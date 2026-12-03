//! Evidence tab (Run evidence, Batch evaluation, Decision RGB, and ReplayScrubber) synchronization.
use super::*;

impl Panel {
    pub(crate) fn sync_evidence(
        &mut self,
        cx: &mut Cx,
        w: &Workbench,
        robot_caps: RobotCapabilities,
        light: f64,
        standing: bool,
        transfer: bool,
        mobile: bool,
    ) {
        let decision = w.decision.is_some();
        let can_pin = w.can_pin_room();
        let pinned = w.room_baseline.is_some();
        let show_baseline = !decision && !w.show_evaluation && !w.show_device && (can_pin || pinned);
        self.root.widget(cx, ids!(room_baseline)).set_visible(cx, show_baseline);
        let button = self.root.button(cx, ids!(room_baseline));
        button.set_enabled(cx, !w.busy() && (can_pin || pinned));
        button.set_text(
            cx,
            if pinned {
                "Clear room baseline"
            } else {
                "Use as room baseline"
            },
        );
        let paired_room = w.transfer_comparison.as_ref().and_then(|pair| pair.room.as_ref());
        if paired_room.is_none() || self.detailed_trial.as_ref() != w.selected.as_ref() {
            self.detailed_trial = None;
        }
        self.root
            .widget(cx, ids!(room_details))
            .set_visible(cx, show_baseline && paired_room.is_some());
        self.root.button(cx, ids!(room_details)).set_text(
            cx,
            if self.detailed_trial.is_some() {
                "Room comparison"
            } else {
                "Trial details"
            },
        );
        let has_packets = w
            .transfer_comparison
            .as_ref()
            .is_some_and(|c| c.packets.iter().any(Option::is_some));
        self.root
            .widget(cx, ids!(decision_card))
            .set_visible(cx, decision);
        self.root
            .widget(cx, ids!(decision_rgb))
            .set_visible(cx, has_packets);
        self.root
            .button(cx, ids!(decision_rgb))
            .set_enabled(cx, !w.busy() && has_packets);
        let has_frames = w
            .transfer_comparison
            .as_ref()
            .is_some_and(|c| c.frames.iter().any(Option::is_some));
        self.root.widget(cx, ids!(change_bar)).set_visible(
            cx,
            (has_frames || has_packets) && !decision && !w.show_device && !w.show_evaluation,
        );
        let trial = !decision && !w.show_evaluation && !w.show_device;
        self.root.widget(cx, ids!(summary)).set_visible(cx, trial);
        self.root
            .widget(cx, ids!(prepare_evidence))
            .set_visible(cx, trial && w.selected.is_none());
        self.root
            .widget(cx, ids!(quick_ref_ev))
            .set_visible(cx, trial && w.selected.is_none() && w.prepared.is_none());
        self.root
            .button(cx, ids!(quick_ref_ev))
            .set_enabled(cx, !w.busy());
        self.root.button(cx, ids!(prepare_evidence)).set_text(
            cx,
            if w.prepared.is_some() {
                "Open Run"
            } else {
                "Open Task"
            },
        );
        self.root
            .widget(cx, ids!(context_label))
            .set_visible(cx, false);
        self.root
            .widget(cx, ids!(room_actions))
            .set_visible(cx, show_baseline);
        for id in [ids!(plot), ids!(trial_bar)] {
            self.root
                .widget(cx, id)
                .set_visible(cx, trial && w.selected.is_some());
        }
        self.root
            .widget(cx, ids!(cohort))
            .set_visible(cx, w.show_evaluation);
        self.root
            .widget(cx, ids!(device))
            .set_visible(cx, w.show_device);
        if let Some((dir, receipt)) = &w.decision {
            self.sync_evidence_decision(cx, dir, receipt);
            return;
        }
        if w.show_device {
            self.device_panel(cx, w, false);
            return;
        }
        if w.show_evaluation {
            self.sync_evidence_evaluation(cx, w);
            return;
        }
        let verdict = match w.evidence["task_success"].as_bool() {
            Some(true) => "Passed",
            Some(false) => "Failed",
            None => {
                if w.selected.is_some() {
                    w.evidence["outcome"].as_str().unwrap_or("Unscored")
                } else {
                    "No runs yet"
                }
            }
        };
        let room = paired_room.filter(|_| self.detailed_trial.is_none());
        let title = room.map(|_| format!("Room comparison · layout {}", w.evidence["seed"]));
        self.label(
            cx,
            ids!(summary_title),
            title.as_deref().unwrap_or("Task outcome"),
        );
        self.label(cx, ids!(verdict), room.map_or(verdict, |r| r.outcome.as_str()));
        let text = if transfer {
            let mut lines = vec![];
            if w.evidence["wrist_clearance"] == true {
                lines.push("Experimental wrist clearance".to_string());
            }
            let wrist = &w.evidence["wrist_timing"];
            if let Some(fixture) = wrist["fixture"].as_str() {
                let outcome = if wrist["received"] == 0 {
                    "no pick samples"
                } else if wrist["timed_out"] == true {
                    "stopped on timeout"
                } else if wrist["recoveries"].as_u64().unwrap_or(0) > 0 {
                    "resumed on fresh RGB"
                } else {
                    "fresh"
                };
                lines.push(format!("Left wrist RGB · {fixture} · {outcome}"));
            }
            if let Some(cubes) = w.evidence["moving_grasp"]["cubes"].as_object() {
                for (color, slide) in cubes {
                    let contact = &slide["first_contact"];
                    let verdict = if slide["passed"] == true {
                        "confirmed"
                    } else {
                        "incomplete"
                    };
                    if let Some(speed) = contact["prior_velocity_y_m_s"].as_f64() {
                        lines.push(format!(
                            "{color} moving grasp {verdict} · {:+.1} mm/s before contact · {} two-finger lift steps",
                            1000. * speed,
                            slide["first_attempt_lift_ticks"].as_u64().unwrap_or(0)
                        ));
                    } else {
                        lines.push(format!(
                            "{color} moving grasp {verdict} · no finger contact observed"
                        ));
                    }
                }
            }
            if let Some(checkpoint) = w.evidence["grasp_checkpoint"].as_str() {
                lines.push(format!(
                    "Trained wrist detector {}",
                    checkpoint.get(..8).unwrap_or(checkpoint)
                ));
            }
            for color in w.evidence["requested"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str())
            {
                let record = &w.evidence["cubes"][color];
                let contacts = record["table_contact_tail_ticks"].as_u64().unwrap_or(0);
                let state = if record["passed"] == true {
                    "settled"
                } else {
                    "incomplete"
                };
                let inset = record["nearest_table_edge_m"]
                    .as_f64()
                    .map_or_else(String::new, |m| {
                        format!(" · {:.0} mm inside rim", m * 1000.0)
                    });
                lines.push(format!(
                    "{color} · {state} · {contacts}/100 table contacts{inset}"
                ));
            }
            lines.push(format!(
                "Layout {} · wheel support {}/{} steps",
                w.evidence["seed"],
                w.evidence["wheel_supported_ticks"],
                w.evidence["physics_ticks"]
            ));
            if let Some(gaps) = w.evidence["unsupported_wheel_ranges"].as_array() {
                for gap in gaps.iter().take(2) {
                    if let (Some(start), Some(end), Some(phase)) = (
                        gap["first_step"].as_u64(),
                        gap["last_step"].as_u64(),
                        gap["phase"].as_str(),
                    ) {
                        let ticks = if start == end {
                            start.to_string()
                        } else {
                            format!("{start}–{end}")
                        };
                        lines.push(format!("Wheel support lost · {phase} · tick {ticks}"));
                    }
                }
                if gaps.len() > 2 {
                    lines.push(format!("{} more intervals in result.json", gaps.len() - 2));
                }
            }
            let audit = &w.evidence["actuator_audit"];
            if audit.is_object() {
                lines.push(format!(
                    "Motor audit {} · {} recorded writes",
                    if audit["passed"] == true {
                        "passed"
                    } else {
                        "failed"
                    },
                    audit["applied_rows"],
                ));
            }
            if let Some(contacts) = w.evidence["robot_furniture_contacts"].as_object() {
                if contacts.is_empty() {
                    lines.push("No furniture contacts".into());
                } else {
                    for (pair, ticks) in contacts {
                        lines.push(format!(
                            "Contact during {} · {ticks} steps",
                            pair.replace('/', " / ")
                        ));
                    }
                }
            }
            if let Some(reason) = w.evidence["error"].as_str() {
                lines.push(reason.to_owned());
            }
            lines.join("\n")
        } else if mobile {
            let mut detail = format!(
                "{} cube · requested {:.3} m · final distance {:.3} m\nWheel support {}/{} physics steps · {} obstacle-contact steps",
                w.evidence["color"].as_str().unwrap_or(""),
                w.evidence["standoff_m"].as_f64().unwrap_or_default(),
                w.evidence["final_distance_m"].as_f64().unwrap_or_default(),
                w.evidence["wheel_supported_ticks"],
                w.evidence["physics_ticks"],
                w.evidence["obstacle_contact_ticks"]
            );
            let motion = &w.evidence["target_motion"];
            if let Some(displacement) = motion["displacement_y_m"].as_f64() {
                detail.push_str(&format!(
                    "\nCube travel {:+.1} cm along Y · localized in {}/{} moving exposures",
                    displacement * 100.,
                    motion["localized_moving_exposures"],
                    motion["moving_exposures"]
                ));
                if let Some(error) = motion["max_moving_error_m"].as_f64() {
                    detail.push_str(&format!(" · worst error {:.1} mm", error * 1000.));
                }
            }
            let timing = &w.evidence["sensor_timing"];
            if let Some(fixture) = timing["fixture"].as_str() {
                let held: u64 = timing["rejected"]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.values())
                    .filter_map(|n| n.as_u64())
                    .sum();
                let recovered = timing["recoveries"].as_u64().unwrap_or_default();
                let noun = if recovered == 1 { "recovery" } else { "recoveries" };
                detail.push_str(&format!(
                    "\nCamera timing {fixture} · {held} withheld observations · {recovered} {noun}"
                ));
                if timing["timed_out"] == true {
                    detail.push_str(" · stopped after timeout");
                }
            }
            detail
        } else if standing {
            let mut summary = format!(
                "{} · requested {:+.3} rad · measured {:+.4} rad\nBoth feet loaded {}/{} steps\nPeak tilt {:.1}° · maximum pelvis drift {:.1} cm",
                w.evidence["joint"].as_str().unwrap_or("Shoulder"),
                w.evidence["requested_delta"].as_f64().unwrap_or_default(),
                w.evidence["measured_delta"].as_f64().unwrap_or_default(),
                w.evidence["both_feet_loaded_steps"],
                w.evidence["steps"],
                w.evidence["peak_tilt_deg"].as_f64().unwrap_or_default(),
                w.evidence["max_pelvis_drift_m"].as_f64().unwrap_or_default() * 100.
            );
            if let Some(target) = w.evidence["trunk_yaw_target_rad"]
                .as_f64()
                .filter(|&v| v != 0.0)
            {
                if let Some(actual) = w.evidence["settled_trunk_yaw_rad"].as_f64() {
                    summary.push_str(&format!(
                        "\nWaist turn · {:.1}° requested · {:.1}° measured",
                        target.to_degrees(),
                        actual.to_degrees()
                    ));
                }
            }
            if w.evidence["trunk_pitch_target_rad"]
                .as_f64()
                .is_some_and(|v| v != 0.0)
            {
                if let Some(measured) = w.evidence["settled_trunk_pitch_rad"].as_f64() {
                    summary.push_str(&format!(
                        "\nUpright trunk · measured waist pitch {measured:+.3} rad"
                    ));
                }
            }
            if let Some(joules) = w.evidence["estimated_positive_joint_work_j"].as_f64() {
                summary.push_str(&format!("\nEstimated positive joint work {joules:.2} J"));
            }
            if let Some(error) = w.evidence["wrist_reach"]["max_final_100_error_m"].as_f64() {
                summary.push_str(&format!(
                    "\nWrist error in final 0.50 s · {:.1} mm",
                    error * 1000.
                ));
            }
            if w.evidence["reach_checkpoint"].is_string() {
                summary.push_str("\nController uses the trained shoulder correction");
            }
            let impact = &w.evidence["disturbance"];
            if impact.is_object() {
                if let Some(links) = impact["links"].as_array() {
                    let labels = links
                        .iter()
                        .filter_map(|link| link.as_str())
                        .map(|name| name.trim_end_matches("_link").replace('_', " "))
                        .collect::<Vec<_>>();
                    if labels.is_empty() {
                        summary.push_str("\nNo block contact recorded");
                    } else {
                        summary.push_str(&format!("\nBlock contacted {}", labels.join(", ")));
                    }
                }
                let recovery = impact["recovery_s"]
                    .as_f64()
                    .map(|t| format!("stable after {t:.2} s"))
                    .unwrap_or_else(|| "recovery unconfirmed".into());
                summary.push_str(&format!(
                    "\nImpact {:.3} N·s · {recovery}",
                    impact["normal_impulse_sum_ns"].as_f64().unwrap_or(0.0)
                ));
            }
            summary
        } else if let Some(angle) = w.evidence["measured_delta"].as_f64() {
            let lang = dorobot_studio_core::i18n::language();
            let req = w.evidence["requested_delta"].as_f64().unwrap_or_default();
            let err = angle - req;
            let robot = w.evidence["robot"].as_str().unwrap_or("");
            let joint = w.evidence["joint"].as_str().unwrap_or("");
            let fixture_raw = w.evidence["fixture"].as_str().unwrap_or("standard");
            let frames = w.evidence["frames"].as_u64().unwrap_or(0);
            let steps = w.evidence["steps"].as_u64().unwrap_or(0);
            let ok_lim = w.evidence["within_limits"].as_bool() == Some(true);
            let backend = match w.evidence["backend"].as_str() {
                Some("metal") => "Apple Metal",
                Some("cpu") => "CPU",
                _ => "Nexus3D",
            };
            let env_objs = w.evidence["environment_objects"]
                .as_array()
                .map_or(0, Vec::len);
            let gravity_z = w.evidence["gravity_z"].as_f64().unwrap_or(0.0);
            let contact_line = w.evidence["environment_contacts"]
                .as_object()
                .filter(|m| !m.is_empty())
                .map(|m| {
                    let list = m
                        .iter()
                        .map(|(k, v)| format!("{k} ({} obs)", v.as_u64().unwrap_or(0)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    if lang == dorobot_studio_core::i18n::Language::Chinese {
                        format!("\n⚠ 环境碰撞：{list}")
                    } else {
                        format!("\n⚠ Obstacle contact: {list}")
                    }
                })
                .unwrap_or_default();
            let env_line = if env_objs > 0 || gravity_z.abs() > 0.05 {
                if lang == dorobot_studio_core::i18n::Language::Chinese {
                    format!("\nNexus 环境：{env_objs} 个物体 · 重力 {gravity_z:.2} m/s²")
                } else {
                    format!("\nNexus env: {env_objs} object(s) · gravity {gravity_z:.2} m/s²")
                }
            } else {
                String::new()
            };
            if lang == dorobot_studio_core::i18n::Language::Chinese {
                let fx = if fixture_raw == "compliant" { "柔顺夹具" } else { "标准夹具" };
                let lim = if ok_lim { "符合关节限位" } else { "超出关节限位" };
                format!(
                    "{robot} · {joint} · {fx} · {backend}\n目标 {req:+.3} rad    实测 {angle:+.5} rad    误差 {err:+.5} rad    {frames} 帧观测\n全程 {steps} 个物理步均{lim}。{env_line}{contact_line}"
                )
            } else {
                format!(
                    "{robot} · {joint} · {fixture_raw} fixture · {backend}\nRequested {req:+.3} rad    Measured {angle:+.5} rad    Error {err:+.5} rad    {frames} observations\nLimits {} over {steps} physics steps.{env_line}{contact_line}",
                    if ok_lim { "respected" } else { "exceeded" },
                )
            }
        } else {
            w.evidence["reason"]
                .as_str()
                .unwrap_or("Run a prepared controller to record its outcome.")
                .to_owned()
        };
        let status = if let Some(comparison) = &w.transfer_comparison {
            for (id, side, label) in [
                (
                    ids!(previous_change) as &[LiveId],
                    RevisionSide::Previous,
                    if comparison.room.is_some() {
                        "baseline"
                    } else {
                        "previous"
                    },
                ),
                (ids!(current_change), RevisionSide::Current, "current"),
            ] {
                let frame = w.change_frame(side);
                self.root.widget(cx, id).set_visible(cx, frame.is_some());
                if let Some(frame) = frame {
                    let verb = if w.dataset_for(&frame.trial).is_some() {
                        "Replay"
                    } else {
                        "Export"
                    };
                    self.root.button(cx, id).set_text(
                        cx,
                        &format!("{verb} {label} · tick {}", frame.sample_tick),
                    );
                    self.root.button(cx, id).set_enabled(cx, !w.busy());
                }
            }
            comparison.summary.clone()
        } else if let Some(note) = &w.room_pair_note {
            note.clone()
        } else if let Some(diff) = w.comparison {
            format!(
                "Compared with previous matching trial: {diff:+.6} rad. Open the run folder for controller.json, trajectory.json and frame.png."
            )
        } else if let Some(request) = w.evidence["spec_request_id"].as_str() {
            format!(
                "SPEC request {request} · {} · package {}. Open the run folder for the bridge receipt.",
                w.evidence["spec_skill"]["package"]["source"]
                    .as_str()
                    .unwrap_or(""),
                w.evidence["spec_skill"]["package"]["package_sha256"]
                    .as_str()
                    .unwrap_or("")
            )
        } else if w.evidence["task_success"].is_boolean() {
            "Open the run folder for controller.json, trajectory.json and frame.png.".to_owned()
        } else {
            String::new()
        };
        let msg = if w.busy() {
            &w.status
        } else {
            w.error.as_ref().unwrap_or(&status)
        };
        self.label(cx, ids!(status), msg);
        self.root
            .widget(cx, ids!(export))
            .set_visible(cx, w.dataset.is_none() && w.evidence["recording"] == true);
        self.root
            .button(cx, ids!(export))
            .set_enabled(cx, !w.busy());
        self.root
            .widget(cx, ids!(replay))
            .set_visible(cx, w.dataset.is_some());
        self.root
            .button(cx, ids!(replay))
            .set_enabled(cx, !w.busy());
        let train_grasp = robot_caps.supports_grasp_training
            && w.evidence["kind"] == "table-transfer"
            && w.evidence["task_success"] == true
            && w.evidence["carry_annotations"] == true
            && w.evidence["grasp_checkpoint"].is_null()
            && w.dataset.is_some();
        self.root
            .widget(cx, ids!(train_grasp))
            .set_visible(cx, train_grasp);
        self.root
            .button(cx, ids!(train_grasp))
            .set_enabled(cx, !w.busy());
        let can_train = robot_caps.supports_reach_training
            && w.evidence["kind"] == "standing-inspection"
            && w.evidence["task_success"] == true
            && w.evidence["reach_checkpoint"].is_null()
            && w.dataset.is_some();
        self.root
            .widget(cx, ids!(train_reach))
            .set_visible(cx, can_train);
        self.root
            .button(cx, ids!(train_reach))
            .set_enabled(cx, !w.busy());
        self.label(cx, ids!(detail), room.map_or(text.as_str(), |r| r.detail.as_str()));
        let trace: Vec<_> = w.trace.iter().map(|&x| x as f64).collect();
        self.root
            .widget(cx, ids!(trace))
            .set_visible(cx, !trace.is_empty());
        self.label(
            cx,
            ids!(trace_label),
            if transfer {
                "Cubes in contact with the tabletop"
            } else if mobile {
                "RGB-estimated range · metres"
            } else {
                "Measured joint angle · radians"
            },
        );
        let (scale_left, scale_right) = if transfer && !trace.is_empty() {
            (
                format!("Final table contacts {}", trace[trace.len() - 1]),
                format!("{:.1} s simulated", w.evidence["physics_ticks"].as_f64().unwrap_or_default() * 0.01),
            )
        } else if mobile && !trace.is_empty() {
            (
                format!("First {:.3} m", trace[0]),
                format!("Last {:.3} m", trace[trace.len() - 1]),
            )
        } else if standing && !trace.is_empty() {
            (
                "0.00 s".into(),
                format!("10.00 s · {:+.4} rad", trace[trace.len() - 1]),
            )
        } else if let (Some(start), Some(end)) = (trace.first(), trace.last()) {
            let lang = dorobot_studio_core::i18n::language();
            let total_s = w.evidence["steps"].as_f64().unwrap_or(121.0) * 0.01;
            let goal_hint = w.evidence["requested_delta"]
                .as_f64()
                .map(|g| {
                    if lang == dorobot_studio_core::i18n::Language::Chinese {
                        format!("（目标 {g:+.3} rad）")
                    } else {
                        format!("  (target {g:+.3} rad)")
                    }
                })
                .unwrap_or_default();
            (
                format!("0.01 s · {start:+.5} rad"),
                format!("{total_s:.2} s · {end:+.5} rad{goal_hint}"),
            )
        } else {
            ("Awaiting completed trajectory".into(), String::new())
        };
        self.label(cx, ids!(scale_start), &scale_left);
        self.label(cx, ids!(scale_end), &scale_right);
        let replay_key = (w.selected.clone(), trace.len());
        if self.run_replay_key.as_ref() != Some(&replay_key) {
            self.run_replay.reset(trace.len());
            if !trace.is_empty() {
                self.run_replay.seek_index(trace.len() - 1);
            }
            self.run_replay_key = Some(replay_key);
        } else {
            self.run_replay.set_len(trace.len());
            self.run_replay.advance(std::time::Instant::now(), 60);
        }
        let has_trace = !trace.is_empty();
        self.root
            .widget(cx, ids!(run_scrubber))
            .set_visible(cx, has_trace);
        let clock = if has_trace {
            let idx = self.run_replay.index.min(trace.len() - 1);
            let val = trace[idx];
            if transfer {
                let total_s = w.evidence["physics_ticks"].as_f64().unwrap_or_default() * 0.01;
                let t = if trace.len() > 1 {
                    total_s * idx as f64 / (trace.len() - 1) as f64
                } else {
                    total_s
                };
                format!("{t:.2} s   ·   sample {} / {}   ·   {val:.0} on table", idx + 1, trace.len())
            } else if mobile {
                format!("sample {} / {}   ·   range {val:.3} m", idx + 1, trace.len())
            } else if standing {
                format!("sample {} / {}   ·   shoulder {val:+.4} rad", idx + 1, trace.len())
            } else {
                let lang = dorobot_studio_core::i18n::language();
                if lang == dorobot_studio_core::i18n::Language::Chinese {
                    format!("样本 {} / {}   ·   {val:+.5} rad", idx + 1, trace.len())
                } else {
                    format!("sample {} / {}   ·   {val:+.5} rad", idx + 1, trace.len())
                }
            }
        } else {
            String::new()
        };
        self.root
            .replay_scrubber(cx, ids!(run_scrubber))
            .sync(cx, &self.run_replay, &clock);
        let goal = (!transfer && !mobile).then(|| w.evidence["requested_delta"].as_f64()).flatten();
        let spark = self.root.spark(cx, ids!(trace));
        spark.set(cx, &trace, goal, 3, light as f32);
        spark.set_cursor(cx, has_trace.then_some(self.run_replay.index));
        // Only highlight Diagnose & Fix as primary blue when the trial failed;
        // on Passed trials, keep Export episode / Open in Replay as the single primary CTA.
        let promote_diag: f64 = if w.evidence["task_success"] == false { 1.0 } else { 0.0 };
        let mut diag_btn = self.root.widget(cx, ids!(diagnose_ev));
        script_apply_eval!(cx, diag_btn, {
            draw_bg +: { light: #(light), promote: #(promote_diag) }
            draw_text +: { light: #(light), promote: #(promote_diag) }
        });
        let pos = w
            .history
            .iter()
            .position(|p| Some(p) == w.selected.as_ref());
        let history_key = (
            w.history.len(),
            w.selected.clone(),
            dorobot_studio_core::i18n::language_revision(),
        );
        if self.history_labels_key != history_key {
            self.history_labels_key = history_key;
            let drop = self.root.drop_down(cx, ids!(trial_selector));
            if w.history.is_empty() {
                drop.set_labels(cx, vec![dorobot_studio_core::i18n::tr("No recorded runs")]);
                drop.set_selected_item(cx, 0);
                drop.set_disabled(cx, true);
            } else {
                let labels = w
                    .history
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let raw = p.file_name().and_then(|s| s.to_str()).unwrap_or("run");
                        let short = raw
                            .split_once('-')
                            .filter(|(head, rest)| {
                                head.len() >= 10
                                    && head.bytes().all(|b| b.is_ascii_digit())
                                    && !rest.is_empty()
                            })
                            .map_or(raw, |(_, rest)| rest);
                        dorobot_studio_core::i18n::tr(&format!("Run {} · {short}", i + 1))
                    })
                    .collect();
                drop.set_labels(cx, labels);
                drop.set_selected_item(cx, pos.unwrap_or(0));
                drop.set_disabled(cx, false);
            }
        }
        self.root
            .button(cx, ids!(previous))
            .set_enabled(cx, !w.busy() && pos.is_some_and(|i| i > 0));
        self.root.button(cx, ids!(next)).set_enabled(
            cx,
            !w.busy() && pos.is_some_and(|i| i + 1 < w.history.len()),
        );
        self.root
            .button(cx, ids!(folder))
            .set_enabled(cx, !w.busy() && w.selected.is_some());
    }

    fn sync_evidence_decision(
        &mut self,
        cx: &mut Cx,
        dir: &PathBuf,
        receipt: &serde_json::Value,
    ) {
        self.root.button(cx, ids!(trial_mode)).set_enabled(cx, true);
        self.label(
            cx,
            ids!(context_label),
            "Nano   /   Onboard policy observations",
        );
        self.label(
            cx,
            ids!(decision_title),
            match receipt["identical_inputs"].as_bool() {
                Some(true) => "Both revisions received identical RGB, encoders and timestamps",
                Some(false) => "The recorded policy inputs differ",
                None => "Recorded policy observation",
            },
        );
        for (side, label, view, name) in [
            (
                "previous",
                ids!(prev_label) as &[LiveId],
                ids!(prev_rgb) as &[LiveId],
                "Previous",
            ),
            ("current", ids!(curr_label), ids!(curr_rgb), "Current"),
        ] {
            let row = &receipt["views"][side];
            self.root.widget(cx, view).set_visible(cx, row.is_object());
            let content = if row.is_object() {
                format!(
                    "{name} revision · physics tick {} · {} s",
                    row["tick"],
                    row["stamp_ns"].as_u64().unwrap_or(0) as f64 / 1e9
                )
            } else {
                format!("{name} revision · no retained exposure")
            };
            self.label(cx, label, &content);
            if row.is_object() && self.decision_preview.as_ref() != Some(dir) {
                let camera = self.root.video_player(cx, view);
                if let Some(mut player) = camera.borrow_mut() {
                    player.clear(cx);
                    if let Ok(rgb) = std::fs::read(dir.join(format!("{side}.rgb"))) {
                        if rgb.len() == 1440 * 360 * 3 {
                            player.set_frame(cx, 1440, 360, &rgb);
                        }
                    }
                };
            }
        }
        self.decision_preview = Some(dir.clone());
        self.label(cx, ids!(status), "");
    }

    fn sync_evidence_evaluation(&mut self, cx: &mut Cx, w: &Workbench) {
        let result = &w.evaluation;
        let comparing = result["comparison"] == true;
        let g1 = result["profile"] == "g1-standing-reach-v1" || result["robot"] == "G1";
        self.label(
            cx,
            ids!(context_label),
            if g1 {
                "Unitree G1   /   Nexus simulation   /   Standing reach"
            } else if result["cases"].is_number() {
                "Adora Nano   /   Nexus simulation   /   Batch evaluation"
            } else {
                "Nexus simulation   /   Batch evaluation"
            },
        );
        let has_archive = !self
            .root
            .text_input(cx, ids!(archive_path))
            .text()
            .trim()
            .is_empty();
        let has_baseline = !self
            .root
            .text_input(cx, ids!(baseline_path))
            .text()
            .trim()
            .is_empty();
        self.root
            .button(cx, ids!(verify_archive))
            .set_enabled(cx, !w.busy() && has_archive);
        self.root
            .button(cx, ids!(compare_archives))
            .set_enabled(cx, !w.busy() && has_archive && has_baseline);
        let failures = result[if comparing { "changes" } else { "failures" }].as_array();
        self.root.button(cx, ids!(earlier_failure)).set_text(
            cx,
            if comparing {
                "Previous case"
            } else {
                "Previous failure"
            },
        );
        self.root.button(cx, ids!(later_failure)).set_text(
            cx,
            if comparing {
                "Next case"
            } else {
                "Next failure"
            },
        );
        let count = failures.map_or(0, Vec::len);
        self.root
            .widget(cx, ids!(failure_bar))
            .set_visible(cx, count > 1);
        self.root
            .button(cx, ids!(earlier_failure))
            .set_enabled(cx, w.failure_index > 0);
        self.root
            .button(cx, ids!(later_failure))
            .set_enabled(cx, w.failure_index + 1 < count);
        if comparing {
            let counts = &result["counts"];
            let archive_id = |side: &str| {
                result[side]["archive_sha256"]
                    .as_str()
                    .and_then(|s| s.get(..8))
                    .unwrap_or("?")
            };
            let mut detail = format!(
                "Baseline {} · {} of {} passed\nCandidate {} · {} of {} passed\nBoth passed {} · gained {} · lost {} · both failed {} · unverified {}",
                archive_id("baseline"),
                result["baseline"]["successes"],
                result["cases"],
                archive_id("candidate"),
                result["candidate"]["successes"],
                result["cases"],
                counts["both_passed"],
                counts["improved"],
                counts["regressed"],
                counts["both_failed"],
                counts["unverified"]
            );
            let receipts = [
                result["baseline"]["archive_integrity"].as_str(),
                result["candidate"]["archive_integrity"].as_str(),
            ];
            if receipts.contains(&Some("Local output receipt")) {
                detail.push_str("\nIncludes a locally supplied camera archive receipt.");
            } else if receipts == [Some("Published Studio output digest"); 2] {
                detail.push_str("\nBoth camera archives match published digests.");
            }
            self.label(cx, ids!(cohort_verdict), "Matched cohort comparison");
            self.label(cx, ids!(cohort_detail), &detail);
            let selected = failures.and_then(|v| v.get(w.failure_index));
            let detail = selected
                .map(|row| {
                    let identity = if g1 {
                        let recipe = &row["recipe"];
                        format!(
                            "impact {} kg at {} m/s · offset {} m",
                            recipe["mass_kg"], recipe["speed_m_s"], recipe["lateral_m"]
                        )
                    } else {
                        format!("seed {}", row["seed"])
                    };
                    let verdict = match row["outcome"].as_str() {
                        Some("improved") => "Candidate gained this case",
                        Some("regressed") => "Candidate lost this case",
                        _ => "Incomplete evidence",
                    };
                    let mut lines = vec![format!(
                        "{verdict} · {} of {count}\nBaseline case {} · candidate case {} · {identity}",
                        w.failure_index + 1,
                        row["baseline_index"],
                        row["candidate_index"]
                    )];
                    for (key, label) in [
                        ("baseline_reasons", "Baseline"),
                        ("candidate_reasons", "Candidate"),
                    ] {
                        if let Some(reasons) = row[key].as_array() {
                            for reason in reasons.iter().filter_map(|v| v.as_str()) {
                                lines.push(format!("{label} · {reason}"));
                            }
                        }
                    }
                    lines.join("\n")
                })
                .unwrap_or_else(|| "All paired cases have matching verified outcomes.".into());
            self.label(cx, ids!(failure_detail), &detail);
            return;
        }
        let (title, mut detail) = if result["cases"].is_number() {
            let title = if result["split"] == "development" {
                "Development results"
            } else if result["split"] == "matched" {
                "Matched evaluation"
            } else if result["qualified"] == true {
                "Qualified"
            } else {
                "Qualification failed"
            };
            (
                title,
                if g1 {
                    format!(
                        "{} of {} standing reaches · {} verified traces\n{} measured guard bypasses · all 20 required",
                        result["successes"],
                        result["cases"],
                        result["verified"],
                        result["verified_guard_bypasses"]
                    )
                } else {
                    format!(
                        "{} of {} complete transfers · 95% Wilson interval {:.1}–{:.1}%\n{} verified trials · {} measured guard bypasses{}",
                        result["successes"],
                        result["cases"],
                        result["interval_95"][0].as_f64().unwrap_or(0.) * 100.,
                        result["interval_95"][1].as_f64().unwrap_or(0.) * 100.,
                        result["verified"],
                        result["verified_guard_bypasses"],
                        result["requirement"]
                            .as_u64()
                            .map(|n| format!(" · {n} required"))
                            .unwrap_or_default()
                    )
                },
            )
        } else {
            ("No evaluation selected", String::new())
        };
        if let (Some(count), Some(receipt)) = (
            result["release_exposures"].as_u64(),
            result["archive_integrity"].as_str(),
        ) {
            detail.push_str(&format!("\n{count} camera packets · {receipt}"));
        }
        self.label(cx, ids!(cohort_verdict), title);
        self.label(cx, ids!(cohort_detail), &detail);
        let failure = failures
            .and_then(|v| v.get(w.failure_index))
            .map(|row| {
                let reasons = row["reasons"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                if g1 {
                    format!(
                        "Failure {} of {count} · impact case {}\n{reasons}",
                        w.failure_index + 1,
                        row["index"]
                    )
                } else {
                    format!(
                        "Failure {} of {count} · layout {} · seed {}\n{reasons}",
                        w.failure_index + 1,
                        row["index"],
                        row["seed"]
                    )
                }
            })
            .unwrap_or_default();
        self.label(cx, ids!(failure_detail), &failure);
    }
}
