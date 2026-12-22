//! Native AISLE Studio workspace pane for the Dora 1.1.0 Atomic Skill Factory & Full-Auto Gate RSI.
//!
//! 3-Zone Robotics Developer IDE layout:
//! - Left foldable **Scene & Task Browser** (`PortalList` with search, source/status filters,
//!   native file `Open / Import` for saved scenes/tasks/scenarios, and pinned bottom global arena bar).
//! - Top **Selected Scene+Task Context Header & Parameter Bar** (100% scoped to the selected task,
//!   zero redundant buttons between L2 zero-compile and L1 Rust modes).
//! - Main **Contextual Inspector** with 4 tabs:
//!   1. `3D View & Replay` (live ON AIR / selected training run 3D replay / frozen skill / static room preview)
//!   2. `Training State & History (N)` (frozen summary + clickable list of every historical Gate/RSI run + per-check diagnosis + 1-click 3D replay/artifact/log jump)
//!   3. `Skill Artifacts` (`plan.json` / `skill_node.rs` / `dataflow_l2.yml` / `gate_report.json` / 9-node L2 catalog)
//!   4. `Run Log` (live streaming output or selected historical run's `dora.log`)

use crate::metal_replay_view::{MetalReplayAction, MetalReplayViewWidgetExt};
use crate::replay_scrubber::{ReplayCursor, ReplayScrubberAction};
use crate::run_gpu;
use dorobot_nexus_native::LiveSceneFrame;
use dorobot_studio_core::{
    api::dora_factory::{self, DoraScenarioSummary, ScenarioSource, ScenarioTrainingRun},
    api::skill_registry::{friendly_scenario_summary, friendly_scenario_title, humanize_judge_check},
    i18n, runtime,
    ui::frame::{self, Themed},
};
use dorobot_studio_plugin::*;
use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

const AGENT_CHOICES: [&str; 4] = ["codex", "agy", "claude", "octos"];
const ARCH_CHOICES: [&str; 2] = ["l2", "l1"];
const PERC_CHOICES: [&str; 3] = ["rust", "vlm-dryrun", "vlm"];
const TARGET_CHOICES: [&str; 3] = ["sim", "real-nano-mock", "real-nano"];

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum BrowserFilter {
    #[default]
    All,
    Mine,
    Verified,
    Pending,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum RightTab {
    #[default]
    Video,
    History,
    Code,
    Log,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum ActiveInspectTarget {
    /// Inspect the frozen verified skill (or static preview if unfrozen).
    #[default]
    Frozen,
    /// Inspect a specific historical training run index in `self.scenario_runs`.
    Run(usize),
}

fn humanize_predicates_summary(preds: &[String], zh: bool) -> String {
    if preds.is_empty() {
        return if zh {
            "无障碍碰撞 + 轮地稳定".to_owned()
        } else {
            "zero collisions + wheel stability".to_owned()
        };
    }
    let mut placed_n = 0usize;
    let mut zero_contacts = false;
    let mut wheel_ok = false;
    let mut other: Vec<&str> = Vec::new();
    for p in preds {
        let lc = p.to_ascii_lowercase();
        if lc.ends_with("_placed") || lc.contains("on_surface") || lc.contains("placed") {
            placed_n += 1;
        } else if lc.contains("zero_obstacle")
            || lc.contains("zero_contact")
            || lc.contains("collision")
        {
            zero_contacts = true;
        } else if lc.contains("upright") || lc.contains("wheel") || lc.contains("guard") {
            wheel_ok = true;
        } else {
            other.push(p.as_str());
        }
    }
    let mut parts = Vec::new();
    if placed_n > 0 {
        parts.push(if zh {
            format!("{placed_n} 项物体放置")
        } else {
            format!("{placed_n} placements")
        });
    }
    if zero_contacts {
        parts.push(if zh {
            "0 碰撞".to_owned()
        } else {
            "0 collisions".to_owned()
        });
    }
    if wheel_ok {
        parts.push(if zh {
            "倾角<5°".to_owned()
        } else {
            "tilt<5°".to_owned()
        });
    }
    for o in other.iter().take(2) {
        parts.push((*o).to_owned());
    }
    if other.len() > 2 {
        parts.push(if zh {
            format!("等 {} 项", preds.len())
        } else {
            format!("+{} more", other.len() - 2)
        });
    }
    parts.join(" · ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum ArtifactFilter {
    #[default]
    All,
    Plan,
    Dataflow,
    Gate,
    Catalog,
}

fn slice_artifact_bundle(full: &str, flt: ArtifactFilter, zh: bool) -> String {
    if flt == ArtifactFilter::All {
        return full.to_owned();
    }
    let mut sections: Vec<(&str, String)> = Vec::new();
    let mut cur_hdr: &str = "";
    let mut cur_buf = String::new();
    for line in full.lines() {
        if line.starts_with("# === ") || line.starts_with("=== ") {
            if !cur_buf.trim().is_empty() {
                sections.push((cur_hdr, cur_buf.clone()));
            }
            cur_hdr = line;
            cur_buf.clear();
            cur_buf.push_str(line);
            cur_buf.push('\n');
        } else {
            cur_buf.push_str(line);
            cur_buf.push('\n');
        }
    }
    if !cur_buf.trim().is_empty() {
        sections.push((cur_hdr, cur_buf));
    }
    let matched: Vec<String> = sections
        .into_iter()
        .filter(|(hdr, _)| {
            let h = hdr.to_ascii_lowercase();
            match flt {
                ArtifactFilter::All => true,
                ArtifactFilter::Plan => {
                    h.contains("plan.json")
                        || h.contains("skill_node.rs")
                        || h.contains("scenario")
                        || hdr.is_empty()
                }
                ArtifactFilter::Dataflow => h.contains("dataflow"),
                ArtifactFilter::Gate => h.contains("gate") || h.contains("verdict") || h.contains("skill.json"),
                ArtifactFilter::Catalog => h.contains("catalog") || h.contains("l2 ") || h.contains("预构建") || h.contains("pre-built"),
            }
        })
        .map(|(_, body)| body)
        .collect();
    if matched.is_empty() {
        if zh {
            "当前轮次未生成该类别产物，可切换「全部」查看完整内容。".to_owned()
        } else {
            "No artifact section of this type in the selected run; switch to All to inspect the full bundle.".to_owned()
        }
    } else {
        matched.join("\n")
    }
}

fn title_case_snake(s: &str) -> String {
    s.split('_')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let up = w.to_ascii_uppercase();
            if matches!(
                up.as_str(),
                "SE" | "SW" | "NE" | "NW" | "RGB" | "IK" | "FK" | "L1" | "L2" | "VLM" | "ARP" | "URDF"
            ) {
                return up;
            }
            let mut cs = w.chars();
            match cs.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), cs.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn short_skill_name(raw: &str) -> &str {
    raw.rsplit('.').next().unwrap_or(raw)
}

fn humanize_judge_check_rich(name: &str, detail: &str, passed: bool, zh: bool) -> String {
    let base = humanize_judge_check(name, detail, passed, zh);
    let icon = if passed { "✓" } else { "✕" };
    // If `humanize_judge_check` returned the raw snake_case predicate name verbatim, format it nicely.
    let raw_trimmed = base.trim_start_matches(['✓', '✕', ' ']);
    if raw_trimmed == name && name.contains('_') {
        if let Some((obj, dst)) = name.split_once("_tossed_in_") {
            let o = title_case_snake(obj);
            let d = title_case_snake(dst);
            return if zh {
                format!("{icon} {o} 已投入 {d}")
            } else {
                format!("{icon} {o} tossed into {d}")
            };
        }
        if let Some((obj, dst)) = name.split_once("_on_") {
            let o = title_case_snake(obj);
            let d = title_case_snake(dst);
            return if zh {
                format!("{icon} {o} 已放至 {d}")
            } else {
                format!("{icon} {o} placed on {d}")
            };
        }
        if let Some((obj, dst)) = name.split_once("_in_") {
            let o = title_case_snake(obj);
            let d = title_case_snake(dst);
            return if zh {
                format!("{icon} {o} 已进入 {d}")
            } else {
                format!("{icon} {o} inside {d}")
            };
        }
        let pretty = title_case_snake(name);
        if detail.is_empty() {
            return format!("{icon} {pretty}");
        }
        return format!("{icon} {pretty} ({detail})");
    }
    base
}

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*
    mod.widgets.DoraFactoryPaneBase = #(DoraFactoryPane::register_widget(vm))
    let Card = mod.widgets.ux.Card{padding:12.0 spacing:8.0 flow:Down draw_bg +:{light:mod.widgets.ux.LIGHT border_radius:6.0}}
    let Bar = View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}}
    let Section = Label{width:Fit text:"" draw_text +:{light:mod.widgets.ux.LIGHT text_style:mod.widgets.ux.TEXT_META{}}}
    let Title = Label{width:Fill text:"" draw_text +:{light:mod.widgets.ux.LIGHT text_style:mod.widgets.ux.TEXT_TITLE{}}}
    let Body = Label{width:Fill max_lines:0 text:"" draw_text +:{light:mod.widgets.ux.LIGHT}}
    let Field = TextInput{
        width: Fill height: 28 min_height: 0 margin: 0
        padding: Inset{left: 8 right: 8 top: 4 bottom: 4}
        draw_bg +: {
            light: uniform(mod.widgets.ux.LIGHT)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 4.0)
                let base = mix(#x1A1C21, #xFFFFFF, self.light)
                let hov = mix(#x22252C, #xF7F9FC, self.light)
                let edge = mix(#x3A3E48, #xC7CCD4, self.light)
                let acc = mix(#x0A84FF, #x007AFF, self.light)
                sdf.fill_keep(mix(base, hov, self.hover * 0.65))
                sdf.stroke(mix(edge, acc, self.focus), 1.0)
                return sdf.result
            }
        }
        draw_text +: {
            light: uniform(mod.widgets.ux.LIGHT)
            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 11.2}
            get_color: fn() {
                let normal = mix(#xF3F4F6, #x1C1C1E, self.light)
                let empty = mix(#x717888, #x8E95A2, self.light)
                return mix(normal, empty, self.empty)
            }
        }
    }
    let Tool = mod.widgets.ux.ToolButton{height:28 min_height:28}
    let IconBtn = mod.widgets.ux.IconButton{width:28 height:28 min_height:28}
    let StopIconBtn = mod.widgets.ux.StopIconButton{width:30 height:30 min_height:30}

    // Rich clickable 2-line Scene+Task browser card with left colored status accent bar.
    // Visible text is rendered by non-overlapping flex labels above; button keeps a11y text transparent.
    let BrowserCardBg = mod.widgets.nx.NxBtn {
        width: Fill height: 56 min_height: 56
        align: Align{x: 0.0 y: 0.0}
        padding: Inset{left: 12 right: 12 top: 4 bottom: 4}
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 11.5}
            max_lines: 1 text_overflow: Ellipsis
            get_color: fn() { return vec4(0.0, 0.0, 0.0, 0.0) }
        }
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            // tone: 0=neutral/untrained, 1=verified/green, 2=in-progress/amber, 3=failed/red
            tone: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 1.0, self.rect_size.x - 1.0, self.rect_size.y - 2.0, 5.0)
                let idle = mix(#x1D2026, #xF7F9FC, self.light)
                let hov = mix(#x272B35, #xEAF1FB, self.light)
                let sel = mix(#x163454, #xD8E9FF, self.light)
                let face = mix(mix(idle, hov, self.hover), sel, self.on)
                let edge_idle = mix(#x2A2E38, #xE2E6EE, self.light)
                let edge_sel = mix(#x0A84FF, #x007AFF, self.light)
                sdf.fill_keep(face)
                sdf.stroke(mix(edge_idle, edge_sel, self.on), mix(0.8, 1.2, self.on))

                // Left 3px status accent bar
                let is_ok = step(0.5, self.tone) * step(self.tone, 1.5)
                let is_warn = step(1.5, self.tone) * step(self.tone, 2.5)
                let is_fail = step(2.5, self.tone)
                let c_none = mix(#x4A5160, #xCBD5E1, self.light)
                let c_ok = mix(#x22C55E, #x16A34A, self.light)
                let c_warn = mix(#xF59E0B, #xD97706, self.light)
                let c_fail = mix(#xEF4444, #xDC2626, self.light)
                let bar_c = mix(mix(mix(c_none, c_ok, is_ok), c_warn, is_warn), c_fail, is_fail)
                sdf.box(2.0, 7.0, 3.0, self.rect_size.y - 14.0, 1.5)
                sdf.fill(bar_c)
                return sdf.result
            }
        }
    }

    let CardTitleLabel = Label {
        width: Fill height: Fit padding: 0 max_lines: 1 text_overflow: Ellipsis
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            on: instance(0.0)
            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 11.6}
            get_color: fn() {
                let idle = mix(#xE5E9F0, #x1B222C, self.light)
                let sel = mix(#xFFFFFF, #x004EA8, self.light)
                return mix(idle, sel, self.on)
            }
        }
    }

    let CardSubLabel = Label {
        width: Fill height: Fit padding: 0 max_lines: 1 text_overflow: Ellipsis
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 10.2}
            get_color: fn() { return mix(#x8B93A3, #x64748B, self.light) }
        }
    }

    let CardBadgeLabel = Label {
        width: Fit height: Fit padding: 0 max_lines: 1
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            tone: instance(0.0)
            text_style: mod.widgets.ux.FONT_BOLD{font_size: 10.2}
            get_color: fn() {
                let is_ok = step(0.5, self.tone) * step(self.tone, 1.5)
                let is_warn = step(1.5, self.tone) * step(self.tone, 2.5)
                let is_fail = step(2.5, self.tone)
                let c_none = mix(#x8B93A3, #x6B7280, self.light)
                let c_ok = mix(#x4ADE80, #x15803D, self.light)
                let c_warn = mix(#xFBBF24, #xB45309, self.light)
                let c_fail = mix(#xF87171, #xDC2626, self.light)
                return mix(mix(mix(c_none, c_ok, is_ok), c_warn, is_warn), c_fail, is_fail)
            }
        }
    }

    let FilterPill = mod.widgets.nx.NxBtn {
        width: Fit height: 24 min_height: 24
        padding: Inset{left: 7 right: 7 top: 0 bottom: 0}
        align: Align{x: 0.5 y: 0.5}
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 10.8}
            get_color: fn() {
                let idle = mix(#xAEB6C4, #x4B5563, self.light)
                let sel = mix(#x64B5FF, #x0066CC, self.light)
                return mix(idle, sel, self.on)
            }
        }
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 4.0)
                let idle = mix(#x242831, #xEFF2F7, self.light)
                let hov = mix(#x2E333F, #xE2E9F5, self.light)
                let sel = mix(#x19334D, #xDCEBFF, self.light)
                sdf.fill_keep(mix(mix(idle, hov, self.hover), sel, self.on))
                let edge_i = mix(#x343844, #xD6DCE6, self.light)
                let edge_s = mix(#x0A84FF, #x007AFF, self.light)
                sdf.stroke(mix(edge_i, edge_s, self.on), 1.0)
                return sdf.result
            }
        }
    }

    let SubBanner = View {
        width: Fill height: Fit flow: Down spacing: 4
        padding: Inset{left: 10 right: 10 top: 8 bottom: 8}
        show_bg: true
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                sdf.fill_keep(mix(#x1B1E24, #xF4F6FA, self.light))
                sdf.stroke(mix(#x2D313B, #xDCE1EA, self.light), 1.0)
                return sdf.result
            }
        }
    }

    let FailBanner = View {
        width: Fill height: Fit flow: Down spacing: 3
        padding: Inset{left: 10 right: 10 top: 7 bottom: 7}
        show_bg: true
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                sdf.fill_keep(mix(#x2E161A, #xFEF2F2, self.light))
                sdf.stroke(mix(#xDC2626, #xFCA5A5, self.light), 1.0)
                return sdf.result
            }
        }
    }

    mod.widgets.DoraFactoryPane = set_type_default() do mod.widgets.DoraFactoryPaneBase{
        width:Fill height:Fill flow:Right spacing:10

        // ====================================================================
        // ZONE 1: Foldable Scene & Task Browser (replaces cramped dropdown)
        // ====================================================================
        df_browser_collapsed := Card{
            visible: false
            width: 38 height: Fill
            padding: Inset{left: 5 right: 5 top: 8 bottom: 8}
            flow: Down align: Align{x: 0.5} spacing: 8
            df_browser_expand := Tool{width: 28 height: 28 min_height: 28 padding: 0 text: "›"}
            df_browser_count_mini := CardSubLabel{width: Fit text: "0"}
            View{width: 1 height: Fill}
            df_collapsed_arena_btn := mod.widgets.nx.NxBtn{
                width: 26 height: 26 min_height: 26
                padding: 0 align: Align{x: 0.5 y: 0.5}
                text: "●"
                draw_bg +: {
                    light: mod.widgets.ux.LIGHT
                    pixel: fn() {
                        let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                        sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                        let base = mix(#x1F242D, #xEEF2F7, self.light)
                        let hov = mix(#x2B313E, #xE2E8F0, self.light)
                        sdf.fill_keep(mix(base, hov, self.hover))
                        sdf.stroke(mix(#x333945, #xCBD5E1, self.light), 1.0)
                        return sdf.result
                    }
                }
                draw_text +: {
                    light: mod.widgets.ux.LIGHT
                    online: instance(0.0)
                    text_style: mod.widgets.ux.FONT_BOLD{font_size: 12.0}
                    get_color: fn() {
                        let off = mix(#xF59E0B, #xB45309, self.light)
                        let on = mix(#x4ADE80, #x16A34A, self.light)
                        return mix(off, on, self.online)
                    }
                }
            }
        }

        df_browser := Card{width: 304 height: Fill padding: Inset{left: 10 right: 10 top: 10 bottom: 8} spacing: 6
            // Header
            Bar{spacing: 4
                df_title := Label{
                    width: Fit height: Fit max_lines: 1
                    draw_text +: {
                        light: mod.widgets.ux.LIGHT
                        text_style: mod.widgets.ux.FONT_BOLD{font_size: 12.5}
                        get_color: fn() { return mix(#xF3F4F6, #x111827, self.light) }
                    }
                    text: "Scene · Task Browser"
                }
                df_summary := CardSubLabel{width: Fill align: Align{x: 1.0 y: 0.5} text: ""}
                df_refresh := IconBtn{width: 24 height: 24 min_height: 24 a11y_name: "Refresh tasks & skills" draw_icon.svg: crate_resource("self:resources/modeling/refresh.svg")}
                df_browser_collapse := Tool{width: 24 height: 24 min_height: 24 padding: 0 text: "‹"}
            }

            // Open / Load saved Scene+Task from disk + Create/Edit in Task page
            Bar{spacing: 5
                df_import_btn := Tool{width: Fill height: 27 min_height: 27 text: "Open / Load…"}
                df_edit_task_btn := Tool{width: Fill height: 27 min_height: 27 text: "+ New / Edit"}
            }

            // Instant search
            df_search := Field{height: 30 text: "" empty_text: "Search scene, task, object…"}

            // Filter pills
            Bar{spacing: 4
                df_flt_all := FilterPill{width: Fill text: "All"}
                df_flt_mine := FilterPill{width: Fill text: "Mine"}
                df_flt_verified := FilterPill{width: Fill text: "Verified"}
                df_flt_pending := FilterPill{width: Fill text: "Pending"}
            }

            // Scrollable Scene+Task Browser list
            View{width: Fill height: Fill flow: Overlay
                df_browser_empty := Body{
                    visible: false
                    margin: Inset{top: 20 left: 4 right: 4}
                    text: "No matching scenes or tasks."
                }
                df_scenario_list := PortalList{
                    width: Fill height: Fill
                    ScenarioRow := View{
                        width: Fill height: 60 flow: Overlay
                        padding: Inset{top: 2 bottom: 2}
                        row_btn := BrowserCardBg{}
                        View{
                            width: Fill height: Fill flow: Down
                            padding: Inset{left: 13 right: 10 top: 9 bottom: 7}
                            spacing: 4
                            Bar{height: 18 spacing: 6 align: Align{y: 0.5}
                                title_lbl := CardTitleLabel{text: ""}
                                badge := CardBadgeLabel{text: ""}
                            }
                            sub := CardSubLabel{height: 15 text: ""}
                        }
                    }
                }
            }

            // Pinned Global Physics Engine Footer (visually decoupled from task workflow!)
            df_arena_footer := SubBanner{padding: Inset{left: 8 right: 8 top: 6 bottom: 6} spacing: 5
                Bar{spacing: 4
                    df_arena_status := Label{
                        width: Fill height: Fit max_lines: 1 text_overflow: Ellipsis
                        draw_text +: {
                            light: mod.widgets.ux.LIGHT
                            online: instance(0.0)
                            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 11.0}
                            get_color: fn() {
                                let off = mix(#xF59E0B, #xB45309, self.light)
                                let on = mix(#x4ADE80, #x15803D, self.light)
                                return mix(off, on, self.online)
                            }
                        }
                        text: "● Checking arena…"
                    }
                    df_check_arena := IconBtn{width: 24 height: 24 min_height: 24 a11y_name: "Check physics arena health" draw_icon.svg: crate_resource("self:resources/modeling/pulse.svg")}
                    df_start_arena := IconBtn{width: 24 height: 24 min_height: 24 a11y_name: "Start physics arena" draw_icon.svg: crate_resource("self:resources/modeling/play.svg")}
                    df_arena_cfg_btn := IconBtn{width: 24 height: 24 min_height: 24 a11y_name: "Configure arena URL" draw_icon.svg: crate_resource("self:resources/modeling/gear.svg")}
                }
                df_arena_url_row := Bar{visible: false
                    df_arena_url := Field{height: 26 text: "http://127.0.0.1:8766" empty_text: "http://127.0.0.1:8766"}
                }
            }
        }

        // ====================================================================
        // ZONE 2 & 3: Selected Scene+Task Context Stage + Tabbed Inspector
        // ====================================================================
        df_workspace := View{width: Fill height: Fill flow: Down spacing: 8

            // Contextual Header + Task-Scoped Learning & Gate Controls
            df_context_card := Card{width: Fill height: Fit padding: Inset{left: 14 right: 14 top: 10 bottom: 10} spacing: 6
                // Row 1: Full-width identity of selected Scene+Task (never crushed by metadata)
                Bar{spacing: 8
                    df_ctx_chip := mod.widgets.ux.MockupChip{
                        draw_bg +: {tone: 0.0}
                        chip_text +: {text: "Pending" draw_text +: {tone: 0.0}}
                    }
                    df_ctx_title := Label{
                        width: Fill height: Fit padding: 0 max_lines: 1 text_overflow: Ellipsis
                        draw_text +: {
                            light: mod.widgets.ux.LIGHT
                            text_style: mod.widgets.ux.FONT_BOLD{font_size: 13.5}
                            get_color: fn() { return mix(#xF3F4F6, #x111827, self.light) }
                        }
                        text: "Select a Scene & Task"
                    }
                    df_open_folder := IconBtn{width: 26 height: 26 min_height: 26 a11y_name: "Open skill or scenario folder" draw_icon.svg: crate_resource("self:resources/modeling/folder.svg")}
                    df_mp4_bar := Bar{visible: false width: Fit spacing: 4
                        df_mp4_btn := Tool{height: 26 min_height: 26 padding: Inset{left: 8 right: 8 top: 0 bottom: 0} text: "MP4"}
                        df_open_mp4 := Tool{visible: false height: 26 min_height: 26 padding: Inset{left: 8 right: 8 top: 0 bottom: 0} text: "Play"}
                    }
                }

                // Row 1b: Scene/Task metadata subtitle + live inline status note
                Bar{spacing: 8
                    df_ctx_meta := CardSubLabel{width: Fit text: ""}
                    df_status := Label{
                        width: Fill height: Fit padding: 0 max_lines: 1 text_overflow: Ellipsis
                        align: Align{x: 1.0 y: 0.5}
                        draw_text +: {
                            light: mod.widgets.ux.LIGHT
                            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 10.8}
                            get_color: fn() { return mix(#x93C5FD, #x1D4ED8, self.light) }
                        }
                        text: ""
                    }
                }

                // Row 2: Task-scoped training architecture, agent, perception & execution target (zero truncation!)
                Bar{spacing: 6
                    df_arch_lbl := Section{text: "Arch"}
                    df_arch_choice := AisleChoice{width: 148 height: 28 draw_text +: {max_lines: 1 text_overflow: Ellipsis}}
                    df_agent_lbl := Section{text: "AI"}
                    df_rsi_agent := AisleChoice{width: 98 height: 28 draw_text +: {max_lines: 1 text_overflow: Ellipsis}}
                    df_perc_choice := AisleChoice{width: 112 height: 28 draw_text +: {max_lines: 1 text_overflow: Ellipsis}}
                    df_target_choice := AisleChoice{width: 128 height: 28 draw_text +: {max_lines: 1 text_overflow: Ellipsis}}
                }

                // Row 3: Non-redundant contextual actions + Gate thresholds (always visible, never clipped!)
                Bar{spacing: 6
                    df_rsi_btn := mod.widgets.ux.PrimaryButton{width: Fit height: 30 min_height: 30 padding: Inset{left: 12 right: 12 top: 0 bottom: 0} text: "Learn & Verify"}
                    df_replay_btn := Tool{width: Fit height: 30 min_height: 30 padding: Inset{left: 10 right: 10 top: 0 bottom: 0} text: "Re-test"}
                    df_codex_btn := Tool{visible: false width: Fit height: 30 min_height: 30 padding: Inset{left: 10 right: 10 top: 0 bottom: 0} text: "Direct Rust"}
                    df_stop_btn := StopIconBtn{visible: false a11y_name: "Stop active learning or verification job" draw_icon.svg: crate_resource("self:resources/modeling/stop.svg")}
                    View{width: Fill height: 1}
                    df_trials_lbl := Section{text: "N"}
                    df_gate_trials := Field{width: 34 height: 26 text: "5" empty_text: "5"}
                    df_ratio_lbl := Section{text: "%"}
                    df_gate_ratio := Field{width: 38 height: 26 text: "80" empty_text: "80"}
                    df_perturb_lbl := Section{text: "±cm"}
                    df_gate_perturb := Field{width: 34 height: 26 text: "2" empty_text: "2"}
                }
            }

            // Tabbed Contextual Inspector
            df_right := Card{width: Fill height: Fill padding: 12 spacing: 8
                Bar{spacing: 6
                    df_tab_video := Tool{text: "3D View"}
                    df_tab_history := Tool{text: "Runs"}
                    df_tab_code := Tool{text: "Artifacts"}
                    df_tab_log := Tool{text: "Log"}
                    df_right_meta := Label{
                        width: Fill height: Fit padding: Inset{right: 6} max_lines: 1 text_overflow: Ellipsis
                        align: Align{x: 1.0 y: 0.5}
                        draw_text +: {
                            light: mod.widgets.ux.LIGHT
                            text_style: mod.widgets.ux.TEXT_META{}
                            get_color: fn() { return mix(#x9CA3AF, #x4B5563, self.light) }
                        }
                        text: ""
                    }
                }

                // Tab 1: 3D View & Replay
                df_video_panel := View{width: Fill height: Fill flow: Down spacing: 6
                    df_kf_bar := Bar{visible: false
                        df_kf_0 := Tool{text: "Start"}
                        df_kf_1 := Tool{text: "Mid"}
                        df_kf_2 := Tool{text: "Final"}
                        df_kf_3 := Tool{text: "Top-down"}
                        df_kf_4 := Tool{text: "Robot Head"}
                    }
                    df_video_hint := Body{visible: false max_lines: 2 text: ""}
                    df_replay := MetalReplayView{width: Fill height: Fill show_scrubber: true compact_cam_labels: false}
                    df_video_footer := SubBanner{padding: Inset{left: 10 right: 10 top: 7 bottom: 7} spacing: 3
                        Bar{spacing: 6
                            df_instruction := Label{
                                width: Fill height: Fit max_lines: 1 text_overflow: Ellipsis
                                draw_text +: {
                                    light: mod.widgets.ux.LIGHT
                                    text_style: mod.widgets.ux.FONT_REGULAR{font_size: 11.2}
                                    get_color: fn() { return mix(#xD1D5DB, #x374151, self.light) }
                                }
                                text: ""
                            }
                            df_video_reset_frozen_btn := Tool{visible: false height: 24 min_height: 24 padding: Inset{left: 8 right: 8 top: 0 bottom: 0} text: "Back to Frozen"}
                            df_jump_history_btn := Tool{height: 24 min_height: 24 padding: Inset{left: 8 right: 8 top: 0 bottom: 0} text: "Runs →"}
                        }
                        df_metrics := Label{
                            width: Fill height: Fit max_lines: 1 text_overflow: Ellipsis
                            draw_text +: {
                                light: mod.widgets.ux.LIGHT
                                // tone: 0=info/blue, 1=passed/green, 3=failed/red
                                tone: instance(0.0)
                                text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 11.0}
                                get_color: fn() {
                                    let is_ok = step(0.5, self.tone) * step(self.tone, 1.5)
                                    let is_fail = step(2.5, self.tone)
                                    let c_info = mix(#x93C5FD, #x1D4ED8, self.light)
                                    let c_ok = mix(#x4ADE80, #x15803D, self.light)
                                    let c_fail = mix(#xFCA5A5, #xDC2626, self.light)
                                    return mix(mix(c_info, c_ok, is_ok), c_fail, is_fail)
                                }
                            }
                            text: ""
                        }
                    }
                }

                // Tab 2: Training State & Run History under THIS Scene+Task
                df_history_panel := View{visible: false width: Fill height: Fill flow: Down spacing: 8
                    df_frozen_banner := SubBanner{padding: Inset{left: 12 right: 12 top: 8 bottom: 8} spacing: 4
                        df_frozen_title := Label{
                            width: Fill height: Fit max_lines: 1 text_overflow: Ellipsis
                            draw_text +: {
                                light: mod.widgets.ux.LIGHT
                                text_style: mod.widgets.ux.FONT_BOLD{font_size: 12.2}
                                get_color: fn() { return mix(#xF3F4F6, #x111827, self.light) }
                            }
                            text: ""
                        }
                        df_frozen_body := Body{max_lines: 0 text: ""}
                    }
                    View{width: Fill height: Fill flow: Right spacing: 10
                        // Left: scrollable list of Frozen + All historical runs/rounds
                        View{width: 304 height: Fill flow: Down spacing: 5
                            df_runs_heading := Section{text: "Training & Gate Runs"}
                            View{width: Fill height: Fill flow: Overlay
                                df_runs_empty := Body{
                                    visible: false
                                    margin: Inset{top: 16 left: 4 right: 4}
                                    text: "No training runs recorded for this scene & task yet."
                                }
                                df_runs_list := PortalList{
                                    width: Fill height: Fill
                                    RunRow := View{
                                        width: Fill height: 60 flow: Overlay
                                        padding: Inset{top: 2 bottom: 2}
                                        row_btn := BrowserCardBg{}
                                        View{
                                            width: Fill height: Fill flow: Down
                                            padding: Inset{left: 13 right: 10 top: 9 bottom: 7}
                                            spacing: 4
                                            Bar{height: 18 spacing: 6 align: Align{y: 0.5}
                                                title_lbl := CardTitleLabel{text: ""}
                                                badge := CardBadgeLabel{text: ""}
                                            }
                                            sub := CardSubLabel{height: 15 text: ""}
                                        }
                                    }
                                }
                            }
                        }
                        // Right: Selected run diagnosis + 1-click 3D Replay / Artifact / Log jump
                        df_run_detail_card := SubBanner{width: Fill height: Fill padding: 12 spacing: 8
                            Bar{spacing: 6
                                df_run_detail_title := Label{
                                    width: Fill height: Fit padding: 0 max_lines: 1 text_overflow: Ellipsis
                                    draw_text +: {
                                        light: mod.widgets.ux.LIGHT
                                        text_style: mod.widgets.ux.FONT_BOLD{font_size: 12.4}
                                        get_color: fn() { return mix(#xF3F4F6, #x111827, self.light) }
                                    }
                                    text: ""
                                }
                                df_run_detail_time := CardSubLabel{width: Fit text: ""}
                            }
                            Bar{spacing: 5
                                df_run_play_3d_btn := mod.widgets.ux.PrimaryButton{width: Fit height: 28 min_height: 28 padding: Inset{left: 10 right: 10 top: 0 bottom: 0} text: "▶ 3D Replay"}
                                df_run_view_code_btn := Tool{height: 28 min_height: 28 padding: Inset{left: 8 right: 8 top: 0 bottom: 0} text: "Artifacts"}
                                df_run_view_log_btn := Tool{height: 28 min_height: 28 padding: Inset{left: 8 right: 8 top: 0 bottom: 0} text: "Log"}
                                df_run_open_dir_btn := IconBtn{width: 28 height: 28 min_height: 28 a11y_name: "Open run directory" draw_icon.svg: crate_resource("self:resources/modeling/folder.svg")}
                            }
                            df_run_fail_callout := FailBanner{visible: false
                                df_run_fail_title := Label{
                                    width: Fill height: Fit padding: 0 max_lines: 1 text_overflow: Ellipsis
                                    draw_text +: {
                                        light: mod.widgets.ux.LIGHT
                                        text_style: mod.widgets.ux.FONT_BOLD{font_size: 11.4}
                                        get_color: fn() { return mix(#xF87171, #xDC2626, self.light) }
                                    }
                                    text: ""
                                }
                                df_run_fail_body := Label{
                                    width: Fill height: Fit padding: 0 max_lines: 0
                                    draw_text +: {
                                        light: mod.widgets.ux.LIGHT
                                        text_style: mod.widgets.ux.FONT_REGULAR{font_size: 11.0}
                                        get_color: fn() { return mix(#xFCA5A5, #xB91C1C, self.light) }
                                    }
                                    text: ""
                                }
                            }
                            df_run_detail_scroll := ScrollYView{width: Fill height: Fill flow: Down
                                scroll_bars +: {scroll_bar_y +: {bar_size: 8.0 bar_side_margin: 2.0}}
                                df_run_detail_body := Body{max_lines: 0 text: ""}
                            }
                        }
                    }
                }

                // Tab 3: Skill Artifacts (plan.json / skill_node.rs / dataflow.yml / L2 catalog)
                df_code_panel := View{visible: false width: Fill height: Fill flow: Down spacing: 6
                    Bar{spacing: 5
                        df_art_all := FilterPill{text: "All"}
                        df_art_plan := FilterPill{text: "Plan / Code"}
                        df_art_flow := FilterPill{text: "Dataflow"}
                        df_art_gate := FilterPill{text: "Gate"}
                        df_art_cat := FilterPill{text: "L2 Catalog"}
                        View{width: Fill height: 1}
                        df_code_reset_frozen := Tool{visible: false height: 24 min_height: 24 padding: Inset{left: 8 right: 8 top: 0 bottom: 0} text: "View Frozen"}
                    }
                    df_code_banner := Section{width: Fill text: ""}
                    df_code_scroll := ScrollYView{width: Fill height: Fill flow: Down padding: 6
                        scroll_bars +: {scroll_bar_y +: {bar_size: 8.0 bar_side_margin: 2.0}}
                        df_code_text := Body{max_lines: 0 text: ""}
                    }
                }

                // Tab 4: Run Log (live stdout/stderr or historical dora.log)
                df_log_panel := View{visible: false width: Fill height: Fill flow: Down spacing: 6
                    Bar{
                        df_log_banner := Section{width: Fill text: ""}
                        df_log_live_btn := Tool{visible: false height: 24 min_height: 24 text: "Live Log"}
                    }
                    df_log_scroll := ScrollYView{width: Fill height: Fill flow: Down padding: 6
                        scroll_bars +: {scroll_bar_y +: {bar_size: 8.0 bar_side_margin: 2.0}}
                        df_log_text := Body{max_lines: 0 text: "No Dora Factory run started yet."}
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DoraFactoryAction {
    #[default]
    None,
    JobFinished,
    RequestImportDialog,
}

enum RunnerMsg {
    Log(String),
    LiveStatus(String),
    LiveGpuFrame(Box<LiveSceneFrame>),
    Arena(Result<String, String>),
    Finished { ok: bool, summary: String },
}

#[derive(Clone, Debug)]
struct RunListRow {
    target: ActiveInspectTarget,
    title: String,
    subtitle: String,
    badge: String,
    tone: f64,
}

#[derive(Script, ScriptHook, Widget)]
pub struct DoraFactoryPane {
    #[deref]
    view: View,
    #[rust]
    loaded: bool,
    #[rust]
    theme_rev: u64,
    #[rust]
    lang_rev: u64,
    #[rust]
    browser_collapsed: bool,
    #[rust]
    arena_cfg_open: bool,
    #[rust]
    filter: BrowserFilter,
    #[rust]
    search_query: String,
    #[rust]
    scenarios: Vec<DoraScenarioSummary>,
    #[rust]
    filtered_indices: Vec<usize>,
    #[rust]
    selected: usize,
    #[rust]
    runs_scenario_id: Option<String>,
    #[rust]
    scenario_runs: Vec<ScenarioTrainingRun>,
    #[rust]
    run_rows: Vec<RunListRow>,
    #[rust]
    inspect_target: ActiveInspectTarget,
    #[rust]
    right_tab: RightTab,
    #[rust]
    artifact_filter: ArtifactFilter,
    #[rust]
    pending_autoplay_3d: bool,
    #[rust]
    prefer_live_log: bool,
    #[rust]
    rsi_agent_idx: usize,
    #[rust]
    arch_idx: usize,
    #[rust]
    perc_idx: usize,
    #[rust]
    target_idx: usize,
    #[rust]
    last_catalog_sync: Option<Instant>,
    #[rust]
    last_synced_scene_id: Option<String>,
    #[rust]
    arena_status: String,
    #[rust]
    status_note: String,
    #[rust]
    log_lines: Vec<String>,
    #[rust]
    running: bool,
    #[rust]
    active_child: Arc<Mutex<Option<Child>>>,
    #[rust]
    cancel_flag: Arc<AtomicBool>,
    #[rust]
    rx: Option<mpsc::Receiver<RunnerMsg>>,
    #[rust]
    cursor: ReplayCursor,
    #[rust]
    cursor_key: Option<(String, usize)>,
    #[rust]
    shown_frame: Option<PathBuf>,
    #[rust]
    pinned_keyframe: Option<(String, PathBuf)>,
    #[rust]
    cached_code_key: Option<String>,
    #[rust]
    cached_code_text: String,
    #[rust]
    cached_hist_log_key: Option<String>,
    #[rust]
    cached_hist_log_text: String,
    #[rust]
    live_gpu_frame: Option<LiveSceneFrame>,
    #[rust]
    live_caption: String,
    #[rust]
    arena_preview_bridge: run_gpu::ArenaLiveBridge,
    #[rust]
    cached_preview_key: Option<PathBuf>,
    #[rust]
    cached_preview_frame: Option<LiveSceneFrame>,
    #[rust]
    pending_job_finished: bool,
    #[rust]
    pending_import_dialog: bool,
}

impl DoraFactoryPane {
    fn studio_root(&self) -> PathBuf {
        runtime::root()
    }

    fn aisle_root(&self) -> PathBuf {
        runtime::user_data().join("aisle")
    }

    fn current(&self) -> Option<&DoraScenarioSummary> {
        self.scenarios.get(self.selected)
    }

    fn is_mine(sc: &DoraScenarioSummary) -> bool {
        matches!(
            sc.source,
            ScenarioSource::ActiveStudioTask
                | ScenarioSource::SavedStudioTask
                | ScenarioSource::CustomScenario
        )
    }

    fn is_verified(sc: &DoraScenarioSummary) -> bool {
        sc.frozen.as_ref().is_some_and(|f| f.passed)
    }

    fn find_scenario_for_active_scene(
        scenarios: &[DoraScenarioSummary],
        scene: &dorobot_studio_core::studio_state::ActiveSceneRef,
    ) -> Option<usize> {
        let s_name = scene.name.trim().to_ascii_lowercase();
        let s_id = scene.id.trim().to_ascii_lowercase();
        if s_name.is_empty() && s_id.is_empty() {
            return None;
        }
        if let Some(pos) = scenarios.iter().position(|sc| {
            sc.source == ScenarioSource::ActiveStudioTask
                && sc
                    .scene_name
                    .as_deref()
                    .is_some_and(|n| n.trim().eq_ignore_ascii_case(&s_name))
        }) {
            return Some(pos);
        }
        if let Some(pos) = scenarios.iter().position(|sc| {
            sc.scene_name
                .as_deref()
                .is_some_and(|n| n.trim().eq_ignore_ascii_case(&s_name))
        }) {
            return Some(pos);
        }
        if s_id == "scene-tidy01" || s_name.contains("tidybot") {
            if let Some(pos) = scenarios
                .iter()
                .position(|sc| sc.id == "07_tidybot_living_room_sort")
            {
                return Some(pos);
            }
        }
        if !s_name.is_empty() {
            if let Some(pos) = scenarios.iter().position(|sc| {
                let t = sc.title.to_ascii_lowercase();
                let sn = sc.scene_name.as_deref().unwrap_or("").to_ascii_lowercase();
                t.contains(&s_name) || (!sn.is_empty() && s_name.contains(&sn))
            }) {
                return Some(pos);
            }
        }
        None
    }

    fn rebuild_filtered_list(&mut self, zh: bool) {
        let q = self.search_query.trim().to_ascii_lowercase();
        self.filtered_indices.clear();
        for (i, sc) in self.scenarios.iter().enumerate() {
            let pass_filter = match self.filter {
                BrowserFilter::All => true,
                BrowserFilter::Mine => Self::is_mine(sc),
                BrowserFilter::Verified => Self::is_verified(sc),
                BrowserFilter::Pending => !Self::is_verified(sc),
            };
            if !pass_filter {
                continue;
            }
            if !q.is_empty() {
                let friendly = friendly_scenario_title(&sc.id, &sc.title, zh).to_ascii_lowercase();
                let hay = format!(
                    "{} {} {} {} {}",
                    sc.id.to_ascii_lowercase(),
                    sc.title.to_ascii_lowercase(),
                    friendly,
                    sc.scene_name.as_deref().unwrap_or("").to_ascii_lowercase(),
                    sc.dynamic_objects.join(" ").to_ascii_lowercase()
                );
                if !hay.contains(&q) {
                    continue;
                }
            }
            self.filtered_indices.push(i);
        }
        // Smart robotics-developer sort:
        // 0 = Active Studio bound task, 1 = Mine/Custom with verified skill or runs (e.g. Unseen Loft),
        // 2 = Verified built-in benchmarks (TidyBot etc.), 3 = Remaining Mine tasks, 4 = Pending demos.
        let scenarios = &self.scenarios;
        self.filtered_indices.sort_by_key(|&idx| {
            let sc = &scenarios[idx];
            let has_activity = Self::is_verified(sc) || sc.training_run_count > 0;
            let tier = if sc.source == ScenarioSource::ActiveStudioTask {
                0u8
            } else if Self::is_mine(sc) && has_activity {
                1u8
            } else if Self::is_verified(sc) {
                2u8
            } else if Self::is_mine(sc) {
                3u8
            } else {
                4u8
            };
            (tier, std::cmp::Reverse(sc.training_run_count), idx)
        });
    }

    fn ensure_runs_loaded_for_current(&mut self, zh: bool) {
        let cur_id = self.current().map(|s| s.id.clone());
        if self.runs_scenario_id == cur_id {
            return;
        }
        self.runs_scenario_id = cur_id.clone();
        self.scenario_runs.clear();
        self.run_rows.clear();
        self.inspect_target = ActiveInspectTarget::Frozen;
        self.cached_code_key = None;
        self.cached_hist_log_key = None;
        let Some(sid) = cur_id else { return };
        self.scenario_runs =
            dora_factory::list_training_runs_for_scenario(&self.studio_root(), &self.aisle_root(), &sid);
        self.rebuild_run_rows(zh);
        // If no frozen skill exists yet, automatically focus the newest historical training run so
        // the developer immediately sees the latest attempt's diagnosis & 3D replay!
        let has_frozen = self.current().and_then(|s| s.frozen.as_ref()).is_some();
        if !has_frozen && !self.scenario_runs.is_empty() {
            self.inspect_target = ActiveInspectTarget::Run(0);
        }
    }

    fn rebuild_run_rows(&mut self, zh: bool) {
        self.run_rows.clear();
        if let Some(f) = self.current().and_then(|s| s.frozen.as_ref()) {
            let arch_tag = if f.architecture.contains("l2") { "L2" } else { "L1" };
            let gate_str = match (f.gate_passed_count, f.gate_trials) {
                (Some(p), Some(n)) => format!("{p}/{n} ({:.0}%)", f.gate_pass_rate.unwrap_or(p as f64 / n.max(1) as f64) * 100.0),
                _ => if f.passed { if zh { "已通过" } else { "Passed" }.into() } else { if zh { "草稿" } else { "Draft" }.into() },
            };
            let tilt = f.tilt_deg.map(|t| format!("{t:.2}°")).unwrap_or_else(|| "-".into());
            self.run_rows.push(RunListRow {
                target: ActiveInspectTarget::Frozen,
                title: if zh {
                    format!("★ 当前冻结 · {arch_tag}")
                } else {
                    format!("★ Frozen · {arch_tag}")
                },
                subtitle: if zh {
                    format!("{} 碰 · {tilt} · {:.0}s · 3D 就绪", f.contacts_count, f.sim_time_s)
                } else {
                    format!("{} hit · {tilt} · {:.0}s · 3D", f.contacts_count, f.sim_time_s)
                },
                badge: gate_str,
                tone: if f.passed { 1.0 } else { 2.0 },
            });
        }
        let total = self.scenario_runs.len();
        for (idx, run) in self.scenario_runs.iter().enumerate() {
            let ordinal = total - idx;
            let badge = match (run.gate_passed, run.gate_trials) {
                (Some(p), Some(n)) => format!("{} {p}/{n}", if run.passed { "✓" } else { "✕" }),
                _ => if run.passed {
                    if zh { "✓ 通过" } else { "✓ Pass" }.into()
                } else {
                    if zh { "✕ 未过" } else { "✕ Fail" }.into()
                },
            };
            let tilt = run.peak_tilt_deg.map(|t| format!(" · {t:.2}°")).unwrap_or_default();
            let replay_tag = if run.gpu_frames_path.is_some() { " · 3D" } else { "" };
            let ts = if run.timestamp_label.is_empty() {
                String::new()
            } else {
                format!("{} · ", run.timestamp_label)
            };
            let compact_lbl = run
                .label
                .replace(" · l2-orchestrator", "")
                .replace(" · ", " ");
            self.run_rows.push(RunListRow {
                target: ActiveInspectTarget::Run(idx),
                title: format!("#{ordinal} · {compact_lbl}"),
                subtitle: if zh {
                    format!("{ts}{} 碰{tilt} · {:.0}s{replay_tag}", run.contacts_count, run.sim_time_s)
                } else {
                    format!("{ts}{} hit{tilt} · {:.0}s{replay_tag}", run.contacts_count, run.sim_time_s)
                },
                badge,
                tone: if run.passed { 1.0 } else { 3.0 },
            });
        }
    }

    fn select_scenario(&mut self, cx: &mut Cx, idx: usize) {
        if idx >= self.scenarios.len() {
            return;
        }
        self.selected = idx;
        self.runs_scenario_id = None;
        self.cached_code_key = None;
        self.cached_hist_log_key = None;
        self.cached_preview_key = None;
        self.cached_preview_frame = None;
        self.shown_frame = None;
        self.pinned_keyframe = None;
        self.cursor_key = None;
        self.view.metal_replay_view(cx, ids!(df_replay)).clear_gpu_frames();
        self.view.redraw(cx);
    }

    fn reload_catalog(&mut self, cx: &mut Cx, preferred_id: Option<&str>) {
        let old_selected_id = self.current().map(|s| s.id.clone());
        let prev_id = preferred_id
            .map(str::to_owned)
            .or_else(|| old_selected_id.clone());
        let aisle_root = self.aisle_root();
        let active_scene = dorobot_studio_core::studio_state::active_editor_scene();
        let active_scene_id = active_scene.as_ref().map(|s| s.id.clone());
        let scene_switched = active_scene_id.is_some() && active_scene_id != self.last_synced_scene_id;
        self.last_synced_scene_id = active_scene_id;

        self.scenarios = dora_factory::list_unified_tasks_and_demos(&self.studio_root(), &aisle_root)
            .unwrap_or_default();
        self.last_catalog_sync = Some(Instant::now());
        if preferred_id.is_some() {
            if let Some(id) = prev_id {
                self.selected = self.scenarios.iter().position(|s| s.id == id).unwrap_or(0);
            }
        } else if scene_switched {
            if let Some(scene) = active_scene.as_ref() {
                if let Some(pos) = Self::find_scenario_for_active_scene(&self.scenarios, scene) {
                    self.selected = pos;
                } else if let Some(id) = prev_id {
                    self.selected = self.scenarios.iter().position(|s| s.id == id).unwrap_or(0);
                } else {
                    self.selected = 0;
                }
            } else {
                self.selected = 0;
            }
        } else if let Some(id) = prev_id {
            self.selected = self.scenarios.iter().position(|s| s.id == id).unwrap_or(0);
        } else {
            self.selected = 0;
        }
        let new_selected_id = self.current().map(|s| s.id.clone());
        let selection_changed = new_selected_id != old_selected_id || preferred_id.is_some();
        if selection_changed {
            self.runs_scenario_id = None;
            self.cached_code_key = None;
            self.cached_hist_log_key = None;
            self.view.metal_replay_view(cx, ids!(df_replay)).clear_gpu_frames();
            self.cached_preview_key = None;
            self.cached_preview_frame = None;
            self.shown_frame = None;
            self.pinned_keyframe = None;
            self.cursor_key = None;
        }
        let zh = i18n::language() == i18n::Language::Chinese;
        self.rebuild_filtered_list(zh);
        self.populate_dropdowns(cx);
    }

    pub fn import_scenario_file(&mut self, cx: &mut Cx, path: &Path) {
        let zh = i18n::language() == i18n::Language::Chinese;
        match dora_factory::import_scenario_or_task_file(&self.aisle_root(), path) {
            Ok(imported_id) => {
                self.filter = BrowserFilter::All;
                self.search_query.clear();
                self.view.text_input(cx, ids!(df_search)).set_text(cx, "");
                self.reload_catalog(cx, Some(&imported_id));
                self.status_note = if zh {
                    format!("✓ 已加载并选中：{imported_id}")
                } else {
                    format!("✓ Loaded & selected: {imported_id}")
                };
                self.right_tab = RightTab::Video;
                self.view.redraw(cx);
            }
            Err(e) => {
                self.status_note = if zh {
                    format!("✕ 导入失败：{e}")
                } else {
                    format!("✕ Import failed: {e}")
                };
                self.view.redraw(cx);
            }
        }
    }

    fn populate_dropdowns(&mut self, cx: &mut Cx) {
        let zh = i18n::language() == i18n::Language::Chinese;
        let agent_labels: Vec<String> = vec![
            "Codex".into(),
            "Antigravity".into(),
            "Claude Code".into(),
            "Octos".into(),
        ];
        let add = self.view.drop_down(cx, ids!(df_rsi_agent));
        add.set_labels(cx, agent_labels);
        add.set_selected_item(cx, self.rsi_agent_idx.min(AGENT_CHOICES.len() - 1));

        let arch_labels: Vec<String> = if zh {
            vec![
                "L2 零编译组合".into(),
                "L1 Rust 单节点".into(),
            ]
        } else {
            vec![
                "L2 Composable".into(),
                "L1 Rust Node".into(),
            ]
        };
        let arch_dd = self.view.drop_down(cx, ids!(df_arch_choice));
        arch_dd.set_labels(cx, arch_labels);
        arch_dd.set_selected_item(cx, self.arch_idx.min(ARCH_CHOICES.len() - 1));

        let perc_labels: Vec<String> = if zh {
            vec![
                "Rust 视觉".into(),
                "VLM 自检".into(),
                "Qwen2-VL".into(),
            ]
        } else {
            vec![
                "Rust RGB".into(),
                "VLM Dry-Run".into(),
                "Qwen2-VL".into(),
            ]
        };
        let perc_dd = self.view.drop_down(cx, ids!(df_perc_choice));
        perc_dd.set_labels(cx, perc_labels);
        perc_dd.set_selected_item(cx, self.perc_idx.min(PERC_CHOICES.len() - 1));

        let target_labels: Vec<String> = if zh {
            vec![
                "Nexus 仿真".into(),
                "真机预演".into(),
                "Nano 真机".into(),
            ]
        } else {
            vec![
                "Nexus Sim".into(),
                "Nano Dry-Run".into(),
                "Real Nano".into(),
            ]
        };
        let tgt_dd = self.view.drop_down(cx, ids!(df_target_choice));
        tgt_dd.set_labels(cx, target_labels);
        tgt_dd.set_selected_item(cx, self.target_idx.min(TARGET_CHOICES.len() - 1));
    }

    fn is_l2_selected(&self) -> bool {
        self.arch_idx == 0
    }

    fn selected_perception_mode(&self) -> &'static str {
        PERC_CHOICES.get(self.perc_idx).copied().unwrap_or("rust")
    }

    fn selected_execution_target(&self) -> &'static str {
        TARGET_CHOICES.get(self.target_idx).copied().unwrap_or("sim")
    }

    fn read_gate_args(&self, cx: &mut Cx) -> (String, usize, f64, f64) {
        let agent = AGENT_CHOICES
            .get(self.rsi_agent_idx)
            .copied()
            .unwrap_or("codex")
            .to_owned();
        let trials = self
            .view
            .text_input(cx, ids!(df_gate_trials))
            .text()
            .trim()
            .parse::<usize>()
            .unwrap_or(5)
            .clamp(1, 50);
        let ratio_pct = self
            .view
            .text_input(cx, ids!(df_gate_ratio))
            .text()
            .trim()
            .parse::<f64>()
            .unwrap_or(80.0);
        let ratio = if ratio_pct > 1.0 {
            (ratio_pct / 100.0).clamp(0.01, 1.0)
        } else {
            ratio_pct.clamp(0.01, 1.0)
        };
        let perturb_cm = self
            .view
            .text_input(cx, ids!(df_gate_perturb))
            .text()
            .trim()
            .parse::<f64>()
            .unwrap_or(2.0)
            .clamp(0.0, 20.0);
        (agent, trials, ratio, perturb_cm / 100.0)
    }

    fn spawn_arena_probe(&mut self, cx: &mut Cx) {
        let url = self.view.text_input(cx, ids!(df_arena_url)).text();
        let (tx, rx) = mpsc::channel();
        if !self.running {
            self.rx = Some(rx);
            std::thread::spawn(move || {
                let res = dora_factory::probe_arena_health(&url);
                let _ = tx.send(RunnerMsg::Arena(res));
                SignalToUI::set_ui_signal();
            });
        }
    }

    fn spawn_orchestrate_job(&mut self, cx: &mut Cx, label: String, extra_args: Vec<String>) {
        if self.running {
            return;
        }
        let arena_url = self.view.text_input(cx, ids!(df_arena_url)).text();
        let root = self.studio_root();
        let arg_refs: Vec<&str> = extra_args.iter().map(String::as_str).collect();
        let mut cmd = dora_factory::build_orchestrate_command(&root, &arena_url, &arg_refs);
        self.running = true;
        self.cancel_flag.store(false, Ordering::SeqCst);
        self.right_tab = RightTab::Video;
        self.live_gpu_frame = None;
        self.live_caption = format!("Starting {label}...");
        self.status_note = format!("● ON AIR · {label}");
        self.log_lines.clear();
        self.log_lines.push(format!("[studio] Launching: {label}"));

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let child_slot = Arc::clone(&self.active_child);
        let cancel_flag = Arc::clone(&self.cancel_flag);
        let poll_arena_url = arena_url.clone();

        std::thread::spawn(move || {
            if dora_factory::probe_arena_health(&poll_arena_url).is_err() {
                let _ = tx.send(RunnerMsg::Log(format!(
                    "[studio] Arena offline at {poll_arena_url}; auto-starting native Metal nano_sim_server..."
                )));
                SignalToUI::set_ui_signal();
                match dora_factory::build_start_arena_command(&root, &poll_arena_url)
                    .and_then(|mut c| c.spawn())
                {
                    Ok(_) => {
                        let mut ready = false;
                        for _ in 0..45 {
                            if cancel_flag.load(Ordering::SeqCst) {
                                break;
                            }
                            if let Ok(ok) = dora_factory::probe_arena_health(&poll_arena_url) {
                                let _ = tx.send(RunnerMsg::Arena(Ok(ok)));
                                ready = true;
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(350));
                        }
                        if !ready {
                            let _ = tx.send(RunnerMsg::Finished {
                                ok: false,
                                summary: format!("Metal arena did not become healthy at {poll_arena_url}"),
                            });
                            SignalToUI::set_ui_signal();
                            return;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(RunnerMsg::Finished {
                            ok: false,
                            summary: format!("Failed to auto-start Metal arena: {e}"),
                        });
                        SignalToUI::set_ui_signal();
                        return;
                    }
                }
            }

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    let _ = tx.send(RunnerMsg::Finished {
                        ok: false,
                        summary: format!("Failed to launch pure-Rust dora_skill_factory: {e}"),
                    });
                    SignalToUI::set_ui_signal();
                    return;
                }
            };
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();
            if let Ok(mut guard) = child_slot.lock() {
                *guard = Some(child);
            }

            let watcher_stop = Arc::new(AtomicBool::new(false));
            let watcher_done = Arc::clone(&watcher_stop);
            let tx_gpu = tx.clone();
            let gpu_thread = std::thread::spawn(move || {
                let mut cached_env = None;
                let mut last_sent: Option<(u64, u64)> = None;
                while !watcher_done.load(Ordering::SeqCst) {
                    if let Some(frame) =
                        run_gpu::fetch_scene_frame_http(&poll_arena_url, &mut cached_env)
                    {
                        let key = (frame.env_id, frame.tick);
                        if last_sent != Some(key) {
                            last_sent = Some(key);
                            let _ = tx_gpu.send(RunnerMsg::LiveGpuFrame(Box::new(frame)));
                            SignalToUI::set_ui_signal();
                        }
                    }
                    std::thread::sleep(Duration::from_millis(65));
                }
            });

            let tx_err = tx.clone();
            let err_thread = stderr.map(|err| {
                std::thread::spawn(move || {
                    for line in BufReader::new(err).lines().map_while(Result::ok) {
                        let _ = tx_err.send(RunnerMsg::Log(line));
                        SignalToUI::set_ui_signal();
                    }
                })
            });
            if let Some(out) = stdout {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if line.starts_with("[rsi] ")
                        || line.starts_with("[arena] ")
                        || line.starts_with("[agent:")
                    {
                        let _ = tx.send(RunnerMsg::LiveStatus(line.clone()));
                    }
                    let _ = tx.send(RunnerMsg::Log(line));
                    SignalToUI::set_ui_signal();
                }
            }
            watcher_stop.store(true, Ordering::SeqCst);
            let _ = gpu_thread.join();
            if let Some(handle) = err_thread {
                let _ = handle.join();
            }
            let status = child_slot
                .lock()
                .ok()
                .and_then(|mut g| g.take())
                .and_then(|mut c| c.wait().ok());
            let ok = status.is_some_and(|s| s.success());
            let summary = if cancel_flag.load(Ordering::SeqCst) {
                format!("Stopped {label}")
            } else if ok {
                format!("✓ Passed & Frozen · {label}")
            } else {
                format!("✕ Finished with failures · {label}")
            };
            let _ = tx.send(RunnerMsg::Finished { ok, summary });
            SignalToUI::set_ui_signal();
        });
    }

    fn stop_active_job(&mut self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.active_child.lock() {
            if let Some(child) = guard.as_mut() {
                #[cfg(unix)]
                {
                    let pgid = child.id() as i32;
                    if pgid > 0 {
                        let _ = Command::new("/bin/kill")
                            .args(["-TERM", &format!("-{pgid}")])
                            .status();
                    }
                }
                let _ = child.kill();
            }
        }
    }

    fn drain_messages(&mut self, cx: &mut Cx) {
        let mut finished = false;
        let mut need_reload = false;
        if let Some(rx) = &self.rx {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    RunnerMsg::Log(line) => {
                        self.log_lines.push(line);
                        if self.log_lines.len() > 300 {
                            let drop_n = self.log_lines.len() - 300;
                            self.log_lines.drain(0..drop_n);
                        }
                    }
                    RunnerMsg::LiveStatus(s) => {
                        self.live_caption = s.clone();
                        self.status_note = s;
                    }
                    RunnerMsg::LiveGpuFrame(frame) => {
                        self.live_gpu_frame = Some(*frame);
                    }
                    RunnerMsg::Arena(res) => match res {
                        Ok(ok) => self.arena_status = ok,
                        Err(err) => self.arena_status = err,
                    },
                    RunnerMsg::Finished { ok, summary } => {
                        self.running = false;
                        self.live_gpu_frame = None;
                        self.status_note = summary.clone();
                        self.log_lines.push(format!("[studio] {summary}"));
                        finished = true;
                        need_reload = ok || true;
                    }
                }
            }
        }
        if finished {
            self.rx = None;
            self.pending_job_finished = true;
            if need_reload {
                let prev = self.current().map(|s| s.id.clone());
                self.reload_catalog(cx, prev.as_deref());
                self.runs_scenario_id = None;
            }
        }
    }

    fn sync_theme_and_lang(&mut self, cx: &mut Cx) {
        let light = frame::light_mode();
        let theme_rev = frame::theme_revision();
        if self.theme_rev != theme_rev {
            for (id, kind) in [
                (ids!(df_browser_collapsed) as &[LiveId], Themed::Bg),
                (ids!(df_browser), Themed::Bg),
                (ids!(df_context_card), Themed::Bg),
                (ids!(df_right), Themed::Bg),
                (ids!(df_arena_footer), Themed::Bg),
                (ids!(df_video_footer), Themed::Bg),
                (ids!(df_frozen_banner), Themed::Bg),
                (ids!(df_run_detail_card), Themed::Bg),
                (ids!(df_run_fail_callout), Themed::Bg),
                (ids!(df_rsi_agent), Themed::Bg),
                (ids!(df_arch_choice), Themed::Bg),
                (ids!(df_perc_choice), Themed::Bg),
                (ids!(df_target_choice), Themed::Bg),
                (ids!(df_title), Themed::Text),
                (ids!(df_summary), Themed::Text),
                (ids!(df_browser_count_mini), Themed::Text),
                (ids!(df_browser_empty), Themed::Text),
                (ids!(df_arena_status), Themed::Text),
                (ids!(df_ctx_title), Themed::Text),
                (ids!(df_ctx_meta), Themed::Text),
                (ids!(df_arch_lbl), Themed::Text),
                (ids!(df_agent_lbl), Themed::Text),
                (ids!(df_trials_lbl), Themed::Text),
                (ids!(df_ratio_lbl), Themed::Text),
                (ids!(df_perturb_lbl), Themed::Text),
                (ids!(df_status), Themed::Text),
                (ids!(df_right_meta), Themed::Text),
                (ids!(df_instruction), Themed::Text),
                (ids!(df_metrics), Themed::Text),
                (ids!(df_frozen_title), Themed::Text),
                (ids!(df_frozen_body), Themed::Text),
                (ids!(df_runs_heading), Themed::Text),
                (ids!(df_runs_empty), Themed::Text),
                (ids!(df_run_detail_title), Themed::Text),
                (ids!(df_run_detail_time), Themed::Text),
                (ids!(df_run_fail_title), Themed::Text),
                (ids!(df_run_fail_body), Themed::Text),
                (ids!(df_run_detail_body), Themed::Text),
                (ids!(df_code_banner), Themed::Text),
                (ids!(df_code_text), Themed::Text),
                (ids!(df_log_banner), Themed::Text),
                (ids!(df_log_text), Themed::Text),
                (ids!(df_browser_expand), Themed::Both),
                (ids!(df_collapsed_arena_btn), Themed::Both),
                (ids!(df_browser_collapse), Themed::Both),
                (ids!(df_import_btn), Themed::Both),
                (ids!(df_edit_task_btn), Themed::Both),
                (ids!(df_flt_all), Themed::Both),
                (ids!(df_flt_mine), Themed::Both),
                (ids!(df_flt_verified), Themed::Both),
                (ids!(df_flt_pending), Themed::Both),
                (ids!(df_art_all), Themed::Both),
                (ids!(df_art_plan), Themed::Both),
                (ids!(df_art_flow), Themed::Both),
                (ids!(df_art_gate), Themed::Both),
                (ids!(df_art_cat), Themed::Both),
                (ids!(df_replay_btn), Themed::Both),
                (ids!(df_codex_btn), Themed::Both),
                (ids!(df_mp4_btn), Themed::Both),
                (ids!(df_open_mp4), Themed::Both),
                (ids!(df_tab_video), Themed::Both),
                (ids!(df_tab_history), Themed::Both),
                (ids!(df_tab_code), Themed::Both),
                (ids!(df_tab_log), Themed::Both),
                (ids!(df_video_reset_frozen_btn), Themed::Both),
                (ids!(df_jump_history_btn), Themed::Both),
                (ids!(df_run_view_code_btn), Themed::Both),
                (ids!(df_run_view_log_btn), Themed::Both),
                (ids!(df_code_reset_frozen), Themed::Both),
                (ids!(df_log_live_btn), Themed::Both),
                (ids!(df_kf_0), Themed::Both),
                (ids!(df_kf_1), Themed::Both),
                (ids!(df_kf_2), Themed::Both),
                (ids!(df_kf_3), Themed::Both),
                (ids!(df_kf_4), Themed::Both),
                (ids!(df_search), Themed::Both),
                (ids!(df_arena_url), Themed::Both),
                (ids!(df_gate_trials), Themed::Both),
                (ids!(df_gate_ratio), Themed::Both),
                (ids!(df_gate_perturb), Themed::Both),
            ] {
                let mut w = self.view.widget(cx, id);
                match kind {
                    Themed::Bg => script_apply_eval!(cx, w, { draw_bg +: { light: #(light) } }),
                    Themed::Text => script_apply_eval!(cx, w, { draw_text +: { light: #(light) } }),
                    Themed::Both => script_apply_eval!(cx, w, {
                        draw_bg +: { light: #(light) }
                        draw_text +: { light: #(light) }
                    }),
                }
            }
            for id in [
                ids!(df_refresh) as &[LiveId],
                ids!(df_open_folder),
                ids!(df_check_arena),
                ids!(df_start_arena),
                ids!(df_arena_cfg_btn),
                ids!(df_run_open_dir_btn),
            ] {
                frame::sync_icon_button(cx, &self.view.widget(cx, id), light);
            }
            self.theme_rev = theme_rev;
        }
        let lang_rev = i18n::language_revision();
        if self.lang_rev != lang_rev {
            self.lang_rev = lang_rev;
            let zh = i18n::language() == i18n::Language::Chinese;
            self.rebuild_filtered_list(zh);
            self.runs_scenario_id = None;
            self.populate_dropdowns(cx);
        }
    }

    pub fn sync(&mut self, cx: &mut Cx) {
        if !self.loaded {
            self.loaded = true;
            if let Ok(raw) =
                std::fs::read(dorobot_studio_core::runtime::user_data().join("agent_profile.json"))
            {
                if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&raw) {
                    if let Some(rt) = val["runtime"].as_str() {
                        if let Some(pos) = AGENT_CHOICES.iter().position(|&a| a == rt) {
                            self.rsi_agent_idx = pos;
                        }
                    }
                }
            }
            let pending = dorobot_studio_core::studio_state::take_pending_dora_factory_scenario();
            self.reload_catalog(cx, pending.as_deref());
            self.spawn_arena_probe(cx);
        } else if let Some(pending) =
            dorobot_studio_core::studio_state::take_pending_dora_factory_scenario()
        {
            self.reload_catalog(cx, Some(&pending));
        } else if !self.running {
            let active_scene_id =
                dorobot_studio_core::studio_state::active_editor_scene().map(|s| s.id);
            let scene_changed =
                active_scene_id.is_some() && active_scene_id != self.last_synced_scene_id;
            if scene_changed
                || self
                    .last_catalog_sync
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(6))
            {
                self.reload_catalog(cx, None);
            }
        }
        self.drain_messages(cx);
        self.sync_theme_and_lang(cx);

        let zh = i18n::language() == i18n::Language::Chinese;
        let light = frame::light_mode();

        // Track live search input changes
        let cur_search = self.view.text_input(cx, ids!(df_search)).text();
        if cur_search != self.search_query {
            self.search_query = cur_search;
            self.rebuild_filtered_list(zh);
        }
        self.ensure_runs_loaded_for_current(zh);

        // --- Zone 1: Scene & Task Browser chrome ---
        self.view
            .widget(cx, ids!(df_browser_collapsed))
            .set_visible(cx, self.browser_collapsed);
        self.view
            .widget(cx, ids!(df_browser))
            .set_visible(cx, !self.browser_collapsed);

        let total_n = self.scenarios.len();
        let mine_n = self.scenarios.iter().filter(|s| Self::is_mine(s)).count();
        let verified_n = self.scenarios.iter().filter(|s| Self::is_verified(s)).count();
        let pending_n = total_n.saturating_sub(verified_n);

        self.view.label(cx, ids!(df_title)).set_text(
            cx,
            if zh { "场景 · 任务浏览器" } else { "Scene · Task Browser" },
        );
        self.view.label(cx, ids!(df_summary)).set_text(
            cx,
            &if zh {
                format!("{verified_n}/{total_n} 过关")
            } else {
                format!("{verified_n}/{total_n} pass")
            },
        );
        self.view
            .label(cx, ids!(df_browser_count_mini))
            .set_text(cx, &total_n.to_string());
        self.view.button(cx, ids!(df_import_btn)).set_text(
            cx,
            if zh { "打开 / 导入…" } else { "Open / Load…" },
        );
        self.view.button(cx, ids!(df_edit_task_btn)).set_text(
            cx,
            if zh { "+ 新建 / 编辑" } else { "+ New / Edit" },
        );
        if let Some(mut search_in) = self.view.text_input(cx, ids!(df_search)).borrow_mut() {
            let ph = if zh { "搜索场景、任务或物体…" } else { "Search scene, task, object…" };
            if search_in.empty_text() != ph {
                search_in.set_empty_text(cx, ph.to_owned());
            }
        }

        let filter_specs: [(&[LiveId], BrowserFilter, String); 4] = [
            (
                ids!(df_flt_all),
                BrowserFilter::All,
                if zh { format!("全部 {total_n}") } else { format!("All {total_n}") },
            ),
            (
                ids!(df_flt_mine),
                BrowserFilter::Mine,
                if zh { format!("我的 {mine_n}") } else { format!("Mine {mine_n}") },
            ),
            (
                ids!(df_flt_verified),
                BrowserFilter::Verified,
                if zh { format!("已过 {verified_n}") } else { format!("Pass {verified_n}") },
            ),
            (
                ids!(df_flt_pending),
                BrowserFilter::Pending,
                if zh { format!("待训 {pending_n}") } else { format!("Todo {pending_n}") },
            ),
        ];
        for (id, kind, label) in filter_specs {
            self.view.button(cx, id).set_text(cx, &label);
            let on = if self.filter == kind { 1.0 } else { 0.0 };
            let mut b = self.view.widget(cx, id);
            script_apply_eval!(cx, b, {
                draw_bg +: { on: #(on) light: #(light) }
                draw_text +: { on: #(on) light: #(light) }
            });
        }
        let empty_browser = self.filtered_indices.is_empty();
        self.view
            .widget(cx, ids!(df_browser_empty))
            .set_visible(cx, empty_browser);
        self.view
            .widget(cx, ids!(df_scenario_list))
            .set_visible(cx, !empty_browser);
        if empty_browser {
            self.view.label(cx, ids!(df_browser_empty)).set_text(
                cx,
                if zh {
                    "当前筛选条件下无匹配场景/任务，可点击「打开 / 导入…」加载本地 JSON，或切换「全部」。"
                } else {
                    "No matching scenes/tasks. Click Open / Load… to import a saved JSON or switch to All."
                },
            );
        }

        // Global Physics Engine footer
        self.view
            .widget(cx, ids!(df_arena_url_row))
            .set_visible(cx, self.arena_cfg_open);
        let arena_online = self.arena_status.starts_with("Online");
        let port = self
            .view
            .text_input(cx, ids!(df_arena_url))
            .text()
            .rsplit(':')
            .next()
            .unwrap_or("8766")
            .to_owned();
        let arena_lbl = if self.arena_status.is_empty() {
            if zh { "○ 检测物理引擎…" } else { "○ Checking arena…" }.into()
        } else if arena_online {
            if zh {
                format!("● 物理引擎在线 :{port}")
            } else {
                format!("● Arena Online :{port}")
            }
        } else if zh {
            "○ 物理引擎离线（点 ▶ 启动）".into()
        } else {
            "○ Arena offline (click ▶)".into()
        };
        let online_f = if arena_online { 1.0 } else { 0.0 };
        let mut st_w = self.view.widget(cx, ids!(df_arena_status));
        script_apply_eval!(cx, st_w, { draw_text +: { light: #(light) online: #(online_f) } });
        self.view.label(cx, ids!(df_arena_status)).set_text(cx, &arena_lbl);
        let mut col_dot = self.view.widget(cx, ids!(df_collapsed_arena_btn));
        script_apply_eval!(cx, col_dot, {
            draw_bg +: { light: #(light) }
            draw_text +: { light: #(light) online: #(online_f) }
        });
        self.view
            .button(cx, ids!(df_collapsed_arena_btn))
            .set_text(cx, if arena_online { "●" } else { "○" });
        self.view
            .button(cx, ids!(df_start_arena))
            .set_enabled(cx, !arena_online && !self.running);

        // --- Zone 2: Active Scene+Task Context Header & Controls ---
        let cur = self.current().cloned();
        let run_count = self.scenario_runs.len();

        let (chip_tone, chip_text) = if self.running {
            (3.0, if zh { "● ON AIR · 训练中" } else { "● ON AIR · Running" }.to_owned())
        } else if let Some(sc) = cur.as_ref() {
            if let Some(f) = &sc.frozen {
                let arch_tag = if f.architecture.contains("l2") { "L2" } else { "L1" };
                if f.passed {
                    let score = match (f.gate_passed_count, f.gate_trials) {
                        (Some(p), Some(n)) => format!("{p}/{n}"),
                        _ => if zh { "通过" } else { "Pass" }.into(),
                    };
                    (
                        1.0,
                        if zh {
                            format!("✓ 已冻结 · {arch_tag} {score}")
                        } else {
                            format!("✓ Frozen · {arch_tag} {score}")
                        },
                    )
                } else {
                    (2.0, if zh { "◐ 草稿待验收" } else { "◐ Draft" }.into())
                }
            } else if run_count > 0 {
                (
                    3.0,
                    if zh {
                        format!("◐ 已跑 {run_count} 次 · 未冻结")
                    } else {
                        format!("◐ {run_count} runs · Unfrozen")
                    },
                )
            } else {
                (0.0, if zh { "○ 待训练" } else { "○ Untrained" }.into())
            }
        } else {
            (0.0, if zh { "未选择" } else { "None" }.into())
        };
        let mut chip = self.view.widget(cx, ids!(df_ctx_chip));
        script_apply_eval!(cx, chip, { draw_bg +: { light: #(light) tone: #(chip_tone) } });
        let mut chip_lbl = self.view.widget(cx, ids!(df_ctx_chip.chip_text));
        script_apply_eval!(cx, chip_lbl, { draw_text +: { light: #(light) tone: #(chip_tone) } });
        self.view
            .label(cx, ids!(df_ctx_chip.chip_text))
            .set_text(cx, &chip_text);

        if let Some(sc) = cur.as_ref() {
            let friendly = friendly_scenario_title(&sc.id, &sc.title, zh);
            self.view.label(cx, ids!(df_ctx_title)).set_text(cx, &friendly);
            let origin = match (sc.source, zh) {
                (ScenarioSource::ActiveStudioTask, true) => "★ 当前绑定任务",
                (ScenarioSource::ActiveStudioTask, false) => "★ Active Task",
                (ScenarioSource::SavedStudioTask, true) => "我的保存任务",
                (ScenarioSource::SavedStudioTask, false) => "Saved Task",
                (ScenarioSource::CustomScenario, true) => "自定义 / 导入场景",
                (ScenarioSource::CustomScenario, false) => "Custom / Imported",
                (ScenarioSource::BuiltinDemo, true) => "内置基准示例",
                (ScenarioSource::BuiltinDemo, false) => "Built-in Benchmark",
            };
            let meta = if zh {
                format!(
                    "{origin} · {} 物体 · {} 目标 · {} 次记录",
                    sc.object_count,
                    sc.dynamic_objects.len(),
                    run_count
                )
            } else {
                format!(
                    "{origin} · {} objs · {} targets · {} runs",
                    sc.object_count,
                    sc.dynamic_objects.len(),
                    run_count
                )
            };
            self.view.label(cx, ids!(df_ctx_meta)).set_text(cx, &meta);
        } else {
            self.view.label(cx, ids!(df_ctx_title)).set_text(
                cx,
                if zh { "请在左侧选择一个场景与任务" } else { "Select a Scene & Task on the left" },
            );
            self.view.label(cx, ids!(df_ctx_meta)).set_text(cx, "");
        }

        // Row 2 parameter labels & visibility
        self.view.label(cx, ids!(df_arch_lbl)).set_text(cx, if zh { "架构" } else { "Arch" });
        self.view.label(cx, ids!(df_agent_lbl)).set_text(cx, if zh { "代理" } else { "AI" });
        self.view.label(cx, ids!(df_trials_lbl)).set_text(cx, if zh { "局" } else { "N" });
        self.view.label(cx, ids!(df_ratio_lbl)).set_text(cx, "%");
        self.view.label(cx, ids!(df_perturb_lbl)).set_text(cx, "±cm");
        let is_l2 = self.is_l2_selected();
        self.view.widget(cx, ids!(df_perc_choice)).set_visible(cx, is_l2);
        self.view.widget(cx, ids!(df_target_choice)).set_visible(cx, is_l2);

        // Row 3 non-redundant actions
        self.view.button(cx, ids!(df_rsi_btn)).set_text(
            cx,
            if is_l2 {
                if zh { "✦ 智能体编排并验收 (L2)" } else { "✦ AI Compose & Gate (L2)" }
            } else if zh {
                "✦ 一键学习并验收 (Auto-RSI)"
            } else {
                "✦ Learn & Verify (Auto-RSI)"
            },
        );
        self.view.button(cx, ids!(df_replay_btn)).set_text(
            cx,
            if zh { "▶ 扰动复测" } else { "▶ Gate Re-test" },
        );
        // Hide redundant third button in L2 mode, and hide Stop when idle (avoids pale box in Light mode)!
        self.view.widget(cx, ids!(df_codex_btn)).set_visible(cx, !is_l2);
        self.view.button(cx, ids!(df_codex_btn)).set_text(
            cx,
            if zh { "直写 Rust" } else { "Direct Rust" },
        );

        let has_sc = cur.is_some();
        let has_frozen = cur.as_ref().and_then(|s| s.frozen.as_ref()).is_some();
        let has_mp4 = cur
            .as_ref()
            .and_then(|s| s.frozen.as_ref())
            .and_then(|f| f.mp4_path.as_ref())
            .is_some();
        self.view.button(cx, ids!(df_rsi_btn)).set_enabled(cx, !self.running && has_sc);
        self.view.button(cx, ids!(df_replay_btn)).set_enabled(cx, !self.running && (has_frozen || (is_l2 && has_sc)));
        self.view.button(cx, ids!(df_codex_btn)).set_enabled(cx, !self.running && has_sc);
        self.view.widget(cx, ids!(df_stop_btn)).set_visible(cx, self.running);
        self.view.button(cx, ids!(df_stop_btn)).set_enabled(cx, self.running);
        self.view.widget(cx, ids!(df_mp4_bar)).set_visible(cx, has_frozen);
        self.view.button(cx, ids!(df_mp4_btn)).set_enabled(cx, !self.running && has_frozen);
        self.view.widget(cx, ids!(df_open_mp4)).set_visible(cx, has_mp4);
        self.view.button(cx, ids!(df_open_mp4)).set_enabled(cx, has_mp4);
        self.view.label(cx, ids!(df_status)).set_text(cx, &self.status_note);

        // --- Zone 3: Contextual Inspector Tabs (compact labels so right meta never clips!) ---
        self.view.button(cx, ids!(df_tab_video)).set_text(
            cx,
            if zh { "3D 视图" } else { "3D View" },
        );
        self.view.button(cx, ids!(df_tab_history)).set_text(
            cx,
            &if zh {
                format!("训练记录 ({run_count})")
            } else {
                format!("Runs ({run_count})")
            },
        );
        self.view.button(cx, ids!(df_tab_code)).set_text(
            cx,
            if zh { "技能产物" } else { "Artifacts" },
        );
        self.view.button(cx, ids!(df_tab_log)).set_text(
            cx,
            if zh { "运行日志" } else { "Log" },
        );

        for (id, on) in [
            (ids!(df_tab_video) as &[LiveId], self.right_tab == RightTab::Video),
            (ids!(df_tab_history), self.right_tab == RightTab::History),
            (ids!(df_tab_code), self.right_tab == RightTab::Code),
            (ids!(df_tab_log), self.right_tab == RightTab::Log),
        ] {
            frame::sync_nav_button(cx, &self.view.widget(cx, id), on, light);
        }
        self.view.widget(cx, ids!(df_video_panel)).set_visible(cx, self.right_tab == RightTab::Video);
        self.view.widget(cx, ids!(df_history_panel)).set_visible(cx, self.right_tab == RightTab::History);
        self.view.widget(cx, ids!(df_code_panel)).set_visible(cx, self.right_tab == RightTab::Code);
        self.view.widget(cx, ids!(df_log_panel)).set_visible(cx, self.right_tab == RightTab::Log);

        match self.right_tab {
            RightTab::Video => self.sync_video_panel(cx, cur.as_ref(), zh, light),
            RightTab::History => self.sync_history_panel(cx, cur.as_ref(), zh, light),
            RightTab::Code => self.sync_code_panel(cx, cur.as_ref(), zh),
            RightTab::Log => self.sync_log_panel(cx, zh, light),
        }
    }

    fn sync_history_panel(
        &mut self,
        cx: &mut Cx,
        cur: Option<&DoraScenarioSummary>,
        zh: bool,
        light: f64,
    ) {
        let has_frozen_row = cur.and_then(|s| s.frozen.as_ref()).is_some();
        let hist_n = self.scenario_runs.len();
        self.view.label(cx, ids!(df_runs_heading)).set_text(
            cx,
            &if has_frozen_row {
                if zh {
                    format!("当前冻结 + {hist_n} 条历史")
                } else {
                    format!("Frozen + {hist_n} Historical Runs")
                }
            } else if zh {
                format!("历史训练记录 ({hist_n})")
            } else {
                format!("Historical Runs ({hist_n})")
            },
        );
        let empty = self.run_rows.is_empty();
        self.view.widget(cx, ids!(df_runs_empty)).set_visible(cx, empty);
        self.view.widget(cx, ids!(df_runs_list)).set_visible(cx, !empty);
        if empty {
            self.view.label(cx, ids!(df_runs_empty)).set_text(
                cx,
                if zh {
                    "该场景与任务尚无训练记录。点击上方「✦ 智能体编排并验收」即可自动执行并沉淀记录。"
                } else {
                    "No training runs yet for this scene & task. Click Learn & Verify above to start."
                },
            );
        }

        // Top frozen summary banner
        if let Some(sc) = cur {
            if let Some(f) = &sc.frozen {
                let arch_lbl = if f.architecture.contains("l2") {
                    if zh { "L2 零编译组合技能（dora-pose-tree）" } else { "L2 Zero-Compile Composable (dora-pose-tree)" }
                } else if zh {
                    "L1 纯 Rust 单体节点"
                } else {
                    "L1 Pure-Rust Monolithic Node"
                };
                let gate_str = match (f.gate_passed_count, f.gate_trials) {
                    (Some(p), Some(n)) => {
                        let pct = f.gate_pass_rate.unwrap_or(p as f64 / n.max(1) as f64) * 100.0;
                        let req = f.gate_ratio.unwrap_or(0.80) * 100.0;
                        if zh {
                            format!("门禁通过 {p}/{n}（{pct:.0}% ≥ {req:.0}%）")
                        } else {
                            format!("Gate {p}/{n} ({pct:.0}% ≥ {req:.0}%)")
                        }
                    }
                    _ => if f.passed {
                        if zh { "单次验收通过" } else { "Single-run passed" }.into()
                    } else {
                        if zh { "草稿未过门禁" } else { "Draft (unverified)" }.into()
                    },
                };
                let tilt = f.tilt_deg.map(|t| format!("{t:.2}°")).unwrap_or_else(|| "-".into());
                self.view.label(cx, ids!(df_frozen_title)).set_text(
                    cx,
                    &if f.passed {
                        if zh {
                            format!("✓ 当前冻结技能就绪 · {arch_lbl} · {gate_str}")
                        } else {
                            format!("✓ Frozen Skill Ready · {arch_lbl} · {gate_str}")
                        }
                    } else if zh {
                        format!("◐ 草稿技能 · {arch_lbl} · {gate_str}")
                    } else {
                        format!("◐ Draft Skill · {arch_lbl} · {gate_str}")
                    },
                );
                let skills_part = if f.crystallized_skills.is_empty() {
                    String::new()
                } else {
                    let short: Vec<&str> = f.crystallized_skills.iter().map(|s| short_skill_name(s)).collect();
                    if zh {
                        format!(" · 复用 {} 项技能：{}", short.len(), short.join(" · "))
                    } else {
                        format!(" · {} skills: {}", short.len(), short.join(" · "))
                    }
                };
                self.view.label(cx, ids!(df_frozen_body)).set_text(
                    cx,
                    &if zh {
                        format!(
                            "智能体 {} · 碰撞 {} 次 · 最大倾角 {tilt} · 仿真 {:.1} s{skills_part}",
                            f.outer_agent, f.contacts_count, f.sim_time_s
                        )
                    } else {
                        format!(
                            "Agent {} · {} contacts · peak tilt {tilt} · {:.1}s sim{skills_part}",
                            f.outer_agent, f.contacts_count, f.sim_time_s
                        )
                    },
                );
            } else {
                self.view.label(cx, ids!(df_frozen_title)).set_text(
                    cx,
                    &if zh {
                        format!("○ 尚未冻结技能包（已有 {} 次训练/测试记录）", self.scenario_runs.len())
                    } else {
                        format!("○ Not Frozen Yet ({} training/gate runs recorded)", self.scenario_runs.len())
                    },
                );
                let preds = humanize_predicates_summary(&sc.predicate_names, zh);
                self.view.label(cx, ids!(df_frozen_body)).set_text(
                    cx,
                    &if zh {
                        format!("物理裁判要求：{preds} · 过门禁后将自动冻结为可离线复用的 Dora 1.1.0 技能包。")
                    } else {
                        format!("Physical judge criteria: {preds} · Auto-freezes into offline Dora 1.1.0 skill once Gate passes.")
                    },
                );
            }
        }

        // Right selected-run diagnosis panel
        self.view.button(cx, ids!(df_run_play_3d_btn)).set_text(
            cx,
            if zh { "▶ 3D 回放" } else { "▶ 3D Replay" },
        );
        self.view.button(cx, ids!(df_run_view_code_btn)).set_text(
            cx,
            if zh { "产物" } else { "Artifacts" },
        );
        self.view.button(cx, ids!(df_run_view_log_btn)).set_text(
            cx,
            if zh { "日志" } else { "Log" },
        );

        match self.inspect_target {
            ActiveInspectTarget::Frozen => {
                if let Some(f) = cur.and_then(|s| s.frozen.as_ref()) {
                    let has_run_3d = self.scenario_runs.iter().any(|r| r.passed && r.gpu_frames_path.is_some());
                    let has_3d = f.skill_dir.join("gpu_frames.json").is_file() || has_run_3d || !f.frames.is_empty();
                    self.view.button(cx, ids!(df_run_play_3d_btn)).set_enabled(cx, has_3d);
                    self.view.button(cx, ids!(df_run_view_code_btn)).set_enabled(cx, true);
                    self.view.button(cx, ids!(df_run_view_log_btn)).set_enabled(cx, f.skill_dir.join("dora.log").is_file());
                    self.view.label(cx, ids!(df_run_detail_title)).set_text(
                        cx,
                        if zh { "★ 当前冻结版本 · 完整验收明细" } else { "★ Frozen Skill · Verification Detail" },
                    );
                    self.view.label(cx, ids!(df_run_detail_time)).set_text(cx, if zh { "已冻结" } else { "Frozen" });

                    let failed_checks: Vec<String> = f
                        .checks
                        .iter()
                        .filter(|c| !c.passed)
                        .map(|c| humanize_judge_check_rich(&c.name, &c.detail, false, zh))
                        .collect();
                    let show_fail = !f.passed || !failed_checks.is_empty();
                    self.view.widget(cx, ids!(df_run_fail_callout)).set_visible(cx, show_fail);
                    if show_fail {
                        self.view.label(cx, ids!(df_run_fail_title)).set_text(
                            cx,
                            if zh { "✕ 未通过项与失败诊断" } else { "✕ Failed Checks & Diagnosis" },
                        );
                        self.view.label(cx, ids!(df_run_fail_body)).set_text(cx, &failed_checks.join("\n"));
                    }

                    let mut lines = Vec::new();
                    let tilt = f.tilt_deg.map(|t| format!("{t:.2}°")).unwrap_or_else(|| "-".into());
                    lines.push(if zh {
                        format!(
                            "架构：{} · 智能体：{} · 仿真：{:.1}s · 碰撞：{} 次 · 峰值倾角：{tilt}",
                            f.architecture, f.outer_agent, f.sim_time_s, f.contacts_count
                        )
                    } else {
                        format!(
                            "Arch: {} · Agent: {} · Sim: {:.1}s · Contacts: {} · Peak tilt: {tilt}",
                            f.architecture, f.outer_agent, f.sim_time_s, f.contacts_count
                        )
                    });
                    let passed_checks: Vec<String> = f
                        .checks
                        .iter()
                        .filter(|c| c.passed)
                        .map(|c| humanize_judge_check_rich(&c.name, &c.detail, true, zh))
                        .collect();
                    if !passed_checks.is_empty() {
                        lines.push(String::new());
                        lines.push(if zh {
                            format!("已通过物理裁判项（{} / {}）：", passed_checks.len(), f.checks.len())
                        } else {
                            format!("Passed Physical Checks ({} / {}):", passed_checks.len(), f.checks.len())
                        });
                        lines.extend(passed_checks);
                    }
                    self.view.label(cx, ids!(df_run_detail_body)).set_text(cx, &lines.join("\n"));
                } else {
                    self.view.widget(cx, ids!(df_run_fail_callout)).set_visible(cx, false);
                    self.view.label(cx, ids!(df_run_detail_time)).set_text(cx, "");
                    self.view.button(cx, ids!(df_run_play_3d_btn)).set_enabled(cx, false);
                    self.view.button(cx, ids!(df_run_view_code_btn)).set_enabled(cx, false);
                    self.view.button(cx, ids!(df_run_view_log_btn)).set_enabled(cx, false);
                    self.view.label(cx, ids!(df_run_detail_title)).set_text(
                        cx,
                        if zh { "尚未开始训练" } else { "Not yet trained" },
                    );
                    self.view.label(cx, ids!(df_run_detail_body)).set_text(
                        cx,
                        if zh {
                            "在上方配置执行架构（推荐 L2 零编译）、AI 代理与门禁扰动参数后，点击蓝色「✦ 智能体编排并验收」即可开始。"
                        } else {
                            "Configure Architecture (L2 Zero-Compile recommended), Agent, and Gate thresholds above, then click Learn & Verify."
                        },
                    );
                }
            }
            ActiveInspectTarget::Run(idx) => {
                if let Some(run) = self.scenario_runs.get(idx) {
                    self.view.button(cx, ids!(df_run_play_3d_btn)).set_enabled(cx, run.gpu_frames_path.is_some());
                    self.view.button(cx, ids!(df_run_view_code_btn)).set_enabled(cx, run.code_or_plan_path.is_some() || run.dataflow_path.is_some());
                    self.view.button(cx, ids!(df_run_view_log_btn)).set_enabled(cx, run.log_path.is_some());
                    let verdict = if run.passed {
                        if zh { "✓ 达标通过" } else { "✓ Passed" }
                    } else if zh {
                        "✕ 未达标"
                    } else {
                        "✕ Failed"
                    };
                    let short_lbl = run.label.replace(" · l2-orchestrator", "");
                    self.view.label(cx, ids!(df_run_detail_title)).set_text(
                        cx,
                        &format!("{verdict} · {short_lbl}"),
                    );
                    self.view.label(cx, ids!(df_run_detail_time)).set_text(cx, &run.timestamp_label);

                    let failed_checks: Vec<String> = run
                        .checks
                        .iter()
                        .filter(|c| !c.passed)
                        .map(|c| humanize_judge_check_rich(&c.name, &c.detail, false, zh))
                        .collect();
                    let show_fail = !run.passed || !failed_checks.is_empty();
                    self.view.widget(cx, ids!(df_run_fail_callout)).set_visible(cx, show_fail);
                    if show_fail {
                        self.view.label(cx, ids!(df_run_fail_title)).set_text(
                            cx,
                            &if zh {
                                format!("✕ 根因诊断 · {}", if failed_checks.is_empty() { "门禁未达标" } else { "物理裁判存在未通过项" })
                            } else {
                                format!("✕ Failure Diagnosis · {}", if failed_checks.is_empty() { "Gate Failed" } else { "Failed Physical Checks" })
                            },
                        );
                        let mut flines = Vec::new();
                        if !failed_checks.is_empty() {
                            flines.extend(failed_checks);
                        } else if !run.summary_line.is_empty() {
                            flines.push(run.summary_line.clone());
                        }
                        self.view.label(cx, ids!(df_run_fail_body)).set_text(cx, &flines.join("\n"));
                    }

                    let mut lines = Vec::new();
                    let gate_part = match (run.gate_passed, run.gate_trials) {
                        (Some(p), Some(n)) => format!("{p}/{n}"),
                        _ => "-".into(),
                    };
                    let tilt = run.peak_tilt_deg.map(|t| format!("{t:.2}°")).unwrap_or_else(|| "-".into());
                    lines.push(if zh {
                        format!(
                            "架构：{} · 代理：{} · 门禁：{gate_part} · 碰撞：{} 次 · 峰值倾角：{tilt} · 仿真：{:.1}s",
                            run.architecture, run.outer_agent, run.contacts_count, run.sim_time_s
                        )
                    } else {
                        format!(
                            "Arch: {} · Agent: {} · Gate: {gate_part} · Contacts: {} · Peak tilt: {tilt} · Sim: {:.1}s",
                            run.architecture, run.outer_agent, run.contacts_count, run.sim_time_s
                        )
                    });
                    let passed_checks: Vec<String> = run
                        .checks
                        .iter()
                        .filter(|c| c.passed)
                        .map(|c| humanize_judge_check_rich(&c.name, &c.detail, true, zh))
                        .collect();
                    if !passed_checks.is_empty() {
                        lines.push(String::new());
                        lines.push(if zh {
                            format!("已通过物理裁判项（{} / {}）：", passed_checks.len(), run.checks.len())
                        } else {
                            format!("Passed Physical Checks ({} / {}):", passed_checks.len(), run.checks.len())
                        });
                        lines.extend(passed_checks);
                    }
                    self.view.label(cx, ids!(df_run_detail_body)).set_text(cx, &lines.join("\n"));
                }
            }
        }

        let meta_col = if light > 0.5 { vec4(0.357, 0.384, 0.439, 1.0) } else { vec4(0.659, 0.690, 0.737, 1.0) };
        let mut meta_w = self.view.widget(cx, ids!(df_right_meta));
        script_apply_eval!(cx, meta_w, { draw_text +: { color: #(meta_col) } });
        self.view.label(cx, ids!(df_right_meta)).set_text(
            cx,
            &if zh {
                format!("共 {} 条历史记录", self.scenario_runs.len())
            } else {
                format!("{} historical runs", self.scenario_runs.len())
            },
        );
    }

    fn sync_code_panel(&mut self, cx: &mut Cx, cur: Option<&DoraScenarioSummary>, zh: bool) {
        let Some(sc) = cur else { return };
        let is_hist_run = matches!(self.inspect_target, ActiveInspectTarget::Run(_));
        self.view
            .widget(cx, ids!(df_code_reset_frozen))
            .set_visible(cx, is_hist_run && sc.frozen.is_some());
        self.view.button(cx, ids!(df_code_reset_frozen)).set_text(
            cx,
            if zh { "切回冻结版本" } else { "View Frozen" },
        );

        let key = match self.inspect_target {
            ActiveInspectTarget::Frozen => format!("frozen:{}:{}", sc.id, self.is_l2_selected()),
            ActiveInspectTarget::Run(idx) => self
                .scenario_runs
                .get(idx)
                .map(|r| format!("run:{}:{}", sc.id, r.id))
                .unwrap_or_else(|| format!("frozen:{}", sc.id)),
        };

        if self.cached_code_key.as_deref() != Some(key.as_str()) {
            self.cached_code_text = match self.inspect_target {
                ActiveInspectTarget::Run(idx) => self
                    .scenario_runs
                    .get(idx)
                    .map(dora_factory::read_training_run_artifacts)
                    .unwrap_or_default(),
                ActiveInspectTarget::Frozen => {
                    let mut text = if let Some(f) = &sc.frozen {
                        dora_factory::read_skill_source_bundle(f)
                    } else if let Ok(raw) = std::fs::read_to_string(&sc.scenario_path) {
                        format!(
                            "# Scenario JSON ({}) — not yet frozen\n\n{raw}",
                            sc.scenario_path.display()
                        )
                    } else {
                        String::new()
                    };
                    if self.is_l2_selected() {
                        let catalog_preview = dora_factory::read_l2_catalog_preview(&self.studio_root());
                        text.push_str("\n\n");
                        text.push_str(&catalog_preview);
                    }
                    text
                }
            };
            self.cached_code_key = Some(key);
        }
        let banner = match self.inspect_target {
            ActiveInspectTarget::Run(idx) => self
                .scenario_runs
                .get(idx)
                .map(|r| {
                    if zh {
                        format!("正在查看历史轮次产物：{} ({})", r.label, r.timestamp_label)
                    } else {
                        format!("Viewing historical run artifacts: {} ({})", r.label, r.timestamp_label)
                    }
                })
                .unwrap_or_default(),
            ActiveInspectTarget::Frozen => {
                if sc.frozen.is_some() {
                    if zh { "当前冻结技能产物（plan.json / skill_node.rs / dataflow_l2.yml / gate_report.json）" } else { "Frozen skill artifacts (plan.json / skill_node.rs / dataflow_l2.yml / gate_report.json)" }.into()
                } else if zh {
                    "当前场景定义（Scenario JSON）+ L2 预构建节点目录".into()
                } else {
                    "Scenario JSON + L2 pre-built node catalog".into()
                }
            }
        };
        let light = frame::light_mode();
        let art_pills: [(&[LiveId], ArtifactFilter, &str, &str); 5] = [
            (ids!(df_art_all), ArtifactFilter::All, "全部", "All"),
            (ids!(df_art_plan), ArtifactFilter::Plan, "Plan / Code", "Plan / Code"),
            (ids!(df_art_flow), ArtifactFilter::Dataflow, "Dataflow", "Dataflow"),
            (ids!(df_art_gate), ArtifactFilter::Gate, "门禁报告", "Gate"),
            (ids!(df_art_cat), ArtifactFilter::Catalog, "L2 目录", "L2 Catalog"),
        ];
        for (id, kind, cn, en) in art_pills {
            self.view.button(cx, id).set_text(cx, if zh { cn } else { en });
            let on = if self.artifact_filter == kind { 1.0 } else { 0.0 };
            let mut b = self.view.widget(cx, id);
            script_apply_eval!(cx, b, {
                draw_bg +: { on: #(on) light: #(light) }
                draw_text +: { on: #(on) light: #(light) }
            });
        }
        let filtered_code = slice_artifact_bundle(&self.cached_code_text, self.artifact_filter, zh);
        self.view.label(cx, ids!(df_code_banner)).set_text(cx, &banner);
        self.view.label(cx, ids!(df_code_text)).set_text(cx, &filtered_code);
        let kb = filtered_code.len() as f64 / 1024.0;
        let size_str = if kb >= 1.0 {
            format!("{kb:.1} KB")
        } else {
            format!("{} B", filtered_code.len())
        };
        let meta_col = if light > 0.5 { vec4(0.357, 0.384, 0.439, 1.0) } else { vec4(0.659, 0.690, 0.737, 1.0) };
        let mut meta_w = self.view.widget(cx, ids!(df_right_meta));
        script_apply_eval!(cx, meta_w, { draw_text +: { color: #(meta_col) } });
        self.view.label(cx, ids!(df_right_meta)).set_text(cx, &size_str);
    }

    fn sync_log_panel(&mut self, cx: &mut Cx, zh: bool, light: f64) {
        let hist_run = match self.inspect_target {
            ActiveInspectTarget::Run(idx) if !self.running && !self.prefer_live_log => {
                self.scenario_runs.get(idx)
            }
            _ => None,
        };
        let has_live = !self.log_lines.is_empty() || self.running;
        self.view
            .widget(cx, ids!(df_log_live_btn))
            .set_visible(cx, hist_run.is_some() && has_live);
        self.view.button(cx, ids!(df_log_live_btn)).set_text(
            cx,
            if zh { "切回实时日志" } else { "Live Log" },
        );

        let (banner, text) = if let Some(run) = hist_run {
            let key = format!("log:{}", run.id);
            if self.cached_hist_log_key.as_deref() != Some(key.as_str()) {
                self.cached_hist_log_text = dora_factory::read_training_run_log(run);
                self.cached_hist_log_key = Some(key);
            }
            (
                if zh {
                    format!("历史运行日志：{} ({})", run.label, run.timestamp_label)
                } else {
                    format!("Historical log: {} ({})", run.label, run.timestamp_label)
                },
                self.cached_hist_log_text.clone(),
            )
        } else if has_live {
            (
                if zh { "实时运行日志（stdout / stderr）" } else { "Live Run Log (stdout / stderr)" }.to_owned(),
                self.log_lines.join("\n"),
            )
        } else {
            (
                if zh { "运行日志" } else { "Run Log" }.to_owned(),
                if zh {
                    "尚无实时日志。点击上方「✦ 智能体编排并验收」或前往「训练记录」选择任意历史轮次查看其 dora.log。"
                } else {
                    "No live run log yet. Click Learn & Verify above, or open Runs to inspect any past run's dora.log."
                }
                .to_owned(),
            )
        };
        self.view.label(cx, ids!(df_log_banner)).set_text(cx, &banner);
        self.view.label(cx, ids!(df_log_text)).set_text(cx, &text);
        let meta_col = if light > 0.5 { vec4(0.357, 0.384, 0.439, 1.0) } else { vec4(0.659, 0.690, 0.737, 1.0) };
        let mut meta_w = self.view.widget(cx, ids!(df_right_meta));
        script_apply_eval!(cx, meta_w, { draw_text +: { color: #(meta_col) } });
        self.view.label(cx, ids!(df_right_meta)).set_text(
            cx,
            &format!("{} lines", text.lines().count()),
        );
    }

    fn sync_video_panel(
        &mut self,
        cx: &mut Cx,
        cur: Option<&DoraScenarioSummary>,
        zh: bool,
        light: f64,
    ) {
        let replay = self.view.metal_replay_view(cx, ids!(df_replay));
        let kf_ids: [&[LiveId]; 5] = [
            ids!(df_kf_0),
            ids!(df_kf_1),
            ids!(df_kf_2),
            ids!(df_kf_3),
            ids!(df_kf_4),
        ];

        // Update bottom instruction + jump button
        if let Some(sc) = cur {
            let summary_instr = friendly_scenario_summary(&sc.id, zh)
                .map(str::to_owned)
                .unwrap_or_else(|| sc.instruction.split_whitespace().collect::<Vec<_>>().join(" "));
            self.view.label(cx, ids!(df_instruction)).set_text(
                cx,
                &if zh {
                    format!("任务：{summary_instr}")
                } else {
                    format!("Task: {summary_instr}")
                },
            );
            self.view.button(cx, ids!(df_jump_history_btn)).set_text(
                cx,
                &if zh {
                    format!("训练记录 ({}) →", self.scenario_runs.len())
                } else {
                    format!("Runs ({}) →", self.scenario_runs.len())
                },
            );
            let show_reset_frozen = !self.running
                && matches!(self.inspect_target, ActiveInspectTarget::Run(_))
                && sc.frozen.is_some();
            self.view
                .widget(cx, ids!(df_video_reset_frozen_btn))
                .set_visible(cx, show_reset_frozen);
            self.view.button(cx, ids!(df_video_reset_frozen_btn)).set_text(
                cx,
                if zh { "★ 切回冻结" } else { "★ Frozen" },
            );
        } else {
            self.view.label(cx, ids!(df_instruction)).set_text(cx, "");
            self.view
                .widget(cx, ids!(df_video_reset_frozen_btn))
                .set_visible(cx, false);
        }

        let set_metrics_tone = |view: &View, cx: &mut Cx, tone: f64| {
            let mut mw = view.widget(cx, ids!(df_metrics));
            script_apply_eval!(cx, mw, { draw_text +: { light: #(light) tone: #(tone) } });
        };

        // 1. LIVE NATIVE METAL GPU VIEWPORT while Auto-RSI or Gate is actively running!
        if self.running {
            self.arena_preview_bridge.set_enabled(false);
            self.view.widget(cx, ids!(df_kf_bar)).set_visible(cx, false);
            self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, false);
            replay.clear_gpu_frames();
            replay.clear_legacy_rgb(cx);
            self.shown_frame = None;
            if let Some(frame) = self.live_gpu_frame.as_ref() {
                replay.show_single_frame(cx, frame, light);
                let meta_col = if light > 0.5 { vec4(0.86, 0.15, 0.15, 1.0) } else { vec4(0.98, 0.35, 0.35, 1.0) };
                let mut meta_w = self.view.widget(cx, ids!(df_right_meta));
                script_apply_eval!(cx, meta_w, { draw_text +: { color: #(meta_col) } });
                self.view.label(cx, ids!(df_right_meta)).set_text(
                    cx,
                    &format!("● ON AIR Metal 3D · {}", self.live_caption),
                );
                self.view.label(cx, ids!(df_metrics)).set_text(
                    cx,
                    &format!("● ON AIR · tick {} · {}", frame.tick, self.live_caption),
                );
            }
            return;
        }

        // 1.5 HISTORICAL TRAINING RUN 3D REPLAY if user selected a specific run in Training History!
        if let ActiveInspectTarget::Run(idx) = self.inspect_target {
            if let Some(run) = self.scenario_runs.get(idx).cloned() {
                self.arena_preview_bridge.set_enabled(false);
                if let Some(gpu_path) = run.gpu_frames_path.as_ref() {
                    let gpu_total = replay.load_gpu_frames_cached(gpu_path);
                    if gpu_total > 0 {
                let key = (format!("run_gpu:{}", run.id), gpu_total);
                if self.cursor_key.as_ref() != Some(&key) {
                    self.cursor.reset(gpu_total);
                    if self.pending_autoplay_3d {
                        self.pending_autoplay_3d = false;
                        self.cursor.seek_index(0);
                        if !self.cursor.is_playing() {
                            self.cursor.toggle_play(Instant::now());
                        }
                    } else {
                        self.cursor.seek_index(gpu_total - 1);
                    }
                    self.cursor_key = Some(key);
                    self.pinned_keyframe = None;
                } else {
                    if self.pending_autoplay_3d {
                        self.pending_autoplay_3d = false;
                        self.cursor.seek_index(0);
                        if !self.cursor.is_playing() {
                            self.cursor.toggle_play(Instant::now());
                        }
                    }
                    self.cursor.set_len(gpu_total);
                    let step_ms = if gpu_total >= 250 && run.sim_time_s > 1.0 {
                        ((run.sim_time_s * 500.0) / gpu_total as f64).round().clamp(33.0, 100.0) as u64
                    } else {
                        50
                    };
                    self.cursor.advance(Instant::now(), step_ms);
                }
                self.view.widget(cx, ids!(df_kf_bar)).set_visible(cx, false);
                self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, false);
                let f_idx = self.cursor.index.min(gpu_total - 1);
                let ordinal = self.scenario_runs.len().saturating_sub(idx);
                let caption = if zh {
                    format!(
                        "历史 #{ordinal} · 帧 {} / {} · 2× 回放 · {:.1}s",
                        f_idx + 1,
                        gpu_total,
                        run.sim_time_s
                    )
                } else {
                    format!(
                        "Run #{ordinal} · frame {} / {} · 2× replay · {:.1}s",
                        f_idx + 1,
                        gpu_total,
                        run.sim_time_s
                    )
                };
                replay.sync_playback(cx, &self.cursor, &caption, light);
                let meta_col = if run.passed {
                    if light > 0.5 { vec4(0.082, 0.502, 0.239, 1.0) } else { vec4(0.290, 0.871, 0.502, 1.0) }
                } else if light > 0.5 {
                    vec4(0.86, 0.15, 0.15, 1.0)
                } else {
                    vec4(0.98, 0.45, 0.45, 1.0)
                };
                let mut meta_w = self.view.widget(cx, ids!(df_right_meta));
                script_apply_eval!(cx, meta_w, { draw_text +: { color: #(meta_col) } });
                self.view.label(cx, ids!(df_right_meta)).set_text(
                    cx,
                    &if zh {
                        format!(
                            "历史 #{ordinal} · {}",
                            if run.passed { "✓ 通过" } else { "✕ 未通过" }
                        )
                    } else {
                        format!(
                            "Run #{ordinal} · {}",
                            if run.passed { "✓ Passed" } else { "✕ Failed" }
                        )
                    },
                );
                let tilt = run.peak_tilt_deg.map(|t| format!("{t:.2}°")).unwrap_or_else(|| "-".into());
                set_metrics_tone(&self.view, cx, if run.passed { 1.0 } else { 3.0 });
                self.view.label(cx, ids!(df_metrics)).set_text(
                    cx,
                    &if zh {
                        format!(
                            "当前画面：历史 #{ordinal} ({}) · {} · 碰撞 {} 次 · 倾角 {tilt} · {}",
                            run.timestamp_label,
                            if run.passed { "✓ 通过" } else { "✕ 未通过" },
                            run.contacts_count,
                            run.summary_line
                        )
                    } else {
                        format!(
                            "Viewing Run #{ordinal} ({}) · {} · {} contacts · tilt {tilt} · {}",
                            run.timestamp_label,
                            if run.passed { "✓ Passed" } else { "✕ Failed" },
                            run.contacts_count,
                            run.summary_line
                        )
                    },
                );
                return;
                    }
                }
            }
        }

        // 2. FROZEN SKILL NATIVE METAL 3D REPLAY (when `gpu_frames.json` exists)
        let frozen = cur.and_then(|s| s.frozen.as_ref());
        if let Some(f) = frozen {
            self.arena_preview_bridge.set_enabled(false);
            let tilt = f.tilt_deg.map(|t| format!("{t:.2}°")).unwrap_or_else(|| "-".into());
            let gate_str = match (f.gate_passed_count, f.gate_trials) {
                (Some(p), Some(n)) => format!("{p}/{n} ({:.0}%)", f.gate_pass_rate.unwrap_or(p as f64 / n.max(1) as f64) * 100.0),
                _ => if f.passed { "PASS".into() } else { "DRAFT".into() },
            };
            set_metrics_tone(&self.view, cx, if f.passed { 1.0 } else { 0.0 });
            self.view.label(cx, ids!(df_metrics)).set_text(
                cx,
                &if zh {
                    format!(
                        "当前画面：★ 冻结技能 ({}) · 门禁 {gate_str} · 0 外部依赖 · 碰撞 {} 次 · 倾角 {tilt} · 仿真 {:.1}s",
                        if f.architecture.contains("l2") { "L2" } else { "L1" },
                        f.contacts_count,
                        f.sim_time_s
                    )
                } else {
                    format!(
                        "Viewing ★ Frozen Skill ({}) · Gate {gate_str} · 0-LLM · {} contacts · tilt {tilt} · {:.1}s",
                        if f.architecture.contains("l2") { "L2" } else { "L1" },
                        f.contacts_count,
                        f.sim_time_s
                    )
                },
            );

            let direct_gpu = f.skill_dir.join("gpu_frames.json");
            let fallback_gpu = if direct_gpu.is_file() {
                Some(direct_gpu)
            } else {
                // Prefer the latest passed run's full Metal 3D gpu_frames.json over 2-frame static PNGs!
                self.scenario_runs
                    .iter()
                    .find(|r| r.passed && r.gpu_frames_path.is_some())
                    .or_else(|| self.scenario_runs.iter().find(|r| r.gpu_frames_path.is_some()))
                    .and_then(|r| r.gpu_frames_path.clone())
            };
            let gpu_total = if let Some(gpu_path) = fallback_gpu.as_ref() {
                replay.load_gpu_frames_cached(gpu_path)
            } else {
                replay.clear_gpu_frames();
                0
            };

            if gpu_total > 0 {
                let sc_id = cur.map(|s| s.id.clone()).unwrap_or_default();
                let key = (format!("gpu:{sc_id}"), gpu_total);
                if self.cursor_key.as_ref() != Some(&key) {
                    self.cursor.reset(gpu_total);
                    if self.pending_autoplay_3d {
                        self.pending_autoplay_3d = false;
                        self.cursor.seek_index(0);
                        if !self.cursor.is_playing() {
                            self.cursor.toggle_play(Instant::now());
                        }
                    } else {
                        self.cursor.seek_index(gpu_total - 1);
                    }
                    self.cursor_key = Some(key);
                    self.pinned_keyframe = None;
                } else {
                    if self.pending_autoplay_3d {
                        self.pending_autoplay_3d = false;
                        self.cursor.seek_index(0);
                        if !self.cursor.is_playing() {
                            self.cursor.toggle_play(Instant::now());
                        }
                    }
                    self.cursor.set_len(gpu_total);
                    let step_ms = if gpu_total >= 250 && f.sim_time_s > 1.0 {
                        ((f.sim_time_s * 500.0) / gpu_total as f64).round().clamp(33.0, 100.0) as u64
                    } else {
                        50
                    };
                    self.cursor.advance(Instant::now(), step_ms);
                }
                self.view.widget(cx, ids!(df_kf_bar)).set_visible(cx, false);
                self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, false);
                let idx = self.cursor.index.min(gpu_total - 1);
                let caption = if zh {
                    format!("帧 {} / {} · 2× 回放 · {:.1}s", idx + 1, gpu_total, f.sim_time_s)
                } else {
                    format!("frame {} / {} · 2× replay · {:.1}s", idx + 1, gpu_total, f.sim_time_s)
                };
                replay.sync_playback(cx, &self.cursor, &caption, light);
                let meta_col = if light > 0.5 { vec4(0.082, 0.502, 0.239, 1.0) } else { vec4(0.290, 0.871, 0.502, 1.0) };
                let mut meta_w = self.view.widget(cx, ids!(df_right_meta));
                script_apply_eval!(cx, meta_w, { draw_text +: { color: #(meta_col) } });
                self.view.label(cx, ids!(df_right_meta)).set_text(
                    cx,
                    if zh { "★ 冻结技能回放" } else { "★ Frozen Replay" },
                );
                return;
            }

            // Legacy PNG frames fallback (when no `gpu_frames.json` exists yet)
            if !f.frames.is_empty() {
                self.view.widget(cx, ids!(df_kf_bar)).set_visible(cx, true);
                for (i, id) in kf_ids.iter().enumerate() {
                    if let Some((lbl, _)) = f.keyframes.get(i) {
                        self.view.widget(cx, id).set_visible(cx, true);
                        self.view.button(cx, id).set_text(cx, lbl);
                    } else {
                        self.view.widget(cx, id).set_visible(cx, false);
                    }
                }
                let sc_id = cur.map(|s| s.id.clone()).unwrap_or_default();
                let total = f.frames.len();
                let key = (sc_id, total);
                if self.cursor_key.as_ref() != Some(&key) {
                    self.cursor.reset(total);
                    if total > 0 {
                        self.cursor.seek_index(total - 1);
                    }
                    self.cursor_key = Some(key);
                    self.pinned_keyframe = None;
                } else {
                    self.cursor.set_len(total);
                    let step_ms = if total >= 250 && f.sim_time_s > 1.0 {
                        ((f.sim_time_s * 500.0) / total as f64).round().clamp(33.0, 120.0) as u64
                    } else if total > 10 {
                        100
                    } else {
                        650
                    };
                    self.cursor.advance(Instant::now(), step_ms);
                }
                self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, false);
                let (frame_to_show, caption) = if let Some((kf_label, kf_path)) = &self.pinned_keyframe {
                    (Some(kf_path.clone()), format!("Keyframe · {kf_label}"))
                } else if let Some(p) = f.frames.get(self.cursor.index) {
                    (
                        Some(p.clone()),
                        format!("frame {} / {} · {:.1}s", self.cursor.index + 1, total, f.sim_time_s),
                    )
                } else {
                    (None, String::new())
                };
                if let Some(path) = frame_to_show {
                    if self.shown_frame.as_ref() != Some(&path) {
                        if let Ok((w, h, rgb)) = dorobot_nexus_native::load_rgb_frame(&path) {
                            replay.set_legacy_rgb(cx, w, h, &rgb);
                            self.shown_frame = Some(path);
                        }
                    }
                }
                replay.sync_legacy_mode(cx, &self.cursor, &caption, total > 0);
                self.view.label(cx, ids!(df_right_meta)).set_text(cx, &caption);
                return;
            }
        }

        // 3. INTERACTIVE METAL 3D STATIC ROOM PREVIEW (for unfrozen tasks or frozen without frames)
        // Only overlay live arena frames if the arena server is actually loaded with THIS scenario's objects!
        let is_active_task = cur.is_some_and(|s| s.source == ScenarioSource::ActiveStudioTask);
        self.arena_preview_bridge.set_enabled(is_active_task);
        let live_arena_frame = if let (true, Some(sc)) = (is_active_task, cur) {
            self.arena_preview_bridge
                .latest_frame()
                .map(|(f, _)| (*f).clone())
                .filter(|lf| {
                    let dyn_match = if sc.dynamic_objects.is_empty() {
                        lf.dynamic_poses.is_empty()
                    } else {
                        lf.dynamic_poses.len() == sc.dynamic_objects.len()
                            && sc.dynamic_objects.iter().all(|name| {
                                lf.dynamic_poses.iter().any(|(n, _, _)| n == name)
                            })
                    };
                    dyn_match
                })
        } else {
            None
        };

        let preview_frame = if let Some(lf) = live_arena_frame {
            Some((lf, true))
        } else if let Some(sc) = cur {
            if self.cached_preview_key.as_ref() != Some(&sc.scenario_path) {
                self.cached_preview_key = Some(sc.scenario_path.clone());
                self.cached_preview_frame =
                    run_gpu::preview_frame_from_scenario_json(&sc.scenario_path, &sc.id);
            }
            self.cached_preview_frame.clone().map(|f| (f, false))
        } else {
            None
        };

        self.view.widget(cx, ids!(df_kf_bar)).set_visible(cx, false);
        replay.clear_gpu_frames();
        replay.clear_legacy_rgb(cx);
        self.shown_frame = None;

        if let Some((frame, is_live)) = preview_frame {
            replay.show_single_frame(cx, &frame, light);
            self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, false);
            set_metrics_tone(&self.view, cx, 0.0);
            if let Some(sc) = cur {
                let preds = humanize_predicates_summary(&sc.predicate_names, zh);
                self.view.label(cx, ids!(df_metrics)).set_text(
                    cx,
                    &if zh {
                        format!(
                            "当前画面：3D 场景预览（{} 物体 · {} 目标）· 裁判标准：{preds}",
                            sc.object_count,
                            sc.dynamic_objects.len()
                        )
                    } else {
                        format!(
                            "3D Scene Preview ({} objs · {} targets) · Judge: {preds}",
                            sc.object_count,
                            sc.dynamic_objects.len()
                        )
                    },
                );
            }
            let meta_col = if light > 0.5 { vec4(0.357, 0.384, 0.439, 1.0) } else { vec4(0.659, 0.690, 0.737, 1.0) };
            let mut meta_w = self.view.widget(cx, ids!(df_right_meta));
            script_apply_eval!(cx, meta_w, { draw_text +: { color: #(meta_col) } });
            let meta = if is_live {
                if zh { format!("● 实时联动 · tick {}", frame.tick) } else { format!("● Live Arena · tick {}", frame.tick) }
            } else if zh {
                "3D 场景预览".into()
            } else {
                "3D Scene Preview".into()
            };
            self.view.label(cx, ids!(df_right_meta)).set_text(cx, &meta);
        } else {
            replay.clear(cx);
            self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, true);
            self.view.label(cx, ids!(df_video_hint)).set_text(
                cx,
                if zh {
                    "点击上方「✦ 智能体编排并验收」开始实时 3D 学习与多轮门禁大考。"
                } else {
                    "Click Learn & Verify above to run live Metal 3D learning & multi-trial Gate."
                },
            );
            self.view.label(cx, ids!(df_right_meta)).set_text(cx, "");
        }
    }

    fn handle_panel_actions(&mut self, cx: &mut Cx, actions: &Actions) {
        let zh = i18n::language() == i18n::Language::Chinese;

        // Browser collapse / expand
        if self.view.button(cx, ids!(df_browser_collapse)).clicked(actions) {
            self.browser_collapsed = true;
            self.view.redraw(cx);
        } else if self.view.button(cx, ids!(df_browser_expand)).clicked(actions) {
            self.browser_collapsed = false;
            self.view.redraw(cx);
        } else if self.view.button(cx, ids!(df_collapsed_arena_btn)).clicked(actions) {
            self.browser_collapsed = false;
            self.arena_cfg_open = true;
            self.view.redraw(cx);
        }
        if self.view.button(cx, ids!(df_arena_cfg_btn)).clicked(actions) {
            self.arena_cfg_open = !self.arena_cfg_open;
            self.view.redraw(cx);
        }
        if self.view.button(cx, ids!(df_import_btn)).clicked(actions) {
            self.pending_import_dialog = true;
        }

        // Filter pills
        for (id, kind) in [
            (ids!(df_flt_all) as &[LiveId], BrowserFilter::All),
            (ids!(df_flt_mine), BrowserFilter::Mine),
            (ids!(df_flt_verified), BrowserFilter::Verified),
            (ids!(df_flt_pending), BrowserFilter::Pending),
        ] {
            if self.view.button(cx, id).clicked(actions) {
                self.filter = kind;
                self.rebuild_filtered_list(zh);
                self.view.redraw(cx);
            }
        }

        // Click on Scene+Task Browser list item
        if !self.browser_collapsed {
            let list = self.view.portal_list(cx, ids!(df_scenario_list));
            for (item_id, item) in list.items_with_actions(actions) {
                if item.button(cx, ids!(row_btn)).clicked(actions) {
                    if let Some(&sc_idx) = self.filtered_indices.get(item_id) {
                        self.select_scenario(cx, sc_idx);
                    }
                    break;
                }
            }
        }

        // Click on Training History runs list item
        if self.right_tab == RightTab::History {
            let rlist = self.view.portal_list(cx, ids!(df_runs_list));
            for (item_id, item) in rlist.items_with_actions(actions) {
                if item.button(cx, ids!(row_btn)).clicked(actions) {
                    if let Some(row) = self.run_rows.get(item_id) {
                        self.inspect_target = row.target;
                        self.cached_code_key = None;
                        self.cached_hist_log_key = None;
                        self.cursor_key = None;
                        self.view.redraw(cx);
                    }
                    break;
                }
            }
        }

        // Jump buttons from History Diagnosis Card & Video Footer
        if self.view.button(cx, ids!(df_jump_history_btn)).clicked(actions) {
            self.right_tab = RightTab::History;
            self.view.redraw(cx);
        }
        if self.view.button(cx, ids!(df_video_reset_frozen_btn)).clicked(actions) {
            self.inspect_target = ActiveInspectTarget::Frozen;
            self.cursor_key = None;
            self.pending_autoplay_3d = false;
            self.view.redraw(cx);
        }
        if self.view.button(cx, ids!(df_run_play_3d_btn)).clicked(actions) {
            self.right_tab = RightTab::Video;
            self.cursor_key = None;
            self.pending_autoplay_3d = true;
            self.view.redraw(cx);
        }
        if self.view.button(cx, ids!(df_run_view_code_btn)).clicked(actions) {
            self.right_tab = RightTab::Code;
            self.cached_code_key = None;
            self.view.redraw(cx);
        }
        if self.view.button(cx, ids!(df_run_view_log_btn)).clicked(actions) {
            self.right_tab = RightTab::Log;
            self.prefer_live_log = false;
            self.cached_hist_log_key = None;
            self.view.redraw(cx);
        }
        if self.view.button(cx, ids!(df_run_open_dir_btn)).clicked(actions) {
            let target_dir = match self.inspect_target {
                ActiveInspectTarget::Run(idx) => self.scenario_runs.get(idx).map(|r| r.run_dir.clone()),
                ActiveInspectTarget::Frozen => self.current().and_then(|s| s.frozen.as_ref()).map(|f| f.skill_dir.clone()),
            };
            if let Some(dir) = target_dir {
                let _ = Command::new("open").arg(dir).spawn();
            }
        }
        if self.view.button(cx, ids!(df_code_reset_frozen)).clicked(actions) {
            self.inspect_target = ActiveInspectTarget::Frozen;
            self.cached_code_key = None;
            self.view.redraw(cx);
        }
        if self.view.button(cx, ids!(df_log_live_btn)).clicked(actions) {
            self.prefer_live_log = true;
            self.view.redraw(cx);
        }
        for (id, kind) in [
            (ids!(df_art_all) as &[LiveId], ArtifactFilter::All),
            (ids!(df_art_plan), ArtifactFilter::Plan),
            (ids!(df_art_flow), ArtifactFilter::Dataflow),
            (ids!(df_art_gate), ArtifactFilter::Gate),
            (ids!(df_art_cat), ArtifactFilter::Catalog),
        ] {
            if self.view.button(cx, id).clicked(actions) {
                self.artifact_filter = kind;
                self.view.redraw(cx);
            }
        }

        // Dropdowns
        if let Some(idx) = self.view.drop_down(cx, ids!(df_rsi_agent)).selected(actions) {
            self.rsi_agent_idx = idx;
        }
        if let Some(idx) = self.view.drop_down(cx, ids!(df_arch_choice)).selected(actions) {
            self.arch_idx = idx;
            self.cached_code_key = None;
        }
        if let Some(idx) = self.view.drop_down(cx, ids!(df_perc_choice)).selected(actions) {
            self.perc_idx = idx;
        }
        if let Some(idx) = self.view.drop_down(cx, ids!(df_target_choice)).selected(actions) {
            self.target_idx = idx;
        }

        if self.view.button(cx, ids!(df_refresh)).clicked(actions) {
            self.reload_catalog(cx, None);
            self.spawn_arena_probe(cx);
        }
        if self.view.button(cx, ids!(df_check_arena)).clicked(actions) {
            self.spawn_arena_probe(cx);
        }
        if self.view.button(cx, ids!(df_start_arena)).clicked(actions) {
            let url = self.view.text_input(cx, ids!(df_arena_url)).text();
            match dora_factory::build_start_arena_command(&self.studio_root(), &url)
                .and_then(|mut c| c.spawn())
            {
                Ok(_) => {
                    self.arena_status = format!("Starting nano_sim_server at {url} ...");
                }
                Err(e) => {
                    self.arena_status = format!("Cannot start arena: {e}");
                }
            }
        }
        if self.view.button(cx, ids!(df_rsi_btn)).clicked(actions) {
            if let Some(sc) = self.current().cloned() {
                let (agent, trials, ratio, perturb_m) = self.read_gate_args(cx);
                let args = if self.is_l2_selected() {
                    vec![
                        "--l2".into(),
                        "--l2-compose-agent".into(),
                        "--scenario".into(),
                        sc.id.clone(),
                        "--outer-agent".into(),
                        agent.clone(),
                        "--perception-mode".into(),
                        self.selected_perception_mode().into(),
                        "--target".into(),
                        self.selected_execution_target().into(),
                        "--gate-trials".into(),
                        trials.to_string(),
                        "--gate-ratio".into(),
                        format!("{ratio:.3}"),
                        "--gate-perturb-xy".into(),
                        format!("{perturb_m:.4}"),
                    ]
                } else {
                    vec![
                        "--rsi".into(),
                        "--scenario".into(),
                        sc.id.clone(),
                        "--outer-agent".into(),
                        agent.clone(),
                        "--gate-trials".into(),
                        trials.to_string(),
                        "--gate-ratio".into(),
                        format!("{ratio:.3}"),
                        "--gate-perturb-xy".into(),
                        format!("{perturb_m:.4}"),
                    ]
                };
                self.spawn_orchestrate_job(
                    cx,
                    format!(
                        "{} ({agent}, {trials} trials ≥ {:.0}%) · {}",
                        if self.is_l2_selected() { "L2 Zero-Compile" } else { "Auto-RSI" },
                        ratio * 100.0,
                        sc.id
                    ),
                    args,
                );
            }
        }
        if self.view.button(cx, ids!(df_replay_btn)).clicked(actions) {
            if let Some(sc) = self.current().cloned() {
                let (_, trials, ratio, perturb_m) = self.read_gate_args(cx);
                let args = if self.is_l2_selected() {
                    vec![
                        "--l2".into(),
                        "--scenario".into(),
                        sc.id.clone(),
                        "--perception-mode".into(),
                        self.selected_perception_mode().into(),
                        "--target".into(),
                        self.selected_execution_target().into(),
                        "--gate-trials".into(),
                        trials.to_string(),
                        "--gate-ratio".into(),
                        format!("{ratio:.3}"),
                        "--gate-perturb-xy".into(),
                        format!("{perturb_m:.4}"),
                    ]
                } else {
                    vec![
                        "--replay-skill".into(),
                        sc.id.clone(),
                        "--gate-trials".into(),
                        trials.to_string(),
                        "--gate-ratio".into(),
                        format!("{ratio:.3}"),
                        "--gate-perturb-xy".into(),
                        format!("{perturb_m:.4}"),
                    ]
                };
                self.spawn_orchestrate_job(
                    cx,
                    format!(
                        "{} Gate Re-test ({trials} trials ≥ {:.0}%) · {}",
                        if self.is_l2_selected() { "L2" } else { "L1" },
                        ratio * 100.0,
                        sc.id
                    ),
                    args,
                );
            }
        }
        if self.view.button(cx, ids!(df_codex_btn)).clicked(actions) {
            if let Some(sc) = self.current().cloned() {
                let (agent, trials, ratio, perturb_m) = self.read_gate_args(cx);
                let args = vec![
                    "--scenario".into(),
                    sc.id.clone(),
                    "--outer-agent".into(),
                    agent.clone(),
                    "--gate-trials".into(),
                    trials.to_string(),
                    "--gate-ratio".into(),
                    format!("{ratio:.3}"),
                    "--gate-perturb-xy".into(),
                    format!("{perturb_m:.4}"),
                ];
                self.spawn_orchestrate_job(
                    cx,
                    format!("Direct {agent} Rust ({trials} trials ≥ {:.0}%) · {}", ratio * 100.0, sc.id),
                    args,
                );
            }
        }
        if self.view.button(cx, ids!(df_mp4_btn)).clicked(actions) {
            if let Some(sc) = self.current().cloned() {
                self.spawn_orchestrate_job(
                    cx,
                    format!("Record 2× MP4 · {}", sc.id),
                    vec![
                        "--replay-skill".into(),
                        sc.id,
                        "--video-fps".into(),
                        "10".into(),
                        "--export-mp4".into(),
                        "--speed".into(),
                        "2.0".into(),
                    ],
                );
            }
        }
        if self.view.button(cx, ids!(df_stop_btn)).clicked(actions) {
            self.stop_active_job();
        }
        if self.view.button(cx, ids!(df_open_folder)).clicked(actions) {
            if let Some(sc) = self.current() {
                let target = sc
                    .frozen
                    .as_ref()
                    .map(|f| f.skill_dir.clone())
                    .unwrap_or_else(|| {
                        sc.scenario_path
                            .parent()
                            .map(Path::to_path_buf)
                            .unwrap_or_else(|| dora_factory::scenarios_dir(&self.studio_root()))
                    });
                let _ = Command::new("open").arg(target).spawn();
            }
        }
        if self.view.button(cx, ids!(df_open_mp4)).clicked(actions) {
            if let Some(mp4) = self
                .current()
                .and_then(|s| s.frozen.as_ref())
                .and_then(|f| f.mp4_path.as_ref())
            {
                let _ = Command::new("open").arg(mp4).spawn();
            }
        }

        for (id, tab) in [
            (ids!(df_tab_video) as &[LiveId], RightTab::Video),
            (ids!(df_tab_history), RightTab::History),
            (ids!(df_tab_code), RightTab::Code),
            (ids!(df_tab_log), RightTab::Log),
        ] {
            if self.view.button(cx, id).clicked(actions) {
                self.right_tab = tab;
                self.view.redraw(cx);
            }
        }

        let kf_ids: [&[LiveId]; 5] = [
            ids!(df_kf_0),
            ids!(df_kf_1),
            ids!(df_kf_2),
            ids!(df_kf_3),
            ids!(df_kf_4),
        ];
        for (i, id) in kf_ids.iter().enumerate() {
            if self.view.button(cx, id).clicked(actions) {
                if let Some((lbl, p)) = self
                    .current()
                    .and_then(|s| s.frozen.as_ref())
                    .and_then(|f| f.keyframes.get(i))
                    .cloned()
                {
                    self.cursor.pause();
                    self.pinned_keyframe = Some((lbl, p));
                }
            }
        }

        match self
            .view
            .metal_replay_view(cx, ids!(df_replay))
            .action(actions)
        {
            MetalReplayAction::Scrubber(ReplayScrubberAction::Seek(v)) => {
                self.pinned_keyframe = None;
                self.cursor.pause();
                self.cursor.seek_norm(v);
            }
            MetalReplayAction::Scrubber(ReplayScrubberAction::TogglePlay) => {
                self.pinned_keyframe = None;
                self.cursor.toggle_play(Instant::now());
            }
            MetalReplayAction::Scrubber(ReplayScrubberAction::StepBack) => {
                self.pinned_keyframe = None;
                self.cursor.step_back();
            }
            MetalReplayAction::Scrubber(ReplayScrubberAction::StepForward) => {
                self.pinned_keyframe = None;
                self.cursor.step_forward();
            }
            MetalReplayAction::CameraChanged(_)
            | MetalReplayAction::Scrubber(ReplayScrubberAction::None)
            | MetalReplayAction::None => {}
        }
    }
}

impl DoraFactoryPaneRef {
    pub fn update(&self, cx: &mut Cx) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.sync(cx);
        }
    }

    pub fn toggle_browser(&self, cx: &mut Cx) -> bool {
        if let Some(mut inner) = self.borrow_mut() {
            inner.browser_collapsed = !inner.browser_collapsed;
            inner.view.redraw(cx);
            inner.browser_collapsed
        } else {
            false
        }
    }

    pub fn is_browser_collapsed(&self) -> bool {
        self.borrow().is_some_and(|i| i.browser_collapsed)
    }

    pub fn import_scenario_file(&self, cx: &mut Cx, path: &Path) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.import_scenario_file(cx, path);
        }
    }

    pub fn action(&self, actions: &Actions) -> DoraFactoryAction {
        if let Some(item) = actions.find_widget_action(self.widget_uid()) {
            item.cast()
        } else {
            DoraFactoryAction::None
        }
    }

    pub fn job_finished(&self, actions: &Actions) -> bool {
        self.action(actions) == DoraFactoryAction::JobFinished
    }
}

impl Widget for DoraFactoryPane {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        if !self.view.visible {
            return;
        }
        self.drain_messages(cx);
        let uid = self.widget_uid();
        if self.pending_job_finished {
            self.pending_job_finished = false;
            cx.widget_action(uid, DoraFactoryAction::JobFinished);
        }
        let actions = cx.capture_actions(|cx| self.view.handle_event(cx, event, scope));
        self.handle_panel_actions(cx, &actions);
        if self.pending_import_dialog {
            self.pending_import_dialog = false;
            cx.widget_action(uid, DoraFactoryAction::RequestImportDialog);
        }
        cx.extend_actions(actions);
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        let light = frame::light_mode();
        let zh = i18n::language() == i18n::Language::Chinese;
        while let Some(item) = self.view.draw_walk(cx, scope, walk).step() {
            if let Some(mut list) = item.as_portal_list().borrow_mut() {
                if item.widget_uid() == self.view.portal_list(cx, ids!(df_scenario_list)).widget_uid() {
                    list.set_item_range(cx, 0, self.filtered_indices.len());
                    while let Some(item_id) = list.next_visible_item(cx) {
                        let Some(&sc_idx) = self.filtered_indices.get(item_id) else {
                            continue;
                        };
                        let Some(sc) = self.scenarios.get(sc_idx) else {
                            continue;
                        };
                        let view = list.item(cx, item_id, id!(ScenarioRow));
                        let selected = sc_idx == self.selected;
                        let on = if selected { 1.0 } else { 0.0 };
                        let friendly = friendly_scenario_title(&sc.id, &sc.title, zh);
                        let (icon, badge, tone): (&str, String, f64) = match &sc.frozen {
                            Some(f) if f.passed => {
                                let arch = if f.architecture.contains("l2") { "L2" } else { "L1" };
                                let b = match (f.gate_passed_count, f.gate_trials) {
                                    (Some(p), Some(n)) => format!("{arch} {p}/{n}"),
                                    _ => format!("{arch} ✓"),
                                };
                                ("✓", b, 1.0)
                            }
                            Some(_) => ("◐", if zh { "草稿" } else { "Draft" }.into(), 2.0),
                            None if sc.training_run_count > 0 => {
                                ("◐", format!("{} 次", sc.training_run_count), 2.0)
                            }
                            None => ("○", if zh { "待训练" } else { "Todo" }.into(), 0.0),
                        };
                        let origin = match (sc.source, zh) {
                            (ScenarioSource::ActiveStudioTask, true) => "★ 当前",
                            (ScenarioSource::ActiveStudioTask, false) => "★ Active",
                            (ScenarioSource::SavedStudioTask, true) => "我的",
                            (ScenarioSource::SavedStudioTask, false) => "Saved",
                            (ScenarioSource::CustomScenario, true) => "自定义",
                            (ScenarioSource::CustomScenario, false) => "Custom",
                            (ScenarioSource::BuiltinDemo, true) => "示例",
                            (ScenarioSource::BuiltinDemo, false) => "Demo",
                        };
                        let runs_part = if sc.training_run_count > 0 {
                            if zh {
                                format!(" · {} 次训练", sc.training_run_count)
                            } else {
                                format!(" · {} runs", sc.training_run_count)
                            }
                        } else {
                            String::new()
                        };
                        let sub = if zh {
                            format!("{origin} · {} 物体{runs_part}", sc.object_count)
                        } else {
                            format!("{origin} · {} objs{runs_part}", sc.object_count)
                        };
                        let full_title = format!("{icon} {friendly}");
                        let mut btn = view.widget(cx, ids!(row_btn));
                        btn.set_text(cx, &full_title);
                        script_apply_eval!(cx, btn, {
                            draw_bg +: { on: #(on) tone: #(tone) light: #(light) }
                        });
                        let mut t = view.widget(cx, ids!(title_lbl));
                        t.set_text(cx, &full_title);
                        script_apply_eval!(cx, t, { draw_text +: { on: #(on) light: #(light) } });
                        let mut b = view.widget(cx, ids!(badge));
                        b.set_text(cx, &badge);
                        script_apply_eval!(cx, b, { draw_text +: { tone: #(tone) light: #(light) } });
                        let mut s = view.widget(cx, ids!(sub));
                        s.set_text(cx, &sub);
                        script_apply_eval!(cx, s, { draw_text +: { light: #(light) } });
                        view.draw_all(cx, scope);
                    }
                } else if item.widget_uid() == self.view.portal_list(cx, ids!(df_runs_list)).widget_uid() {
                    list.set_item_range(cx, 0, self.run_rows.len());
                    while let Some(item_id) = list.next_visible_item(cx) {
                        let Some(row) = self.run_rows.get(item_id) else {
                            continue;
                        };
                        let view = list.item(cx, item_id, id!(RunRow));
                        let on = if self.inspect_target == row.target { 1.0 } else { 0.0 };
                        let mut btn = view.widget(cx, ids!(row_btn));
                        btn.set_text(cx, &row.title);
                        script_apply_eval!(cx, btn, {
                            draw_bg +: { on: #(on) tone: #(row.tone) light: #(light) }
                        });
                        let mut t = view.widget(cx, ids!(title_lbl));
                        t.set_text(cx, &row.title);
                        script_apply_eval!(cx, t, { draw_text +: { on: #(on) light: #(light) } });
                        let mut b = view.widget(cx, ids!(badge));
                        b.set_text(cx, &row.badge);
                        script_apply_eval!(cx, b, { draw_text +: { tone: #(row.tone) light: #(light) } });
                        let mut s = view.widget(cx, ids!(sub));
                        s.set_text(cx, &row.subtitle);
                        script_apply_eval!(cx, s, { draw_text +: { light: #(light) } });
                        view.draw_all(cx, scope);
                    }
                }
            }
        }
        DrawStep::done()
    }
}
