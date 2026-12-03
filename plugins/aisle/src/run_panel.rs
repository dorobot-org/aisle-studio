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
        self.root.widget(cx, ids!(normal_run)).set_visible(cx, !self.experiment_open);
        self.root.widget(cx, ids!(experiment_pane)).set_visible(cx, self.experiment_open);
        for (id, selected) in [
            (ids!(local_run) as &[LiveId], !self.experiment_open),
            (ids!(experiment_mode), self.experiment_open),
        ] {
            frame::sync_nav_button(cx, &self.root.widget(cx, id), selected, frame::light_mode());
        }
        self.root.widget(cx, ids!(workers)).set_visible(cx, !self.experiment_open);
        self.root.button(cx, ids!(workers)).set_text(
            cx,
            if w.workers_open { "Local simulation" } else { "Remote worker" },
        );
        self.root.button(cx, ids!(workers)).set_enabled(cx, !w.busy());
        self.root.button(cx, ids!(local_run)).set_enabled(cx, !w.busy());
        self.label(
            cx,
            ids!(run_heading),
            if self.experiment_open {
                "Repeat experiment"
            } else if w.workers_open {
                "Remote worker"
            } else {
                "Live simulation"
            },
        );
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

        self.root
            .widget(cx, ids!(fleet_controls))
            .set_visible(cx, w.workers_open);
        self.root
            .widget(cx, ids!(inspector))
            .set_visible(cx, !w.workers_open);
        let needs_controller = !w.workers_open && w.prepared.is_none() && !w.busy() && w.progress.is_null();
        self.root.widget(cx, ids!(row)).set_visible(cx, !needs_controller);
        self.root.widget(cx, ids!(empty_run)).set_visible(cx, needs_controller);
        self.root.button(cx, ids!(quick_ref_run)).set_enabled(cx, !w.busy());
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
        self.show_camera(cx, w.live.as_ref(), false);
        self.camera_title(
            cx,
            if mobile {
                "Onboard head camera · RGB"
            } else {
                "External operator camera"
            },
            w.running_local_trial(),
        );
        self.label(
            cx,
            ids!(measure_label),
            if transfer {
                "Table transfer"
            } else if standing {
                "Standing shoulder tracking"
            } else if mobile {
                "Cube approach"
            } else {
                "Measured joint response"
            },
        );
        let text = if transfer {
            format!(
                "{} cube · {}\n{:.1} s simulated",
                w.progress["color"].as_str().unwrap_or(""),
                w.progress["state"].as_str().unwrap_or("Starting"),
                w.progress["step"].as_u64().unwrap_or(1).saturating_sub(1) as f64 * 0.01
            )
        } else if mobile {
            let distance = w.progress["distance_m"]
                .as_f64()
                .map(|v| format!("{v:.3} m"))
                .unwrap_or_else(|| "Target out of view".into());
            let motion = match w.progress["target_motion"].as_str() {
                Some("slide-positive") => "\nCube slides along +Y",
                Some("slide-negative") => "\nCube slides along −Y",
                _ => "",
            };
            format!(
                "{} cube · {}\nRGB distance {}\nRequested {:.2} m{motion}",
                w.progress["color"].as_str().unwrap_or(""),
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
                    format!("\n环境：{env_n} 个物体 · g={gravity_z:.2} m/s² · 碰撞 {contacts_n}")
                } else {
                    format!("\nEnv: {env_n} object(s) · g={gravity_z:.2} m/s² · contacts {contacts_n}")
                }
            } else {
                String::new()
            };
            if lang == dorobot_studio_core::i18n::Language::Chinese {
                format!(
                    "{status_line}\n\n引擎：{backend}\n关节：{joint}\n目标角度：{target:+.4} rad\n实测角度：{angle:+.5} rad\n跟踪误差：{err:+.5} rad\n物理步数：{step} / {total_steps}{env_line}"
                )
            } else {
                format!(
                    "{status_line}\n\nEngine: {backend}\nJoint: {joint}\nTarget: {target:+.4} rad\nMeasured: {angle:+.5} rad\nError: {err:+.5} rad\nPhysics steps: {step} / {total_steps}{env_line}"
                )
            }
        } else {
            let lang = dorobot_studio_core::i18n::language();
            let joint = w.plan["joint"].as_str().unwrap_or("left_j2_pitch");
            let target = w.plan["delta_rad"].as_f64().unwrap_or(0.1);
            if lang == dorobot_studio_core::i18n::Language::Chinese {
                format!("就绪 · Nexus3D 原生仿真\n关节：{joint}\n目标角度：{target:+.3} rad\n点击“开始运行”执行闭环物理仿真。")
            } else {
                format!("Ready · Nexus3D Native\nJoint: {joint}\nTarget: {target:+.3} rad\nClick Start run to execute closed-loop physics.")
            }
        };
        self.label(cx, ids!(detail), &text);
        self.root
            .button(cx, ids!(start_run))
            .set_enabled(cx, !w.busy() && w.prepared.is_some());
        self.root
            .widget(cx, ids!(stop_run))
            .set_visible(cx, w.busy());
        let has_result = !w.busy() && w.evidence["task_success"].is_boolean();
        let light = frame::light_mode();
        let promote_start: f64 = if has_result { 0.0 } else { 1.0 };
        let mut start_w = self.root.widget(cx, ids!(start_run));
        script_apply_eval!(cx, start_w, {
            draw_bg +: { light: #(light), promote: #(promote_start) }
            draw_text +: { light: #(light), promote: #(promote_start) }
        });
        self.root.button(cx, ids!(start_run)).set_text(
            cx,
            if has_result { "Run again" } else { "Start run" },
        );
        self.root
            .widget(cx, ids!(open_evidence))
            .set_visible(cx, has_result);
        self.root
            .button(cx, ids!(open_evidence))
            .set_enabled(cx, has_result);
    }
}
