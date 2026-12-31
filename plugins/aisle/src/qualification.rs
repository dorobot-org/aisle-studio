//! Register Nexus simulation suites and review their measurements.
use super::*;
use dorobot_studio_core::{
    api::{
        qualification::{registration_issue, registration_pin_issue, review, Request},
        skill_registry,
    },
    i18n,
    runtime,
};
use serde_json::Value;
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

struct QualificationReply {
    data: Value,
    frame: Vec<u8>,
}

struct PinCheck {
    revision: u64,
    robot: Robot,
    controller: Option<String>,
    pending: mpsc::Receiver<Value>,
    skill: Option<Value>,
}

impl PinCheck {
    fn start(w: &Workbench) -> Self {
        let revision = skill_registry::pin_revision();
        let robot = w.robot;
        let (tx, pending) = mpsc::channel();
        std::thread::spawn(move || {
            let aisle = runtime::user_data().join("aisle");
            let mut lock = skill_registry::lock(
                &runtime::root(), &aisle, &aisle.join("spec-skills"), robot.name(),
            );
            let _ = tx.send(lock["spec_skill"].take());
            SignalToUI::set_ui_signal();
        });
        Self {
            revision,
            robot,
            controller: w.prepared_digest().map(str::to_owned),
            pending,
            skill: None,
        }
    }

    fn matches(&self, w: &Workbench) -> bool {
        self.revision == skill_registry::pin_revision()
            && self.robot == w.robot
            && self.controller.as_deref() == w.prepared_digest()
    }

    fn poll(&mut self) {
        if self.skill.is_none() {
            self.skill = match self.pending.try_recv() {
                Ok(skill) => Some(skill),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Value::Null),
            };
        }
    }
}

#[derive(Default)]
pub(super) struct Qualification {
    pub open: bool,
    robot: Option<Robot>,
    pin: Option<PinCheck>,
    catalog: Value,
    choice_language: Option<i18n::Language>,
    pending: Option<mpsc::Receiver<Result<QualificationReply, String>>>,
    operation: String,
    message: String,
    next_progress: Option<Instant>,
    progress: Option<(usize, usize)>,
    replay_index: usize,
    loaded_comparison: Option<(String, u64)>,
    comparison: Value,
    inspecting: bool,
    inspected_retry: Option<(String, String)>,
    case_index: usize,
    exposure_index: usize,
    inspected: Value,
}

impl Qualification {
    fn registration_blocker(&self, w: &Workbench) -> Option<&'static str> {
        if w.prepared.is_none() || w.prepared_digest().is_none() {
            return Some("In Task, select a skill and prepare a controller for this robot.");
        }
        if let Some(issue) = registration_issue(w.robot.name(), &w.plan) {
            return Some(issue);
        }
        let Some(skill) = self.pin.as_ref()
            .filter(|check| check.matches(w))
            .and_then(|check| check.skill.as_ref())
        else {
            return Some("Checking the pinned skill…");
        };
        registration_pin_issue(&w.plan, skill)
    }

    pub(super) fn open_signoff(&mut self) {
        self.open = true;
        self.pin = None;
        if self.pending.is_none() {
            self.robot = None;
        }
    }
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn case_status(passed: bool) -> String {
    i18n::tr(if passed { "passed" } else { "failed" })
}

// The local verifier writes stable, English measurement fields. Translate just
// these display fields and leave stored receipts and user-entered text intact.
fn measurement_fields(source: &str) -> String {
    if i18n::language() != i18n::Language::Chinese {
        return source.to_owned();
    }
    source.split(" · ").map(i18n::tr).collect::<Vec<_>>().join(" · ")
}

fn replay_folder(id: &str, index: u64) -> PathBuf {
    runtime::user_data()
        .join("aisle/case-replays")
        .join(id)
        .join(format!("case-{index:03}"))
}

impl Panel {
    fn qualification_op(
        &mut self,
        cx: &mut Cx,
        w: &Workbench,
        op: &'static str,
        id: Option<String>,
    ) {
        if op == "list" {
            self.qualification.pin = None;
        }
        let robot = w.robot;
        let state = runtime::user_data().join("aisle/qualifications");
        let controller = w.prepared.clone();
        let name = self.root.text_input(cx, ids!(qa_reviewer)).text();
        let reason = self.root.text_input(cx, ids!(qa_reason)).text();
        let expected = s(&self.qualification.catalog, "verdict_sha256").to_owned();
        let digest = w.prepared_digest().map(str::to_owned);
        let retry = self.qualification.inspected_retry.clone();
        let case_index = if op == "replay" {
            let Some(index) = self.qualification.catalog["replay_cases"]
                .get(self.qualification.replay_index)
                .and_then(|r| r["index"].as_u64())
            else {
                self.qualification.message = "Choose a verified local case to replay.".into();
                return;
            };
            index as usize
        } else {
            self.qualification.case_index
        };
        let exposure_index = self.qualification.exposure_index;
        let (tx, rx) = mpsc::channel();
        self.qualification.pending = Some(rx);
        self.qualification.operation = op.into();
        self.qualification.message.clear();
        std::thread::spawn(move || {
            let result = (|| {
                if matches!(op, "register" | "replay") {
                    let file = controller.as_ref().ok_or("Prepare a controller first")?;
                    let current =
                        dorobot_nexus_native::sha256_file(file).map_err(|e| e.to_string())?;
                    if Some(current) != digest {
                        return Err("The selected controller changed. Prepare it again.".to_owned());
                    }
                }
                let (data, frame) = review(Request {
                    op,
                    state: &state,
                    robot: robot.name(),
                    id: id.as_deref(),
                    expected: &expected,
                    case: case_index,
                    exposure: exposure_index,
                    retry: retry.as_ref(),
                    controller: controller.as_deref(),
                    reviewer: &name,
                    rationale: &reason,
                })
                .map_err(|e| format!("{e:#}"))?;
                Ok(QualificationReply { data, frame })
            })();
            let _ = tx.send(result);
            SignalToUI::set_ui_signal();
        });
    }

    fn sync_qualification_choices(&mut self, cx: &mut Cx, robot: Robot) {
        let qa = &mut self.qualification;
        let language = i18n::language();
        if qa.choice_language == Some(language) {
            return;
        }
        qa.choice_language = Some(language);
        let v = &qa.catalog;
        let count = v["report"]["cases"].as_u64().unwrap_or(0);
        let failures = v["failures"].as_array();
        let selector = self.root.drop_down(cx, ids!(qa_case_selector));
        let labels = (0..count)
            .map(|i| {
                let failed = failures.is_some_and(|rows| {
                    rows.iter().any(|row| row["index"].as_u64() == Some(i))
                });
                format!("{i} · {}", case_status(!failed))
            })
            .collect();
        selector.set_labels(cx, labels);
        selector.set_selected_item(cx, qa.case_index);
        let mut labels: Vec<_> = v["replay_cases"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| {
                let status = case_status(row["passed"] == true);
                let fixture = s(&row["opening"], "fixture");
                format!("{} {} · {fixture} · {status}", i18n::tr("Case"), row["index"])
            })
            .collect();
        if labels.is_empty() {
            labels.push(i18n::tr("No measured cases"));
        }
        qa.replay_index = qa.replay_index.min(labels.len() - 1);
        let cases = self.root.drop_down(cx, ids!(qa_cases));
        cases.set_labels(cx, labels);
        cases.set_selected_item(cx, qa.replay_index);
        let ids = v["ids"].as_array().map(Vec::as_slice).unwrap_or_default();
        let labels = if ids.is_empty() {
            vec![i18n::tr("No registrations")]
        } else {
            ids.iter()
                .map(|id| {
                    let short = id.as_str().unwrap_or("").chars().take(16).collect::<String>();
                    format!("{} · {short}", robot.name())
                })
                .collect()
        };
        let dd = self.root.drop_down(cx, ids!(qa_selector));
        dd.set_labels(cx, labels);
        dd.set_selected_item(cx, ids.iter().position(|id| id == &v["selected"]).unwrap_or(0));
    }

    pub(super) fn qualification_sync(&mut self, cx: &mut Cx, w: &Workbench) {
        if self.qualification.robot != Some(w.robot) {
            self.qualification.robot = Some(w.robot);
            self.qualification.catalog = Value::Null;
            self.qualification.choice_language = None;
            self.qualification.progress = None;
            self.qualification_op(cx, w, "list", None);
        }
        let reply = self
            .qualification
            .pending
            .as_ref()
            .and_then(|rx| match rx.try_recv() {
                Ok(v) => Some(v),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(_) => Some(Err("Qualification worker stopped".into())),
            });
        if let Some(reply) = reply {
            self.qualification.pending = None;
            self.qualification.progress = None;
            match reply {
                Ok(reply) if self.qualification.operation == "inspect" => {
                    let v = reply.data;
                    if let Some(mut player) = self
                        .root
                        .video_player(cx, ids!(qa_exposure_rgb))
                        .borrow_mut()
                    {
                        player.clear(cx);
                        if !reply.frame.is_empty() {
                            player.set_frame(
                                cx,
                                v["width"].as_u64().unwrap_or(0) as usize,
                                v["height"].as_u64().unwrap_or(0) as usize,
                                &reply.frame,
                            );
                        }
                    }
                    self.root
                        .drop_down(cx, ids!(qa_case_selector))
                        .set_selected_item(cx, self.qualification.case_index);
                    self.qualification.inspected = v;
                }
                Ok(reply) if self.qualification.operation == "replay" => {
                    self.qualification.comparison = reply.data;
                }
                Ok(reply) => {
                    let v = reply.data;
                    if v["verdict_sha256"] != self.qualification.catalog["verdict_sha256"]
                        || v["selected"] != self.qualification.catalog["selected"]
                    {
                        self.qualification.inspecting = false;
                        self.qualification.inspected_retry = None;
                        self.qualification.inspected = Value::Null;
                        self.qualification.case_index = 0;
                        self.qualification.exposure_index = 0;
                        self.qualification.replay_index = 0;
                    }
                    self.qualification.choice_language = None;
                    if v["checked"] == true {
                        self.qualification.message =
                            "Recorded measurements checked against the registration.".into();
                    }
                    if let Some(file) = v["exported"].as_str() {
                        self.qualification.message = format!(
                            "Saved {}",
                            runtime::user_data()
                                .join("aisle/qualifications")
                                .join(s(&v, "selected"))
                                .join(file)
                                .display()
                        );
                    }
                    self.qualification.catalog = v;
                }
                Err(e) => {
                    self.qualification.message = e;
                }
            }
        }
        self.sync_qualification_choices(cx, w.robot);
        if self.qualification.pin.as_ref().is_none_or(|check| !check.matches(w)) {
            self.qualification.pin = Some(PinCheck::start(w));
        }
        if let Some(check) = self.qualification.pin.as_mut() {
            check.poll();
        }
        let v = &self.qualification.catalog;
        let pending = self.qualification.pending.is_some();
        let selected = s(v, "selected");
        let reg = !selected.is_empty();
        let local = v["local"] == true;
        let issue = self.qualification.registration_blocker(w);
        let checking = self.qualification.pin.as_ref().is_none_or(|p| p.skill.is_none());
        let matches_registration = self.qualification.pin.as_ref()
            .filter(|p| p.matches(w))
            .and_then(|p| p.skill.as_ref())
            .is_some_and(|skill| skill.is_object() && skill["package"] == v["package"]);
        let zh =
            dorobot_studio_core::i18n::language() == dorobot_studio_core::i18n::Language::Chinese;
        let scope = if let Some(desc) = v["suite_description"].as_str().filter(|s| !s.is_empty()) {
            format!("{} · {}", w.robot.name(), measurement_fields(desc))
        } else if reg {
            format!(
                "{} · {} · {}",
                w.robot.name(),
                i18n::tr("archived release simulation"),
                s(v, "protocol")
            )
        } else if zh {
            format!("{} · 本地 Nexus 仿真 · 每个案例均需验证", w.robot.name())
        } else {
            format!(
                "{} · local Nexus simulation · verify all cases before review",
                w.robot.name()
            )
        };
        self.label(cx, ids!(qa_scope), &scope);
        let pin = &v["package"];
        let ident = if reg {
            let inputs = v["sensors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|value| match value {
                    "onboard_rgb" if zh => "机载 RGB",
                    "onboard_rgb" => "onboard RGB",
                    "imu" => "IMU",
                    "joint_encoders" if zh => "关节编码器",
                    "scene" if zh => "场景",
                    "joint_encoders" => "joint encoders",
                    v => v,
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{} {} · {} · Nexus · {}\n{} {}\n{} {}\n{} {}",
                s(pin, "name"),
                s(pin, "version"),
                i18n::tr(s(pin, "source")),
                inputs,
                i18n::tr("Package"),
                s(pin, "package_sha256"),
                if zh { "控制器" } else { "Controller" },
                s(v, "controller_sha256"),
                i18n::tr("Registration"),
                selected
            )
        } else if issue.is_none() {
            format!(
                "{} {} · {}\n{} {}",
                i18n::tr("Prepared"),
                s(&w.plan["spec_skill"]["package"], "name"),
                i18n::tr(s(&w.plan["spec_skill"]["package"], "source")),
                if zh { "控制器" } else { "Controller" },
                w.prepared_digest().unwrap_or("")
            )
        } else {
            String::new()
        };
        self.label(cx, ids!(qa_identity), &ident);
        if reg
            && self
                .qualification
                .next_progress
                .is_none_or(|t| Instant::now() >= t)
        {
            self.qualification.next_progress = Some(Instant::now() + Duration::from_secs(1));
            let dir = runtime::user_data()
                .join("aisle/qualifications")
                .join(selected);
            if let Ok(files) = dir.read_dir() {
                let mut counts = (0, 0);
                for file in files.flatten() {
                    let name = file.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with("case-") && name.ends_with(".log") {
                        counts.0 += 1;
                    }
                    if name.starts_with("attempt-") && name.ends_with(".json") {
                        counts.1 += 1;
                    }
                }
                self.qualification.progress = Some(counts);
            }
        }
        let r = &v["report"];
        let cases = v["cases"].as_u64().unwrap_or(0) as usize;
        let (started, finished) = self.qualification.progress.unwrap_or((
            v["started"].as_u64().unwrap_or(0) as usize,
            v["finished"].as_u64().unwrap_or(0) as usize,
        ));
        let result = if r.is_object() {
            let limit = i18n::tr(if local { "command-limit violations" } else { "guard bypasses" });
            let gate = i18n::tr(if r["qualified"] == true {
                "Simulation gate met"
            } else {
                "Below simulation gate"
            });
            let count = r["guard_bypasses"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| i18n::tr("unmeasured"));
            if zh {
                format!("通过 {}/{} · 已核验 {} · {limit} {count} · {gate}",
                    r["successes"], r["cases"], r["verified"])
            } else {
                format!("{} / {} passed · {} verified · {count} {limit} · {gate}",
                    r["successes"], r["cases"], r["verified"])
            }
        } else if reg && zh {
            format!("已完成 {finished}/{cases} · 已启动 {started}")
        } else if reg {
            format!("{finished} of {cases} finished · {started} started")
        } else {
            String::new()
        };
        self.label(cx, ids!(qa_result), &result);
        self.update_case_inspector(cx, r.is_object(), w.robot);
        let v = &self.qualification.catalog;
        let r = &v["report"];
        let failures = v["failures"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                let reason = measurement_fields(s(r, "reason"));
                format!("{} {} · {reason}", i18n::tr("Case"), r["index"])
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.label(cx, ids!(qa_failures), &failures);
        self.root
            .widget(cx, ids!(qa_failure_scroll))
            .set_visible(cx, !failures.is_empty());
        let selected_case = v["replay_cases"]
            .get(self.qualification.replay_index)
            .and_then(|row| row["index"].as_u64());
        let development = selected_case.is_some();
        let compatible = issue.is_none()
            && v["kind"] == w.plan["kind"]
            && v["bound_task_sha256"] == w.plan["bound_task_sha256"];
        self.root
            .widget(cx, ids!(qa_development))
            .set_visible(cx, development);
        if let Some(index) = selected_case.filter(|_| development) {
            let key = (selected.to_owned(), index);
            if self.qualification.loaded_comparison.as_ref() != Some(&key) {
                self.qualification.loaded_comparison = Some(key);
                self.qualification.comparison =
                    std::fs::read(replay_folder(selected, index).join("latest.json"))
                        .ok()
                        .and_then(|raw| serde_json::from_slice(&raw).ok())
                        .unwrap_or_default();
            }
        }
        let c = &self.qualification.comparison;
        let show = development
            && s(c, "original_registration") == selected
            && c["case"].as_u64() == selected_case;
        self.root
            .widget(cx, ids!(qa_comparison))
            .set_visible(cx, show);
        self.root
            .widget(cx, ids!(qa_inspect_retry))
            .set_visible(cx, show && c["evidence"].is_object());
        self.root
            .button(cx, ids!(qa_inspect_retry))
            .set_enabled(cx, self.qualification.pending.is_none());
        if show {
            let index = &c["case"];
            let baseline = case_status(c["baseline_passed"] == true);
            let candidate = case_status(c["candidate_passed"] == true);
            let ticks = &c["physics_ticks"];
            let violations = &c["bypasses"];
            let digest = s(c, "candidate_controller_sha256");
            let comparison = if zh {
                format!("用例 {index} · 基线 {baseline} → 候选 {candidate} · 计分 {ticks} 步 · 指令越限 {violations} 次\n候选控制器 {digest}")
            } else {
                format!("Case {index} · baseline {baseline} → candidate {candidate} · {ticks} scored ticks · {violations} command-limit violations\nCandidate {digest}")
            };
            self.label(cx, ids!(qa_comparison), &comparison);
        }
        let review = &v["latest_review"];
        let signer_ready = std::env::var_os("DOROBOT_QUALIFICATION_SIGNING_KEY").is_some()
            && std::env::var_os("DOROBOT_QUALIFICATION_ALLOWED_SIGNERS").is_some();
        let decision = if review.is_object() {
            format!(
                "Signed {} · {} · {}\n{}",
                s(review, "disposition"),
                s(review, "reviewer"),
                s(review, "at"),
                s(review, "rationale")
            )
        } else if r.is_object() && !signer_ready {
            "To sign a decision, configure the reviewer key and allowed signers.".into()
        } else if r.is_object() {
            "Awaiting a trusted reviewer’s signature".into()
        } else {
            String::new()
        };
        self.label(cx, ids!(qa_decision), &decision);
        self.root
            .widget(cx, ids!(qa_review_card))
            .set_visible(cx, reg);
        self.root
            .widget(cx, ids!(qa_export))
            .set_visible(cx, s(review, "disposition") == "approve");
        self.root
            .widget(cx, ids!(qa_run))
            .set_visible(cx, reg && !r.is_object() && started < cases);
        let needs_registered_pin = local && reg && !r.is_object() && started < cases
            && !matches_registration && !checking;
        let guidance = issue.or_else(|| needs_registered_pin.then_some(
            "Select the registered skill again to run the remaining cases.",
        ));
        self.root.widget(cx, ids!(qa_prepare)).set_visible(cx, guidance.is_some() && !checking);
        self.root.button(cx, ids!(qa_prepare)).set_text(
            cx, if zh { "返回任务策略 →" } else { "Back to Controller →" },
        );
        self.label(
            cx,
            ids!(qa_status),
            &i18n::tr(if pending {
                match self.qualification.operation.as_str() {
                    "run" => "Executing registered cases in Nexus…",
                    "register" => "Registering the frozen controller and cases…",
                    "replay" => "Testing the selected controller on this case in Nexus…",
                    "verify" | "approve" | "reject" | "handoff" => {
                        "Checking the registered evidence and measurements…"
                    }
                    _ => "Loading qualification…",
                }
            } else if let Some(message) = guidance {
                message
            } else if !self.qualification.message.is_empty() {
                &self.qualification.message
            } else if reg && !local {
                "Archived release. Use its original runtime to execute cases or test revisions."
            } else if development && !compatible {
                "Select the same task and scene to replay this case."
            } else if !reg {
                "Register the prepared controller to freeze its simulation cases."
            } else if started < cases {
                "Run the remaining cases to enable verification."
            } else if !r.is_object() {
                "Verify the measurements before reviewing the cases."
            } else {
                "Replays are stored separately from the registered results."
            }),
        );
        for (id, enabled) in [
            (ids!(qa_register) as &[LiveId], issue.is_none() && !w.busy()),
            (ids!(qa_run), local && !r.is_object() && started < cases && matches_registration),
            (ids!(qa_replay_case), development && local && compatible),
            (ids!(qa_refresh), true),
            (
                ids!(qa_verify),
                reg && (r.is_object() || (local && started == cases)),
            ),
            (ids!(qa_approve), signer_ready && r["qualified"] == true),
            (ids!(qa_reject), signer_ready && r.is_object()),
            (
                ids!(qa_export),
                w.prepared_digest() == Some(s(v, "controller_sha256"))
                    && r["qualified"] == true
                    && s(review, "disposition") == "approve",
            ),
        ] {
            self.root
                .button(cx, id)
                .set_enabled(cx, enabled && !pending);
        }
    }

    fn update_case_inspector(&self, cx: &mut Cx, has_report: bool, robot: Robot) {
        let qa = &self.qualification;
        self.root
            .widget(cx, ids!(qa_inspect))
            .set_visible(cx, has_report);
        self.root
            .button(cx, ids!(qa_inspect))
            .set_enabled(cx, qa.pending.is_none());
        self.root.button(cx, ids!(qa_inspect)).set_text(
            cx,
            if qa.inspecting {
                "Close case evidence"
            } else {
                "Inspect case evidence"
            },
        );
        self.root
            .widget(cx, ids!(qa_inspector))
            .set_visible(cx, has_report && qa.inspecting);
        if !has_report || !qa.inspecting {
            return;
        }
        self.root
            .widget(cx, ids!(qa_case_picker))
            .set_visible(cx, qa.inspected_retry.is_none());
        let v = &qa.inspected;
        self.label(cx, ids!(qa_case_coverage), &measurement_fields(s(v, "coverage")));
        let summary = if v.is_object() {
            measurement_fields(s(v, "summary"))
        } else if qa.pending.is_some() {
            i18n::tr("Reading the recorded case…")
        } else {
            i18n::tr(&qa.message)
        };
        self.label(cx, ids!(qa_case_summary), &summary);
        let n = v["exposures"].as_u64().unwrap_or(0) as usize;
        self.root
            .widget(cx, ids!(qa_exposures))
            .set_visible(cx, n > 0);
        self.root
            .widget(cx, ids!(qa_exposure_rgb))
            .set_visible(cx, n > 0);
        self.root.widget(cx, ids!(qa_exposure_caption)).set_visible(
            cx,
            robot == Robot::Nano && v.is_object() && qa.catalog["local"] != true,
        );
        if n == 0 {
            self.label(
                cx,
                ids!(qa_exposure_caption),
                "No recorded release exposures for this case",
            );
        } else {
            self.label(
                cx,
                ids!(qa_exposure_count),
                &format!("Exposure {} of {n}", qa.exposure_index + 1),
            );
            self.label(
                cx,
                ids!(qa_exposure_caption),
                &format!(
                    "{}\n{}",
                    s(v, "caption"),
                    i18n::tr(&format!(
                        "Camera order · head, left wrist, right wrist · RGB {}",
                        s(v, "frame_sha256").get(..12).unwrap_or("")
                    ))
                ),
            );
        }
        self.root
            .button(cx, ids!(qa_previous_exposure))
            .set_enabled(cx, qa.pending.is_none() && qa.exposure_index > 0);
        self.root
            .button(cx, ids!(qa_next_exposure))
            .set_enabled(cx, qa.pending.is_none() && qa.exposure_index + 1 < n);
    }

    pub(super) fn qualification_actions(
        &mut self,
        cx: &mut Cx,
        actions: &Actions,
        w: &Workbench,
    ) -> bool {
        if !self.qualification.open || self.qualification.pending.is_some() {
            return false;
        }
        let v = &self.qualification.catalog;
        let inspect_button = self.root.button(cx, ids!(qa_inspect)).clicked(actions);
        let retry_button = self
            .root
            .button(cx, ids!(qa_inspect_retry))
            .clicked(actions);
        if retry_button {
            let comparison = &self.qualification.comparison;
            let (Some(trial), Some(receipt), Some(index)) = (
                comparison["trial"].as_str(),
                comparison["candidate_receipt"]["receipt_sha256"].as_str(),
                comparison["case"].as_u64(),
            ) else {
                return true;
            };
            self.qualification.inspected_retry = Some((trial.to_owned(), receipt.to_owned()));
            self.qualification.case_index = index as usize;
            self.qualification.exposure_index = 0;
            self.qualification.inspecting = true;
        } else if inspect_button {
            self.qualification.inspected_retry = None;
            self.qualification.exposure_index = 0;
            self.qualification.inspecting = !self.qualification.inspecting;
            if !self.qualification.inspecting {
                return true;
            }
        }
        if self.qualification.inspecting {
            let selected = self
                .root
                .drop_down(cx, ids!(qa_case_selector))
                .selected(actions);
            let prev = self
                .root
                .button(cx, ids!(qa_previous_exposure))
                .clicked(actions);
            let next = self
                .root
                .button(cx, ids!(qa_next_exposure))
                .clicked(actions);
            if let Some(index) = selected {
                self.qualification.case_index = index;
                self.qualification.exposure_index = 0;
            } else if prev {
                self.qualification.exposure_index =
                    self.qualification.exposure_index.saturating_sub(1);
            } else if next {
                self.qualification.exposure_index += 1;
            }
            if inspect_button || retry_button || selected.is_some() || prev || next {
                let id = v["selected"].as_str().map(str::to_owned);
                self.qualification.inspected = Value::Null;
                self.qualification_op(cx, w, "inspect", id);
                return true;
            }
        }
        if let Some(i) = self.root.drop_down(cx, ids!(qa_selector)).selected(actions) {
            let id = v["ids"].get(i).and_then(Value::as_str).map(str::to_owned);
            self.qualification_op(cx, w, "list", id);
            return true;
        }
        if let Some(i) = self.root.drop_down(cx, ids!(qa_cases)).selected(actions) {
            self.qualification.replay_index = i;
            return true;
        }
        for (id, op) in [
            (ids!(qa_replay_case) as &[LiveId], "replay"),
            (ids!(qa_register) as &[LiveId], "register"),
            (ids!(qa_run), "run"),
            (ids!(qa_verify), "verify"),
            (ids!(qa_refresh), "list"),
            (ids!(qa_approve), "approve"),
            (ids!(qa_reject), "reject"),
            (ids!(qa_export), "handoff"),
        ] {
            if self.root.button(cx, id).clicked(actions) {
                if op == "register" && (w.busy() || self.qualification.registration_blocker(w).is_some()) {
                    return true;
                }
                let id = v["selected"].as_str().map(str::to_owned);
                self.qualification_op(cx, w, op, id);
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_measurements_keep_the_joint_and_values_across_languages() {
        let source = "left_j2_pitch · measured 0.0788 rad · error 0.0212 rad (limit 0.015) · within joint limits true · 121 ticks · 0 command-limit violations";
        let previous = i18n::language();
        i18n::set_language(i18n::Language::Chinese);
        assert_eq!(measurement_fields(source),
            "left_j2_pitch · 实测 0.0788 rad · 误差 0.0212 rad（上限 0.015） · 关节未超限 · 121 步 · 指令越限 0 次");
        assert_eq!(measurement_fields("fixed-base joint inspection · local simulation only · require 2/2 and zero command-limit violations"),
            "固定底座关节检查 · 仅限本地仿真 · 要求通过 2/2，且指令越限次数为零");
        i18n::set_language(i18n::Language::English);
        assert_eq!(measurement_fields(source), source);
        i18n::set_language(previous);
    }
}
