//! Evidence tab (Run evidence, Batch evaluation, Decision RGB, and ReplayScrubber) synchronization.
use super::*;

fn collect_run_video_frames(run_dir: &std::path::Path, video_disabled: bool) -> Vec<PathBuf> {
    if video_disabled {
        return Vec::new();
    }
    let cam_dir = run_dir.join("camera");
    let mut frames = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&cam_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("png") || e.eq_ignore_ascii_case("jpg"))
            {
                frames.push(path);
            }
        }
    }
    frames.sort();
    if frames.is_empty() {
        let fallback = run_dir.join("frame.png");
        if fallback.is_file() {
            frames.push(fallback);
        }
    }
    frames
}

fn map_timeline_index(index: usize, timeline_len: usize, target_len: usize) -> usize {
    if target_len <= 1 || timeline_len <= 1 {
        return 0;
    }
    ((index * (target_len - 1) + (timeline_len - 1) / 2) / (timeline_len - 1)).min(target_len - 1)
}

/// Milliseconds per timeline step so that an episode with a video trace replays in simulated
/// real time. The timeline has one entry per curve sample or video frame, whichever is finer,
/// and spans `physics_steps` ticks of 10 ms, so its pace must not depend on the rate the trace
/// was recorded at: a 10 fps trace of 1.2 s of motion still takes 1.2 s. Without a finished
/// run to measure against, fall back to one step per recorded frame.
fn replay_step_ms(timeline_len: usize, physics_steps: Option<f64>, video_fps: u32) -> u64 {
    match physics_steps {
        Some(steps) if steps > 1.0 && timeline_len > 1 => {
            (((steps - 1.0) * 10.0) / (timeline_len - 1) as f64).round().max(1.0) as u64
        }
        _ => (1000 / u64::from(video_fps.max(1))).max(16),
    }
}

impl Panel {
    pub(crate) fn sync_evidence(
        &mut self,
        cx: &mut Cx,
        w: &Workbench,
        _robot_caps: RobotCapabilities,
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
        let show_prepare = trial && w.selected.is_none();
        self.root
            .widget(cx, ids!(prepare_evidence_bar))
            .set_visible(cx, show_prepare);
        self.root
            .widget(cx, ids!(prepare_evidence))
            .set_visible(cx, show_prepare);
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
        let dora_gate = w.evidence["kind"].as_str() == Some("dora-gate");
        let lang = dorobot_studio_core::i18n::language();
        let zh_ev = lang == dorobot_studio_core::i18n::Language::Chinese;
        let dora_verdict: Option<String> = if dora_gate {
            let passed = w.evidence["task_success"]
                .as_bool()
                .or_else(|| w.evidence["passed"].as_bool())
                .unwrap_or(false);
            let gp = w.evidence["gate"]["passed_count"].as_u64();
            let gt = w.evidence["gate"]["trials_requested"].as_u64();
            Some(match (gp, gt) {
                (Some(p), Some(n)) if n > 0 => {
                    if zh_ev {
                        if passed {
                            format!("门禁通过 · {p}/{n}")
                        } else {
                            format!("门禁未通过 · {p}/{n}")
                        }
                    } else if passed {
                        format!("Gate Passed · {p}/{n}")
                    } else {
                        format!("Gate Failed · {p}/{n}")
                    }
                }
                _ => {
                    if zh_ev {
                        if passed { "门禁通过".into() } else { "门禁未通过".into() }
                    } else if passed {
                        "Gate Passed".into()
                    } else {
                        "Gate Failed".into()
                    }
                }
            })
        } else {
            None
        };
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
        let title = if let Some(_) = room {
            Some(format!("Room comparison · layout {}", w.evidence["seed"]))
        } else if dora_gate {
            let t = w.evidence["title"]
                .as_str()
                .or_else(|| w.evidence["scenario_id"].as_str())
                .unwrap_or("Dora Skill");
            Some(if zh_ev {
                format!("Dora 门禁验收 · {t}")
            } else {
                format!("Dora Gate · {t}")
            })
        } else {
            None
        };
        self.label(
            cx,
            ids!(summary_title),
            title.as_deref().unwrap_or("Task outcome"),
        );
        let verdict_text = room.map_or_else(
            || dora_verdict.as_deref().unwrap_or(verdict),
            |r| r.outcome.as_str(),
        );
        self.label(cx, ids!(verdict), verdict_text);
        let verdict_col = if verdict_text.contains("Failed")
            || verdict_text.contains("未通过")
            || verdict_text.contains("失败")
        {
            if light > 0.5 {
                vec4(0.863, 0.149, 0.149, 1.0)
            } else {
                vec4(0.973, 0.443, 0.443, 1.0)
            }
        } else if verdict_text.contains("Passed") || verdict_text.contains("通过") {
            if light > 0.5 {
                vec4(0.082, 0.502, 0.239, 1.0)
            } else {
                vec4(0.204, 0.827, 0.600, 1.0)
            }
        } else if light > 0.5 {
            vec4(0.110, 0.118, 0.137, 1.0)
        } else {
            vec4(0.950, 0.960, 0.980, 1.0)
        };
        let mut verdict_w = self.root.widget(cx, ids!(verdict));
        script_apply_eval!(cx, verdict_w, { draw_text +: { color: #(verdict_col) } });
        let text = if dora_gate {
            let mut lines = Vec::new();
            let g = &w.evidence["gate"];
            let gp = g["passed_count"].as_u64().unwrap_or(0);
            let gt = g["trials_requested"].as_u64().unwrap_or(1).max(1);
            let rate = g["pass_rate"].as_f64().unwrap_or(0.0) * 100.0;
            let ratio = g["gate_ratio"].as_f64().unwrap_or(0.8) * 100.0;
            let perturb_cm = g["perturb_xy_m"].as_f64().unwrap_or(0.0) * 100.0;
            let agent = w.evidence["outer_agent"].as_str().unwrap_or("dora");
            let rt = w.evidence["runtime"].as_str().unwrap_or("dora-1.1.0");
            lines.push(if zh_ev {
                format!(
                    "门禁通过率：{gp}/{gt}（{rate:.0}% · 阈值 ≥ {ratio:.0}%）· 扰动 ±{perturb_cm:.1} cm · {agent} · {rt}"
                )
            } else {
                format!(
                    "Gate pass rate: {gp}/{gt} ({rate:.0}% · threshold ≥ {ratio:.0}%) · perturb ±{perturb_cm:.1} cm · {agent} · {rt}"
                )
            });
            let services: Vec<&str> = w.evidence["atomic_services"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .collect();
            let grounded = w.evidence["perception_grounded"].as_bool().unwrap_or(false);
            if !services.is_empty() {
                lines.push(if zh_ev {
                    format!(
                        "5 节点原子服务：{}{}",
                        services.join(" · "),
                        if grounded { " · 感知闭环" } else { "" }
                    )
                } else {
                    format!(
                        "Atomic Dora services: {}{}",
                        services.join(" · "),
                        if grounded { " · perception-grounded" } else { "" }
                    )
                });
            }
            let sim_s = w.evidence["sim_time_s"].as_f64().unwrap_or(0.0);
            let ticks = w.evidence["steps"].as_u64().unwrap_or(0);
            let wall_s = w.evidence["wall_time_s"].as_f64().unwrap_or(0.0);
            let tilt = w.evidence["peak_tilt_deg"].as_f64().unwrap_or(0.0);
            let contacts = w.evidence["contacts_count"].as_u64().unwrap_or(0);
            lines.push(if zh_ev {
                format!(
                    "物理指标：仿真 {sim_s:.2} s（{ticks} 步）· 耗时 {wall_s:.2} s · 峰值倾角 {tilt:.2}° · 障碍碰撞 {contacts} 次"
                )
            } else {
                format!(
                    "Physics: {sim_s:.2} s sim ({ticks} ticks) · {wall_s:.2} s wall · peak tilt {tilt:.2}° · {contacts} obstacle contact(s)"
                )
            });
            let mut failed_checks = Vec::new();
            let mut passed_checks = Vec::new();
            for chk in w.evidence["checks"].as_array().into_iter().flatten() {
                let ok = chk["passed"].as_bool().unwrap_or(false);
                let name = chk["name"].as_str().unwrap_or("check");
                let detail = chk["detail"].as_str().unwrap_or("");
                let row = if detail.is_empty() {
                    format!("{} {name}", if ok { "✓" } else { "✗" })
                } else {
                    format!("{} {name} · {detail}", if ok { "✓" } else { "✗" })
                };
                if ok {
                    passed_checks.push(row);
                } else {
                    failed_checks.push(row);
                }
            }
            lines.extend(failed_checks);
            lines.extend(passed_checks);
            lines.join("\n")
        } else if transfer {
            let mut lines = vec![];
            if w.evidence["wrist_clearance"] == true {
                lines.push("Wrist clearance".to_string());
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
            let zh_t = dorobot_studio_core::i18n::language() == dorobot_studio_core::i18n::Language::Chinese;
            if let Some(reason) = w.evidence["error"].as_str() {
                let tilt_summary = w.evidence["peak_tilt_deg"]
                    .as_f64()
                    .map(|t| {
                        if zh_t {
                            format!(" · 峰值倾角 {t:.2}°")
                        } else {
                            format!(" · peak tilt {t:.2}°")
                        }
                    })
                    .unwrap_or_default();
                let collision_summary = w.evidence["robot_furniture_contacts"]
                    .as_object()
                    .map(|c| {
                        if zh_t {
                            format!(" · 障碍碰撞 {} 次", c.len())
                        } else {
                            format!(" · {} obstacle contacts", c.len())
                        }
                    })
                    .unwrap_or_default();
                if zh_t {
                    let translated = if let Some(rest) = reason.strip_prefix("Placed ") {
                        if let Some((ratio, tail)) = rest.split_once(" cubes on target surface") {
                            let lifted = tail
                                .split('(')
                                .nth(1)
                                .and_then(|s| s.split_whitespace().next())
                                .map(|n| format!("（已抓起 {n} 个）"))
                                .unwrap_or_default();
                            format!("总览：目标表面已放稳 {ratio} 个目标物体{lifted}{tilt_summary}{collision_summary}")
                        } else {
                            format!("总览：{reason}{tilt_summary}{collision_summary}")
                        }
                    } else {
                        format!("总览：{reason}{tilt_summary}{collision_summary}")
                    };
                    lines.push(translated);
                } else {
                    lines.push(format!("Summary: {reason}{tilt_summary}{collision_summary}"));
                }
            }
            let mut failed_cube_lines = Vec::new();
            let mut passed_cube_lines = Vec::new();
            for color in w.evidence["requested"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str())
            {
                let record = &w.evidence["cubes"][color];
                let contacts = record["table_contact_tail_ticks"].as_u64().unwrap_or(0);
                let ok = record["passed"] == true;
                if zh_t {
                    let prefix = if ok { "✓" } else { "✗" };
                    let state = if ok { "已放稳" } else { "未完成" };
                    let inset = record["nearest_table_edge_m"]
                        .as_f64()
                        .map_or_else(String::new, |m| {
                            format!(" · 距边缘内侧 {:.0} mm", m * 1000.0)
                        });
                    let row = format!(
                        "{prefix} {color} · {state} · 目标表面接触 {contacts}/100 帧{inset}"
                    );
                    if ok {
                        passed_cube_lines.push(row);
                    } else {
                        failed_cube_lines.push(row);
                    }
                } else {
                    let prefix = if ok { "✓" } else { "✗" };
                    let state = if ok { "settled" } else { "incomplete" };
                    let inset = record["nearest_table_edge_m"]
                        .as_f64()
                        .map_or_else(String::new, |m| {
                            format!(" · {:.0} mm inside rim", m * 1000.0)
                        });
                    let row = format!(
                        "{prefix} {color} · {state} · {contacts}/100 target contacts{inset}"
                    );
                    if ok {
                        passed_cube_lines.push(row);
                    } else {
                        failed_cube_lines.push(row);
                    }
                }
            }
            // Show failed / incomplete targets first so root cause is immediately visible without scrolling.
            lines.extend(failed_cube_lines);
            lines.extend(passed_cube_lines);
            if zh_t {
                lines.push(format!(
                    "布局 {} · 轮地稳定支撑 {}/{} 步",
                    w.evidence["seed"],
                    w.evidence["wheel_supported_ticks"],
                    w.evidence["physics_ticks"]
                ));
            } else {
                lines.push(format!(
                    "Layout {} · wheel support {}/{} steps",
                    w.evidence["seed"],
                    w.evidence["wheel_supported_ticks"],
                    w.evidence["physics_ticks"]
                ));
            }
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
                        if zh_t {
                            lines.push(format!("轮地支撑丢失 · {phase} · 步数 {ticks}"));
                        } else {
                            lines.push(format!("Wheel support lost · {phase} · tick {ticks}"));
                        }
                    }
                }
                if gaps.len() > 2 {
                    if zh_t {
                        lines.push(format!("另有 {} 处间隔详见 result.json", gaps.len() - 2));
                    } else {
                        lines.push(format!("{} more intervals in result.json", gaps.len() - 2));
                    }
                }
            }
            let audit = &w.evidence["actuator_audit"];
            if audit.is_object() {
                if zh_t {
                    lines.push(format!(
                        "电机控制审计 {} · {} 条有效写入",
                        if audit["passed"] == true { "通过" } else { "未通过" },
                        audit["applied_rows"],
                    ));
                } else {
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
            }
            if let Some(peak_tilt) = w.evidence["peak_tilt_deg"].as_f64() {
                if zh_t {
                    let status = if peak_tilt < 5.0 { "通过" } else { "超限" };
                    lines.push(format!(
                        "底盘峰值倾角 {peak_tilt:.2}°（< 5.0° 限制 · {status}）"
                    ));
                } else {
                    let status = if peak_tilt < 5.0 { "OK" } else { "exceeded" };
                    lines.push(format!(
                        "Peak chassis tilt {peak_tilt:.2}° (< 5.0° limit · {status})"
                    ));
                }
            }
            if let Some(contacts) = w.evidence["robot_furniture_contacts"].as_object() {
                if contacts.is_empty() {
                    lines.push(if zh_t {
                        "无家具障碍碰撞（0 次）".into()
                    } else {
                        "No furniture contacts".into()
                    });
                } else {
                    for (pair, ticks) in contacts {
                        if zh_t {
                            lines.push(format!(
                                "碰撞发生于 {} · {ticks} 步",
                                pair.replace('/', " / ")
                            ));
                        } else {
                            lines.push(format!(
                                "Contact during {} · {ticks} steps",
                                pair.replace('/', " / ")
                            ));
                        }
                    }
                }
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
                .map(dorobot_studio_core::i18n::tr)
                .unwrap_or_else(|| {
                    dorobot_studio_core::i18n::tr("Run a prepared controller to record its outcome.")
                })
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
                "Compared with previous matching trial: {diff:+.6} rad. Open the run folder for controller.json, trajectory.json and gpu_frames.json."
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
        } else if dora_gate {
            if zh_ev {
                "打开运行文件夹可查看 gate_report.json、atomic_composition.json、gpu_frames.json 与 dora.log。".to_owned()
            } else {
                "Open the run folder for gate_report.json, atomic_composition.json, gpu_frames.json and dora.log.".to_owned()
            }
        } else if w.evidence["task_success"].is_boolean() {
            "Open the run folder for controller.json, trajectory.json and gpu_frames.json.".to_owned()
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
        self.label(cx, ids!(detail), room.map_or(text.as_str(), |r| r.detail.as_str()));
        let ev_replay = self.root.metal_replay_view(cx, ids!(ev_replay));
        let trace: Vec<_> = w.trace.iter().map(|&x| x as f64).collect();
        let video_disabled = w.evidence["video_trace"].as_bool() == Some(false);
        let expected_vframes = w.evidence["video_frames"]
            .as_u64()
            .or_else(|| w.evidence["gpu_frames"].as_u64())
            .unwrap_or(0) as usize;
        let current_vframes = ev_replay.frame_count().max(self.run_video_frames.len());
        let now = std::time::Instant::now();
        let need_scan = self.run_video_dir != w.selected
            || (w.busy()
                && self
                    .run_video_scan_at
                    .is_none_or(|t| now.duration_since(t).as_millis() >= 250))
            || (expected_vframes > current_vframes && !video_disabled);
        if need_scan {
            self.run_video_dir = w.selected.clone();
            self.run_video_scan_at = Some(now);
            ev_replay.clear_gpu_frames();
            self.run_video_frames.clear();
            self.run_video_shown = None;
            if let Some(dir) = w.selected.as_deref() {
                let gpu_path = dir.join("gpu_frames.json");
                let loaded = if !video_disabled && gpu_path.is_file() {
                    ev_replay.reload_gpu_frames(&gpu_path)
                } else {
                    0
                };
                if loaded == 0 {
                    // Read-only fallback for legacy pre-migration runs on disk that only have PNGs.
                    self.run_video_frames = collect_run_video_frames(dir, video_disabled);
                }
            }
            if self.run_video_frames.is_empty() {
                ev_replay.clear_legacy_rgb(cx);
            }
        }
        let has_gpu_video = ev_replay.has_gpu_frames();
        let video_len = if has_gpu_video {
            ev_replay.frame_count()
        } else {
            self.run_video_frames.len()
        };
        let has_video = video_len > 0;
        let has_trace = !trace.is_empty();
        let video_fps = if has_gpu_video && ev_replay.fps() > 0 {
            ev_replay.fps()
        } else {
            w.evidence["video_fps"]
                .as_u64()
                .map(|v| (v as u32).clamp(1, 60))
                .unwrap_or(20)
        };
        let effective_mode = if has_video && !has_trace {
            EvidenceViewMode::Video
        } else if has_video {
            self.ev_view_mode
        } else {
            EvidenceViewMode::Curve
        };
        let show_video = has_video && matches!(effective_mode, EvidenceViewMode::Both | EvidenceViewMode::Video);
        let show_curve = has_trace && (!has_video || matches!(effective_mode, EvidenceViewMode::Both | EvidenceViewMode::Curve));
        self.root.widget(cx, ids!(ev_video_box)).set_visible(cx, show_video);
        self.root.widget(cx, ids!(ev_replay)).set_visible(cx, show_video);
        self.root
            .widget(cx, ids!(ev_video_label))
            .set_visible(cx, show_video && !has_gpu_video);
        self.root
            .button(cx, ids!(ev_view_both))
            .set_text(cx, if zh_ev { "3D + 曲线" } else { "3D + Curve" });
        self.root
            .button(cx, ids!(ev_view_video))
            .set_text(cx, if zh_ev { "仅 3D 回放" } else { "3D Replay" });
        self.root
            .button(cx, ids!(ev_view_curve))
            .set_text(cx, if zh_ev { "仅曲线" } else { "Curve" });
        self.label(
            cx,
            ids!(ev_video_label),
            if zh_ev {
                "历史静态帧回放"
            } else {
                "Legacy recorded frames"
            },
        );
        self.root.widget(cx, ids!(ev_curve_box)).set_visible(cx, show_curve);
        self.root.widget(cx, ids!(trace)).set_visible(cx, has_trace);
        frame::sync_nav_button(cx, &self.root.widget(cx, ids!(ev_view_both)), effective_mode == EvidenceViewMode::Both, light);
        frame::sync_nav_button(cx, &self.root.widget(cx, ids!(ev_view_video)), effective_mode == EvidenceViewMode::Video, light);
        frame::sync_nav_button(cx, &self.root.widget(cx, ids!(ev_view_curve)), effective_mode == EvidenceViewMode::Curve, light);
        frame::set_button_enabled(cx, &self.root.widget(cx, ids!(ev_view_both)), has_video && has_trace);
        frame::set_button_enabled(cx, &self.root.widget(cx, ids!(ev_view_video)), has_video);
        frame::set_button_enabled(cx, &self.root.widget(cx, ids!(ev_view_curve)), has_trace);
        let video_status = if has_gpu_video {
            if lang == dorobot_studio_core::i18n::Language::Chinese {
                format!("Metal 3D 轨迹已录制 · {} 帧 · {} fps", video_len, video_fps)
            } else {
                format!("Metal 3D trace · {} frames · {} fps", video_len, video_fps)
            }
        } else if has_video {
            if lang == dorobot_studio_core::i18n::Language::Chinese {
                format!("视频轨迹已录制 · {} 帧 · {} fps", video_len, video_fps)
            } else {
                format!("Video trace · {} frames · {} fps", video_len, video_fps)
            }
        } else if video_disabled {
            if lang == dorobot_studio_core::i18n::Language::Chinese {
                "该任务已关闭视频轨迹录制（仅记录曲线）".into()
            } else {
                "Video trace turned off for this task (curve only)".into()
            }
        } else if lang == dorobot_studio_core::i18n::Language::Chinese {
            "暂无已录制的视频帧".into()
        } else {
            "No video frames recorded".into()
        };
        self.label(cx, ids!(ev_video_status), &video_status);
        self.label(
            cx,
            ids!(trace_label),
            if transfer {
                "Target surface contacts"
            } else if mobile {
                "RGB-estimated range · metres"
            } else {
                "Measured joint angle · radians"
            },
        );
        let (scale_left, scale_right) = if transfer && !trace.is_empty() {
            let sim_s = w.evidence["physics_ticks"].as_f64().unwrap_or_default() * 0.01;
            if zh_ev {
                (
                    format!("最终目标接触数 {:.0}", trace[trace.len() - 1]),
                    format!("已仿真 {sim_s:.1} 秒"),
                )
            } else {
                (
                    format!("Final target contacts {:.0}", trace[trace.len() - 1]),
                    format!("{sim_s:.1} s simulated"),
                )
            }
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
        let timeline_len = video_len.max(trace.len());
        let replay_key = (w.selected.clone(), timeline_len);
        if self.run_replay_key.as_ref() != Some(&replay_key) {
            self.run_replay.reset(timeline_len);
            if timeline_len > 0 {
                self.run_replay.seek_index(timeline_len - 1);
            }
            self.run_replay_key = Some(replay_key);
        } else {
            self.run_replay.set_len(timeline_len);
            let physics_steps = has_video.then(|| w.evidence["steps"].as_f64()).flatten();
            let step_ms = replay_step_ms(timeline_len, physics_steps, video_fps);
            self.run_replay.advance(now, step_ms);
        }
        let has_timeline = timeline_len > 0;
        self.root
            .widget(cx, ids!(run_scrubber))
            .set_visible(cx, has_timeline);

        let video_idx = if has_gpu_video {
            let idx = map_timeline_index(self.run_replay.index, timeline_len, ev_replay.frame_count());
            if show_video {
                ev_replay.sync_external_index(cx, idx, light);
            }
            Some(idx)
        } else if has_video {
            let idx = map_timeline_index(self.run_replay.index, timeline_len, self.run_video_frames.len());
            if show_video {
                let frame_path = &self.run_video_frames[idx];
                if self.run_video_shown.as_ref().map(|(p, i)| (p, *i)) != Some((frame_path, idx)) {
                    if let Ok((fw, fh, rgb)) = dorobot_nexus_native::load_rgb_frame(frame_path) {
                        ev_replay.set_legacy_rgb(cx, fw, fh, &rgb);
                        self.run_video_shown = Some((frame_path.clone(), idx));
                    }
                }
            }
            Some(idx)
        } else {
            None
        };
        let curve_idx = has_trace
            .then(|| map_timeline_index(self.run_replay.index, timeline_len, trace.len()));
        let clock = if has_timeline {
            let frame_prefix = video_idx
                .map(|vi| {
                    if lang == dorobot_studio_core::i18n::Language::Chinese {
                        format!("帧 {} / {}   ·   ", vi + 1, video_len)
                    } else {
                        format!("frame {} / {}   ·   ", vi + 1, video_len)
                    }
                })
                .unwrap_or_default();
            if let Some(idx) = curve_idx {
                let val = trace[idx];
                if transfer {
                    let total_s = w.evidence["physics_ticks"].as_f64().unwrap_or_default() * 0.01;
                    let t = if trace.len() > 1 {
                        total_s * idx as f64 / (trace.len() - 1) as f64
                    } else {
                        total_s
                    };
                    if zh_ev {
                        format!(
                            "{frame_prefix}{t:.2} 秒   ·   样本 {} / {}   ·   目标表面已放稳 {val:.0} 个",
                            idx + 1,
                            trace.len()
                        )
                    } else {
                        format!("{frame_prefix}{t:.2} s   ·   sample {} / {}   ·   {val:.0} on target", idx + 1, trace.len())
                    }
                } else if mobile {
                    if zh_ev {
                        format!("{frame_prefix}样本 {} / {}   ·   距离 {val:.3} m", idx + 1, trace.len())
                    } else {
                        format!("{frame_prefix}sample {} / {}   ·   range {val:.3} m", idx + 1, trace.len())
                    }
                } else if standing {
                    if zh_ev {
                        format!("{frame_prefix}样本 {} / {}   ·   肩关节 {val:+.4} rad", idx + 1, trace.len())
                    } else {
                        format!("{frame_prefix}sample {} / {}   ·   shoulder {val:+.4} rad", idx + 1, trace.len())
                    }
                } else if lang == dorobot_studio_core::i18n::Language::Chinese {
                    format!("{frame_prefix}样本 {} / {}   ·   {val:+.5} rad", idx + 1, trace.len())
                } else {
                    format!("{frame_prefix}sample {} / {}   ·   {val:+.5} rad", idx + 1, trace.len())
                }
            } else {
                frame_prefix.trim_end_matches("   ·   ").to_owned()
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
        spark.set_cursor(cx, curve_idx);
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
        for id in [ids!(previous) as &[LiveId], ids!(next), ids!(folder)] {
            frame::sync_icon_button(cx, &self.root.widget(cx, id), light);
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
            "Onboard policy observations",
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
                        let width = row["width"].as_u64().unwrap_or(1440) as usize;
                        let height = row["height"].as_u64().unwrap_or(360) as usize;
                        if width.checked_mul(height).and_then(|n| n.checked_mul(3))
                            == Some(rgb.len())
                        {
                            player.set_frame(cx, width, height, &rgb);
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
        let robot_lbl = result["robot"].as_str().unwrap_or("");
        self.label(
            cx,
            ids!(context_label),
            if !robot_lbl.is_empty() {
                "Nexus simulation   /   Batch evaluation"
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
                        "{} of {} passed · {} verified traces\n{} measured guard bypasses{}",
                        result["successes"],
                        result["cases"],
                        result["verified"],
                        result["verified_guard_bypasses"],
                        result["requirement"]
                            .as_u64()
                            .map(|n| format!(" · {n} required"))
                            .unwrap_or_default()
                    )
                } else {
                    format!(
                        "{} of {} passed · 95% Wilson interval {:.1}–{:.1}%\n{} verified trials · {} measured guard bypasses{}",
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
                format!(
                    "Failure {} of {count} · case {}{}\n{reasons}",
                    w.failure_index + 1,
                    row["index"],
                    row["seed"]
                        .as_u64()
                        .map(|s| format!(" · seed {s}"))
                        .unwrap_or_default()
                )
            })
            .unwrap_or_default();
        self.label(cx, ids!(failure_detail), &failure);
    }
}

#[cfg(test)]
mod tests {
    use super::replay_step_ms;

    #[test]
    fn a_video_trace_replays_in_simulated_time_at_any_recorded_rate() {
        // 121 physics steps of 10 ms: 1.2 s from the first sample to the last.
        let total = |timeline_len: usize, fps: u32| {
            replay_step_ms(timeline_len, Some(121.0), fps) * (timeline_len as u64 - 1)
        };
        assert_eq!(total(25, 5), 1200); // 7 frames, timeline follows the 25 curve samples
        assert_eq!(total(25, 10), 1200); // 13 frames
        assert_eq!(total(25, 20), 1200); // 25 frames
        assert_eq!(total(41, 30), 1200); // 41 frames
        assert_eq!(total(121, 60), 1200); // a frame per step: 10 ms, below one display frame
    }

    #[test]
    fn without_a_finished_run_the_pace_follows_the_recorded_rate() {
        assert_eq!(replay_step_ms(14, None, 20), 50);
        assert_eq!(replay_step_ms(14, None, 10), 100);
        assert_eq!(replay_step_ms(14, None, 60), 16);
        assert_eq!(replay_step_ms(1, Some(121.0), 20), 50);
    }
}
