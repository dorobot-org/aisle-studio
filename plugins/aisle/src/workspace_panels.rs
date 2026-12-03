//! Robot, Scene, and Task workspace panel synchronization.
use super::*;

impl Panel {
    pub(crate) fn sync_task(
        &mut self,
        cx: &mut Cx,
        w: &Workbench,
        robot_caps: RobotCapabilities,
        light: f64,
        transfer: bool,
        mobile: bool,
    ) {
        if !self.providers_checked {
            self.providers_checked = true;
            let has_octos = has_cli("octos");
            let has_codex = has_cli("codex");
            let promote_ref = if has_octos { 0.0 } else { 1.0 };
            let promote_octos = if has_octos { 1.0 } else { 0.0 };
            let mut octos_btn = self.root.widget(cx, ids!(octos));
            script_apply_eval!(cx, octos_btn, {
                draw_bg +: {promote: #(promote_octos)}
                draw_text +: {promote: #(promote_octos)}
            });
            let mut reference = self.root.widget(cx, ids!(reference));
            script_apply_eval!(cx, reference, {
                draw_bg +: {promote: #(promote_ref)}
                draw_text +: {promote: #(promote_ref)}
            });
            let hint = match (has_octos, has_codex) {
                (false, false) => "Offline reference ready · install Octos or Codex CLI for AI authoring",
                (false, true) => "Offline reference & Codex ready · install Octos CLI for DeepSeek",
                (true, false) => "DeepSeek & offline reference ready · install Codex CLI for Codex",
                (true, true) => "",
            };
            self.root.widget(cx, ids!(author_hint)).set_visible(cx, !hint.is_empty());
            if !hint.is_empty() {
                self.label(cx, ids!(author_hint), hint);
            }
        }
        self.skill_sync(cx, w);
        frame::sync_nav_button(cx, &self.root.widget(cx, ids!(onboard)), w.onboard_context, light);
        self.root.widget(cx, ids!(controller_section)).set_visible(cx, w.prepared.is_some());
        self.root.widget(cx, ids!(revision_history)).set_visible(cx, w.revisions.len() > 1);

        let stance = self.root.button(cx, ids!(turned_stance));
        stance.set_visible(cx, robot_caps.supports_turned_stance);
        stance.set_enabled(cx, !w.busy());
        let capture = w.plan["scene_observation"]["files"]["onboard-head.rgb"].is_string();
        let reviewing = w.controller_diff.is_some();
        let review = self.root.button(cx, ids!(review_controller));
        review.set_visible(cx, w.prepared.is_some());
        review.set_enabled(cx, w.prepared.is_some() && !w.busy());
        review.set_text(cx, if reviewing { "Close review" } else { "Review changes" });
        self.root.widget(cx, ids!(diff_scroll)).set_visible(cx, reviewing);
        if let Some(report) = &w.controller_diff {
            self.label(cx, ids!(controller_changes), report["display"].as_str().unwrap_or(""));
        }
        self.root.widget(cx, ids!(robot)).set_visible(cx, !capture && !reviewing);
        self.root
            .widget(cx, ids!(onboard_photo))
            .set_visible(cx, capture && !reviewing);
        self.label(
            cx,
            ids!(preview_title),
            if reviewing {
                "Controller changes"
            } else if capture {
                "Head camera at task authoring"
            } else {
                "Robot preview"
            },
        );
        let inputs = &w.plan["scene_observation"]["author_input"];
        let label = match (inputs["provider"].as_str(), inputs["images"].as_array()) {
            (Some("codex"), Some(images)) if images.len() == 3 => "Sent to Codex · Head and both wrist images plus measured positions",
            (Some("octos-deepseek"), Some(images)) if images.is_empty() => "Sent to DeepSeek · Positions measured from onboard RGB",
            _ => "",
        };
        self.root.widget(cx, ids!(author_inputs)).set_visible(cx, !reviewing && !label.is_empty());
        self.label(cx, ids!(author_inputs), label);
        let draft = (w.robot, w.prepared.clone());
        if self.draft.as_ref() != Some(&draft) {
            self.root
                .text_input(cx, ids!(instruction))
                .set_text(cx, &w.task);
            let photo = self.root.video_player(cx, ids!(onboard_photo));
            photo.clear(cx);
            if capture {
                if let Some(raw) = w
                    .prepared
                    .as_ref()
                    .and_then(|p| std::fs::read(p.with_file_name("onboard-head.rgb")).ok())
                {
                    if raw.len() == 480 * 360 * 3 {
                        photo.set_frame(cx, 480, 360, &raw);
                    }
                }
            }
            self.draft = Some(draft);
        }
        let mut detail = if w.plan.is_null() {
            "Choose a reference task or use an agent to prepare a controller.".into()
        } else if transfer {
            format!(
                "Move floor cubes to the coffee table{}\n{} · {} · revision {}/{}",
                if w.plan["wrist_clearance"] == true {
                    " · Experimental wrist clearance"
                } else {
                    ""
                },
                w.plan["color_order"]
                    .as_str()
                    .unwrap_or("")
                    .replace(",", " → "),
                w.plan["policy_model"].as_str().unwrap_or("Reference"),
                w.revision_index().unwrap_or(0) + 1,
                w.revisions.len()
            )
        } else if mobile {
            format!(
                "Approach {} cube · stop at {:.2} m\n{} · revision {}/{}",
                w.plan["color"].as_str().unwrap_or(""),
                w.plan["standoff_m"].as_f64().unwrap_or_default(),
                w.plan["policy_model"].as_str().unwrap_or(""),
                w.revision_index().unwrap_or(0) + 1,
                w.revisions.len()
            )
        } else {
            let lang = dorobot_studio_core::i18n::language();
            let ready_lbl = dorobot_studio_core::i18n::text(lang, "✓ Ready to run");
            let rev_lbl = dorobot_studio_core::i18n::text(lang, "revision");
            let gains = match (w.plan["kp"].as_f64(), w.plan["kd"].as_f64()) {
                (Some(kp), Some(kd)) => format!("   ·   Kp {kp:.1}  Kd {kd:.2}"),
                _ => String::new(),
            };
            format!(
                "{ready_lbl}   ·   {}   ·   {}\n{:+.3} rad{gains}\n{}   ·   {rev_lbl} {}/{}",
                w.robot.name(),
                w.plan["joint"].as_str().unwrap_or(""),
                w.plan["delta_rad"].as_f64().unwrap_or_default(),
                if w.plan["reach_checkpoint"].is_string() {
                    dorobot_studio_core::i18n::text(lang, "Trained shoulder correction")
                } else {
                    w.plan["policy_model"]
                        .as_str()
                        .or_else(|| w.plan["provider"].as_str())
                        .unwrap_or("")
                        .to_owned()
                },
                w.revision_index().unwrap_or(0) + 1,
                w.revisions.len()
            )
        };
        if let Some(request) = w.plan["revision_instruction"].as_str() {
            detail.push_str(&format!("\nRevision request · {request}"));
        } else if let Some(request) = w.plan["preparation_instruction"].as_str() {
            detail.push_str(&format!("\nRequested posture · {request}"));
        }
        if w.plan["track_grasp"] == true {
            detail.push_str("\nWrist-guided interception during descent");
        }
        if let Some(cap) = w.plan["max_forward_speed_m_s"].as_f64() {
            detail.push_str(&format!("\nForward speed limit · {cap:.3} m/s"));
        }
        if let Some(reason) = w.plan["pickup_revision"]["rationale"].as_str() {
            let revision = &w.plan["pickup_revision"];
            let label = |v: &str| {
                if v == "wrist-agreement-v1" {
                    "wrist agreement"
                } else {
                    "unique detection per view"
                }
            };
            if let (Some(before), Some(after)) = (
                revision["previous_association"].as_str(),
                revision["grasp_association"].as_str(),
            ) {
                detail.push_str(&format!(
                    "\nPickup rule · {} → {}\n{reason}",
                    label(before),
                    label(after)
                ));
            }
        }
        if let Some(target) = w.plan["trunk_yaw_rad"].as_f64() {
            detail.push_str(&format!("\nWaist turn · {:.1}° left", target.to_degrees()));
        }
        if let Some(target) = w.plan["trunk_pitch_rad"].as_f64() {
            detail.push_str(&format!(
                "\nUpright trunk · waist pitch target {target:+.2} rad"
            ));
        }
        if let (Some(checkpoint), Some(dataset)) = (
            w.plan["grasp_checkpoint"].as_str(),
            w.plan["training_dataset"].as_str(),
        ) {
            detail.push_str(&format!(
                "\nWrist detector {} · dataset {}",
                checkpoint.get(..8).unwrap_or(checkpoint),
                dataset.get(..8).unwrap_or(dataset)
            ));
        }
        if let Some(n) = w.plan["scene_observation"]["visible"].as_u64() {
            detail.push_str(&format!(
                "\nAuthored from onboard RGB · {n} cubes localized"
            ));
        }
        self.label(cx, ids!(detail), &detail);
        self.root
            .widget(cx, ids!(onboard))
            .set_visible(cx, robot_caps.supports_onboard_rgb);
        let onboard = self.root.button(cx, ids!(onboard));
        onboard.set_enabled(cx, !w.busy());
        onboard.set_text(
            cx,
            if w.onboard_context {
                "Onboard RGB on"
            } else {
                "Onboard RGB off"
            },
        );
        let index = w.revision_index();
        self.root.button(cx, ids!(older)).set_enabled(
            cx,
            !w.busy() && !w.revisions.is_empty() && index.is_none_or(|i| i > 0),
        );
        self.root.button(cx, ids!(newer)).set_enabled(
            cx,
            !w.busy()
                && !w.revisions.is_empty()
                && index.is_none_or(|i| i + 1 < w.revisions.len()),
        );
        self.root.widget(cx, ids!(revision_actions)).set_visible(
            cx,
            w.evidence["robot"].as_str() == Some(w.robot.name())
                && w.evidence["task_success"].is_boolean(),
        );
        for id in [ids!(revise), ids!(revise_codex)] {
            self.root.button(cx, id).set_enabled(cx, !w.busy());
        }
        self.model(cx, w);
        for id in [ids!(reference), ids!(codex), ids!(octos)] {
            self.root.button(cx, id).set_enabled(cx, !w.busy());
        }
    }

    pub(crate) fn sync_robot(
        &mut self,
        cx: &mut Cx,
        w: &Workbench,
        robot_caps: RobotCapabilities,
        light: f64,
        standing: bool,
        transfer: bool,
        mobile: bool,
    ) {
        if self.joint_robot.is_some_and(|robot| robot != w.robot) {
            self.joint_robot = None;
            self.robot_mode = RobotMode::Model;
        }
        for (id, mode) in [
            (ids!(robot_mode) as &[LiveId], RobotMode::Model),
            (ids!(joint_mode), RobotMode::Joints),
            (ids!(cameras_mode), RobotMode::Cameras),
            (ids!(hardware_mode), RobotMode::Hardware),
        ] {
            frame::sync_nav_button(cx, &self.root.widget(cx, id), self.robot_mode == mode, light);
        }
        let robot_choice = self.root.drop_down(cx, ids!(robot_choice));
        let robot_idx = match w.robot {
            Robot::Nano => 0,
            Robot::G1 => 1,
        };
        if robot_choice.selected_item() != robot_idx {
            robot_choice.set_selected_item(cx, robot_idx);
        }
        robot_choice.set_disabled(cx, w.busy());
        self.root.button(cx, ids!(skip_to_task)).set_enabled(cx, !w.busy());
        let hardware = self.robot_mode == RobotMode::Hardware;
        let cameras = self.robot_mode == RobotMode::Cameras;
        let joints = self.robot_mode == RobotMode::Joints;
        self.root.widget(cx, ids!(row)).set_visible(cx, !hardware);
        self.root.widget(cx, ids!(device)).set_visible(cx, hardware);
        self.root.widget(cx, ids!(fixture_controls)).set_visible(cx, self.robot_mode == RobotMode::Model);
        self.root.widget(cx, ids!(joint_card)).set_visible(cx, joints);
        self.root.widget(cx, ids!(calibration)).set_visible(cx, cameras);
        self.label(
            cx,
            ids!(robot_heading),
            match self.robot_mode {
                RobotMode::Model => "Robot setup",
                RobotMode::Joints => "Joint limits",
                RobotMode::Cameras => "Onboard calibration",
                RobotMode::Hardware => "Hardware preflight",
            },
        );
        if hardware {
            self.device_panel(cx, w, true);
            return;
        }
        if cameras {
            let has_cal = robot_caps.supports_camera_calibration;
            for id in [ids!(calibration_path) as &[LiveId], ids!(browse_calibration), ids!(import_calibration)] {
                self.root.widget(cx, id).set_visible(cx, has_cal);
            }
            self.root.button(cx, ids!(import_calibration)).set_enabled(cx, !w.busy());
            self.root
                .widget(cx, ids!(clear_calibration))
                .set_visible(cx, has_cal && !w.robot_calibration.is_null());
            self.root.button(cx, ids!(clear_calibration)).set_enabled(cx, !w.busy());
            let mut lines = Vec::new();
            if !has_cal {
                lines.push(robot_caps.calibration_note.to_string());
            } else {
                let profile = if w.robot_calibration.is_null() {
                    &w.room_info["settings"]
                } else {
                    &w.robot_calibration
                };
                lines.push(
                    profile["calibration_source"]
                        .as_str()
                        .unwrap_or("URDF camera defaults")
                        .to_owned(),
                );
                for &(name, label) in robot_caps.camera_mounts {
                    let check = &profile["camera_mount_checks"][name];
                    lines.push(match check["max_check_px"].as_f64() {
                        Some(error) => {
                            format!("{label} · {error:.2} px max on {} check points", check["check_points"])
                        }
                        None => match name {
                            "head" => format!("{label} · 640×480 RGB-D · FOV 69° · head_tilt"),
                            "left_wrist" => format!("{label} · 640×480 RGB · FOV 64° · left_wrist_cam"),
                            "right_wrist" => format!("{label} · 640×480 RGB · FOV 64° · right_wrist_cam"),
                            _ => format!("{label} · 640×480 RGB · URDF default mount"),
                        },
                    });
                }
                if w.robot_calibration.is_null() && profile["cameras"].is_object() {
                    lines.push("Camera mounts from the selected legacy room survey.".into());
                }
            }
            self.label(cx, ids!(calibration_detail), &lines.join("\n"));
        }
        self.model(cx, w);
        self.sync_joint_inspector(cx, w, joints);
        self.root.button(cx, ids!(inspect)).set_enabled(cx, !w.busy());
        let inspected = w.scene["robot"].as_str() == Some(w.robot.name())
            && w.scene["joint_count"].as_u64().is_some();
        let lang = dorobot_studio_core::i18n::language();
        let summary_text = if inspected {
            let jc = w.scene["joint_count"].as_u64().unwrap_or(0);
            let mc = w.scene["mesh_count"].as_u64().unwrap_or(0);
            if lang == dorobot_studio_core::i18n::Language::Chinese {
                format!("{jc} 个可动关节 · {mc} 个网格资产")
            } else {
                format!("{jc} movable joints · {mc} mesh assets")
            }
        } else {
            match w.robot {
                Robot::Nano => dorobot_studio_core::i18n::text(
                    lang,
                    "17 movable joints · 28 visual STLs · click Inspect model to hash URDF",
                ),
                Robot::G1 => dorobot_studio_core::i18n::text(
                    lang,
                    "29 movable joints · 35 visual STLs · click Inspect model to hash URDF",
                ),
            }
        };
        self.label(cx, ids!(detail), &summary_text);
        let chip_tone: f64 = if inspected { 1.0 } else { 0.0 };
        let mut chip = self.root.widget(cx, ids!(urdf_ok_chip));
        script_apply_eval!(cx, chip, { draw_bg +: { light: #(light), tone: #(chip_tone) } });
        let mut chip_txt = self.root.widget(cx, ids!(urdf_ok_chip.chip_text));
        script_apply_eval!(cx, chip_txt, { draw_text +: { light: #(light), tone: #(chip_tone) } });
        self.root.label(cx, ids!(urdf_ok_chip.chip_text)).set_text(
            cx,
            &if inspected {
                dorobot_studio_core::i18n::text(lang, "✓ URDF verified")
            } else {
                dorobot_studio_core::i18n::text(lang, "○ URDF loaded")
            },
        );
        self.root.widget(cx, ids!(fixed_fixtures)).set_visible(cx, !standing && !mobile);
        self.root.button(cx, ids!(standard)).set_enabled(cx, !w.busy());
        self.root.button(cx, ids!(compliant)).set_enabled(cx, !w.busy());
        frame::sync_nav_button(cx, &self.root.widget(cx, ids!(standard)), !w.compliant, light);
        frame::sync_nav_button(cx, &self.root.widget(cx, ids!(compliant)), w.compliant, light);
        self.label(
            cx,
            ids!(fixture_kind),
            if standing {
                "Floating-base standing"
            } else if mobile {
                "Mobile base"
            } else if w.compliant {
                "Compliant position control"
            } else {
                "Standard position control"
            },
        );
        self.root.widget(cx, ids!(camera_profile)).set_visible(cx, transfer);
        self.root
            .button(cx, ids!(original_visuals))
            .set_enabled(cx, !w.busy() && w.compact_visuals);
        self.root
            .button(cx, ids!(compact_visuals))
            .set_enabled(cx, !w.busy() && !w.compact_visuals && w.plan["scene_observation"].is_null());
    }

    pub(crate) fn sync_scene(
        &mut self,
        cx: &mut Cx,
        w: &Workbench,
        robot_caps: RobotCapabilities,
        light: f64,
        standing: bool,
        transfer: bool,
        mobile: bool,
    ) {
        if self.root.scene_editor_pane(cx, ids!(composer)).take_open_request() {
            self.composer_open = true;
            self.survey_open = false;
        }
        // Legacy `Room survey` mode is retired into `Layout` / `Photos & assets`
        // with ambient light and floor friction consolidated under `Physics`.
        let room = false;
        let conditions = !self.survey_open && !self.composer_open;
        self.root.widget(cx, ids!(room_mode)).set_visible(cx, false);
        for (id, selected) in [
            (ids!(asset_mode) as &[LiveId], self.survey_open),
            (ids!(composer_mode), self.composer_open),
            (ids!(conditions_mode), conditions),
        ] {
            frame::sync_nav_button(cx, &self.root.widget(cx, id), selected, light);
        }
        self.root
            .widget(cx, ids!(project_survey))
            .set_visible(cx, self.survey_open);
        let can_bind = self.composer_open
            && self
                .root
                .scene_editor_pane(cx, ids!(composer))
                .task_scene()
                .is_some();
        self.root
            .widget(cx, ids!(create_bound_task))
            .set_visible(cx, can_bind);
        self.root
            .widget(cx, ids!(next_task))
            .set_visible(cx, !can_bind);
        self.root
            .widget(cx, ids!(composer))
            .set_visible(cx, self.composer_open);
        let expanded = self.composer_open
            && self.root.scene_editor_pane(cx, ids!(composer)).expanded();
        self.root
            .widget(cx, ids!(context_label))
            .set_visible(cx, false);
        self.root
            .widget(cx, ids!(scene_modes))
            .set_visible(cx, !expanded);
        self.root
            .widget(cx, ids!(row))
            .set_visible(cx, room || conditions);
        self.label(
            cx,
            ids!(scene_heading),
            if self.survey_open {
                "Survey & assets"
            } else if self.composer_open {
                "Scene editor"
            } else if room {
                "Room survey"
            } else {
                "Simulation settings"
            },
        );
        if self.survey_open || self.composer_open {
            return;
        }
        self.root.widget(cx, ids!(inspector)).set_visible(cx, conditions);
        for id in [ids!(photo_card), ids!(survey_card)] {
            self.root.widget(cx, id).set_visible(cx, room);
        }
        if room {
            let draft = w.room_draft_path.is_some();
            self.label(
                cx,
                ids!(photo_label),
                if draft {
                    "Proposed floor footprint"
                } else {
                    "Selected floor footprint"
                },
            );
            self.root
                .widget(cx, ids!(room_edits))
                .set_visible(cx, !draft && w.room_path.is_some());
            let info = if draft { &w.room_draft_info } else { &w.room_info };
            let preview = w.room_draft_path.as_ref().or(w.room_path.as_ref());
            self.root
                .widget(cx, ids!(draft_actions))
                .set_visible(cx, draft);
            for id in [
                ids!(photo_octos),
                ids!(photo_codex),
                ids!(apply_draft),
                ids!(discard_draft),
            ] {
                self.root.button(cx, id).set_enabled(cx, !w.busy());
            }
            let mut text = vec![info["description"]
                .as_str()
                .unwrap_or("Default living room")
                .to_string()];
            if draft {
                text.insert(0, "Draft · review the footprint before use".to_owned());
            }
            for b in info["obstacles"].as_array().into_iter().flatten() {
                let name = b["name"].as_str().unwrap_or("").trim_start_matches("room_");
                text.push(format!(
                    "{name} · x {:.2}, y {:.2} m\n{:.2} × {:.2} m · height {:.2} m",
                    b["position"][0].as_f64().unwrap_or_default(),
                    b["position"][1].as_f64().unwrap_or_default(),
                    b["size"][0].as_f64().unwrap_or_default(),
                    b["size"][1].as_f64().unwrap_or_default(),
                    b["size"][2].as_f64().unwrap_or_default()
                ));
            }
            self.label(cx, ids!(room_detail), &text.join("\n"));
            self.root
                .button(cx, ids!(import_survey))
                .set_enabled(cx, !w.busy());
            for id in [ids!(save_geometry), ids!(save_environment), ids!(default_room)] {
                self.root
                    .button(cx, id)
                    .set_enabled(cx, !w.busy() && !draft && w.room_path.is_some());
            }
            if self.room_preview.as_ref() != preview {
                let settings = &info["settings"];
                let ambient = settings["ambient_rgb"]
                    .as_array()
                    .map(|rgb| rgb.iter().map(ToString::to_string).collect::<Vec<_>>().join(" "))
                    .unwrap_or_default();
                let friction = settings["floor_friction"]
                    .as_f64()
                    .map(|value| value.to_string())
                    .unwrap_or_default();
                self.root.text_input(cx, ids!(room_ambient)).set_text(cx, &ambient);
                self.root.text_input(cx, ids!(room_friction)).set_text(cx, &friction);
                let player = self.root.video_player(cx, ids!(photo));
                player.clear(cx);
                if let Some(raw) = preview
                    .and_then(|p| std::fs::read(p.with_file_name("room-preview.rgb")).ok())
                {
                    if raw.len() == 480 * 320 * 3 {
                        player.set_frame(cx, 480, 320, &raw);
                    }
                }
                self.room_preview = preview.cloned();
            }
        }
        self.label(
            cx,
            ids!(fixture_kind),
            if mobile {
                "Living room · gravity 9.81 m/s²"
            } else if standing {
                "Floor · gravity 9.81 m/s²"
            } else {
                "Fixed base · zero gravity"
            },
        );
        self.root
            .widget(cx, ids!(room_env_section))
            .set_visible(cx, mobile && w.room_path.is_some());
        self.root
            .button(cx, ids!(save_environment))
            .set_enabled(cx, !w.busy() && w.room_path.is_some());
        if conditions && self.room_preview.as_ref() != w.room_path.as_ref() {
            let settings = &w.room_info["settings"];
            let ambient = settings["ambient_rgb"]
                .as_array()
                .map(|rgb| rgb.iter().map(ToString::to_string).collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            let friction = settings["floor_friction"]
                .as_f64()
                .map(|value| value.to_string())
                .unwrap_or_default();
            self.root.text_input(cx, ids!(room_ambient)).set_text(cx, &ambient);
            self.root.text_input(cx, ids!(room_friction)).set_text(cx, &friction);
            self.room_preview = w.room_path.clone();
        }
        self.root
            .widget(cx, ids!(layouts))
            .set_visible(cx, mobile || (robot_caps.supports_onboard_rgb && w.onboard_context));
        self.root
            .widget(cx, ids!(rgb_delivery))
            .set_visible(cx, mobile);
        self.root
            .widget(cx, ids!(timing_controls))
            .set_visible(cx, mobile);
        self.label(
            cx,
            ids!(timing_title),
            if transfer {
                "Left wrist RGB during pick"
            } else {
                "Onboard camera timing"
            },
        );
        for (id, motion) in [
            (ids!(still) as &[LiveId], TargetMotion::Stationary),
            (ids!(slide_pos), TargetMotion::PositiveY),
            (ids!(slide_neg), TargetMotion::NegativeY),
        ] {
            self.root
                .button(cx, id)
                .set_enabled(cx, !w.busy() && w.target_motion != motion);
        }
        for (id, timing) in [
            (ids!(on_time) as &[LiveId], RgbTiming::Normal),
            (ids!(late_rgb), RgbTiming::Intermittent),
            (ids!(frozen_rgb), RgbTiming::Disconnected),
        ] {
            self.root
                .button(cx, id)
                .set_enabled(cx, !w.busy() && w.rgb_timing != timing);
        }
        self.root
            .widget(cx, ids!(physics_fixture_bar))
            .set_visible(cx, !standing && !mobile);
        self.root.button(cx, ids!(standard)).set_enabled(cx, !w.busy());
        self.root.button(cx, ids!(compliant)).set_enabled(cx, !w.busy());
        frame::sync_nav_button(cx, &self.root.widget(cx, ids!(standard)), !w.compliant, light);
        frame::sync_nav_button(cx, &self.root.widget(cx, ids!(compliant)), w.compliant, light);
        self.root
            .widget(cx, ids!(standing_fixtures))
            .set_visible(cx, standing);
        self.root
            .button(cx, ids!(level))
            .set_enabled(cx, !w.busy() && w.impact);
        self.root
            .button(cx, ids!(impact))
            .set_enabled(cx, !w.busy() && !w.impact);
        self.label(cx, ids!(seed_title), &format!("Layout {}", w.layout_seed));
        self.root.button(cx, ids!(apply_seed)).set_enabled(cx, !w.busy());
        for (id, seed) in [
            (ids!(layout0) as &[LiveId], 0),
            (ids!(layout1), 1),
            (ids!(layout2), 2),
        ] {
            self.root
                .button(cx, id)
                .set_enabled(cx, !w.busy() && w.layout_seed != seed);
        }
        let physics_detail = if mobile {
            "Engine: Nexus3D Native (Apple Metal / CPU)\nTimestep: 0.010 s (100 Hz) · Gravity: −9.81 m/s²\nSensors: Head + Left/Right Wrist RGB cameras · Wheel drive\nTask fixture: Three floor cubes with contact & support validation"
        } else if standing {
            if w.impact {
                "Engine: Nexus3D Native (Apple Metal / CPU)\nTimestep: 0.005 s (200 Hz) · Gravity: −9.81 m/s²\nFixture: 0.25 kg impact block at 1.2 m/s · Both feet & recovery monitored"
            } else {
                "Engine: Nexus3D Native (Apple Metal / CPU)\nTimestep: 0.005 s (200 Hz) · Gravity: −9.81 m/s²\nFixture: Free pelvis · Ankle feedback · Both feet monitored"
            }
        } else if w.compliant {
            "Engine: Nexus3D Native (Apple Metal / CPU)\nTimestep: 0.010 s (100 Hz) · Horizon: 121 physics steps (1.21 s)\nColliders: OBB proxy meshes · Self-contacts disabled\nActuator profile: Compliant · Position gain Kp 18 · Velocity damping 12"
        } else {
            "Engine: Nexus3D Native (Apple Metal / CPU)\nTimestep: 0.010 s (100 Hz) · Horizon: 121 physics steps (1.21 s)\nColliders: OBB proxy meshes · Self-contacts disabled\nActuator profile: Standard · Position gain Kp 28 · Velocity damping 32"
        };
        self.label(cx, ids!(fixture), physics_detail);
    }
}
