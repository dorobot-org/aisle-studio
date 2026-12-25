//! Unified `Scene ▸ Task ▸ Run` project tree index loaded in one lightweight metadata pass.
//!
//! Reads survey scenes (`<aisle>/survey/scenes/<id>/<rev>.json`), bound tasks
//! (`<aisle>/survey/tasks/<sha256>.json`), and simulation run receipts (`<run>/controller.json`,
//! `result.json`, `stopped.json`, `error.json`) without eagerly reading heavy 3D frame logs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::dora_factory::{DoraScenarioSummary, ScenarioSource};
use super::skill_registry::{friendly_scenario_title, humanize_judge_check};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    Passed,
    Failed,
    Stopped,
    Error,
    Unscored,
}

impl RunOutcome {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Passed => "✓",
            Self::Failed => "✕",
            Self::Stopped => "□",
            Self::Error => "!",
            Self::Unscored => "○",
        }
    }

    pub fn tone(self) -> f64 {
        match self {
            Self::Passed => 1.0,
            Self::Failed | Self::Error => 3.0,
            Self::Stopped | Self::Unscored => 0.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RunNode {
    pub history_idx: usize,
    pub run_number: usize,
    pub dir: PathBuf,
    pub dir_name: String,
    pub kind: String,
    pub robot: String,
    pub outcome: RunOutcome,
    pub verdict_badge: String,
    pub short_meta: String,
    pub report_title: String,
    pub report_body: String,
    pub sim_time_s: Option<f64>,
    pub has_3d_replay: bool,
    pub has_recording: bool,
    pub scenario_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct TaskNode {
    pub key: String,
    pub task_sha256: Option<String>,
    pub scenario_id: Option<String>,
    pub scene_id: String,
    pub title: String,
    pub full_instruction: String,
    pub robot: String,
    pub runs: Vec<RunNode>,
    pub passed_runs: usize,
    pub newest_idx: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct SceneNode {
    pub scene_id: String,
    pub title: String,
    pub tasks: Vec<TaskNode>,
    pub total_runs: usize,
    pub passed_runs: usize,
    pub newest_idx: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeRow {
    Scene {
        scene_id: String,
        title: String,
        badge: String,
        expanded: bool,
        has_runs: bool,
    },
    Task {
        scene_id: String,
        task_key: String,
        task_sha256: Option<String>,
        scenario_id: Option<String>,
        title: String,
        badge: String,
        expanded: bool,
        active_live: bool,
        newest_history_idx: Option<usize>,
    },
    Run {
        scene_id: String,
        task_key: String,
        history_idx: usize,
        run_number: usize,
        label: String,
        outcome: RunOutcome,
        selected: bool,
    },
}

#[derive(Clone, Debug, Default)]
pub struct ProjectTree {
    pub scenes: Vec<SceneNode>,
    pub total_runs: usize,
    pub passed_runs: usize,
}

fn read_json(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn friendly_scene_title(scene_id: &str, raw_name: &str, zh: bool) -> String {
    let trimmed = raw_name.trim();
    if zh {
        if scene_id == "scene-tidy01" || trimmed.eq_ignore_ascii_case("Princeton TidyBot Living Room") {
            return "TidyBot 客厅（混合整理）".into();
        }
        if scene_id == "scene-tidy02" || trimmed.eq_ignore_ascii_case("TidyBot S1 Laundry Room") {
            return "TidyBot 场景 1 · 深浅洗衣房".into();
        }
        if scene_id == "scene-tidy03" || trimmed.eq_ignore_ascii_case("TidyBot S2 Toys & Coffee Table") {
            return "TidyBot 场景 2 · 玩具客厅".into();
        }
        if scene_id == "scene-tidy04" || trimmed.eq_ignore_ascii_case("TidyBot S3 Three-Section Shelves") {
            return "TidyBot 场景 3 · 三联货架室".into();
        }
        if scene_id == "scene-tidy05" || trimmed.eq_ignore_ascii_case("TidyBot S4 Clothes Bags Snacks") {
            return "TidyBot 场景 4 · 居家三路整理".into();
        }
        if scene_id == "scene-tidy06" || trimmed.eq_ignore_ascii_case("TidyBot S5 Recycling & Kitchen") {
            return "TidyBot 场景 5 · 厨客回收四路".into();
        }
        if scene_id == "scene-tidy07" || trimmed.eq_ignore_ascii_case("TidyBot S6 Study & Bedroom") {
            return "TidyBot 场景 6 · 书房卧室四路".into();
        }
        if scene_id == "scene-tidy08" || trimmed.eq_ignore_ascii_case("TidyBot S7 Wardrobe 5-Way") {
            return "TidyBot 场景 7 · 衣帽间五路".into();
        }
        if scene_id == "scene-tidy09" || trimmed.eq_ignore_ascii_case("TidyBot S8 Full Living 5-Way") {
            return "TidyBot 场景 8 · 客厅五路基准".into();
        }
        if scene_id == "scene-tidy10"
            || trimmed.eq_ignore_ascii_case("Bimanual T-Shirt Folding Workbench")
        {
            return "双臂叠衣工作台 · 3件儿童T恤".into();
        }
        if trimmed.eq_ignore_ascii_case("Dining Room for Four") {
            return "四人餐厅".into();
        }
        if trimmed.eq_ignore_ascii_case("Dining Room with Three Boxes") {
            return "三箱餐厅布局".into();
        }
        if trimmed.eq_ignore_ascii_case("Open Calibration Lab") {
            return "开放标定实验室".into();
        }
        if trimmed.eq_ignore_ascii_case("Tabletop Workspace") {
            return "桌面操作台".into();
        }
    }
    if trimmed.is_empty() {
        scene_id.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let clean = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    let mut count = 0usize;
    for ch in clean.chars() {
        if count >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
        count += 1;
    }
    out
}

pub fn friendly_task_title(
    instruction: &str,
    target_objects: &[String],
    scenario_id: Option<&str>,
    kind: &str,
    zh: bool,
) -> String {
    if let Some(sid) = scenario_id.filter(|s| !s.is_empty()) {
        return friendly_scenario_title(sid, instruction.trim(), zh);
    }
    let lower = instruction.to_ascii_lowercase();
    if zh {
        let count = target_objects.len();
        let has_red = lower.contains("red");
        let has_blue = lower.contains("blue");
        let has_green = lower.contains("green");
        if lower.contains("tidybot") || (lower.contains("coffee table") && lower.contains("bin")) {
            return "客厅多物体分类整理与避让".into();
        }
        if lower.contains("cube") || kind == "table-transfer" {
            if has_red && has_blue && has_green {
                return "抓放红蓝绿 3 块积木到桌面".into();
            }
            if count == 6 || lower.contains("six floor cubes") || lower.contains("all six") {
                return "收集 6 块积木放上桌面".into();
            }
            if has_red && !has_blue && (count == 3 || lower.contains("three red")) {
                return "抓放 3 块红色积木到桌面".into();
            }
            if has_blue && !has_red && (count == 3 || lower.contains("three blue")) {
                return "抓放 3 块蓝色积木到桌面".into();
            }
            if count > 0 {
                return format!("抓取 {count} 个目标物体放上桌面");
            }
            return "桌面物体抓取与放置".into();
        }
        if kind == "standing-inspection" {
            return "站立平衡与肩部动作检查".into();
        }
        if kind == "visual-approach" {
            return "视觉导航靠近目标".into();
        }
    }
    let trimmed = instruction.trim();
    if !trimmed.is_empty() {
        truncate_chars(trimmed, if zh { 22 } else { 32 })
    } else if !target_objects.is_empty() {
        truncate_chars(&target_objects.join(", "), 28)
    } else if zh {
        match kind {
            "table-transfer" => "桌面物体抓取放置".into(),
            "standing-inspection" => "站立平衡检查".into(),
            "visual-approach" => "视觉靠近目标".into(),
            _ => "关节闭环仿真".into(),
        }
    } else if kind.is_empty() {
        "Simulation task".into()
    } else {
        kind.to_owned()
    }
}

fn format_run_report(
    result: &Value,
    controller: &Value,
    stopped: bool,
    error_doc: Option<&Value>,
    task_title: &str,
    zh: bool,
) -> (RunOutcome, String, String, String, String, Option<f64>) {
    let kind = result["kind"]
        .as_str()
        .or_else(|| controller["kind"].as_str())
        .unwrap_or("")
        .to_owned();

    // 1. Dora Gate verification runs
    if kind == "dora-gate" {
        let passed = result["task_success"].as_bool() == Some(true);
        let outcome = if passed {
            RunOutcome::Passed
        } else {
            RunOutcome::Failed
        };
        let gate_p = result["gate"]["passed_count"]
            .as_u64()
            .or_else(|| result["gate"]["passed_trials"].as_u64());
        let gate_n = result["gate"]["trials_executed"]
            .as_u64()
            .or_else(|| result["gate"]["trials_requested"].as_u64())
            .or_else(|| result["gate"]["trials"].as_u64());
        let sim_s = result["sim_time_s"].as_f64();
        let contacts = result["contacts_count"].as_u64().unwrap_or(0);
        let tilt = result["peak_tilt_deg"].as_f64();
        let verdict_badge = match (passed, gate_p, gate_n) {
            (true, Some(p), Some(n)) => {
                if zh {
                    format!("验收通过 · {p}/{n}")
                } else {
                    format!("Verified · {p}/{n}")
                }
            }
            (false, Some(p), Some(n)) => {
                if zh {
                    format!("验收未通过 · {p}/{n}")
                } else {
                    format!("Failed · {p}/{n}")
                }
            }
            (true, _, _) => if zh { "验收通过" } else { "Verified" }.into(),
            (false, _, _) => if zh { "验收未通过" } else { "Failed" }.into(),
        };
        let short_meta = match (gate_p, gate_n, sim_s) {
            (Some(p), Some(n), Some(t)) => {
                if zh {
                    format!("{p}/{n} 达标 · {t:.1}s")
                } else {
                    format!("{p}/{n} · {t:.1}s")
                }
            }
            (_, _, Some(t)) => format!("{t:.1}s"),
            _ => if zh { "自动验收" } else { "Gate run" }.into(),
        };
        let report_title = if zh {
            format!("验收报告 · {task_title}")
        } else {
            format!("Verification · {task_title}")
        };
        let mut lines = Vec::new();
        if let (Some(p), Some(n)) = (gate_p, gate_n) {
            let rate = result["gate"]["pass_rate"]
                .as_f64()
                .map(|r| r * 100.0)
                .unwrap_or_else(|| if n > 0 { p as f64 * 100.0 / n as f64 } else { 0.0 });
            let gate_req = result["gate"]["gate_ratio"].as_f64().unwrap_or(0.8) * 100.0;
            let noise_cm = result["gate"]["perturb_xy_m"]
                .as_f64()
                .or_else(|| result["gate"]["noise_pos_m"].as_f64())
                .unwrap_or(0.02)
                * 100.0;
            lines.push(if zh {
                format!("多轮扰动测试：{p}/{n} 通过（{rate:.0}% · 门槛 ≥ {gate_req:.0}% · 随机偏差 ±{noise_cm:.1} cm）")
            } else {
                format!("Perturbed trials: {p}/{n} passed ({rate:.0}% · gate ≥ {gate_req:.0}% · ±{noise_cm:.1} cm)")
            });
        }
        let mut safety = Vec::new();
        safety.push(if zh {
            format!("障碍碰撞 {contacts} 次")
        } else {
            format!("{contacts} obstacle contacts")
        });
        if let Some(t) = tilt {
            safety.push(if zh {
                format!("机身最大晃动 {t:.2}°")
            } else {
                format!("peak tilt {t:.2}°")
            });
        }
        if let Some(s) = sim_s {
            safety.push(if zh {
                format!("仿真时长 {s:.1} 秒")
            } else {
                format!("sim {s:.1} s")
            });
        }
        if !safety.is_empty() {
            lines.push(if zh {
                format!("安全与表现：{}", safety.join(" · "))
            } else {
                format!("Safety & stability: {}", safety.join(" · "))
            });
        }
        if let Some(checks) = result["checks"].as_array() {
            for check in checks {
                let c_name = check["name"].as_str().unwrap_or("check");
                let c_ok = check["passed"].as_bool().unwrap_or(false);
                let c_detail = check["detail"].as_str().unwrap_or("");
                let human = humanize_judge_check(c_name, c_detail, c_ok, zh);
                if human.starts_with('✓') || human.starts_with('✗') {
                    lines.push(human);
                } else {
                    lines.push(format!("{} {human}", if c_ok { "✓" } else { "✗" }));
                }
            }
        }
        return (outcome, verdict_badge, short_meta, report_title, lines.join("\n"), sim_s);
    }

    // 2. Stopped or error runs without result.json
    if result.is_null() {
        if stopped {
            return (
                RunOutcome::Stopped,
                if zh { "已中止" } else { "Stopped" }.into(),
                if zh { "手动中止" } else { "Stopped" }.into(),
                if zh {
                    format!("运行记录 · {task_title}")
                } else {
                    format!("Run · {task_title}")
                },
                if zh {
                    "本次仿真由操作员手动中止，未生成最终验收评分。".into()
                } else {
                    "Simulation was stopped by the operator before completion.".into()
                },
                None,
            );
        }
        if let Some(err) = error_doc {
            let msg = err["message"].as_str().unwrap_or("Simulation failed");
            return (
                RunOutcome::Error,
                if zh { "运行出错" } else { "Error" }.into(),
                if zh { "执行异常" } else { "Error" }.into(),
                if zh {
                    format!("运行记录 · {task_title}")
                } else {
                    format!("Run · {task_title}")
                },
                msg.to_owned(),
                None,
            );
        }
        return (
            RunOutcome::Unscored,
            if zh { "未完成" } else { "Incomplete" }.into(),
            if zh { "无最终评分" } else { "Unscored" }.into(),
            if zh {
                format!("运行记录 · {task_title}")
            } else {
                format!("Run · {task_title}")
            },
            if zh {
                "本次仿真尚未写入最终结果文件（可能中途退出）。".into()
            } else {
                "No final result.json was recorded for this run.".into()
            },
            None,
        );
    }

    // 3. Regular table-transfer / standing / joint runs with result.json
    let outcome = match result["task_success"].as_bool() {
        Some(true) => RunOutcome::Passed,
        Some(false) => RunOutcome::Failed,
        None => RunOutcome::Unscored,
    };
    let sim_s = result["sim_time_s"]
        .as_f64()
        .or_else(|| result["physics_ticks"].as_f64().map(|t| t * 0.01))
        .or_else(|| result["steps"].as_f64().map(|s| s * 0.01));
    let picked = result["cubes_picked"].as_u64();
    let placed = result["cubes_placed"].as_u64();
    let total = result["cubes_total"].as_u64();
    let tilt = result["peak_tilt_deg"].as_f64();
    let contacts = result["robot_furniture_contacts"]
        .as_object()
        .map(|m| m.len() as u64)
        .or_else(|| {
            result["environment_contacts"]
                .as_object()
                .map(|m| m.len() as u64)
        })
        .unwrap_or(0);

    let verdict_badge = match (outcome, placed, total) {
        (RunOutcome::Passed, Some(pl), Some(tot)) => {
            if zh {
                format!("已通过 · {pl}/{tot} 放稳")
            } else {
                format!("Passed · {pl}/{tot} placed")
            }
        }
        (RunOutcome::Failed, Some(pl), Some(tot)) => {
            if zh {
                format!("未通过 · {pl}/{tot} 放稳")
            } else {
                format!("Failed · {pl}/{tot} placed")
            }
        }
        (RunOutcome::Passed, _, _) => if zh { "已通过" } else { "Passed" }.into(),
        (RunOutcome::Failed, _, _) => if zh { "未通过" } else { "Failed" }.into(),
        _ => if zh { "未评分" } else { "Unscored" }.into(),
    };

    let short_meta = match (placed, total, sim_s) {
        (Some(pl), Some(tot), Some(s)) => {
            if zh {
                format!("{pl}/{tot} 放稳 · {s:.0}s")
            } else {
                format!("{pl}/{tot} · {s:.0}s")
            }
        }
        (Some(pl), Some(tot), None) => {
            if zh {
                format!("{pl}/{tot} 放稳")
            } else {
                format!("{pl}/{tot} placed")
            }
        }
        (_, _, Some(s)) => format!("{s:.1}s"),
        _ => kind.clone(),
    };

    let report_title = if zh {
        format!("运行报告 · {task_title}")
    } else {
        format!("Run report · {task_title}")
    };

    let mut lines = Vec::new();
    if let (Some(pl), Some(tot)) = (placed, total) {
        let lift_s = picked
            .map(|pk| {
                if zh {
                    format!("（已抓起 {pk}/{tot}）")
                } else {
                    format!(" ({pk}/{tot} lifted)")
                }
            })
            .unwrap_or_default();
        lines.push(if zh {
            format!("任务完成度：目标桌面已放稳 {pl}/{tot} 个物体{lift_s}")
        } else {
            format!("Completion: {pl}/{tot} objects settled on target surface{lift_s}")
        });
    } else if let Some(measured) = result["measured_delta"].as_f64() {
        let req = result["requested_delta"].as_f64().unwrap_or(0.0);
        let joint = result["joint"].as_str().unwrap_or("joint");
        lines.push(if zh {
            format!("关节 {joint}：目标 {req:+.3} rad · 实测 {measured:+.4} rad")
        } else {
            format!("Joint {joint}: target {req:+.3} rad · measured {measured:+.4} rad")
        });
    }
    let mut metrics = Vec::new();
    metrics.push(if zh {
        format!("障碍碰撞 {contacts} 次")
    } else {
        format!("{contacts} obstacle contacts")
    });
    if let Some(t) = tilt {
        metrics.push(if zh {
            format!("峰值倾角 {t:.2}°")
        } else {
            format!("peak tilt {t:.2}°")
        });
    }
    if let Some(s) = sim_s {
        metrics.push(if zh {
            format!("仿真时长 {s:.1} 秒")
        } else {
            format!("sim {s:.1} s")
        });
    }
    if !metrics.is_empty() {
        lines.push(if zh {
            format!("安全与表现：{}", metrics.join(" · "))
        } else {
            format!("Safety & metrics: {}", metrics.join(" · "))
        });
    }
    if let Some(requested) = result["requested"].as_array() {
        let mut item_rows = Vec::new();
        for item in requested.iter().filter_map(|v| v.as_str()) {
            let rec = &result["cubes"][item];
            if rec.is_object() {
                let ok = rec["passed"].as_bool() == Some(true);
                let ticks = rec["table_contact_tail_ticks"].as_u64().unwrap_or(0);
                item_rows.push(if zh {
                    format!(
                        "{} {item} · {}（桌面接触 {ticks}/100 帧）",
                        if ok { "✓" } else { "✗" },
                        if ok { "已放稳" } else { "未完成" }
                    )
                } else {
                    format!(
                        "{} {item} · {} ({ticks}/100 contact ticks)",
                        if ok { "✓" } else { "✗" },
                        if ok { "settled" } else { "incomplete" }
                    )
                });
            }
        }
        lines.extend(item_rows);
    }
    if lines.is_empty() {
        if let Some(reason) = result["reason"].as_str().or_else(|| result["error"].as_str()) {
            lines.push(reason.to_owned());
        }
    }
    (outcome, verdict_badge, short_meta, report_title, lines.join("\n"), sim_s)
}

fn load_survey_scenes(aisle_dir: &Path, zh: bool) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let scenes_root = aisle_dir.join("survey/scenes");
    let Ok(entries) = fs::read_dir(&scenes_root) else {
        return map;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let dir_id = entry.file_name().to_string_lossy().into_owned();
        let mut best: Option<(u64, PathBuf)> = None;
        if let Ok(files) = fs::read_dir(&dir) {
            for f in files.flatten() {
                let p = f.path();
                if p.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let rev = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                if best.as_ref().is_none_or(|(r, _)| rev >= *r) {
                    best = Some((rev, p));
                }
            }
        }
        if let Some((_, path)) = best {
            if let Some(doc) = read_json(&path) {
                let id = doc["id"].as_str().unwrap_or(&dir_id).to_owned();
                let name = doc["name"].as_str().unwrap_or(&id);
                let title = friendly_scene_title(&id, name, zh);
                map.insert(id, title);
            }
        }
    }
    map
}

struct SurveyTaskMeta {
    sha: String,
    scene_id: String,
    scene_title: String,
    robot: String,
    instruction: String,
    target_objects: Vec<String>,
}

fn load_survey_tasks(
    aisle_dir: &Path,
    scene_titles: &mut HashMap<String, String>,
    zh: bool,
) -> HashMap<String, SurveyTaskMeta> {
    let mut map = HashMap::new();
    let tasks_root = aisle_dir.join("survey/tasks");
    let Ok(entries) = fs::read_dir(&tasks_root) else {
        return map;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(sha) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else {
            continue;
        };
        let Some(doc) = read_json(&path) else {
            continue;
        };
        let scene_id = doc["scene"]["id"]
            .as_str()
            .unwrap_or("scene-unbound")
            .to_owned();
        let raw_scene_name = doc["scene"]["name"].as_str().unwrap_or(&scene_id);
        let scene_title = scene_titles
            .entry(scene_id.clone())
            .or_insert_with(|| friendly_scene_title(&scene_id, raw_scene_name, zh))
            .clone();
        let robot = doc["robot"].as_str().unwrap_or("Nano").to_owned();
        let instruction = doc["instruction"].as_str().unwrap_or("").to_owned();
        let target_objects = doc["target_objects"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        map.insert(
            sha.clone(),
            SurveyTaskMeta {
                sha,
                scene_id,
                scene_title,
                robot,
                instruction,
                target_objects,
            },
        );
    }
    map
}

fn load_dora_scenario_titles(aisle_dir: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let dir = aisle_dir.join("dora_skill_factory").join("scenarios");
    let Ok(entries) = fs::read_dir(&dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Some(doc) = read_json(&p) else { continue };
        let id = doc["id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| p.file_stem().and_then(|s| s.to_str()).map(str::to_owned));
        let title = doc["title"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_owned());
        if let (Some(id), Some(title)) = (id, title) {
            map.insert(id, title);
        }
    }
    map
}

fn map_scenario_to_scene(
    scenario_id: &str,
    raw_title: &str,
    scene_titles: &HashMap<String, String>,
    zh: bool,
) -> (String, String) {
    let lower = scenario_id.to_ascii_lowercase();
    let mapped: Option<(&str, &str)> = match lower.as_str() {
        "07_tidybot_living_room_sort" | "08_tidybot_personalized_flip" => {
            Some(("scene-tidy01", "Princeton TidyBot Living Room"))
        }
        "tidybot_01_laundry_sort" => Some(("scene-tidy02", "TidyBot S1 Laundry Room")),
        "tidybot_02_toys_table_box" => Some(("scene-tidy03", "TidyBot S2 Toys & Coffee Table")),
        "tidybot_03_three_shelves" => Some(("scene-tidy04", "TidyBot S3 Three-Section Shelves")),
        "tidybot_04_clothes_bags_snacks" => Some(("scene-tidy05", "TidyBot S4 Clothes Bags Snacks")),
        "tidybot_05_recycling_trash_utensils" => Some(("scene-tidy06", "TidyBot S5 Recycling & Kitchen")),
        "tidybot_06_study_bedroom_drawer" => Some(("scene-tidy07", "TidyBot S6 Study & Bedroom")),
        "tidybot_07_wardrobe_5way" => Some(("scene-tidy08", "TidyBot S7 Wardrobe 5-Way")),
        "tidybot_08_full_5way_sort" => Some(("scene-tidy09", "TidyBot S8 Full Living 5-Way")),
        "tidybot_10_bimanual_tshirt_fold" => {
            Some(("scene-tidy10", "Bimanual T-Shirt Folding Workbench"))
        }
        _ => None,
    };
    if let Some((sid, raw)) = mapped {
        if let Some(title) = scene_titles.get(sid) {
            return (sid.into(), title.clone());
        }
        return (sid.into(), friendly_scene_title(sid, raw, zh));
    }
    let sid = format!("dora-scene:{scenario_id}");
    let title = friendly_scenario_title(scenario_id, raw_title, zh);
    (sid, title)
}

impl ProjectTree {
    /// Load all survey scenes, survey tasks, and run history directories into a single tree.
    pub fn load(aisle_dir: &Path, history: &[PathBuf], zh: bool) -> Self {
        let mut scene_titles = load_survey_scenes(aisle_dir, zh);
        let survey_tasks = load_survey_tasks(aisle_dir, &mut scene_titles, zh);
        let dora_scenario_titles = load_dora_scenario_titles(aisle_dir);

        // scene_id -> (scene_title, BTreeMap<task_key, TaskNode>)
        let mut scene_map: BTreeMap<String, (String, BTreeMap<String, TaskNode>)> = BTreeMap::new();

        // Seed scenes that already have survey tasks so the tree reflects the full workspace.
        for task in survey_tasks.values() {
            let entry = scene_map
                .entry(task.scene_id.clone())
                .or_insert_with(|| (task.scene_title.clone(), BTreeMap::new()));
            let title = friendly_task_title(
                &task.instruction,
                &task.target_objects,
                None,
                "table-transfer",
                zh,
            );
            entry.1.entry(task.sha.clone()).or_insert_with(|| TaskNode {
                key: task.sha.clone(),
                task_sha256: Some(task.sha.clone()),
                scenario_id: None,
                scene_id: task.scene_id.clone(),
                title,
                full_instruction: task.instruction.clone(),
                robot: task.robot.clone(),
                runs: Vec::new(),
                passed_runs: 0,
                newest_idx: None,
            });
        }

        let mut total_runs = 0usize;
        let mut passed_runs = 0usize;

        for (history_idx, dir) in history.iter().enumerate() {
            let dir_name = dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("run")
                .to_owned();
            let result = read_json(&dir.join("result.json")).unwrap_or(Value::Null);
            let controller = read_json(&dir.join("controller.json")).unwrap_or(Value::Null);
            let stopped = dir.join("stopped.json").is_file();
            let error_doc = read_json(&dir.join("error.json"));

            let bound_sha = controller["bound_task_sha256"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let scenario_id = result["scenario_id"]
                .as_str()
                .or_else(|| controller["scenario_id"].as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let kind = result["kind"]
                .as_str()
                .or_else(|| controller["kind"].as_str())
                .unwrap_or("")
                .to_owned();
            let robot = result["robot"]
                .as_str()
                .or_else(|| controller["robot"].as_str())
                .unwrap_or("Nano")
                .to_owned();
            let instruction = controller["task"].as_str().unwrap_or("").to_owned();
            let target_objects: Vec<String> = controller["target_objects"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();

            let (scene_id, scene_title, task_key, task_sha, task_title, full_instr) =
                if let Some(meta) = bound_sha.as_deref().and_then(|s| survey_tasks.get(s)) {
                    let t = friendly_task_title(
                        &meta.instruction,
                        &meta.target_objects,
                        None,
                        &kind,
                        zh,
                    );
                    (
                        meta.scene_id.clone(),
                        meta.scene_title.clone(),
                        meta.sha.clone(),
                        Some(meta.sha.clone()),
                        t,
                        meta.instruction.clone(),
                    )
                } else if let Some(sid) = scenario_id.as_deref() {
                    let raw_title = result["scenario_title"]
                        .as_str()
                        .or_else(|| result["title"].as_str())
                        .or_else(|| controller["title"].as_str())
                        .or_else(|| dora_scenario_titles.get(sid).map(String::as_str))
                        .unwrap_or("");
                    let (sc_id, sc_title) = map_scenario_to_scene(sid, raw_title, &scene_titles, zh);
                    let t = friendly_scenario_title(sid, raw_title, zh);
                    (
                        sc_id,
                        sc_title,
                        format!("dora:{sid}"),
                        None,
                        t,
                        instruction.clone(),
                    )
                } else {
                    let sc_id = "scene-adhoc".to_owned();
                    let sc_title = if zh {
                        "其他未绑定场景".to_owned()
                    } else {
                        "Other / Ad-hoc".to_owned()
                    };
                    let t = friendly_task_title(&instruction, &target_objects, None, &kind, zh);
                    let key = format!("adhoc:{kind}:{t}");
                    (sc_id, sc_title, key, bound_sha.clone(), t, instruction.clone())
                };

            let (outcome, verdict_badge, short_meta, report_title, report_body, sim_time_s) =
                format_run_report(
                    &result,
                    &controller,
                    stopped,
                    error_doc.as_ref(),
                    &task_title,
                    zh,
                );

            let has_3d_replay = dir.join("gpu_frames.json").is_file()
                || dir.join("frame.png").is_file()
                || dir.join("camera").is_dir();
            let has_recording = result["recording"].as_bool() == Some(true);

            total_runs += 1;
            if outcome == RunOutcome::Passed {
                passed_runs += 1;
            }

            let run_node = RunNode {
                history_idx,
                run_number: history_idx + 1,
                dir: dir.clone(),
                dir_name,
                kind,
                robot: robot.clone(),
                outcome,
                verdict_badge,
                short_meta,
                report_title,
                report_body,
                sim_time_s,
                has_3d_replay,
                has_recording,
                scenario_id: scenario_id.clone(),
            };

            let scene_entry = scene_map
                .entry(scene_id.clone())
                .or_insert_with(|| (scene_title, BTreeMap::new()));
            let task_entry = scene_entry
                .1
                .entry(task_key.clone())
                .or_insert_with(|| TaskNode {
                    key: task_key,
                    task_sha256: task_sha,
                    scenario_id,
                    scene_id: scene_id.clone(),
                    title: task_title,
                    full_instruction: full_instr,
                    robot,
                    runs: Vec::new(),
                    passed_runs: 0,
                    newest_idx: None,
                });
            if outcome == RunOutcome::Passed {
                task_entry.passed_runs += 1;
            }
            task_entry.newest_idx = Some(
                task_entry
                    .newest_idx
                    .map_or(history_idx, |prev| prev.max(history_idx)),
            );
            task_entry.runs.push(run_node);
        }

        // Convert maps to sorted vectors: newest runs first, scenes with runs above empty scenes.
        let mut scenes = Vec::with_capacity(scene_map.len());
        for (scene_id, (title, task_map)) in scene_map {
            let mut tasks: Vec<TaskNode> = task_map
                .into_values()
                .map(|mut t| {
                    t.runs.sort_by(|a, b| b.history_idx.cmp(&a.history_idx));
                    t
                })
                .collect();
            // Deduplicate visually identical task titles under the same scene by adding subtle #v suffix
            // when multiple distinct task hashes share the exact same short title.
            let mut title_counts: HashMap<String, usize> = HashMap::new();
            for t in &tasks {
                *title_counts.entry(t.title.clone()).or_insert(0) += 1;
            }
            tasks.sort_by(|a, b| {
                b.newest_idx
                    .cmp(&a.newest_idx)
                    .then_with(|| b.runs.len().cmp(&a.runs.len()))
                    .then_with(|| a.title.cmp(&b.title))
            });
            let mut title_seen: HashMap<String, usize> = HashMap::new();
            for t in &mut tasks {
                if title_counts.get(&t.title).copied().unwrap_or(0) > 1 {
                    let ord = title_seen.entry(t.title.clone()).or_insert(0);
                    *ord += 1;
                    if let Some(sha) = t.task_sha256.as_deref().and_then(|s| s.get(..4)) {
                        t.title = format!("{} ({sha})", t.title);
                    } else {
                        t.title = format!("{} #{ord}", t.title);
                    }
                }
            }

            let sc_total: usize = tasks.iter().map(|t| t.runs.len()).sum();
            let sc_pass: usize = tasks.iter().map(|t| t.passed_runs).sum();
            let sc_newest = tasks.iter().filter_map(|t| t.newest_idx).max();
            scenes.push(SceneNode {
                scene_id,
                title,
                tasks,
                total_runs: sc_total,
                passed_runs: sc_pass,
                newest_idx: sc_newest,
            });
        }

        scenes.sort_by(|a, b| {
            b.newest_idx
                .cmp(&a.newest_idx)
                .then_with(|| b.total_runs.cmp(&a.total_runs))
                .then_with(|| a.title.cmp(&b.title))
        });

        Self {
            scenes,
            total_runs,
            passed_runs,
        }
    }

    pub fn find_run(&self, dir: &Path) -> Option<(&SceneNode, &TaskNode, &RunNode)> {
        for sc in &self.scenes {
            for tk in &sc.tasks {
                for r in &tk.runs {
                    if r.dir == dir {
                        return Some((sc, tk, r));
                    }
                }
            }
        }
        None
    }

    pub fn find_task_by_sha(&self, sha: &str) -> Option<(&SceneNode, &TaskNode)> {
        for sc in &self.scenes {
            for tk in &sc.tasks {
                if tk.task_sha256.as_deref() == Some(sha) {
                    return Some((sc, tk));
                }
            }
        }
        None
    }

    /// Returns all historical runs in `self` belonging to a unified `SceneTaskBrowser` scenario,
    /// newest-first. Matches Dora Gate runs by exact `scenario_id`, Studio saved/active tasks by
    /// normalized instruction or `active_live_task_key`, and falls back to scene-ID match for the
    /// active Studio task so local Nexus runs stay directly accessible under that task.
    pub fn matching_runs_for_scenario<'a>(
        &'a self,
        scenario: &DoraScenarioSummary,
        active_live_task_key: Option<&str>,
    ) -> Vec<(&'a SceneNode, &'a TaskNode, &'a RunNode)> {
        let sc_id = scenario.id.as_str();
        let sc_inst = scenario
            .instruction
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        let sc_scene = scenario
            .scene_name
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let mut seen = HashSet::new();
        let mut out: Vec<(&'a SceneNode, &'a TaskNode, &'a RunNode)> = Vec::new();
        for sc_node in &self.scenes {
            let scene_matches = sc_scene.as_deref().is_some_and(|sn| {
                sc_node.scene_id.eq_ignore_ascii_case(sn)
                    || sc_node.title.to_ascii_lowercase() == sn
            });
            for tk in &sc_node.tasks {
                let tk_inst = tk
                    .full_instruction
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_ascii_lowercase();
                let task_matches_exact = tk.scenario_id.as_deref() == Some(sc_id)
                    || (!sc_inst.is_empty() && !tk_inst.is_empty() && tk_inst == sc_inst)
                    || (scenario.source == ScenarioSource::ActiveStudioTask
                        && active_live_task_key.is_some_and(|k| k == tk.key))
                    || (scenario.source == ScenarioSource::ActiveStudioTask
                        && scene_matches
                        && tk.scenario_id.is_none());

                for run in &tk.runs {
                    let run_matches =
                        task_matches_exact || run.scenario_id.as_deref() == Some(sc_id);
                    if run_matches && seen.insert(run.history_idx) {
                        out.push((sc_node, tk, run));
                    }
                }
            }
        }
        out.sort_by(|a, b| {
            b.2.run_number
                .cmp(&a.2.run_number)
                .then_with(|| b.2.history_idx.cmp(&a.2.history_idx))
        });
        out
    }

    pub fn run_count_for_scenario(
        &self,
        scenario: &DoraScenarioSummary,
        active_live_task_key: Option<&str>,
    ) -> usize {
        self.matching_runs_for_scenario(scenario, active_live_task_key)
            .len()
    }

    pub fn live_context_breadcrumb(
        &self,
        robot: &str,
        plan: &Value,
        zh: bool,
    ) -> (Option<String>, String) {
        if let Some(sha) = plan["bound_task_sha256"].as_str() {
            if let Some((sc, tk)) = self.find_task_by_sha(sha) {
                let tag = if zh { "实时运行台" } else { "Live Run" };
                return (
                    Some(tk.key.clone()),
                    format!("{robot} · {} ▸ {}（{tag}）", sc.title, tk.title),
                );
            }
        }
        if let Some(sid) = plan["scenario_id"].as_str().filter(|s| !s.is_empty()) {
            let raw = plan["scenario_title"]
                .as_str()
                .or_else(|| plan["title"].as_str())
                .unwrap_or("");
            let title = friendly_scenario_title(sid, raw, zh);
            let tag = if zh { "实时运行台" } else { "Live Run" };
            return (Some(format!("dora:{sid}")), format!("{robot} · {title}（{tag}）"));
        }
        let kind = plan["kind"].as_str().unwrap_or("");
        let instr = plan["task"].as_str().unwrap_or("");
        let objs: Vec<String> = plan["target_objects"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        let t = friendly_task_title(instr, &objs, None, kind, zh);
        let tag = if zh { "实时运行台" } else { "Live Run" };
        (None, format!("{robot} · {t}（{tag}）"))
    }

    /// Flatten visible tree rows for `PortalList` rendering given current fold/filter state.
    pub fn visible_rows(
        &self,
        collapsed_scenes: &HashSet<String>,
        collapsed_tasks: &HashSet<String>,
        only_passed: bool,
        selected_run_dir: Option<&Path>,
        in_live_mode: bool,
        active_live_task_key: Option<&str>,
        zh: bool,
    ) -> Vec<TreeRow> {
        let mut rows = Vec::new();
        for sc in &self.scenes {
            if only_passed && sc.passed_runs == 0 {
                continue;
            }
            // Hide scenes with zero runs when filter is active, or keep them collapsed at bottom.
            let expanded = !collapsed_scenes.contains(&sc.scene_id);
            let badge = if sc.total_runs > 0 {
                if zh {
                    format!("{}/{} 通过", sc.passed_runs, sc.total_runs)
                } else {
                    format!("{}/{} pass", sc.passed_runs, sc.total_runs)
                }
            } else if zh {
                format!("{} 任务", sc.tasks.len())
            } else {
                format!("{} task", sc.tasks.len())
            };
            rows.push(TreeRow::Scene {
                scene_id: sc.scene_id.clone(),
                title: sc.title.clone(),
                badge,
                expanded,
                has_runs: sc.total_runs > 0,
            });
            if !expanded {
                continue;
            }
            for tk in &sc.tasks {
                if only_passed && tk.passed_runs == 0 {
                    continue;
                }
                let tk_expanded = !collapsed_tasks.contains(&tk.key);
                let active_live = in_live_mode && active_live_task_key == Some(tk.key.as_str());
                let tk_badge = if tk.runs.is_empty() {
                    if zh { "待运行" } else { "ready" }.into()
                } else if zh {
                    format!("{}/{}", tk.passed_runs, tk.runs.len())
                } else {
                    format!("{}/{}", tk.passed_runs, tk.runs.len())
                };
                rows.push(TreeRow::Task {
                    scene_id: sc.scene_id.clone(),
                    task_key: tk.key.clone(),
                    task_sha256: tk.task_sha256.clone(),
                    scenario_id: tk.scenario_id.clone(),
                    title: tk.title.clone(),
                    badge: tk_badge,
                    expanded: tk_expanded,
                    active_live,
                    newest_history_idx: tk.runs.first().map(|r| r.history_idx),
                });
                if !tk_expanded {
                    continue;
                }
                for run in &tk.runs {
                    if only_passed && run.outcome != RunOutcome::Passed {
                        continue;
                    }
                    let selected = !in_live_mode && selected_run_dir == Some(run.dir.as_path());
                    let label = format!(
                        "{} #{} · {}",
                        run.outcome.symbol(),
                        run.run_number,
                        run.short_meta
                    );
                    rows.push(TreeRow::Run {
                        scene_id: sc.scene_id.clone(),
                        task_key: tk.key.clone(),
                        history_idx: run.history_idx,
                        run_number: run.run_number,
                        label,
                        outcome: run.outcome,
                        selected,
                    });
                }
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn groups_survey_and_dora_runs_into_scene_task_run_tree() {
        let tmp = std::env::temp_dir().join(format!(
            "aisle-project-tree-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("survey/scenes/scene-lab")).unwrap();
        fs::create_dir_all(tmp.join("survey/scenes/scene-tidy01")).unwrap();
        fs::create_dir_all(tmp.join("survey/tasks")).unwrap();

        fs::write(
            tmp.join("survey/scenes/scene-lab/1.json"),
            json!({"id": "scene-lab", "name": "School02", "revision": 1}).to_string(),
        )
        .unwrap();
        fs::write(
            tmp.join("survey/scenes/scene-tidy01/1.json"),
            json!({"id": "scene-tidy01", "name": "Princeton TidyBot Living Room", "revision": 1})
                .to_string(),
        )
        .unwrap();

        let task_sha = "0867cb0b780cc694f7c022d7cdaf7ffa8508fd285575419aaefd6f810a87ca3b";
        fs::write(
            tmp.join(format!("survey/tasks/{task_sha}.json")),
            json!({
                "robot": "Nano",
                "scene": {"id": "scene-lab", "name": "School02"},
                "instruction": "Have Adora Nano pick up the red, blue and green floor cubes individually",
                "target_objects": ["Red floor cube", "Blue floor cube", "Green floor cube"]
            })
            .to_string(),
        )
        .unwrap();

        let run1 = tmp.join("1000-Nano-run");
        let run2 = tmp.join("2000-Nano-run");
        let run3 = tmp.join("3000-Nano-dora-07-tidybot-living-room-sort-run");
        for d in [&run1, &run2, &run3] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(
            run1.join("controller.json"),
            json!({"bound_task_sha256": task_sha, "kind": "table-transfer", "robot": "Nano"})
                .to_string(),
        )
        .unwrap();
        fs::write(
            run1.join("result.json"),
            json!({"kind": "table-transfer", "robot": "Nano", "task_success": false, "cubes_placed": 1, "cubes_total": 3, "physics_ticks": 8500})
                .to_string(),
        )
        .unwrap();

        fs::write(
            run2.join("controller.json"),
            json!({"bound_task_sha256": task_sha, "kind": "table-transfer", "robot": "Nano"})
                .to_string(),
        )
        .unwrap();
        fs::write(
            run2.join("result.json"),
            json!({"kind": "table-transfer", "robot": "Nano", "task_success": true, "cubes_placed": 3, "cubes_total": 3, "physics_ticks": 9200})
                .to_string(),
        )
        .unwrap();

        fs::write(
            run3.join("controller.json"),
            json!({"kind": "dora-gate", "robot": "Nano", "scenario_id": "07_tidybot_living_room_sort"})
                .to_string(),
        )
        .unwrap();
        fs::write(
            run3.join("result.json"),
            json!({
                "kind": "dora-gate",
                "robot": "Nano",
                "scenario_id": "07_tidybot_living_room_sort",
                "task_success": true,
                "sim_time_s": 314.5,
                "contacts_count": 0,
                "peak_tilt_deg": 0.15,
                "gate": {"passed_trials": 4, "trials": 5, "pass_rate": 0.8, "gate_ratio": 0.8, "noise_pos_m": 0.02}
            })
            .to_string(),
        )
        .unwrap();

        let history = vec![run1.clone(), run2.clone(), run3.clone()];
        let tree = ProjectTree::load(&tmp, &history, true);
        assert_eq!(tree.total_runs, 3);
        assert_eq!(tree.passed_runs, 2);
        assert_eq!(tree.scenes.len(), 2);
        // Newest run (TidyBot) scene sorts first.
        assert_eq!(tree.scenes[0].scene_id, "scene-tidy01");
        assert_eq!(tree.scenes[0].passed_runs, 1);
        assert_eq!(tree.scenes[1].scene_id, "scene-lab");
        assert_eq!(tree.scenes[1].total_runs, 2);
        assert_eq!(tree.scenes[1].passed_runs, 1);
        // Runs within School02 sort newest first (#2 then #1).
        assert_eq!(tree.scenes[1].tasks[0].runs[0].run_number, 2);
        assert_eq!(tree.scenes[1].tasks[0].runs[1].run_number, 1);

        let (sc, tk, r) = tree.find_run(&run3).expect("tidybot run linked");
        assert_eq!(sc.scene_id, "scene-tidy01");
        assert!(tk.title.contains("TidyBot"));
        assert_eq!(r.outcome, RunOutcome::Passed);
        assert!(r.verdict_badge.contains("4/5"));

        // Collapse scene-lab and verify rows hide its children.
        let mut collapsed_scenes = HashSet::new();
        collapsed_scenes.insert("scene-lab".into());
        let rows = tree.visible_rows(
            &collapsed_scenes,
            &HashSet::new(),
            false,
            Some(&run3),
            false,
            None,
            true,
        );
        // scene-tidy01 (3 rows: Scene + Task + Run) + scene-lab (1 collapsed Scene row) = 4
        assert_eq!(rows.len(), 4);

        // Filter only_passed without collapse hides failed run #1.
        let passed_rows = tree.visible_rows(
            &HashSet::new(),
            &HashSet::new(),
            true,
            Some(&run3),
            false,
            None,
            true,
        );
        let run_numbers: Vec<usize> = passed_rows
            .iter()
            .filter_map(|row| match row {
                TreeRow::Run { run_number, .. } => Some(*run_number),
                _ => None,
            })
            .collect();
        assert_eq!(run_numbers, vec![3, 2]);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn custom_unseen_tidybot_scenario_never_has_blank_title_or_wrong_scene() {
        let tmp = std::env::temp_dir().join(format!(
            "aisle_project_tree_custom_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let run1 = tmp.join("001-unseen-loft");
        let scenarios_dir = tmp.join("dora_skill_factory/scenarios");
        fs::create_dir_all(&run1).unwrap();
        fs::create_dir_all(&scenarios_dir).unwrap();

        fs::write(
            scenarios_dir.join("tidybot_gen_unseen_loft.json"),
            json!({
                "id": "tidybot_gen_unseen_loft",
                "title": "Loft Unseen Generalization (Place + Toss + Push)"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            run1.join("controller.json"),
            json!({
                "kind": "dora-gate",
                "robot": "Nano",
                "scenario_id": "tidybot_gen_unseen_loft",
                "title": "Loft Unseen Generalization (Place + Toss + Push)"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            run1.join("result.json"),
            json!({
                "kind": "dora-gate",
                "robot": "Nano",
                "scenario_id": "tidybot_gen_unseen_loft",
                "title": "Loft Unseen Generalization (Place + Toss + Push)",
                "task_success": false
            })
            .to_string(),
        )
        .unwrap();

        let tree = ProjectTree::load(&tmp, &[run1.clone()], true);
        let (sc, tk, _) = tree.find_run(&run1).expect("unseen loft linked");
        assert_ne!(sc.scene_id, "scene-tidy01");
        assert!(sc.title.contains("Loft Unseen"));
        assert!(!tk.title.trim().is_empty());
        assert!(tk.title.contains("Loft Unseen"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn matches_dora_and_studio_runs_for_unified_browser_scenarios() {
        let tmp = std::env::temp_dir().join(format!(
            "aisle_project_tree_match_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("survey/scenes/room-table-cube-01")).unwrap();
        fs::create_dir_all(tmp.join("survey/tasks")).unwrap();
        fs::write(
            tmp.join("survey/scenes/room-table-cube-01/1.json"),
            json!({"id": "room-table-cube-01", "name": "room-table-cube-01", "revision": 1})
                .to_string(),
        )
        .unwrap();
        let sha = "abcdef1234567890";
        fs::write(
            tmp.join(format!("survey/tasks/{sha}.json")),
            json!({
                "robot": "Nano",
                "scene": {"id": "room-table-cube-01", "name": "room-table-cube-01"},
                "instruction": "Collect all six floor cubes onto the table",
                "target_objects": ["Red cube"]
            })
            .to_string(),
        )
        .unwrap();

        let local_run = tmp.join("1000-Nano-run");
        let dora_run = tmp.join("2000-Nano-dora-unseen-run");
        fs::create_dir_all(&local_run).unwrap();
        fs::create_dir_all(&dora_run).unwrap();
        fs::write(
            local_run.join("controller.json"),
            json!({"bound_task_sha256": sha, "kind": "table-transfer", "robot": "Nano"}).to_string(),
        )
        .unwrap();
        fs::write(
            local_run.join("result.json"),
            json!({"kind": "table-transfer", "robot": "Nano", "task_success": true, "cubes_placed": 6, "cubes_total": 6})
                .to_string(),
        )
        .unwrap();
        fs::write(
            dora_run.join("controller.json"),
            json!({"kind": "dora-gate", "robot": "Nano", "scenario_id": "tidybot_gen_unseen_loft"})
                .to_string(),
        )
        .unwrap();
        fs::write(
            dora_run.join("result.json"),
            json!({"kind": "dora-gate", "robot": "Nano", "scenario_id": "tidybot_gen_unseen_loft", "task_success": true})
                .to_string(),
        )
        .unwrap();

        let tree = ProjectTree::load(&tmp, &[local_run.clone(), dora_run.clone()], true);

        let studio_sc = DoraScenarioSummary {
            id: "task_collect".into(),
            title: "Collect cubes".into(),
            instruction: "Collect all six floor cubes onto the table".into(),
            scenario_path: tmp.join("task_collect.json"),
            source: ScenarioSource::ActiveStudioTask,
            scene_name: Some("room-table-cube-01".into()),
            physics_engine: "nexus".into(),
            runner_manifest: None,
            object_count: 10,
            dynamic_objects: vec!["Red cube".into()],
            predicate_names: vec![],
            training_run_count: 0,
            frozen: None,
        };
        let dora_sc = DoraScenarioSummary {
            id: "tidybot_gen_unseen_loft".into(),
            title: "Unseen Loft".into(),
            instruction: "Sort items in loft".into(),
            scenario_path: tmp.join("unseen.json"),
            source: ScenarioSource::CustomScenario,
            scene_name: None,
            physics_engine: "nexus".into(),
            runner_manifest: None,
            object_count: 9,
            dynamic_objects: vec![],
            predicate_names: vec![],
            training_run_count: 1,
            frozen: None,
        };

        let m_studio = tree.matching_runs_for_scenario(&studio_sc, Some(sha));
        assert_eq!(m_studio.len(), 1);
        assert_eq!(m_studio[0].2.dir, local_run);

        let m_dora = tree.matching_runs_for_scenario(&dora_sc, Some(sha));
        assert_eq!(m_dora.len(), 1);
        assert_eq!(m_dora[0].2.dir, dora_run);

        let _ = fs::remove_dir_all(&tmp);
    }
}
