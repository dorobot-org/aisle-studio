//! Run tab (local simulation, remote worker fleet, and Experiments mode) synchronization.
use super::*;

impl Panel {
    pub(crate) fn fleet(&mut self, cx: &mut Cx, w: &Workbench) {
        let caps = &w.fleet["capabilities"];
        let jobs = w.fleet["jobs"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let selected = &w.fleet["selected"];
        let observed = &w.worker_observation["job"];
        let job = if observed["id"].is_string() && observed["id"] == selected["id"] {
            observed
        } else {
            selected
        };
        let state = job["state"].as_str().unwrap_or("");
        let active = ["reserved", "running", "stopping"].contains(&state);
        let stream = selected["mode"] == "stream";
        let cap = if let Some(host) = caps["host"].as_str() {
            format!(
                "{} · {} · {}\n{} of {} slots occupied at refresh",
                w.fleet["node"].as_str().unwrap_or("local"),
                host,
                caps["backend"].as_str().unwrap_or("Nexus"),
                caps["active"].as_array().map_or(0, Vec::len),
                caps["slots"]
            )
        } else {
            "Connect to see available simulation slots.".into()
        };
        self.label(cx, ids!(capacity), &cap);
        let pos = jobs.iter().position(|j| j == &selected["id"]);
        let info = if let Some(i) = pos {
            let outcome = match job["result"]["task_success"].as_bool() {
                Some(true) => " · passed",
                Some(false) => " · failed",
                None => "",
            };
            let ticks = job["result"]["physics_ticks"]
                .as_u64()
                .or_else(|| job["result"]["steps"].as_u64())
                .or_else(|| job["progress"]["step"].as_u64())
                .unwrap_or(0);
            let mode = if stream {
                "foreground".to_owned()
            } else {
                let period = selected["observation_period_s"].as_f64().unwrap_or(1.0);
                let clock = if selected["observation_clock"] == "wall" {
                    "wall"
                } else {
                    "sim"
                };
                format!("background\nRGB every {period} s ({clock} time)")
            };
            format!(
                "{} of {} · {} · {}\n{} · {} physics steps{}",
                i + 1,
                jobs.len(),
                selected["robot"].as_str().unwrap_or("Robot"),
                mode,
                state,
                ticks,
                outcome
            )
        } else {
            "No jobs submitted to this worker.".into()
        };
        self.label(cx, ids!(job_detail), &info);
        self.root.button(cx, ids!(clock)).set_text(
            cx,
            if w.observation_clock.name() == "wall" {
                "Wall time"
            } else {
                "Sim time"
            },
        );
        self.root
            .button(cx, ids!(period))
            .set_text(cx, &format!("RGB / {} s", w.background_period_s));
        let frame = if stream {
            &w.worker_observation["frame"]
        } else {
            &w.fleet["sample"]
        };
        let directory = if stream {
            &w.worker_preview
        } else {
            &w.worker_sample
        };
        self.show_camera(cx, directory.as_ref(), true);
        self.camera_title(
            cx,
            if stream {
                "Foreground worker camera"
            } else if frame.is_object() {
                "Background RGB snapshot"
            } else {
                "Connect to a worker to stream live video or run a background job"
            },
            stream && active,
        );
        self.root
            .widget(cx, ids!(sample_job))
            .set_visible(cx, selected["mode"] == "observations");
        let compatible = w.prepared.is_some()
            && caps["robots"][w.robot.name()].is_string()
            && caps["robots"][w.robot.name()] == w.plan["model_hash"];
        for (button, enabled) in [
            (ids!(connect) as &[LiveId], true),
            (ids!(refresh), caps.is_object()),
            (ids!(clock), true),
            (ids!(period), true),
            (
                ids!(sample_job),
                selected["mode"] == "observations" && !state.is_empty(),
            ),
            (ids!(queue_stream), compatible),
            (ids!(queue_background), compatible),
            (ids!(older_job), pos.is_some_and(|i| i > 0)),
            (ids!(newer_job), pos.is_some_and(|i| i + 1 < jobs.len())),
            (ids!(cancel_job), active),
            (
                ids!(fetch_job),
                matches!(state, "completed" | "failed" | "cancelled"),
            ),
        ] {
            frame::set_button_enabled(cx, &self.root.widget(cx, button), enabled && !w.busy());
        }
    }

    pub(crate) fn run(&mut self, cx: &mut Cx, w: &Workbench) {
        if let Some(sub) = dorobot_studio_core::studio_state::take_pending_run_sub_mode() {
            match sub.as_str() {
                "dora" | "dora_factory" | "dora_mode" | "skill_factory" | "auto_rsi" => {
                    self.dora_factory_open = true;
                    self.experiment_open = false;
                }
                "batch" | "experiment" | "experiments" | "experiment_mode" => {
                    self.experiment_open = true;
                    self.dora_factory_open = false;
                }
                "live" | "sim" | "simulation" | "local" | "local_run" => {
                    self.experiment_open = false;
                    self.dora_factory_open = false;
                }
                _ => {}
            }
        }
        let normal = !self.experiment_open && !self.dora_factory_open;
        self.root.widget(cx, ids!(normal_run)).set_visible(cx, normal);
        self.root.widget(cx, ids!(experiment_pane)).set_visible(cx, self.experiment_open);
        self.root.widget(cx, ids!(dora_factory_pane)).set_visible(cx, self.dora_factory_open);
        let zh_nav = dorobot_studio_core::i18n::language() == dorobot_studio_core::i18n::Language::Chinese;
        self.root
            .button(cx, ids!(local_run))
            .set_text(cx, if zh_nav { "实时仿真" } else { "Simulation" });
        self.root
            .button(cx, ids!(experiment_mode))
            .set_text(cx, if zh_nav { "批量实验" } else { "Experiments" });
        self.root
            .button(cx, ids!(dora_mode))
            .set_text(cx, if zh_nav { "自动学习与验收" } else { "Learn & Verify" });
        for (id, selected) in [
            (ids!(local_run) as &[LiveId], normal),
            (ids!(experiment_mode), self.experiment_open),
            (ids!(dora_mode), self.dora_factory_open),
        ] {
            frame::sync_nav_button(cx, &self.root.widget(cx, id), selected, frame::light_mode());
        }
        self.root.widget(cx, ids!(workers)).set_visible(cx, normal);
        self.root
            .widget(cx, ids!(dora_open_evidence))
            .set_visible(cx, self.dora_factory_open);
        self.root.button(cx, ids!(dora_open_evidence)).set_text(
            cx,
            if zh_nav { "查看证据 →" } else { "Open Evidence →" },
        );
        self.root.button(cx, ids!(workers)).set_text(
            cx,
            if w.workers_open {
                if zh_nav { "返回本地仿真" } else { "Local simulation" }
            } else if zh_nav {
                "远程计算节点"
            } else {
                "Remote worker"
            },
        );
        frame::set_button_enabled(cx, &self.root.widget(cx, ids!(workers)), !w.busy());
        frame::set_button_enabled(cx, &self.root.widget(cx, ids!(local_run)), true);
        self.label(
            cx,
            ids!(run_heading),
            if self.dora_factory_open {
                if zh_nav { "自动学习与验收" } else { "Learn & Verify" }
            } else if self.experiment_open {
                if zh_nav { "批量实验" } else { "Repeat experiment" }
            } else if w.workers_open {
                if zh_nav { "远程计算节点" } else { "Remote worker" }
            } else if zh_nav {
                "实时仿真"
            } else {
                "Live simulation"
            },
        );
        if self.dora_factory_open {
            self.label(
                cx,
                ids!(context_label),
                if zh_nav {
                    "自动学习 · 多轮扰动验收"
                } else {
                    "Learn & Verify · Multi-trial validation"
                },
            );
            self.root.dora_factory_pane(cx, ids!(dora_factory_pane)).update(cx);
            return;
        }
        if self.experiment_open {
            self.label(cx, ids!(context_label), "AISLE · Nexus   /   Experiments");
            self.root.experiment_pane(cx, ids!(experiment_pane)).update(cx, w);
            return;
        }
        if w.workers_open && !self.workers_loaded {
            self.workers_loaded = true;
            self.worker_aliases = registered_worker_aliases().unwrap_or_else(|_| vec!["local".into()]);
            let drop = self.root.drop_down(cx, ids!(worker_choice));
            let active_node = w.fleet["node"].as_str().unwrap_or("local");
            let selected = self
                .worker_aliases
                .iter()
                .position(|a| a == active_node)
                .unwrap_or(0);
            drop.set_labels(cx, self.worker_aliases.clone());
            drop.set_selected_item(cx, selected);
            drop.set_disabled(cx, self.worker_aliases.len() <= 1);
        }

        // Keep the live Metal 3D arena bridge enabled when viewing local Run so ARP chat control
        // and Dora Skill Factory runs animate directly in the main Run 3D viewport!
        self.arena_bridge.set_enabled(
            normal
                && !w.workers_open
                && !w.running_local_trial()
                && w.live_view.mode() != LiveViewMode::Off,
        );
        let arena_live_frame = (!w.workers_open && !w.running_local_trial())
            .then(|| self.arena_bridge.latest_frame().map(|(f, _)| f))
            .flatten();

        let needs_controller = !w.workers_open
            && w.prepared.is_none()
            && !w.busy()
            && w.progress.is_null()
            && arena_live_frame.is_none();
        self.root
            .widget(cx, ids!(fleet_controls))
            .set_visible(cx, w.workers_open);
        self.root
            .widget(cx, ids!(inspector))
            .set_visible(cx, !needs_controller && !w.workers_open);
        for id in [
            ids!(live_mode_choice) as &[LiveId],
            ids!(live_window_choice),
        ] {
            self.root.widget(cx, id).set_visible(cx, !w.workers_open);
        }
        if w.workers_open {
            self.root.widget(cx, ids!(sneak_btn)).set_visible(cx, false);
            self.root.widget(cx, ids!(live_off_hint)).set_visible(cx, false);
            self.root.widget(cx, ids!(live_gpu)).set_visible(cx, false);
            self.root.widget(cx, ids!(camera)).set_visible(cx, true);
        }
        self.root.widget(cx, ids!(row)).set_visible(cx, !needs_controller);
        self.root.widget(cx, ids!(empty_run)).set_visible(cx, needs_controller);
        self.root
            .widget(cx, ids!(sim_control_bar))
            .set_visible(cx, !needs_controller && !w.workers_open);
        self.root
            .widget(cx, ids!(readiness))
            .set_visible(cx, !needs_controller && !w.workers_open && !w.running_local_trial());
        if w.workers_open {
            self.fleet(cx, w);
            return;
        }
        let standing = w.progress["kind"] == "standing-inspection";
        let transfer = w.progress["kind"] == "table-transfer";
        let mobile = transfer || w.progress["kind"] == "visual-approach";

        let lang = dorobot_studio_core::i18n::language();
        let zh = lang == dorobot_studio_core::i18n::Language::Chinese;
        let lang_rev = dorobot_studio_core::i18n::language_revision();
        if self.live_labels_lang_rev != lang_rev {
            self.live_labels_lang_rev = lang_rev;
            let mode_labels = if zh {
                vec!["实时视图".into(), "抽帧偷看".into(), "无头 (关闭)".into()]
            } else {
                vec![
                    "Live view".into(),
                    "Sneak view".into(),
                    "Headless (Off)".into(),
                ]
            };
            let win_labels = if zh {
                vec![
                    "操作员 3/4".into(),
                    "俯视图".into(),
                    "侧视图".into(),
                    "头部相机".into(),
                ]
            } else {
                vec![
                    "Operator 3/4".into(),
                    "Top-down".into(),
                    "Side profile".into(),
                    "Robot head".into(),
                ]
            };
            self.root
                .drop_down(cx, ids!(live_mode_choice))
                .set_labels(cx, mode_labels);
            self.root
                .drop_down(cx, ids!(live_window_choice))
                .set_labels(cx, win_labels);
        }

        let lv = &w.live_view;
        let mode = lv.mode();
        let win = lv.window();
        let basis = lv.cadence_basis();
        let mode_idx = match mode {
            LiveViewMode::Live => 0,
            LiveViewMode::Sneak => 1,
            LiveViewMode::Off => 2,
        };
        let win_idx = win as usize;
        let mode_dd = self.root.drop_down(cx, ids!(live_mode_choice));
        if mode_dd.selected_item() != mode_idx {
            mode_dd.set_selected_item(cx, mode_idx);
        }
        let win_dd = self.root.drop_down(cx, ids!(live_window_choice));
        if win_dd.selected_item() != win_idx {
            win_dd.set_selected_item(cx, win_idx);
        }
        win_dd.set_disabled(cx, mode == LiveViewMode::Off);
        self.root
            .widget(cx, ids!(sneak_btn))
            .set_visible(cx, mode == LiveViewMode::Sneak);
        self.root
            .button(cx, ids!(sneak_btn))
            .set_text(cx, if zh { "偷看一帧" } else { "Sneak peek" });
        self.root
            .button(cx, ids!(sneak_btn))
            .set_enabled(cx, mode == LiveViewMode::Sneak);

        // Cadence controls: choose between wall-clock FPS vs simulation physics-step stride.
        let basis_btn = self.root.button(cx, ids!(live_cadence_basis));
        basis_btn.set_text(
            cx,
            match (zh, basis) {
                (true, LiveCadenceBasis::Fps) => "按帧率 (FPS)",
                (true, LiveCadenceBasis::SimSteps) => "按仿真步长",
                (false, LiveCadenceBasis::Fps) => "By FPS",
                (false, LiveCadenceBasis::SimSteps) => "By sim steps",
            },
        );
        frame::set_button_enabled(
            cx,
            &self.root.widget(cx, ids!(live_cadence_basis)),
            mode == LiveViewMode::Live,
        );
        let rate_text = match basis {
            LiveCadenceBasis::Fps => format!("{} fps", lv.target_fps()),
            LiveCadenceBasis::SimSteps => {
                let s = lv.sim_step_stride();
                if zh {
                    format!("每 {s} 步")
                } else if s == 1 {
                    "Every step".into()
                } else {
                    format!("Every {s} steps")
                }
            }
        };
        self.root
            .button(cx, ids!(live_cadence_rate))
            .set_text(cx, &rate_text);
        frame::set_button_enabled(
            cx,
            &self.root.widget(cx, ids!(live_cadence_rate)),
            mode == LiveViewMode::Live,
        );

        // Per-task Evidence video trace toggle & FPS right on the Run inspector too.
        self.root.button(cx, ids!(run_record_video)).set_text(
            cx,
            match (zh, w.record_video) {
                (true, true) => "视频轨迹 · 开启",
                (true, false) => "视频轨迹 · 关闭",
                (false, true) => "Video trace · On",
                (false, false) => "Video trace · Off",
            },
        );
        frame::sync_nav_button(
            cx,
            &self.root.widget(cx, ids!(run_record_video)),
            w.record_video,
            frame::light_mode(),
        );
        frame::set_button_enabled(
            cx,
            &self.root.widget(cx, ids!(run_record_video)),
            !w.busy(),
        );
        self.root
            .button(cx, ids!(run_record_fps))
            .set_text(cx, &format!("{} fps", w.record_video_fps));
        frame::set_button_enabled(
            cx,
            &self.root.widget(cx, ids!(run_record_fps)),
            w.record_video && !w.busy(),
        );

        let is_paused = w.is_run_paused();
        let camera_title_text = if mobile && w.progress["live_window"].is_null() {
            "Onboard head camera · RGB".to_owned()
        } else {
            let win_name = match (zh, win) {
                (true, SimViewWindow::Operator) => "操作员 3/4 视角",
                (true, SimViewWindow::TopDown) => "俯视平面视角",
                (true, SimViewWindow::SideProfile) => "侧面轮廓视角",
                (true, SimViewWindow::RobotHead) => "机器人头部相机",
                (false, _) => win.label(),
            };
            match mode {
                LiveViewMode::Off => {
                    if zh {
                        "无头仿真（实时画面已关闭）".into()
                    } else {
                        "Headless simulation (live view off)".into()
                    }
                }
                LiveViewMode::Sneak => {
                    if zh {
                        format!("抽帧偷看 · {win_name}")
                    } else {
                        format!("Sneak view · {win_name}")
                    }
                }
                LiveViewMode::Live => {
                    if zh {
                        format!("实时窗口 · {win_name} · {rate_text}")
                    } else {
                        format!("Live window · {win_name} · {rate_text}")
                    }
                }
            }
        };
        let camera_title_text = if is_paused {
            if zh {
                format!("已暂停 · {camera_title_text}")
            } else {
                format!("Paused · {camera_title_text}")
            }
        } else {
            camera_title_text
        };

        let mut using_arena_live = false;
        if mode == LiveViewMode::Off {
            if self.frame.is_some() {
                self.root.video_player(cx, ids!(camera)).clear(cx);
                self.frame = None;
            }
            self.root.widget(cx, ids!(live_gpu)).set_visible(cx, false);
            self.root.widget(cx, ids!(camera)).set_visible(cx, false);
            self.root.widget(cx, ids!(live_off_hint)).set_visible(cx, true);
            self.label(
                cx,
                ids!(live_off_hint),
                if zh {
                    "实时视图已关闭 — 物理引擎以最高速度无头运行。可随时在上方切换到“实时视图”或“抽帧偷看”并选择仿真窗口。"
                } else {
                    "Live view is off — physics runs headless at maximum speed. Switch to Live view or Sneak view above to inspect any simulation window."
                },
            );
            self.camera_title(cx, &camera_title_text, false);
        } else {
            self.root.widget(cx, ids!(camera)).set_visible(cx, false);
            self.root.widget(cx, ids!(live_gpu)).set_visible(cx, true);
            let (has_preview, arena_active) = self.sync_live_gpu(cx, w, win);
            using_arena_live = arena_active;
            let show_sneak_hint = mode == LiveViewMode::Sneak && !has_preview;
            self.root
                .widget(cx, ids!(live_off_hint))
                .set_visible(cx, show_sneak_hint);
            if show_sneak_hint {
                self.label(
                    cx,
                    ids!(live_off_hint),
                    if zh {
                        "抽帧偷看模式 — 仿真全速运行；点击上方“偷看一帧”按需截取当前仿真窗口画面。"
                    } else {
                        "Sneak view — simulation runs unpaced; click Sneak peek anytime to sample a live frame from the chosen window."
                    },
                );
            }
            let streaming =
                (w.running_local_trial() && !is_paused && mode == LiveViewMode::Live) || arena_active;
            let light = frame::light_mode();
            let label_col = if arena_active || streaming {
                if light > 0.5 {
                    vec4(0.082, 0.502, 0.239, 1.0)
                } else {
                    vec4(0.204, 0.827, 0.600, 1.0)
                }
            } else if light > 0.5 {
                vec4(0.431, 0.455, 0.502, 1.0)
            } else {
                vec4(0.659, 0.698, 0.757, 1.0)
            };
            let mut cam_lbl_w = self.root.widget(cx, ids!(camera_label));
            script_apply_eval!(cx, cam_lbl_w, { draw_text +: { color: #(label_col) } });
            if arena_active {
                let cadence = self.live_gpu_state.cadence_label();
                let fps_part = if cadence.contains("FPS") {
                    format!(" · {cadence}")
                } else {
                    String::new()
                };
                let title = if zh {
                    format!("● 实时联动 · Metal 3D 考场（ARP / Dora 同步）{fps_part} · 可拖拽旋转/缩放")
                } else {
                    format!("● Live Metal 3D Arena (ARP / Dora synced){fps_part} · drag to orbit")
                };
                self.label(cx, ids!(camera_label), &title);
            } else if streaming {
                let cadence = self.live_gpu_state.cadence_label();
                let hint = if zh { "可拖拽旋转/缩放" } else { "drag to orbit" };
                self.label(
                    cx,
                    ids!(camera_label),
                    &format!("{camera_title_text} · {cadence} · {hint}"),
                );
            } else {
                let hint = if zh { "可拖拽旋转/缩放" } else { "drag to orbit" };
                self.label(cx, ids!(camera_label), &format!("{camera_title_text} · {hint}"));
            }
        }
        self.label(
            cx,
            ids!(measure_label),
            if using_arena_live && !w.running_local_trial() && (transfer || mobile) {
                if zh {
                    "上次离线仿真遥测（上方视口已同步实时 ARP / Dora 考场）"
                } else {
                    "Last local run telemetry (viewport synced to live ARP / Dora arena)"
                }
            } else if transfer || mobile || using_arena_live {
                if zh { "任务遥测" } else { "Task telemetry" }
            } else if standing {
                if zh { "平衡与关节遥测" } else { "Balance & joint telemetry" }
            } else if zh {
                "关节响应遥测"
            } else {
                "Measured joint response"
            },
        );
        let text = if transfer {
            let lang = dorobot_studio_core::i18n::language();
            let zh = lang == dorobot_studio_core::i18n::Language::Chinese;
            let step = w.progress["step"].as_u64().unwrap_or(1);
            let sim_s = step.saturating_sub(1) as f64 * 0.01;
            let raw_state = w.progress["state"].as_str().unwrap_or("Starting");
            let state = if is_paused {
                if zh { "已暂停" } else { "Paused" }
            } else if zh {
                match raw_state {
                    "COMPLETE" | "Complete" | "complete" => "已完成",
                    "Starting" => "启动中",
                    "FAILED" | "Failed" => "未通过",
                    other => other,
                }
            } else {
                raw_state
            };
            let target = w.progress["color"].as_str().unwrap_or("Target");
            let picked = w.progress["cubes_picked"].as_u64();
            let placed = w.progress["cubes_placed"].as_u64();
            let total = w.progress["cubes_total"].as_u64();
            if let (Some(picked), Some(placed), Some(total)) = (picked, placed, total) {
                let backend = match w.progress["backend"].as_str() {
                    Some("metal") => "Nexus3D · Apple Metal",
                    Some("cpu") => "Nexus3D · CPU",
                    _ => "Nexus3D Native",
                };
                let contacts = w.progress["env_contacts"].as_u64().unwrap_or(0);
                let tilt_suffix = w.progress["peak_tilt_deg"]
                    .as_f64()
                    .map(|t| {
                        if zh {
                            format!(" · 峰值倾角 {t:.2}°")
                        } else {
                            format!(" · Peak tilt {t:.2}°")
                        }
                    })
                    .unwrap_or_default();
                if zh {
                    format!(
                        "{state} · 目标 {target} · 引擎：{backend}\n已抓起：{picked}/{total} · 已放稳：{placed}/{total} · 仿真时间：{sim_s:.1} s · 障碍碰撞：{contacts}{tilt_suffix}"
                    )
                } else {
                    format!(
                        "{state} · {target} · Engine: {backend}\nLifted: {picked}/{total} · Placed: {placed}/{total} · Simulated: {sim_s:.1} s · Obstacle contacts: {contacts}{tilt_suffix}"
                    )
                }
            } else {
                format!("{target} · {state} · {sim_s:.1} s simulated")
            }
        } else if mobile {
            let distance = w.progress["distance_m"]
                .as_f64()
                .map(|v| format!("{v:.3} m"))
                .unwrap_or_else(|| "Target out of view".into());
            format!(
                "{} · {}\nRGB distance {} · Requested {:.2} m",
                w.progress["color"].as_str().unwrap_or("Target"),
                w.progress["state"].as_str().unwrap_or(""),
                distance,
                w.progress["standoff_m"].as_f64().unwrap_or_default()
            )
        } else if standing {
            format!(
                "Shoulder {:+.4} rad · pelvis tilt {:.1}°\n{} · {:.1} s simulated",
                w.progress["measured_rad"].as_f64().unwrap_or_default(),
                w.progress["tilt_deg"].as_f64().unwrap_or_default(),
                if w.progress["both_feet"] == true {
                    "Both feet loaded"
                } else {
                    "Checking foot contact"
                },
                w.progress["step"].as_f64().unwrap_or_default() * 0.005
            )
        } else if let Some(angle) = w.progress["measured_rad"].as_f64() {
            let lang = dorobot_studio_core::i18n::language();
            let step = w.progress["step"].as_u64().unwrap_or(0);
            let total_steps = w.evidence["steps"].as_u64().unwrap_or(121);
            let target = w.progress["target_rad"]
                .as_f64()
                .or_else(|| w.evidence["requested_delta"].as_f64())
                .or_else(|| w.plan["delta_rad"].as_f64())
                .unwrap_or(0.1);
            let err = angle - target;
            let joint = w.evidence["joint"]
                .as_str()
                .or_else(|| w.plan["joint"].as_str())
                .unwrap_or("left_j2_pitch");
            let backend = match w.evidence["backend"].as_str() {
                Some("metal") => "Nexus3D · Apple Metal",
                Some("cpu") => "Nexus3D · CPU",
                _ => "Nexus3D Native",
            };
            let status_line = match w.evidence["task_success"].as_bool() {
                Some(true) if !w.busy() => dorobot_studio_core::i18n::text(lang, "✓ Passed · within joint limits"),
                Some(false) if !w.busy() => dorobot_studio_core::i18n::text(lang, "✕ Failed · review in Evidence"),
                _ if is_paused => dorobot_studio_core::i18n::text(lang, "Paused"),
                _ => dorobot_studio_core::i18n::text(lang, "● Running live dynamics…"),
            };
            let env_n = w.evidence["environment_objects"]
                .as_array()
                .map(|a| a.len() as u64)
                .or_else(|| w.progress["env_objects"].as_u64())
                .unwrap_or(0);
            let gravity_z = w.evidence["gravity_z"].as_f64().unwrap_or(0.0);
            let contacts_n = w.evidence["environment_contacts"]
                .as_object()
                .map(|m| m.len() as u64)
                .or_else(|| w.progress["env_contacts"].as_u64())
                .unwrap_or(0);
            let env_line = if env_n > 0 || gravity_z.abs() > 0.05 {
                if lang == dorobot_studio_core::i18n::Language::Chinese {
                    format!(" · 环境：{env_n} 物体 · g={gravity_z:.2} · 碰撞 {contacts_n}")
                } else {
                    format!(" · Env: {env_n} object(s) · g={gravity_z:.2} · contacts {contacts_n}")
                }
            } else {
                String::new()
            };
            if lang == dorobot_studio_core::i18n::Language::Chinese {
                format!(
                    "{status_line} · 引擎：{backend} · 关节：{joint} · 步数：{step}/{total_steps}\n目标：{target:+.4} rad · 实测：{angle:+.5} rad · 误差：{err:+.5} rad{env_line}"
                )
            } else {
                format!(
                    "{status_line} · Engine: {backend} · Joint: {joint} · Steps: {step}/{total_steps}\nTarget: {target:+.4} rad · Measured: {angle:+.5} rad · Error: {err:+.5} rad{env_line}"
                )
            }
        } else if w.plan["kind"] == "table-transfer" {
            let lang = dorobot_studio_core::i18n::language();
            let objs: Vec<&str> = w.plan["target_objects"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_default();
            let surfs: Vec<&str> = w.plan["target_surfaces"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_default();
            let objs_s = if objs.is_empty() {
                "Auto-detected floor cubes".to_owned()
            } else {
                objs.join(", ")
            };
            let surf_s = if surfs.is_empty() {
                "Target table".to_owned()
            } else {
                surfs.join(", ")
            };
            if lang == dorobot_studio_core::i18n::Language::Chinese {
                format!(
                    "就绪 · Nexus3D 纯 Rust 浮点基座抓取放桌 · 放置桌面：{surf_s}\n抓取目标：{objs_s} · 点击“开始运行”执行物理底盘导航 + 机械臂抓取仿真。"
                )
            } else {
                format!(
                    "Ready · Nexus3D Native Pick & Place · Surface: {surf_s}\nTargets: {objs_s} · Click Start run to execute full-body navigation and grasp physics."
                )
            }
        } else if using_arena_live {
            if let Some(af) = arena_live_frame.as_ref() {
                let q = af.base_quat;
                let yaw_deg = (2.0 * (q[3] * q[2] + q[0] * q[1]))
                    .atan2(1.0 - 2.0 * (q[1] * q[1] + q[2] * q[2]))
                    .to_degrees();
                let hud = af.hud_note.as_deref().unwrap_or("ARP / Dora Live Arena");
                let sim_s = af.step as f64 * 0.01;
                if zh {
                    format!(
                        "实时联动 · {hud} · 步数 {} ({sim_s:.1}s) · 物体 {}\n底盘位姿 ({:+.2}, {:+.2}) m · 航向 {yaw_deg:+.1}° · 聊天窗口 ARP 与 Dora 技能工厂共享此 3D 世界",
                        af.step,
                        af.env.objects.len(),
                        af.base_pos[0],
                        af.base_pos[1],
                    )
                } else {
                    format!(
                        "Live Arena · {hud} · step {} ({sim_s:.1}s) · {} objects\nBase ({:+.2}, {:+.2}) m · yaw {yaw_deg:+.1}° · shared across Agent ARP chat & Dora Skill Factory",
                        af.step,
                        af.env.objects.len(),
                        af.base_pos[0],
                        af.base_pos[1],
                    )
                }
            } else {
                String::new()
            }
        } else {
            let lang = dorobot_studio_core::i18n::language();
            let joint = w.plan["joint"].as_str().unwrap_or("left_j2_pitch");
            let target = w.plan["delta_rad"].as_f64().unwrap_or(0.1);
            if lang == dorobot_studio_core::i18n::Language::Chinese {
                format!("就绪 · Nexus3D 原生仿真 · 关节：{joint} · 目标角度：{target:+.3} rad\n点击“开始运行”执行闭环物理仿真。")
            } else {
                format!("Ready · Nexus3D Native · Joint: {joint} · Target: {target:+.3} rad\nClick Start run to execute closed-loop physics.")
            }
        };
        self.label(cx, ids!(detail), &text);
        let has_result = !w.busy() && w.evidence["task_success"].is_boolean();
        let can_start = !w.busy() && w.prepared.is_some();
        let can_pause = w.can_pause_run();
        let can_restart = w.prepared.is_some() && (w.running_local_trial() || has_result);
        let can_stop = w.busy();
        let light = frame::light_mode();

        let (chip_tone, chip_text): (f64, &str) = if is_paused {
            (3.0, if zh { "已暂停" } else { "Paused" })
        } else if w.running_local_trial() {
            (2.0, if zh { "● 运行中" } else { "● Running" })
        } else if using_arena_live && w.prepared.is_none() {
            (1.0, if zh { "● ARP / Dora 实时联动" } else { "● Live ARP / Dora" })
        } else if w.busy() {
            (2.0, if zh { "执行中" } else { "Busy" })
        } else if has_result && w.evidence["task_success"] == true {
            (1.0, if zh { "✓ 已通过" } else { "✓ Passed" })
        } else if has_result {
            (3.0, if zh { "✕ 未通过" } else { "✕ Failed" })
        } else {
            (1.0, if zh { "就绪" } else { "Ready" })
        };
        let show_local_btns = w.prepared.is_some() || w.busy() || has_result;
        for id in [
            ids!(start_run) as &[LiveId],
            ids!(pause_run),
            ids!(restart_run),
            ids!(stop_run),
        ] {
            self.root.widget(cx, id).set_visible(cx, show_local_btns);
        }
        let mut chip = self.root.widget(cx, ids!(sim_state_chip));
        script_apply_eval!(cx, chip, { draw_bg +: { light: #(light), tone: #(chip_tone) } });
        let mut chip_lbl = self.root.widget(cx, ids!(sim_state_chip.chip_text));
        script_apply_eval!(cx, chip_lbl, { draw_text +: { light: #(light), tone: #(chip_tone) } });
        self.root
            .label(cx, ids!(sim_state_chip.chip_text))
            .set_text(cx, chip_text);

        let promote_start: f64 = if can_start && !has_result { 1.0 } else { 0.0 };
        let start_icon_col = if promote_start > 0.5 {
            vec4(1.0, 1.0, 1.0, 1.0)
        } else if light > 0.5 {
            vec4(0.137, 0.161, 0.200, 1.0)
        } else {
            vec4(0.898, 0.906, 0.925, 1.0)
        };
        let mut start_w = self.root.widget(cx, ids!(start_run));
        script_apply_eval!(cx, start_w, {
            draw_bg +: { light: #(light), promote: #(promote_start) }
            draw_icon +: { color: #(start_icon_col) }
        });
        frame::set_button_enabled(cx, &self.root.widget(cx, ids!(start_run)), can_start);

        frame::sync_icon_button(cx, &self.root.widget(cx, ids!(pause_run)), light);
        frame::sync_nav_button(cx, &self.root.widget(cx, ids!(pause_run)), is_paused, light);
        frame::set_button_enabled(cx, &self.root.widget(cx, ids!(pause_run)), can_pause);

        frame::sync_icon_button(cx, &self.root.widget(cx, ids!(restart_run)), light);
        frame::set_button_enabled(cx, &self.root.widget(cx, ids!(restart_run)), can_restart);

        frame::set_button_enabled(cx, &self.root.widget(cx, ids!(stop_run)), can_stop);

        self.root
            .widget(cx, ids!(open_evidence))
            .set_visible(cx, has_result);
        frame::set_button_enabled(cx, &self.root.widget(cx, ids!(open_evidence)), has_result);
    }
}
