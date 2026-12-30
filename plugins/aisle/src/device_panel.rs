use super::*;
use dorobot_studio_core::i18n::{self, Language};

pub(super) const SIM_MANAGER: &str = "Sim Manager";
const CHECK_FILES: &str = "Check simulation files";

fn file_check_guide(lang: Language, need_trial: bool) -> String {
    let tr = |label| i18n::text(lang, label);
    let manager = format!("{} → {}", tr("Run"), tr(SIM_MANAGER));
    let hardware = format!("{} → {}", tr("Robot"), tr("Hardware"));
    let check = tr(CHECK_FILES);
    match (lang, need_trial) {
        (Language::Chinese, true) => format!(
            "先在「{manager}」为当前机器人完成一次通过的仿真。\n返回「{hardware}」，点击「{check}」。该操作只读取本地仿真文件，不连接设备，也不发送电机指令。"
        ),
        (Language::Chinese, false) => format!(
            "在「{hardware}」点击「{check}」，核对所选仿真、控制器和模型。\n该操作只读取本地仿真文件，不连接设备，也不发送电机指令。"
        ),
        (_, true) => format!(
            "Complete a passing simulation for this robot in {manager}.\nReturn to {hardware} and choose {check}. This reads local files only, without connecting to a device or sending motor commands."
        ),
        (_, false) => format!(
            "In {hardware}, choose {check} to check the selected trial, controller and model.\nThis reads local files only, without connecting to a device or sending motor commands."
        ),
    }
}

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
        let lang = i18n::language();
        let mut instructions = file_check_guide(lang, !selected || !matching);
        if setup && g1 {
            let telemetry = if !observer {
                "Optional read-only G1 telemetry is not configured."
            } else if !selected || !standing {
                "Read-only G1 telemetry requires a successful standing trial."
            } else {
                "Observe device reads G1 LowState telemetry on the selected DDS interface."
            };
            instructions.push('\n');
            instructions.push_str(&i18n::tr(telemetry));
        }
        self.label(cx, ids!(device_info), &instructions);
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
            .set_text(cx, &i18n::tr(CHECK_FILES));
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
            Some("Simulation files checked")
                if v["read_only"] == true && v["motor_commands_sent"] == 0
                    && v["physical_qualification"] == false =>
            {
                i18n::tr("Simulation files checked · read-only · 0 motor commands sent\nPhysical device qualification pending")
            }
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
                lines.iter().map(|line| i18n::tr(line)).collect::<Vec<_>>().join("\n")
            }
            Some(state) => format!("{}\n{}", i18n::tr(state), i18n::tr(v["reason"].as_str().unwrap_or(""))),
            None => String::new(),
        };
        let summary = if let Some(pin) = v["spec_simulation"]["package"]["package_sha256"].as_str()
        {
            format!(
                "{summary}\n{} · {} · {pin}",
                i18n::tr("Simulation skill verified"),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_only_points_to_the_local_check_on_real_pages() {
        for lang in [Language::English, Language::Chinese] {
            let guide = file_check_guide(lang, true);
            for name in ["Run", SIM_MANAGER, "Robot", "Hardware", CHECK_FILES] {
                assert!(guide.contains(&i18n::text(lang, name)));
            }
            assert!(!guide.contains("Auto-Learn") && !guide.contains("Dry-Run"));
            assert!(!guide.contains("--preflight"));
        }
    }
}
