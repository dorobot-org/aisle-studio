use super::*;

impl Panel {
    pub(super) fn device_panel(&self, cx: &mut Cx, w: &Workbench, setup: bool) {
        let g1 = if setup {
            w.robot == Robot::G1
        } else {
            w.evidence["robot"] == "G1"
        };
        let observer = setup && g1 && dorobot_studio_core::api::aisle::device_observer_available();
        let standing = w.evidence["kind"] == "standing-inspection";
        let matching = w.evidence["robot"] == w.robot.name();
        let selected = w.evidence["task_success"] == true && (!setup || matching);
        self.root
            .widget(cx, ids!(run_preflight_trial))
            .set_visible(cx, setup && !selected);
        self.label(
            cx,
            ids!(context_label),
            if setup {
                "Hardware preflight   /   Read-only adapter check"
            } else {
                "Selected simulation trial   /   Device preflight"
            },
        );
        self.label(
            cx,
            ids!(device_title),
            if setup && !selected {
                "Run a successful simulation for this robot"
            } else if !setup && !w.preflight.is_object() {
                "No preflight recorded"
            } else if g1 {
                "Unitree G1 · 29-joint LowState"
            } else if selected {
                "Adora Nano · Feetech base"
            } else {
                "Select a successful simulation trial"
            },
        );
        let instructions = if !setup {
            "Open Robot → Hardware preflight to check an adapter for the selected robot."
        } else if g1 && !observer {
            dorobot_studio_core::api::aisle::OBSERVER_SETUP
        } else if g1 && (!selected || !standing) {
            "Complete a successful G1 standing trial to observe external DDS telemetry. Checking local simulation files does not connect to the device."
        } else if !selected {
            "Hardware preflight checklist (read-only · zero motor commands):\n1. Complete a passing closed-loop simulation for this robot in Run.\n2. L2 Real-Nano stack ready: Feetech STS3215 omni-base [IDs 13,14,15] (dorobot-studio) · 6-DOF arm_node + robot_gate (dorobot) · SE(3) TF tree (dora-pose-tree) · Qwen2-VL bridge (dorobot).\n3. Run `dora_skill_factory --preflight-real-nano` or choose Target: Real Nano Dry-Run in Task → Auto-Learn."
        } else if g1 {
            "Check local simulation files offline, or observe read-only G1 LowState telemetry on the selected DDS interface. Neither action sends motor commands."
        } else {
            "Adora Nano L2 Hardware Stack: Feetech STS3215 omni-base [13,14,15] + 250ms BaseGuard (dorobot-studio), 6-DOF arm_node + robot_gate (dorobot), and dora-pose-tree (DPT1). Check adapter measurements with 0 motor commands."
        };
        self.label(cx, ids!(device_info), instructions);
        self.root
            .widget(cx, ids!(device_endpoint))
            .set_visible(cx, observer);
        self.root
            .widget(cx, ids!(device_listen))
            .set_visible(cx, setup && g1);
        self.root
            .widget(cx, ids!(device_stop))
            .set_visible(cx, setup && w.preflighting());
        self.root
            .button(cx, ids!(device_replay))
            .set_text(cx, "Check simulation files");
        self.root
            .button(cx, ids!(device_replay))
            .set_enabled(cx, !w.busy() && selected);
        self.root
            .button(cx, ids!(device_listen))
            .set_enabled(cx, !w.busy() && selected && standing && observer);
        self.root
            .widget(cx, ids!(device_replay))
            .set_visible(cx, setup && selected);
        let v = if setup && !matching {
            &serde_json::Value::Null
        } else {
            &w.preflight
        };
        let summary = match v["state"].as_str() {
            Some("Dry run measured") => {
                let mut lines = vec![
                    format!(
                        "{} · {} measurements",
                        v["source_kind"].as_str().unwrap_or("DDS"),
                        v["samples"]
                    ),
                    format!(
                        "{} joints · {} dry-run steps · 0 motor commands sent",
                        v["joints"], v["dry_run_steps"]
                    ),
                    format!(
                        "Longest gaps · source {:.1} ms · receiver {:.1} ms",
                        v["max_source_gap_ms"].as_f64().unwrap_or_default(),
                        v["max_receive_gap_ms"].as_f64().unwrap_or_default()
                    ),
                    format!(
                        "Peak target to measured joint difference {:.3} rad",
                        v["peak_target_feedback_difference_rad"]
                            .as_f64()
                            .unwrap_or_default()
                    ),
                ];
                if let Some(difference) = v["max_nexus_target_difference_rad"].as_f64() {
                    lines.push(format!(
                        "Maximum paired target difference {difference:.6} rad"
                    ));
                }
                lines.push("Physical device qualification pending".into());
                lines.join("\n")
            }
            Some(state) => format!("{state}\n{}", v["reason"].as_str().unwrap_or("")),
            None => String::new(),
        };
        let summary = if let Some(pin) = v["spec_simulation"]["package"]["package_sha256"].as_str()
        {
            format!(
                "{summary}\nSimulation skill verified · {} · {pin}",
                v["spec_simulation"]["package"]["source"]
                    .as_str()
                    .unwrap_or("")
            )
        } else {
            summary
        };
        self.label(cx, ids!(device_result), &summary);
        self.root
            .button(cx, ids!(device_folder))
            .set_enabled(cx, !w.busy() && v.is_object());
    }
}
