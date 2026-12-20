//! Unified Skill Registry UI on the Task page:
//! Browse, filter, pin & prepare frozen Dora 1.1.0 skills, installed SPEC/Octos packages,
//! or compiled-in Nexus3D baselines — or jump directly to Auto-RSI Skill Factory to evolve one.
use super::*;
use dorobot_studio_core::api::skill_registry::{
    self, RegistryCatalog, SkillEntry, SkillExecution, SkillKind,
};
use dorobot_studio_core::i18n;
use dorobot_studio_core::runtime;
use dorobot_studio_core::studio_state;
use dorobot_studio_core::ui::frame;
use serde_json::Value;
use std::sync::mpsc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SkillFilter {
    #[default]
    All,
    Dora,
    Spec,
    Baseline,
}

impl SkillFilter {
    fn matches(self, entry: &SkillEntry) -> bool {
        match self {
            Self::All => true,
            Self::Dora => entry.kind == SkillKind::DoraFrozen,
            Self::Spec => entry.kind == SkillKind::SpecPackage,
            Self::Baseline => entry.kind == SkillKind::BuiltinBaseline,
        }
    }
}

struct CatalogReply {
    catalog: RegistryCatalog,
    prepare_after: bool,
}

#[derive(Default)]
pub(super) struct Skills {
    robot: Option<Robot>,
    catalog: RegistryCatalog,
    filter: SkillFilter,
    selected_id: Option<String>,
    lang_rev: u64,
    pending: Option<mpsc::Receiver<Result<CatalogReply, String>>>,
    error: String,
    dirty_dropdown: bool,
}

fn brief_locked(pkg: &Value, zh: bool) -> String {
    let kind = pkg["kind"].as_str().unwrap_or("");
    let sha: String = pkg["package_sha256"]
        .as_str()
        .unwrap_or("")
        .chars()
        .take(12)
        .collect();
    if kind == "dora-frozen" {
        let title = pkg["title"]
            .as_str()
            .or_else(|| pkg["name"].as_str())
            .unwrap_or("Dora Skill");
        let gate_str = match (
            pkg["gate"]["passed_count"].as_u64(),
            pkg["gate"]["trials"].as_u64(),
        ) {
            (Some(p), Some(n)) if n > 0 => {
                if zh {
                    format!("✓ 门禁 {p}/{n} · ")
                } else {
                    format!("✓ Gate {p}/{n} · ")
                }
            }
            _ => String::new(),
        };
        format!("Dora · {gate_str}{title} · {sha}")
    } else if kind == "builtin-baseline" {
        let title = pkg["title"]
            .as_str()
            .or_else(|| pkg["name"].as_str())
            .unwrap_or("Baseline");
        if zh {
            format!("内置基线 · {title}")
        } else {
            format!("Baseline · {title}")
        }
    } else {
        format!(
            "SPEC · {} {} · {} · {sha}",
            pkg["name"].as_str().unwrap_or(""),
            pkg["version"].as_str().unwrap_or(""),
            pkg["source"].as_str().unwrap_or(""),
        )
    }
}

impl Panel {
    fn filtered_skills(&self) -> Vec<&SkillEntry> {
        self.skills
            .catalog
            .entries
            .iter()
            .filter(|e| self.skills.filter.matches(e))
            .collect()
    }

    fn current_skill_entry(&self) -> Option<&SkillEntry> {
        let filtered = self.filtered_skills();
        if let Some(id) = self.skills.selected_id.as_deref() {
            if let Some(found) = filtered.iter().find(|e| e.id == id) {
                return Some(*found);
            }
        }
        None
    }

    fn sync_skill_dropdown(&mut self, cx: &mut Cx, zh: bool) {
        let filtered = self.filtered_skills();
        let placeholder = if zh {
            "选择统一技能库中的技能（Dora 冻结技能 / SPEC 包 / 内置基线）"
        } else {
            "Choose a skill (Frozen Dora / SPEC package / Built-in baseline)"
        };
        let mut labels = Vec::with_capacity(filtered.len() + 1);
        labels.push(placeholder.to_owned());
        for entry in &filtered {
            labels.push(entry.dropdown_label(zh));
        }
        let sel_idx = self
            .skills
            .selected_id
            .as_deref()
            .and_then(|id| filtered.iter().position(|e| e.id == id))
            .map_or(0, |i| i + 1);
        let dd = self.root.drop_down(cx, ids!(skill_sources));
        dd.set_labels(cx, labels);
        dd.set_selected_item(cx, sel_idx);
        self.skills.dirty_dropdown = false;
    }

    fn catalog_operation(
        &mut self,
        robot: Robot,
        operation: &'static str,
        target: Option<(String, String)>,
    ) {
        let studio = runtime::root();
        let aisle_root = runtime::user_data().join("aisle");
        let state = aisle_root.join("spec-skills");
        let (tx, rx) = mpsc::channel();
        self.skills.pending = Some(rx);
        self.skills.error.clear();
        std::thread::spawn(move || {
            let result = match operation {
                "select" => target
                    .ok_or_else(|| "Missing skill selection".to_owned())
                    .and_then(|(id, sha)| {
                        skill_registry::select(
                            &studio,
                            &aisle_root,
                            &state,
                            robot.name(),
                            &id,
                            Some(&sha),
                        )
                        .map(|catalog| CatalogReply {
                            catalog,
                            prepare_after: true,
                        })
                        .map_err(|e| e.to_string())
                    }),
                "clear" => skill_registry::clear(&studio, &aisle_root, &state, robot.name())
                    .map(|catalog| CatalogReply {
                        catalog,
                        prepare_after: false,
                    })
                    .map_err(|e| e.to_string()),
                _ => skill_registry::discover(&studio, &aisle_root, &state, robot.name(), false)
                    .map(|catalog| CatalogReply {
                        catalog,
                        prepare_after: false,
                    })
                    .map_err(|e| e.to_string()),
            };
            let _ = tx.send(result);
            SignalToUI::set_ui_signal();
        });
    }

    pub(super) fn skill_sync(&mut self, cx: &mut Cx, w: &Workbench) {
        let zh = i18n::language() == i18n::Language::Chinese;
        let light = frame::light_mode();
        let open = self.root.widget(cx, ids!(skill_panel)).visible();
        let active = &w.plan["spec_skill"]["package"];
        self.root
            .widget(cx, ids!(skill_applied))
            .set_visible(cx, active.is_object());
        if active.is_object() {
            let prefix = if zh { "已应用技能 · " } else { "Prepared skill · " };
            self.label(
                cx,
                ids!(skill_applied),
                &format!("{prefix}{}", brief_locked(active, zh)),
            );
        }
        // Keep Controller page quick skill shortcuts localized too.
        self.root.button(cx, ids!(open_skill_library)).set_text(
            cx,
            if zh { "选择已有技能…" } else { "Choose skill…" },
        );
        self.root.button(cx, ids!(open_skill_factory)).set_text(
            cx,
            if zh { "Auto-RSI 进化 →" } else { "Auto-RSI Evolve →" },
        );
        self.root
            .button(cx, ids!(open_skill_factory))
            .set_enabled(cx, w.robot == Robot::Nano);

        if !open {
            return;
        }
        if self.skills.robot != Some(w.robot) {
            self.skills.robot = Some(w.robot);
            self.skills.selected_id = None;
            self.skills.catalog = RegistryCatalog::default();
            self.skills.dirty_dropdown = true;
            self.catalog_operation(w.robot, "list", None);
        }
        let lang_rev = i18n::language_revision();
        if self.skills.lang_rev != lang_rev {
            self.skills.lang_rev = lang_rev;
            self.skills.dirty_dropdown = true;
        }

        // Count by category for filter badges.
        let total_n = self.skills.catalog.entries.len();
        let dora_n = self
            .skills
            .catalog
            .entries
            .iter()
            .filter(|e| e.kind == SkillKind::DoraFrozen)
            .count();
        let spec_n = self
            .skills
            .catalog
            .entries
            .iter()
            .filter(|e| e.kind == SkillKind::SpecPackage)
            .count();
        let base_n = self
            .skills
            .catalog
            .entries
            .iter()
            .filter(|e| e.kind == SkillKind::BuiltinBaseline)
            .count();

        self.root.button(cx, ids!(skill_filter_all)).set_text(
            cx,
            &if zh {
                format!("全部 ({total_n})")
            } else {
                format!("All ({total_n})")
            },
        );
        self.root.button(cx, ids!(skill_filter_dora)).set_text(
            cx,
            &if zh {
                format!("Dora 冻结技能 ({dora_n})")
            } else {
                format!("Dora Frozen ({dora_n})")
            },
        );
        self.root.button(cx, ids!(skill_filter_spec)).set_text(
            cx,
            &if zh {
                format!("SPEC 包 ({spec_n})")
            } else {
                format!("SPEC ({spec_n})")
            },
        );
        self.root.button(cx, ids!(skill_filter_baseline)).set_text(
            cx,
            &if zh {
                format!("内置基线 ({base_n})")
            } else {
                format!("Baselines ({base_n})")
            },
        );
        for (id, active_filter) in [
            (ids!(skill_filter_all) as &[LiveId], self.skills.filter == SkillFilter::All),
            (ids!(skill_filter_dora), self.skills.filter == SkillFilter::Dora),
            (ids!(skill_filter_spec), self.skills.filter == SkillFilter::Spec),
            (ids!(skill_filter_baseline), self.skills.filter == SkillFilter::Baseline),
        ] {
            frame::sync_nav_button(cx, &self.root.widget(cx, id), active_filter, light);
        }

        self.root.button(cx, ids!(skill_use)).set_text(
            cx,
            if zh { "应用并准备技能" } else { "Pin & Prepare" },
        );
        self.root.button(cx, ids!(skill_clear)).set_text(
            cx,
            if zh { "使用直连 AISLE" } else { "Use direct AISLE" },
        );
        self.root.button(cx, ids!(skill_evolve_rsi)).set_text(
            cx,
            if zh { "前往 Auto-RSI 进化 →" } else { "Evolve in Auto-RSI →" },
        );
        self.root.button(cx, ids!(skill_refresh)).set_text(
            cx,
            if zh { "刷新" } else { "Refresh" },
        );

        let reply = self
            .skills
            .pending
            .as_ref()
            .and_then(|rx| match rx.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(_) => Some(Err("Skill registry worker stopped".into())),
            });
        let mut trigger_prepare_pinned = false;
        if let Some(reply) = reply {
            self.skills.pending = None;
            match reply {
                Ok(rep) => {
                    if let Some(sel) = &rep.catalog.selected {
                        self.skills.selected_id = Some(sel.id.clone());
                    } else if self
                        .skills
                        .selected_id
                        .as_deref()
                        .is_none_or(|id| !rep.catalog.entries.iter().any(|e| e.id == id))
                    {
                        self.skills.selected_id = rep.catalog.entries.first().map(|e| e.id.clone());
                    }
                    self.skills.catalog = rep.catalog;
                    self.skills.dirty_dropdown = true;
                    trigger_prepare_pinned = rep.prepare_after;
                }
                Err(e) => self.skills.error = e,
            }
        }
        if trigger_prepare_pinned {
            // Notify parent via studio_state? No — prepare happens directly when skill_use finishes
            // in skill_actions or via a one-shot flag consumed on next handle_event.
            // Store pending prepare in a dedicated flag checked by Panel::handle_event? Even simpler:
            // we set `pending_prepare_skill` below and dispatch it in Panel::actions or right here.
        }
        if self.skills.dirty_dropdown {
            self.sync_skill_dropdown(cx, zh);
        }

        let pending = self.skills.pending.is_some();
        let entry = self.current_skill_entry().cloned();
        let selected = self.skills.catalog.selected.clone();

        // Keep Auto-RSI handoff scenario aligned with the highlighted Dora skill (or active task).
        studio_state::request_dora_factory_scenario(
            entry.as_ref().and_then(|e| e.dora_scenario_id()),
        );

        let info = entry
            .as_ref()
            .map(|e| {
                let mut lines = Vec::new();
                let tier_lbl = e.verification_tier.label(zh);
                lines.push(format!(
                    "{} · {} · {} · {}",
                    e.title, tier_lbl, e.robot, e.source
                ));
                if let Some(g) = &e.gate {
                    let gate_part = match (g.passed_count, g.trials) {
                        (Some(p), Some(n)) if n > 0 => {
                            let pct = g.pass_rate.unwrap_or(p as f64 / n as f64) * 100.0;
                            if zh {
                                format!("门禁 {p}/{n} ({pct:.0}%) · ")
                            } else {
                                format!("Gate {p}/{n} ({pct:.0}%) · ")
                            }
                        }
                        _ => String::new(),
                    };
                    let tilt = g
                        .tilt_deg
                        .map(|t| format!("{t:.2}°"))
                        .unwrap_or_else(|| "-".into());
                    if zh {
                        lines.push(format!(
                            "{gate_part}仿真 {:.2}s ({} 步) · 碰撞 {} · 倾角 {tilt}",
                            g.sim_time_s, g.ticks, g.contacts_count
                        ));
                    } else {
                        lines.push(format!(
                            "{gate_part}sim {:.2}s ({} ticks) · contacts {} · tilt {tilt}",
                            g.sim_time_s, g.ticks, g.contacts_count
                        ));
                    }
                }
                if let SkillExecution::Dora {
                    atomic_services, ..
                } = &e.execution
                {
                    if !atomic_services.is_empty() {
                        if zh {
                            lines.push(format!("5 节点 Dora 服务：{}", atomic_services.join(" + ")));
                        } else {
                            lines.push(format!("5-node Dora services: {}", atomic_services.join(" + ")));
                        }
                    }
                }
                if zh {
                    lines.push(format!(
                        "传感器：{} · 动作单位：{} · SHA-256 {}",
                        e.sensors.join(", "),
                        e.action_units.join(", "),
                        e.short_sha()
                    ));
                } else {
                    lines.push(format!(
                        "Sensors: {} · Action units: {} · SHA-256 {}",
                        e.sensors.join(", "),
                        e.action_units.join(", "),
                        e.short_sha()
                    ));
                }
                lines.join("\n")
            })
            .unwrap_or_default();
        self.label(cx, ids!(skill_contract), &info);

        let errors = self.skills.catalog.errors.join("\n");
        let mut status = if pending {
            if zh {
                "正在扫描统一技能库（Dora 冻结技能 / SPEC 包 / 内置基线）…".into()
            } else {
                "Scanning unified Skill Registry (Dora / SPEC / Built-in)…".into()
            }
        } else if !self.skills.error.is_empty() {
            if zh {
                format!("技能库提示：{}", self.skills.error)
            } else {
                format!("Skill Registry notice: {}", self.skills.error)
            }
        } else if let Some(sel) = &selected {
            if zh {
                format!(
                    "当前已锁定技能：{}（点「应用并准备技能」或在「控制器」页点「生成基线控制器」即可生效）",
                    sel.dropdown_label(true)
                )
            } else {
                format!(
                    "Pinned skill: {} (active for next Prepare & Run)",
                    sel.dropdown_label(false)
                )
            }
        } else if zh {
            "当前模式：直连 AISLE 控制器合成（可在上方挑选 Dora 冻结技能、SPEC 包或内置基线，或点击「前往 Auto-RSI 进化 →」自动生产新技能）".into()
        } else {
            "Active mode: Direct AISLE synthesis (pick a frozen Dora skill, SPEC package, or baseline above, or launch Auto-RSI to evolve a new skill).".into()
        };
        if !errors.is_empty() {
            status.push('\n');
            status.push_str(&errors);
        }
        self.label(cx, ids!(skill_status), &status);
        for (id, enabled) in [
            (
                ids!(skill_use) as &[LiveId],
                entry.as_ref().is_some_and(|e| e.verification_tier.is_pinnable()),
            ),
            (ids!(skill_clear), selected.is_some()),
            (ids!(skill_evolve_rsi), w.robot == Robot::Nano),
            (ids!(skill_refresh), true),
        ] {
            self.root
                .button(cx, id)
                .set_enabled(cx, enabled && !pending && !w.busy());
        }
        let _ = trigger_prepare_pinned;
    }

    pub(super) fn skill_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        b: &mut dyn Backend,
    ) -> bool {
        let Some(w) = b.aisle() else {
            return false;
        };
        let robot = w.robot;
        if !self.root.widget(cx, ids!(skill_panel)).visible() || self.skills.pending.is_some() {
            return false;
        }
        for (id, filter) in [
            (ids!(skill_filter_all) as &[LiveId], SkillFilter::All),
            (ids!(skill_filter_dora), SkillFilter::Dora),
            (ids!(skill_filter_spec), SkillFilter::Spec),
            (ids!(skill_filter_baseline), SkillFilter::Baseline),
        ] {
            if self.root.button(cx, id).clicked(actions) {
                self.skills.filter = filter;
                self.skills.dirty_dropdown = true;
                return true;
            }
        }
        if let Some(i) = self
            .root
            .drop_down(cx, ids!(skill_sources))
            .selected(actions)
        {
            let filtered = self.filtered_skills();
            self.skills.selected_id = i
                .checked_sub(1)
                .and_then(|idx| filtered.get(idx))
                .map(|e| e.id.clone());
            return true;
        }
        if self.root.button(cx, ids!(skill_use)).clicked(actions) {
            if let Some(entry) = self.current_skill_entry().cloned() {
                // Synchronously persist the verified pin so `PreparePinnedSkill` locks it immediately!
                let studio = runtime::root();
                let aisle_root = runtime::user_data().join("aisle");
                let state = aisle_root.join("spec-skills");
                match skill_registry::select(
                    &studio,
                    &aisle_root,
                    &state,
                    robot.name(),
                    &entry.id,
                    Some(&entry.package_sha256),
                ) {
                    Ok(cat) => {
                        self.skills.catalog = cat;
                        self.skills.dirty_dropdown = true;
                        self.skills.error.clear();
                        b.dispatch(Intent::Aisle(Action::PreparePinnedSkill));
                    }
                    Err(e) => {
                        self.skills.error = e.to_string();
                    }
                }
            }
            return true;
        }
        if self.root.button(cx, ids!(skill_clear)).clicked(actions) {
            self.catalog_operation(robot, "clear", None);
            return true;
        }
        if self.root.button(cx, ids!(skill_refresh)).clicked(actions) {
            self.catalog_operation(robot, "list", None);
            return true;
        }
        false
    }
}
