//! First-class RSI Experiment Definition (`experiment_spec.json`), template library,
//! real CLI compilation, disk-backed Round×Trial Gate matrix aggregation, failure root-cause
//! taxonomy, and L2 `plan.json` structural diff engine.
//!
//! Every single field in `RsiExperimentSpec` compiles 1-to-1 to real `dora_skill_factory`
//! CLI flags or real `RsiWorkerPool` scheduling behavior — zero unbacked UI toggles.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::dora_factory::{self, DoraScenarioSummary};

pub const EXPERIMENT_SPEC_SCHEMA: &str = "dorobot.rsi.experiment_spec/1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RsiExperimentSpec {
    #[serde(default = "default_schema")]
    pub schema: String,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub created_at_ms: u64,
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default)]
    pub is_template: bool,
    /// Scenario IDs bound to this experiment (1 = single-scenario breakthrough, >1 = multi-scenario queue).
    pub scenarios: Vec<String>,
    /// `"l2"` (zero-compile composable DAG) or `"l1"` (pure-Rust source synthesis).
    #[serde(default = "default_arch")]
    pub architecture: String,
    /// `"codex"` | `"agy"` | `"claude"` | `"octos"`.
    #[serde(default = "default_agent")]
    pub outer_agent: String,
    /// `"auto"` | `"low"` | `"medium"` | `"high"` | `"xhigh"`.
    #[serde(default = "default_effort")]
    pub reasoning_effort: String,
    /// L1 distill mode (`"auto"` | `"agent"` | `"deterministic"`).
    #[serde(default = "default_distill")]
    pub distill_mode: String,
    /// `"rust"` | `"vlm-dryrun"` | `"vlm"`.
    #[serde(default = "default_perception")]
    pub perception_mode: String,
    /// `"sim"` | `"real-nano-mock"` | `"real-nano"`.
    #[serde(default = "default_target")]
    pub execution_target: String,
    #[serde(default = "default_max_rounds")]
    pub max_rounds: usize,
    #[serde(default = "default_explore_rounds")]
    pub explore_rounds: usize,
    /// Seed Round 1 from existing frozen `plan.json` (L2) if available.
    #[serde(default = "default_true")]
    pub warm_start: bool,
    /// Ramp perturbation across rounds (`R1 50% -> R2 75% -> R3+ 100%`) with mandatory 100% confirmation gate before freeze.
    #[serde(default)]
    pub curriculum: bool,
    #[serde(default = "default_gate_trials")]
    pub gate_trials: usize,
    #[serde(default = "default_gate_ratio")]
    pub gate_ratio: f64,
    #[serde(default = "default_perturb_xy")]
    pub perturb_xy_m: f64,
    #[serde(default = "default_perturb_yaw")]
    pub perturb_yaw_deg: f64,
    #[serde(default = "default_true")]
    pub early_stop: bool,
    /// Record MP4 via ffmpeg in addition to always-on lightweight `gpu_frames.json`.
    #[serde(default)]
    pub record_mp4: bool,
    /// Auto-freeze skill package when Gate passes (`false` passes `--no-freeze`).
    #[serde(default = "default_true")]
    pub auto_freeze: bool,
    /// Enable anti-cheat ARP v2 ExplorationProxy during L2 RSI (`--rsi`).
    #[serde(default = "default_true")]
    pub enable_arp_probe: bool,
    /// Independent read-only multimodal Gate Evaluator (`"octos"` | `"codex"` | `"none"`).
    #[serde(default = "default_evaluator")]
    pub gate_evaluator: String,
    /// Run single-rule/sub-step fast fail-fast check before full multi-object Gate (`--substep-fast-verify`).
    #[serde(default = "default_true")]
    pub substep_fast_verify: bool,
    /// After freezing L2 skill, automatically run shifted-variant Student generalization Gate (`--student-generalize`).
    #[serde(default)]
    pub student_generalize: bool,
    /// Max concurrent worker slots (`1..=4`, ports `:8766..=:8769`).
    #[serde(default = "default_max_workers")]
    pub max_workers: usize,
}

fn default_schema() -> String {
    EXPERIMENT_SPEC_SCHEMA.to_owned()
}
fn default_arch() -> String {
    "l2".to_owned()
}
fn default_agent() -> String {
    "codex".to_owned()
}
fn default_effort() -> String {
    "high".to_owned()
}
fn default_distill() -> String {
    "auto".to_owned()
}
fn default_perception() -> String {
    "rust".to_owned()
}
fn default_target() -> String {
    "sim".to_owned()
}
fn default_max_rounds() -> usize {
    4
}
fn default_explore_rounds() -> usize {
    2
}
fn default_gate_trials() -> usize {
    5
}
fn default_gate_ratio() -> f64 {
    0.80
}
fn default_perturb_xy() -> f64 {
    0.02
}
fn default_perturb_yaw() -> f64 {
    3.0
}
fn default_max_workers() -> usize {
    2
}
fn default_true() -> bool {
    true
}
fn default_evaluator() -> String {
    "octos".to_owned()
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn sanitize_exp_id(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    let clean = out.trim_matches('_').to_owned();
    if clean.is_empty() {
        format!("exp_{}", now_unix_ms() / 1000)
    } else {
        clean.chars().take(48).collect()
    }
}

impl RsiExperimentSpec {
    pub fn normalized(&self) -> Self {
        let mut s = self.clone();
        if s.schema.trim().is_empty() {
            s.schema = EXPERIMENT_SPEC_SCHEMA.to_owned();
        }
        s.id = sanitize_exp_id(&s.id);
        if s.name.trim().is_empty() {
            s.name = s.id.clone();
        }
        s.architecture = if s.architecture.eq_ignore_ascii_case("l1") {
            "l1".to_owned()
        } else {
            "l2".to_owned()
        };
        s.max_rounds = s.max_rounds.clamp(1, 12);
        s.explore_rounds = s.explore_rounds.clamp(1, 6);
        s.gate_trials = s.gate_trials.clamp(1, 20);
        s.gate_ratio = s.gate_ratio.clamp(0.50, 1.0);
        s.perturb_xy_m = s.perturb_xy_m.clamp(0.0, 0.15);
        s.perturb_yaw_deg = s.perturb_yaw_deg.clamp(0.0, 30.0);
        s.gate_evaluator = match s.gate_evaluator.trim().to_ascii_lowercase().as_str() {
            "codex" => "codex".to_owned(),
            "none" | "off" | "disabled" => "none".to_owned(),
            _ => "octos".to_owned(),
        };
        s.max_workers = s.max_workers.clamp(1, 4);
        // Deduplicate scenarios while keeping order
        let mut seen = std::collections::BTreeSet::new();
        s.scenarios.retain(|id| !id.trim().is_empty() && seen.insert(id.clone()));
        s
    }

    pub fn new_draft(scenarios: Vec<String>, zh: bool) -> Self {
        let ts = now_unix_ms();
        let suffix = (ts / 1000) % 100_000;
        Self {
            schema: EXPERIMENT_SPEC_SCHEMA.to_owned(),
            id: format!("exp_{suffix}"),
            name: if zh {
                format!("EXP-{suffix} 自进化实验")
            } else {
                format!("EXP-{suffix} RSI Experiment")
            },
            created_at_ms: ts,
            updated_at_ms: ts,
            is_template: false,
            scenarios,
            architecture: "l2".to_owned(),
            outer_agent: "codex".to_owned(),
            reasoning_effort: "high".to_owned(),
            distill_mode: "auto".to_owned(),
            perception_mode: "rust".to_owned(),
            execution_target: "sim".to_owned(),
            max_rounds: 4,
            explore_rounds: 2,
            warm_start: true,
            curriculum: false,
            gate_trials: 5,
            gate_ratio: 0.80,
            perturb_xy_m: 0.02,
            perturb_yaw_deg: 3.0,
            early_stop: true,
            record_mp4: false,
            auto_freeze: true,
            enable_arp_probe: true,
            gate_evaluator: "octos".to_owned(),
            substep_fast_verify: true,
            student_generalize: false,
            max_workers: 2,
        }
    }

    pub fn clone_as_new_draft(&self, zh: bool) -> Self {
        let ts = now_unix_ms();
        let suffix = (ts / 1000) % 100_000;
        let mut c = self.normalized();
        c.id = format!("exp_{suffix}");
        c.name = if zh {
            format!("{} (克隆)", self.name.trim())
        } else {
            format!("{} (Clone)", self.name.trim())
        };
        c.created_at_ms = ts;
        c.updated_at_ms = ts;
        c.is_template = false;
        c
    }

    pub fn min_required_passes(&self) -> usize {
        ((self.gate_trials as f64) * self.gate_ratio)
            .ceil()
            .clamp(1.0, self.gate_trials as f64) as usize
    }

    /// Compiles only the experiment-specific flags (meant to pass into
    /// `dora_factory::build_orchestrate_command(studio_root, arena_url, &extra)`).
    pub fn compile_extra_args(
        &self,
        scenario_id: &str,
        scenario_path: Option<&Path>,
    ) -> Vec<String> {
        let s = self.normalized();
        let mut args = vec![
            "--experiment-id".to_owned(),
            s.id.clone(),
            "--scenario".to_owned(),
            scenario_id.to_owned(),
        ];
        if let Some(p) = scenario_path.filter(|p| p.is_file()) {
            args.push("--scenario-file".to_owned());
            args.push(p.to_string_lossy().into_owned());
        }
        if s.architecture == "l2" {
            args.push("--l2".to_owned());
            args.push("--l2-compose-agent".to_owned());
            if s.enable_arp_probe {
                args.push("--rsi".to_owned());
            }
            if s.substep_fast_verify {
                args.push("--substep-fast-verify".to_owned());
            }
            args.push("--perception-mode".to_owned());
            args.push(s.perception_mode.clone());
            args.push("--target".to_owned());
            args.push(s.execution_target.clone());
        } else {
            args.push("--rsi".to_owned());
            args.push("--explore-rounds".to_owned());
            args.push(s.explore_rounds.to_string());
            args.push("--distill-mode".to_owned());
            args.push(s.distill_mode.clone());
        }
        if s.gate_evaluator != "none" {
            args.push("--gate-evaluator".to_owned());
            args.push(s.gate_evaluator.clone());
        }
        if s.student_generalize {
            args.push("--student-generalize".to_owned());
        }
        args.push("--outer-agent".to_owned());
        args.push(s.outer_agent.clone());
        if !s.reasoning_effort.is_empty() && s.reasoning_effort != "auto" {
            args.push("--reasoning-effort".to_owned());
            args.push(s.reasoning_effort.clone());
        }
        args.push("--max-rounds".to_owned());
        args.push(s.max_rounds.to_string());
        args.push("--gate-trials".to_owned());
        args.push(s.gate_trials.to_string());
        args.push("--gate-ratio".to_owned());
        args.push(format!("{:.2}", s.gate_ratio));
        args.push("--gate-perturb-xy".to_owned());
        args.push(format!("{:.3}", s.perturb_xy_m));
        args.push("--gate-perturb-yaw-deg".to_owned());
        args.push(format!("{:.1}", s.perturb_yaw_deg));
        if !s.early_stop {
            args.push("--no-gate-early-stop".to_owned());
        }
        if s.curriculum {
            args.push("--gate-curriculum".to_owned());
        }
        if s.warm_start {
            args.push("--warm-start".to_owned());
        }
        if s.record_mp4 {
            args.push("--record-video".to_owned());
        }
        if !s.auto_freeze {
            args.push("--no-freeze".to_owned());
        }
        args
    }

    /// Compiles this Experiment Spec + target scenario into full standalone CLI arguments.
    pub fn compile_cli_args(
        &self,
        scenario_id: &str,
        scenario_path: Option<&Path>,
        studio_root: &Path,
        aisle_root: &Path,
        arena_url: &str,
    ) -> Vec<String> {
        let user_factory = dora_factory::user_factory_dir_in(aisle_root);
        let mut args = vec![
            "--studio-root".to_owned(),
            studio_root.to_string_lossy().into_owned(),
            "--workspace-dir".to_owned(),
            user_factory.to_string_lossy().into_owned(),
            "--evidence-dir".to_owned(),
            aisle_root.to_string_lossy().into_owned(),
            "--arena".to_owned(),
            arena_url.to_owned(),
        ];
        args.extend(self.compile_extra_args(scenario_id, scenario_path));
        args
    }

    pub fn format_cli_preview(&self) -> String {
        let s = self.normalized();
        let sc = s
            .scenarios
            .first()
            .map(String::as_str)
            .unwrap_or("<scenario_id>");
        let mut parts = vec!["dora_skill_factory".to_owned()];
        parts.push(format!("--experiment-id {}", s.id));
        parts.push(format!("--scenario {sc}"));
        if s.architecture == "l2" {
            let mut l2_flags = "--l2 --l2-compose-agent".to_owned();
            if s.enable_arp_probe {
                l2_flags.push_str(" --rsi");
            }
            if s.substep_fast_verify {
                l2_flags.push_str(" --substep-fast-verify");
            }
            parts.push(l2_flags);
            parts.push(format!(
                "--perception-mode {} --target {}",
                s.perception_mode, s.execution_target
            ));
        } else {
            parts.push(format!(
                "--rsi --explore-rounds {} --distill-mode {}",
                s.explore_rounds, s.distill_mode
            ));
        }
        if s.gate_evaluator != "none" {
            parts.push(format!("--gate-evaluator {}", s.gate_evaluator));
        }
        if s.student_generalize {
            parts.push("--student-generalize".to_owned());
        }
        parts.push(format!("--outer-agent {}", s.outer_agent));
        if s.reasoning_effort != "auto" {
            parts.push(format!("--reasoning-effort {}", s.reasoning_effort));
        }
        parts.push(format!(
            "--max-rounds {} --gate-trials {} --gate-ratio {:.2}",
            s.max_rounds, s.gate_trials, s.gate_ratio
        ));
        parts.push(format!(
            "--gate-perturb-xy {:.3} --gate-perturb-yaw-deg {:.1}",
            s.perturb_xy_m, s.perturb_yaw_deg
        ));
        if s.warm_start {
            parts.push("--warm-start".to_owned());
        }
        if s.curriculum {
            parts.push("--gate-curriculum".to_owned());
        }
        if !s.early_stop {
            parts.push("--no-gate-early-stop".to_owned());
        }
        if s.record_mp4 {
            parts.push("--record-video".to_owned());
        }
        if !s.auto_freeze {
            parts.push("--no-freeze".to_owned());
        }
        parts.join(" \\\n  ")
    }
}

#[derive(Clone, Debug)]
pub struct SpecValidationReport {
    pub ok: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub max_total_trials: usize,
    pub est_trials_min: usize,
    pub est_trials_max: usize,
    pub judge_ready_count: usize,
    pub scenario_count: usize,
    pub cli_preview: String,
}

pub fn validate_spec(
    spec: &RsiExperimentSpec,
    catalog: &[DoraScenarioSummary],
    zh: bool,
) -> SpecValidationReport {
    let s = spec.normalized();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    if s.scenarios.is_empty() {
        errors.push(if zh {
            "至少选择 1 个目标场景/任务".into()
        } else {
            "Select at least 1 target scenario/task".into()
        });
    }

    let mut judge_ready = 0usize;
    for sid in &s.scenarios {
        if let Some(sc) = catalog.iter().find(|c| &c.id == sid) {
            if !sc.predicate_names.is_empty() {
                judge_ready += 1;
            } else {
                warnings.push(if zh {
                    format!("场景 {sid} 缺少显式裁判谓词，将使用默认安全裁判")
                } else {
                    format!("Scenario {sid} has no explicit judge predicates; safety defaults apply")
                });
            }
        } else {
            errors.push(if zh {
                format!("未在场景库中找到：{sid}")
            } else {
                format!("Scenario not found in catalog: {sid}")
            });
        }
    }

    if s.curriculum && s.max_rounds < 2 {
        warnings.push(if zh {
            "开启了课程式渐进扰动，但最大轮次为 1，将直接按 100% 扰动验收".into()
        } else {
            "Curriculum perturbation enabled with max_rounds=1; will run full 100% gate directly".into()
        });
    }

    let sc_n = s.scenarios.len();
    let max_total = sc_n * s.max_rounds * s.gate_trials;
    let est_min = if sc_n == 0 {
        0
    } else if s.early_stop {
        (max_total / 3).max(sc_n * s.min_required_passes())
    } else {
        (max_total / 2).max(sc_n * s.gate_trials)
    };
    let est_max = if s.early_stop {
        ((max_total as f64) * 0.72).ceil() as usize
    } else {
        max_total
    };

    SpecValidationReport {
        ok: errors.is_empty(),
        errors,
        warnings,
        max_total_trials: max_total,
        est_trials_min: est_min.min(max_total),
        est_trials_max: est_max.min(max_total),
        judge_ready_count: judge_ready,
        scenario_count: sc_n,
        cli_preview: s.format_cli_preview(),
    }
}

pub fn builtin_templates(zh: bool) -> Vec<RsiExperimentSpec> {
    vec![
        RsiExperimentSpec {
            schema: EXPERIMENT_SPEC_SCHEMA.to_owned(),
            id: "tpl_standard_robust".to_owned(),
            name: if zh {
                "标准稳健 (±2cm · 80%)".into()
            } else {
                "Standard Robust (±2cm · 80%)".into()
            },
            created_at_ms: 0,
            updated_at_ms: 0,
            is_template: true,
            scenarios: Vec::new(),
            architecture: "l2".to_owned(),
            outer_agent: "codex".to_owned(),
            reasoning_effort: "high".to_owned(),
            distill_mode: "auto".to_owned(),
            perception_mode: "rust".to_owned(),
            execution_target: "sim".to_owned(),
            max_rounds: 4,
            explore_rounds: 2,
            warm_start: true,
            curriculum: false,
            gate_trials: 5,
            gate_ratio: 0.80,
            perturb_xy_m: 0.02,
            perturb_yaw_deg: 3.0,
            early_stop: true,
            record_mp4: false,
            auto_freeze: true,
            enable_arp_probe: true,
            gate_evaluator: "octos".to_owned(),
            substep_fast_verify: true,
            student_generalize: false,
            max_workers: 2,
        },
        RsiExperimentSpec {
            schema: EXPERIMENT_SPEC_SCHEMA.to_owned(),
            id: "tpl_strong_generalization".to_owned(),
            name: if zh {
                "强泛化课程 (±4cm ±5°)".into()
            } else {
                "Strong Generalization (±4cm ±5°)".into()
            },
            created_at_ms: 0,
            updated_at_ms: 0,
            is_template: true,
            scenarios: Vec::new(),
            architecture: "l2".to_owned(),
            outer_agent: "codex".to_owned(),
            reasoning_effort: "high".to_owned(),
            distill_mode: "auto".to_owned(),
            perception_mode: "rust".to_owned(),
            execution_target: "sim".to_owned(),
            max_rounds: 4,
            explore_rounds: 2,
            warm_start: true,
            curriculum: true,
            gate_trials: 5,
            gate_ratio: 0.80,
            perturb_xy_m: 0.04,
            perturb_yaw_deg: 5.0,
            early_stop: true,
            record_mp4: false,
            auto_freeze: true,
            enable_arp_probe: true,
            gate_evaluator: "octos".to_owned(),
            substep_fast_verify: true,
            student_generalize: true,
            max_workers: 2,
        },
        RsiExperimentSpec {
            schema: EXPERIMENT_SPEC_SCHEMA.to_owned(),
            id: "tpl_deep_l2_xhigh".to_owned(),
            name: if zh {
                "深度推理 L2 (xhigh)".into()
            } else {
                "Deep Reasoning L2 (xhigh)".into()
            },
            created_at_ms: 0,
            updated_at_ms: 0,
            is_template: true,
            scenarios: Vec::new(),
            architecture: "l2".to_owned(),
            outer_agent: "codex".to_owned(),
            reasoning_effort: "xhigh".to_owned(),
            distill_mode: "auto".to_owned(),
            perception_mode: "rust".to_owned(),
            execution_target: "sim".to_owned(),
            max_rounds: 5,
            explore_rounds: 3,
            warm_start: false,
            curriculum: true,
            gate_trials: 5,
            gate_ratio: 0.80,
            perturb_xy_m: 0.03,
            perturb_yaw_deg: 4.0,
            early_stop: false,
            record_mp4: false,
            auto_freeze: true,
            enable_arp_probe: true,
            gate_evaluator: "codex".to_owned(),
            substep_fast_verify: true,
            student_generalize: true,
            max_workers: 2,
        },
    ]
}

pub fn experiments_root(aisle_root: &Path) -> PathBuf {
    dora_factory::user_factory_dir_in(aisle_root).join("experiments")
}

pub fn templates_root(aisle_root: &Path) -> PathBuf {
    experiments_root(aisle_root).join("templates")
}

fn write_json_atomic<T: Serialize>(path: &Path, val: &T) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(val).map_err(io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(tmp, path)
}

pub fn save_experiment_spec(aisle_root: &Path, spec: &RsiExperimentSpec) -> io::Result<PathBuf> {
    let mut s = spec.normalized();
    let now = now_unix_ms();
    if s.created_at_ms == 0 {
        s.created_at_ms = now;
    }
    s.updated_at_ms = now;
    s.is_template = false;
    let path = experiments_root(aisle_root)
        .join(&s.id)
        .join("experiment_spec.json");
    write_json_atomic(&path, &s)?;
    Ok(path)
}

pub fn save_template_spec(aisle_root: &Path, spec: &RsiExperimentSpec) -> io::Result<PathBuf> {
    let mut s = spec.normalized();
    s.is_template = true;
    s.updated_at_ms = now_unix_ms();
    let path = templates_root(aisle_root).join(format!("{}.json", s.id));
    write_json_atomic(&path, &s)?;
    Ok(path)
}

pub fn list_templates(aisle_root: &Path, zh: bool) -> Vec<RsiExperimentSpec> {
    let mut out = builtin_templates(zh);
    let dir = templates_root(aisle_root);
    if let Ok(entries) = fs::read_dir(&dir) {
        let mut custom = Vec::new();
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(mut spec) = serde_json::from_str::<RsiExperimentSpec>(&raw) {
                    spec.is_template = true;
                    custom.push(spec);
                }
            }
        }
        custom.sort_by(|a, b| a.name.cmp(&b.name));
        out.extend(custom);
    }
    out
}

// ============================================================================
// Real Disk Analytics: Round × Trial Gate Matrix, Failure Taxonomy & Plan Diff
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FailureCategory {
    PathBlocked,
    GraspOrManip,
    SafetyCollisionOrTilt,
    TimeoutOrRuntime,
    OtherCheck,
}

impl FailureCategory {
    pub fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::PathBlocked, true) => "路径规划无解 (skill_safe_nav)",
            (Self::PathBlocked, false) => "Path Blocked (skill_safe_nav)",
            (Self::GraspOrManip, true) => "抓取 / 放置未达标 (manip)",
            (Self::GraspOrManip, false) => "Grasp / Placement Miss",
            (Self::SafetyCollisionOrTilt, true) => "碰撞 / 倾角超限 (safety)",
            (Self::SafetyCollisionOrTilt, false) => "Collision / Tilt Limit",
            (Self::TimeoutOrRuntime, true) => "超时 / 进程异常 (runtime)",
            (Self::TimeoutOrRuntime, false) => "Timeout / Process Error",
            (Self::OtherCheck, true) => "其他裁判校验未通过",
            (Self::OtherCheck, false) => "Other Judge Check Failed",
        }
    }

    pub fn short_chip(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::PathBlocked, true) => "路径受阻",
            (Self::PathBlocked, false) => "No Path",
            (Self::GraspOrManip, true) => "抓取/放置",
            (Self::GraspOrManip, false) => "Manip",
            (Self::SafetyCollisionOrTilt, true) => "碰撞/倾角",
            (Self::SafetyCollisionOrTilt, false) => "Collision",
            (Self::TimeoutOrRuntime, true) => "超时/异常",
            (Self::TimeoutOrRuntime, false) => "Timeout",
            (Self::OtherCheck, true) => "未达标",
            (Self::OtherCheck, false) => "Failed",
        }
    }
}

pub fn classify_trial_failure(
    failed_checks: &[String],
    log_tail: &str,
    contacts_count: usize,
    peak_tilt_deg: f64,
    timed_out: bool,
    dora_rc: i32,
) -> FailureCategory {
    let hay = format!(
        "{}\n{}",
        failed_checks.join("\n"),
        log_tail
    )
    .to_ascii_lowercase();
    if hay.contains("no collision-free path")
        || hay.contains("skill_safe_nav")
        || hay.contains("nav_plan")
        || hay.contains("path blocked")
        || hay.contains("unreachable")
    {
        return FailureCategory::PathBlocked;
    }
    if contacts_count > 0
        || peak_tilt_deg >= 5.0
        || hay.contains("collision")
        || hay.contains("forbidden_contact")
        || hay.contains("wheel_guard")
        || hay.contains("tilt")
    {
        return FailureCategory::SafetyCollisionOrTilt;
    }
    if timed_out
        || dora_rc == 124
        || hay.contains("timed out")
        || hay.contains("panicked")
        || hay.contains("arena offline")
    {
        return FailureCategory::TimeoutOrRuntime;
    }
    if hay.contains("grasp")
        || hay.contains("placed")
        || hay.contains("tossed")
        || hay.contains("pushed")
        || hay.contains("on_surface")
        || hay.contains("slip")
        || hay.contains("manip")
    {
        return FailureCategory::GraspOrManip;
    }
    FailureCategory::OtherCheck
}

#[derive(Clone, Debug)]
pub struct RsiTrialCell {
    pub trial: usize,
    pub passed: bool,
    pub ticks: u64,
    pub sim_time_s: f64,
    pub wall_time_s: f64,
    pub contacts_count: usize,
    pub peak_tilt_deg: f64,
    pub timed_out: bool,
    pub dora_rc: i32,
    pub nominal: bool,
    pub perturb_label: String,
    pub failure_category: Option<FailureCategory>,
    pub failed_checks: Vec<String>,
    pub log_tail: String,
    pub trial_dir: PathBuf,
    pub gpu_frames_path: Option<PathBuf>,
    pub log_path: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct EvaluatorSummary {
    pub verdict: String,
    pub score: Option<u64>,
    pub critique: String,
    pub evaluator_agent: String,
    pub report_path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct StudentGeneralizationSummary {
    pub passed_variants: usize,
    pub total_variants: usize,
    pub pass_rate: f64,
    pub student_runtime: String,
    pub offline_ready: bool,
    pub report_path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct RsiRoundRecord {
    pub round: usize,
    pub scenario_id: String,
    pub arch: String,
    pub run_dir: PathBuf,
    pub trials_requested: usize,
    pub trials_executed: usize,
    pub passed_count: usize,
    pub pass_rate: f64,
    pub gate_ratio: f64,
    pub gate_passed: bool,
    pub early_stopped: bool,
    pub perturb_xy_m: f64,
    pub perturb_yaw_deg: f64,
    pub trials: Vec<RsiTrialCell>,
    pub plan_path: Option<PathBuf>,
    pub code_path: Option<PathBuf>,
    pub dataflow_path: Option<PathBuf>,
    pub evaluator: Option<EvaluatorSummary>,
    pub arp_probe_steps: usize,
    pub mtime_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RsiExperimentStatus {
    Draft,
    Running,
    Frozen,
    Passed,
    Failed,
}

#[derive(Clone, Debug)]
pub struct RsiExperimentRecord {
    pub id: String,
    pub name: String,
    pub is_legacy: bool,
    pub spec: RsiExperimentSpec,
    pub primary_scenario_id: String,
    pub status: RsiExperimentStatus,
    pub latest_phase: String,
    pub rounds: Vec<RsiRoundRecord>,
    pub best_pass_rate: f64,
    pub latest_pass_rate: f64,
    pub total_executed_trials: usize,
    pub total_failed_trials: usize,
    pub top_failure: Option<FailureCategory>,
    pub latest_evaluator: Option<EvaluatorSummary>,
    pub student_generalization: Option<StudentGeneralizationSummary>,
    pub total_arp_probe_steps: usize,
    pub plan_diff_lines: Vec<String>,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug)]
pub struct ExternalActiveWorker {
    pub experiment_id: String,
    pub experiment_name: String,
    pub scenario_id: String,
    pub scenario_title: String,
    pub arch_tag: String,
    pub agent_tag: String,
    pub phase: String,
    pub round: usize,
    pub max_rounds: usize,
    pub trial: usize,
    pub gate_trials: usize,
    pub gate_passed_so_far: usize,
    pub message: String,
    pub mtime_ms: u64,
}

#[derive(Clone, Debug, Default)]
pub struct RsiDashboardSnapshot {
    pub experiments: Vec<RsiExperimentRecord>,
    pub templates: Vec<RsiExperimentSpec>,
    pub global_failures: Vec<(FailureCategory, usize, f64)>,
    pub total_executed_trials: usize,
    pub total_failed_trials: usize,
    pub overall_pass_rate: f64,
    pub frozen_skill_count: usize,
    pub total_scenario_count: usize,
    pub external_active_workers: Vec<ExternalActiveWorker>,
}

fn mtime_ms(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_json_value(path: &Path) -> Option<Value> {
    let raw = fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn read_evaluator_summary(dir: &Path) -> Option<EvaluatorSummary> {
    let path = dir.join("evaluator_report.json");
    let v = read_json_value(&path)?;
    let verdict = v["verdict"]
        .as_str()
        .unwrap_or(if v["approved"].as_bool().unwrap_or(false) {
            "APPROVE"
        } else {
            "REJECT"
        })
        .to_owned();
    let score = v["score"].as_u64();
    let critique = v["critique"]
        .as_str()
        .or_else(|| v["summary"].as_str())
        .unwrap_or("")
        .to_owned();
    let evaluator_agent = v["evaluator"]
        .as_str()
        .or_else(|| v["evaluator_agent"].as_str())
        .unwrap_or("evaluator")
        .to_owned();
    Some(EvaluatorSummary {
        verdict,
        score,
        critique,
        evaluator_agent,
        report_path: path,
    })
}

fn read_student_gen_summary(dir: &Path) -> Option<StudentGeneralizationSummary> {
    let path = dir.join("student_generalization_report.json");
    let v = read_json_value(&path)?;
    let passed_variants = v["passed_variants"].as_u64().unwrap_or(0) as usize;
    let total_variants = v["total_variants"].as_u64().unwrap_or(0) as usize;
    let pass_rate = v["pass_rate"].as_f64().unwrap_or_else(|| {
        if total_variants > 0 {
            passed_variants as f64 / total_variants as f64
        } else {
            0.0
        }
    });
    let student_runtime = v["student_runtime"]
        .as_str()
        .unwrap_or("octos-student")
        .to_owned();
    let offline_ready = v["offline_ready"]
        .as_bool()
        .unwrap_or(total_variants > 0 && pass_rate >= 0.66);
    Some(StudentGeneralizationSummary {
        passed_variants,
        total_variants,
        pass_rate,
        student_runtime,
        offline_ready,
        report_path: path,
    })
}

fn read_arp_probe_steps(dir: &Path) -> usize {
    read_json_value(&dir.join("arp_probe_trajectory.json"))
        .and_then(|v| v["steps"].as_array().map(Vec::len))
        .unwrap_or(0)
}

fn parse_round_dir(round_dir: &Path, dir_name: &str) -> Option<RsiRoundRecord> {
    let gate = read_json_value(&round_dir.join("gate_report.json"))?;
    let scenario_id = gate["scenario_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            dir_name
                .split("_l2_r")
                .next()
                .or_else(|| dir_name.split("_r").next())
                .unwrap_or(dir_name)
                .to_owned()
        });

    let (arch, round_num) = if let Some((_, n)) = dir_name.rsplit_once("_l2_r") {
        ("L2".to_owned(), n.parse::<usize>().unwrap_or(1))
    } else if let Some((_, n)) = dir_name.rsplit_once("_r") {
        (
            if round_dir.join("plan.json").is_file() {
                "L2".to_owned()
            } else {
                "L1".to_owned()
            },
            n.parse::<usize>().unwrap_or(1),
        )
    } else {
        (
            if round_dir.join("plan.json").is_file() {
                "L2".to_owned()
            } else {
                "L1".to_owned()
            },
            1,
        )
    };

    let trials_requested = gate["trials_requested"].as_u64().unwrap_or(1) as usize;
    let trials_executed = gate["trials_executed"].as_u64().unwrap_or(0) as usize;
    let passed_count = gate["passed_count"].as_u64().unwrap_or(0) as usize;
    let pass_rate = gate["pass_rate"].as_f64().unwrap_or(0.0);
    let gate_ratio = gate["gate_ratio"].as_f64().unwrap_or(0.8);
    let gate_passed = gate["gate_passed"].as_bool().unwrap_or(false);
    let early_stopped = gate["early_stopped"].as_bool().unwrap_or(false);
    let perturb_xy_m = gate["perturb_xy_m"].as_f64().unwrap_or(0.0);
    let perturb_yaw_deg = gate["perturb_yaw_deg"].as_f64().unwrap_or(0.0);

    let mut trials = Vec::new();
    if let Some(arr) = gate["trials"].as_array() {
        for item in arr {
            let tnum = item["trial"].as_u64().unwrap_or((trials.len() + 1) as u64) as usize;
            let passed = item["passed"].as_bool().unwrap_or(false);
            let ticks = item["ticks"].as_u64().unwrap_or(0);
            let sim_time_s = item["sim_time_s"].as_f64().unwrap_or(0.0);
            let wall_time_s = item["wall_time_s"].as_f64().unwrap_or(0.0);
            let contacts_count = item["contacts_count"].as_u64().unwrap_or(0) as usize;
            let peak_tilt_deg = item["peak_tilt_deg"].as_f64().unwrap_or(0.0);
            let timed_out = item["timed_out"].as_bool().unwrap_or(false);
            let dora_rc = item["dora_rc"].as_i64().unwrap_or(0) as i32;
            let nominal = item["perturbation"]["nominal"]
                .as_bool()
                .unwrap_or(tnum == 1);
            let perturb_label = if nominal {
                "Nominal".to_owned()
            } else if let Some(d) = item["perturbation"]["robot_delta"].as_array() {
                let dx = d.first().and_then(|v| v.as_f64()).unwrap_or(0.0) * 100.0;
                let dy = d.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0) * 100.0;
                let dyaw = d.get(2).and_then(|v| v.as_f64()).unwrap_or(0.0);
                format!("{dx:+.1},{dy:+.1}cm {dyaw:+.1}°")
            } else {
                format!("±{:.1}cm", perturb_xy_m * 100.0)
            };
            let failed_checks: Vec<String> = item["failed_checks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            let log_tail = item["log_tail"].as_str().unwrap_or("").to_owned();
            let failure_category = if passed {
                None
            } else {
                Some(classify_trial_failure(
                    &failed_checks,
                    &log_tail,
                    contacts_count,
                    peak_tilt_deg,
                    timed_out,
                    dora_rc,
                ))
            };
            let trial_dir = round_dir.join(format!("trial_{tnum}"));
            let gpu_frames_path = trial_dir
                .join("gpu_frames.json")
                .is_file()
                .then(|| trial_dir.join("gpu_frames.json"));
            let log_path = trial_dir
                .join("dora.log")
                .is_file()
                .then(|| trial_dir.join("dora.log"));
            trials.push(RsiTrialCell {
                trial: tnum,
                passed,
                ticks,
                sim_time_s,
                wall_time_s,
                contacts_count,
                peak_tilt_deg,
                timed_out,
                dora_rc,
                nominal,
                perturb_label,
                failure_category,
                failed_checks,
                log_tail,
                trial_dir,
                gpu_frames_path,
                log_path,
            });
        }
    }

    let plan_path = round_dir
        .join("plan.json")
        .is_file()
        .then(|| round_dir.join("plan.json"));
    let code_path = round_dir
        .join("skill_node.rs")
        .is_file()
        .then(|| round_dir.join("skill_node.rs"));
    let dataflow_path = [
        round_dir.join("trial_1/dataflow_l2.yml"),
        round_dir.join("trial_1/dataflow.yml"),
        round_dir.join("dataflow.yml"),
    ]
    .into_iter()
    .find(|p| p.is_file());

    let evaluator = read_evaluator_summary(round_dir);
    let arp_probe_steps = read_arp_probe_steps(round_dir);

    Some(RsiRoundRecord {
        round: round_num,
        scenario_id,
        arch,
        run_dir: round_dir.to_path_buf(),
        trials_requested,
        trials_executed,
        passed_count,
        pass_rate,
        gate_ratio,
        gate_passed,
        early_stopped,
        perturb_xy_m,
        perturb_yaw_deg,
        trials,
        plan_path,
        code_path,
        dataflow_path,
        evaluator,
        arp_probe_steps,
        mtime_ms: mtime_ms(round_dir),
    })
}

fn summarize_plan_rules(val: &Value) -> Vec<String> {
    val["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let prim = r["primitive"].as_str().unwrap_or("op");
            let label = r["vlm_label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| r["color"].as_str())
                .unwrap_or("obj");
            let dst = r["receptacle"]["name"]
                .as_str()
                .map(|n| format!(" -> {n}"))
                .unwrap_or_default();
            format!("{prim}({label}{dst})")
        })
        .collect()
}

/// Computes a concise human-readable structural diff across two L2 `plan.json` files (or a single plan summary).
pub fn compute_plan_diff_lines(rounds: &[RsiRoundRecord], frozen_plan: Option<&Path>, zh: bool) -> Vec<String> {
    let mut plan_entries: Vec<(String, PathBuf)> = rounds
        .iter()
        .filter_map(|r| r.plan_path.as_ref().map(|p| (format!("R{}", r.round), p.clone())))
        .collect();
    if let Some(fp) = frozen_plan.filter(|p| p.is_file()) {
        if plan_entries.last().map(|(_, p)| p.as_path()) != Some(fp) {
            plan_entries.push((
                if zh { "冻结版".into() } else { "Frozen".into() },
                fp.to_path_buf(),
            ));
        }
    }
    if plan_entries.is_empty() {
        return vec![if zh {
            "暂无 L2 plan.json 演化记录（运行 L2 自进化实验后自动生成跨轮编排 Diff）".into()
        } else {
            "No L2 plan.json lineage yet (run an L2 RSI experiment to generate round diffs)".into()
        }];
    }
    if plan_entries.len() == 1 {
        let (tag, path) = &plan_entries[0];
        if let Some(val) = read_json_value(path) {
            let rules = summarize_plan_rules(&val);
            let obs_n = val["obstacles"].as_array().map_or(0, Vec::len);
            return vec![
                format!("= {tag}: {} ({obs_n} obstacles)", rules.join(" → ")),
            ];
        }
    }

    let mut lines = Vec::new();
    for pair in plan_entries.windows(2) {
        let (t0, p0) = &pair[0];
        let (t1, p1) = &pair[1];
        let (Some(v0), Some(v1)) = (read_json_value(p0), read_json_value(p1)) else {
            continue;
        };
        let r0 = summarize_plan_rules(&v0);
        let r1 = summarize_plan_rules(&v1);
        if r0 != r1 {
            lines.push(format!("- {t0}: {}", r0.join(" → ")));
            lines.push(format!("+ {t1}: {}", r1.join(" → ")));
        } else {
            let o0 = v0["obstacles"].as_array().map_or(0, Vec::len);
            let o1 = v1["obstacles"].as_array().map_or(0, Vec::len);
            if o0 != o1 {
                lines.push(format!("~ {t0}→{t1}: obstacles {o0} → {o1} (same rule sequence)"));
            } else {
                lines.push(format!("~ {t0}→{t1}: refined coordinates / standoff parameters"));
            }
        }
    }
    if lines.is_empty() {
        lines.push(if zh {
            "各轮 L2 编排结构一致".into()
        } else {
            "Identical L2 rule sequence across rounds".into()
        });
    }
    lines
}

fn summarize_experiment_record(
    id: String,
    name: String,
    is_legacy: bool,
    spec: RsiExperimentSpec,
    primary_scenario_id: String,
    mut rounds: Vec<RsiRoundRecord>,
    frozen_skill: Option<&dora_factory::FrozenDoraSkill>,
    live_phase: Option<String>,
    zh: bool,
) -> RsiExperimentRecord {
    rounds.sort_by_key(|r| (r.round, r.mtime_ms));

    // If a scenario has a frozen skill with gate_report.json but no round dirs, synthesize a single round
    // from the frozen skill so frozen skills always show full matrix & pass-rate data!
    if rounds.is_empty() {
        if let Some(f) = frozen_skill {
            let synth_name = format!("{}_l2_r{}", primary_scenario_id, f.solved_on_round.max(1));
            if let Some(mut r) = parse_round_dir(&f.skill_dir, &synth_name) {
                r.round = f.solved_on_round.max(1) as usize;
                r.arch = if f.architecture.contains("l2") {
                    "L2".into()
                } else {
                    "L1".into()
                };
                rounds.push(r);
            }
        }
    }

    let mut total_exec = 0usize;
    let mut total_fail = 0usize;
    let mut best_pr = 0.0_f64;
    let mut latest_pr = 0.0_f64;
    let mut latest_mtime = spec.updated_at_ms;
    let mut cat_counts: BTreeMap<FailureCategory, usize> = BTreeMap::new();

    for r in &rounds {
        total_exec += r.trials_executed;
        total_fail += r.trials_executed.saturating_sub(r.passed_count);
        best_pr = best_pr.max(r.pass_rate);
        latest_pr = r.pass_rate;
        latest_mtime = latest_mtime.max(r.mtime_ms);
        for t in &r.trials {
            if let Some(cat) = t.failure_category {
                *cat_counts.entry(cat).or_insert(0) += 1;
            }
        }
    }

    let top_failure = cat_counts
        .into_iter()
        .max_by_key(|(_, n)| *n)
        .map(|(c, _)| c);

    let any_gate_passed = rounds.iter().any(|r| r.gate_passed);
    let frozen_passed = frozen_skill.is_some_and(|f| f.passed);
    let status = if live_phase.is_some() {
        RsiExperimentStatus::Running
    } else if frozen_passed && (any_gate_passed || is_legacy) {
        RsiExperimentStatus::Frozen
    } else if any_gate_passed {
        RsiExperimentStatus::Passed
    } else if !rounds.is_empty() {
        RsiExperimentStatus::Failed
    } else {
        RsiExperimentStatus::Draft
    };

    let latest_phase = live_phase.unwrap_or_else(|| match status {
        RsiExperimentStatus::Draft => "draft".into(),
        RsiExperimentStatus::Running => "gate".into(),
        RsiExperimentStatus::Frozen => "frozen".into(),
        RsiExperimentStatus::Passed => "passed".into(),
        RsiExperimentStatus::Failed => "gate_failed".into(),
    });

    let frozen_plan = frozen_skill
        .map(|f| f.skill_dir.join("plan.json"))
        .filter(|p| p.is_file());
    let plan_diff_lines = compute_plan_diff_lines(&rounds, frozen_plan.as_deref(), zh);

    let latest_evaluator = rounds
        .iter()
        .rev()
        .find_map(|r| r.evaluator.clone())
        .or_else(|| frozen_skill.and_then(|f| read_evaluator_summary(&f.skill_dir)));
    let student_generalization = rounds
        .iter()
        .rev()
        .find_map(|r| read_student_gen_summary(&r.run_dir))
        .or_else(|| frozen_skill.and_then(|f| read_student_gen_summary(&f.skill_dir)));
    let total_arp_probe_steps: usize = rounds.iter().map(|r| r.arp_probe_steps).sum();

    RsiExperimentRecord {
        id,
        name,
        is_legacy,
        spec,
        primary_scenario_id,
        status,
        latest_phase,
        rounds,
        best_pass_rate: best_pr,
        latest_pass_rate: latest_pr,
        total_executed_trials: total_exec,
        total_failed_trials: total_fail,
        top_failure,
        latest_evaluator,
        student_generalization,
        total_arp_probe_steps,
        plan_diff_lines,
        updated_at_ms: latest_mtime,
    }
}

/// Scans saved `experiments/<id>/experiment_spec.json` + legacy `runs/*` + `skills/*`
/// to build a 100% real, disk-grounded `RsiDashboardSnapshot`.
pub fn load_dashboard_snapshot(
    studio_root: &Path,
    aisle_root: &Path,
    catalog: &[DoraScenarioSummary],
    running_exp_phases: &BTreeMap<String, String>,
    zh: bool,
) -> RsiDashboardSnapshot {
    let mut experiments: Vec<RsiExperimentRecord> = Vec::new();
    let mut external_active_workers: Vec<ExternalActiveWorker> = Vec::new();
    let templates = list_templates(aisle_root, zh);
    let now_ms = now_unix_ms();
    // External CLI / background RSI workers update `<sid>_rsi_status.json` every phase/trial;
    // treat non-terminal status files touched within the last 12 minutes as live active workers.
    let active_window_ms: u64 = 12 * 60 * 1000;

    let scenario_map: BTreeMap<&str, &DoraScenarioSummary> = catalog
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect();

    // 1. Load first-class saved experiments (`experiments/<id>/experiment_spec.json`)
    let exp_root = experiments_root(aisle_root);
    if let Ok(entries) = fs::read_dir(&exp_root) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            if entry.file_name().to_str() == Some("templates") {
                continue;
            }
            let spec_path = dir.join("experiment_spec.json");
            let Ok(raw) = fs::read_to_string(&spec_path) else {
                continue;
            };
            let Ok(spec) = serde_json::from_str::<RsiExperimentSpec>(&raw) else {
                continue;
            };
            let mut rounds = Vec::new();
            let runs_dir = dir.join("runs");
            if let Ok(rentries) = fs::read_dir(&runs_dir) {
                for re in rentries.flatten() {
                    let rp = re.path();
                    if rp.is_dir() {
                        let rname = re.file_name().to_string_lossy().into_owned();
                        if let Some(rr) = parse_round_dir(&rp, &rname) {
                            rounds.push(rr);
                        }
                    }
                }
            }
            let primary_sid = spec
                .scenarios
                .first()
                .cloned()
                .or_else(|| rounds.first().map(|r| r.scenario_id.clone()))
                .unwrap_or_default();
            let frozen = scenario_map
                .get(primary_sid.as_str())
                .and_then(|s| s.frozen.as_ref());

            // Also detect live external/CLI RSI workers writing `<sid>_rsi_status.json` into this experiment dir.
            let mut disk_live_phase: Option<String> = None;
            if let Ok(st_entries) = fs::read_dir(&dir) {
                let mut found_ext = Vec::new();
                for se in st_entries.flatten() {
                    let sp = se.path();
                    let fname = se.file_name().to_string_lossy().into_owned();
                    let Some(sid_part) = fname.strip_suffix("_rsi_status.json") else {
                        continue;
                    };
                    let mt = mtime_ms(&sp);
                    if now_ms.saturating_sub(mt) > active_window_ms {
                        continue;
                    }
                    let Some(v) = read_json_value(&sp) else {
                        continue;
                    };
                    let phase = v["phase"].as_str().unwrap_or("").trim().to_ascii_lowercase();
                    if phase.is_empty()
                        || matches!(
                            phase.as_str(),
                            "frozen"
                                | "passed"
                                | "failed"
                                | "gate_failed"
                                | "stopped"
                                | "done"
                                | "error"
                                | "complete"
                                | "completed"
                        )
                    {
                        continue;
                    }
                    let sc_title = scenario_map
                        .get(sid_part)
                        .map(|s| {
                            crate::api::skill_registry::friendly_scenario_title(&s.id, &s.title, zh)
                        })
                        .unwrap_or_else(|| sid_part.to_owned());
                    if disk_live_phase.is_none() {
                        disk_live_phase = Some(phase.clone());
                    }
                    found_ext.push(ExternalActiveWorker {
                        experiment_id: spec.id.clone(),
                        experiment_name: spec.name.clone(),
                        scenario_id: sid_part.to_owned(),
                        scenario_title: sc_title,
                        arch_tag: spec.architecture.to_ascii_uppercase(),
                        agent_tag: format!("{} {}", spec.outer_agent, spec.reasoning_effort),
                        phase,
                        round: v["round"].as_u64().unwrap_or(1).max(1) as usize,
                        max_rounds: v["max_rounds"].as_u64().unwrap_or(spec.max_rounds as u64).max(1) as usize,
                        trial: v["trial"].as_u64().unwrap_or(0) as usize,
                        gate_trials: v["gate_trials"].as_u64().unwrap_or(spec.gate_trials as u64).max(1) as usize,
                        gate_passed_so_far: v["gate_passed_so_far"]
                            .as_u64()
                            .or_else(|| v["gate_passed_count"].as_u64())
                            .unwrap_or(0) as usize,
                        message: v["message"].as_str().unwrap_or("").to_owned(),
                        mtime_ms: mt,
                    });
                }
                found_ext.sort_by(|a, b| a.scenario_id.cmp(&b.scenario_id));
                external_active_workers.extend(found_ext);
            }

            let live_phase = running_exp_phases
                .get(&spec.id)
                .cloned()
                .or(disk_live_phase);
            let rec = summarize_experiment_record(
                spec.id.clone(),
                spec.name.clone(),
                false,
                spec,
                primary_sid,
                rounds,
                frozen,
                live_phase,
                zh,
            );
            experiments.push(rec);
        }
    }

    // 2. Group legacy `runs/*` and frozen `skills/*` per scenario so existing TidyBot runs appear natively!
    let mut legacy_rounds_by_sid: BTreeMap<String, Vec<RsiRoundRecord>> = BTreeMap::new();
    for runs_dir in [
        dora_factory::user_factory_dir_in(aisle_root).join("runs"),
        dora_factory::factory_dir(studio_root).join("runs"),
    ] {
        let Ok(entries) = fs::read_dir(&runs_dir) else {
            continue;
        };
        for e in entries.flatten() {
            let rp = e.path();
            if !rp.is_dir() {
                continue;
            }
            let rname = e.file_name().to_string_lossy().into_owned();
            if rname.starts_with("_rust_run_") {
                continue;
            }
            if let Some(rr) = parse_round_dir(&rp, &rname) {
                legacy_rounds_by_sid
                    .entry(rr.scenario_id.clone())
                    .or_default()
                    .push(rr);
            }
        }
    }
    // Also ensure scenarios that already have a frozen skill with gate_report appear in the dashboard
    for sc in catalog {
        if sc.frozen.as_ref().is_some_and(|f| f.passed) {
            legacy_rounds_by_sid.entry(sc.id.clone()).or_default();
        }
    }

    for (sid, rounds) in legacy_rounds_by_sid {
        let sc_opt = scenario_map.get(sid.as_str()).copied();
        let frozen = sc_opt.and_then(|s| s.frozen.as_ref());
        let friendly = sc_opt
            .map(|s| {
                crate::api::skill_registry::friendly_scenario_title(&s.id, &s.title, zh)
            })
            .unwrap_or_else(|| sid.clone());
        let last_r = rounds.last();
        let arch = last_r
            .map(|r| if r.arch == "L1" { "l1" } else { "l2" })
            .or_else(|| frozen.map(|f| if f.architecture.contains("l2") { "l2" } else { "l1" }))
            .unwrap_or("l2")
            .to_owned();
        let synth_spec = RsiExperimentSpec {
            schema: EXPERIMENT_SPEC_SCHEMA.to_owned(),
            id: format!("hist_{}", sanitize_exp_id(&sid)),
            name: friendly.clone(),
            created_at_ms: rounds.first().map_or(0, |r| r.mtime_ms),
            updated_at_ms: rounds.last().map_or(0, |r| r.mtime_ms),
            is_template: false,
            scenarios: vec![sid.clone()],
            architecture: arch,
            outer_agent: frozen
                .map(|f| f.outer_agent.clone())
                .unwrap_or_else(|| "codex".into()),
            reasoning_effort: "high".into(),
            distill_mode: "auto".into(),
            perception_mode: "rust".into(),
            execution_target: "sim".into(),
            max_rounds: rounds.len().max(4),
            explore_rounds: 2,
            warm_start: true,
            curriculum: false,
            gate_trials: last_r
                .map(|r| r.trials_requested)
                .or_else(|| frozen.and_then(|f| f.gate_trials))
                .unwrap_or(5),
            gate_ratio: last_r
                .map(|r| r.gate_ratio)
                .or_else(|| frozen.and_then(|f| f.gate_ratio))
                .unwrap_or(0.80),
            perturb_xy_m: last_r.map(|r| r.perturb_xy_m).unwrap_or(0.02),
            perturb_yaw_deg: last_r.map(|r| r.perturb_yaw_deg).unwrap_or(3.0),
            early_stop: true,
            record_mp4: false,
            auto_freeze: true,
            enable_arp_probe: true,
            gate_evaluator: "octos".to_owned(),
            substep_fast_verify: true,
            student_generalize: false,
            max_workers: 1,
        };
        let exp_id = synth_spec.id.clone();
        let live_phase = running_exp_phases.get(&exp_id).cloned();
        let rec = summarize_experiment_record(
            exp_id,
            friendly,
            true,
            synth_spec,
            sid,
            rounds,
            frozen,
            live_phase,
            zh,
        );
        experiments.push(rec);
    }

    // Sort: Running first, then saved non-legacy before legacy if equal time, newest first
    experiments.sort_by(|a, b| {
        let ra = matches!(a.status, RsiExperimentStatus::Running);
        let rb = matches!(b.status, RsiExperimentStatus::Running);
        rb.cmp(&ra)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| a.name.cmp(&b.name))
    });

    // Global failure taxonomy & pass-rate totals across all experiments
    let mut global_cat_counts: BTreeMap<FailureCategory, usize> = BTreeMap::new();
    let mut total_exec = 0usize;
    let mut total_fail = 0usize;
    for exp in &experiments {
        total_exec += exp.total_executed_trials;
        total_fail += exp.total_failed_trials;
        for r in &exp.rounds {
            for t in &r.trials {
                if let Some(cat) = t.failure_category {
                    *global_cat_counts.entry(cat).or_insert(0) += 1;
                }
            }
        }
    }
    let denom = total_fail.max(1) as f64;
    let mut global_failures: Vec<(FailureCategory, usize, f64)> = global_cat_counts
        .into_iter()
        .map(|(c, n)| (c, n, n as f64 / denom))
        .collect();
    global_failures.sort_by(|a, b| b.1.cmp(&a.1));

    let overall_pass_rate = if total_exec > 0 {
        (total_exec.saturating_sub(total_fail)) as f64 / total_exec as f64
    } else {
        0.0
    };
    let frozen_skill_count = catalog
        .iter()
        .filter(|s| s.frozen.as_ref().is_some_and(|f| f.passed))
        .count();

    RsiDashboardSnapshot {
        experiments,
        templates,
        global_failures,
        total_executed_trials: total_exec,
        total_failed_trials: total_fail,
        overall_pass_rate,
        frozen_skill_count,
        total_scenario_count: catalog.len(),
        external_active_workers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_round_trip_and_cli_compilation_match_real_flags() {
        let spec = RsiExperimentSpec {
            scenarios: vec!["tidybot_gen_unseen_loft".into()],
            curriculum: true,
            warm_start: true,
            early_stop: false,
            auto_freeze: false,
            record_mp4: true,
            ..RsiExperimentSpec::new_draft(vec![], false)
        };
        let args = spec.compile_cli_args(
            "tidybot_gen_unseen_loft",
            None,
            Path::new("/studio"),
            Path::new("/aisle"),
            "http://127.0.0.1:8767",
        );
        assert!(args.contains(&"--l2".to_owned()));
        assert!(args.contains(&"--l2-compose-agent".to_owned()));
        assert!(args.contains(&"--rsi".to_owned()));
        assert!(args.contains(&"--substep-fast-verify".to_owned()));
        assert!(args.contains(&"--gate-evaluator".to_owned()));
        assert!(args.contains(&"octos".to_owned()));
        assert!(args.contains(&"--gate-curriculum".to_owned()));
        assert!(args.contains(&"--warm-start".to_owned()));
        assert!(args.contains(&"--no-gate-early-stop".to_owned()));
        assert!(args.contains(&"--no-freeze".to_owned()));
        assert!(args.contains(&"--record-video".to_owned()));
        assert!(args.contains(&"http://127.0.0.1:8767".to_owned()));
    }

    #[test]
    fn round_parser_loads_evaluator_and_arp_probe_metadata() {
        let dir = std::env::temp_dir().join(format!("rsi_eval_meta_test_{}", now_unix_ms()));
        let _ = fs::create_dir_all(&dir);
        fs::write(
            dir.join("gate_report.json"),
            r#"{"scenario_id":"01_slalom_inspect","trials_requested":3,"trials_executed":3,"passed_count":3,"pass_rate":1.0,"gate_ratio":0.66,"gate_passed":true,"trials":[]}"#,
        )
        .unwrap();
        fs::write(
            dir.join("evaluator_report.json"),
            r#"{"verdict":"APPROVE","score":94,"critique":"Clean path and zero contacts.","evaluator":"octos"}"#,
        )
        .unwrap();
        fs::write(
            dir.join("arp_probe_trajectory.json"),
            r#"{"steps":[{"seq":1},{"seq":2},{"seq":3}]}"#,
        )
        .unwrap();
        let rec = parse_round_dir(&dir, "01_slalom_inspect_l2_r2").unwrap();
        assert_eq!(rec.round, 2);
        assert_eq!(rec.arp_probe_steps, 3);
        let ev = rec.evaluator.as_ref().unwrap();
        assert_eq!(ev.verdict, "APPROVE");
        assert_eq!(ev.score, Some(94));
        assert_eq!(ev.evaluator_agent, "octos");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failure_classifier_distinguishes_real_dora_failure_modes() {
        assert_eq!(
            classify_trial_failure(
                &["blue_book_on_table: not placed".into()],
                "[skill] skill_safe_nav: no collision-free path to goal",
                0,
                0.4,
                false,
                0
            ),
            FailureCategory::PathBlocked
        );
        assert_eq!(
            classify_trial_failure(&[], "", 2, 1.2, false, 0),
            FailureCategory::SafetyCollisionOrTilt
        );
        assert_eq!(
            classify_trial_failure(&[], "", 0, 0.5, true, 124),
            FailureCategory::TimeoutOrRuntime
        );
        assert_eq!(
            classify_trial_failure(&["red_cube_placed: off table".into()], "", 0, 0.3, false, 0),
            FailureCategory::GraspOrManip
        );
    }

    #[test]
    fn plan_diff_detects_rule_reordering() {
        let dir = std::env::temp_dir().join(format!("rsi_plan_diff_test_{}", now_unix_ms()));
        let _ = fs::create_dir_all(&dir);
        let p1 = dir.join("p1.json");
        let p2 = dir.join("p2.json");
        fs::write(
            &p1,
            r#"{"rules":[{"primitive":"place","vlm_label":"Blue Book","receptacle":{"name":"Table"}},{"primitive":"push","vlm_label":"Yellow Crate"}]}"#,
        )
        .unwrap();
        fs::write(
            &p2,
            r#"{"rules":[{"primitive":"push","vlm_label":"Yellow Crate"},{"primitive":"place","vlm_label":"Blue Book","receptacle":{"name":"Table"}}]}"#,
        )
        .unwrap();
        let dummy = |round: usize, plan: PathBuf| RsiRoundRecord {
            round,
            scenario_id: "s".into(),
            arch: "L2".into(),
            run_dir: dir.clone(),
            trials_requested: 3,
            trials_executed: 3,
            passed_count: round,
            pass_rate: round as f64 / 3.0,
            gate_ratio: 0.66,
            gate_passed: round >= 2,
            early_stopped: false,
            perturb_xy_m: 0.04,
            perturb_yaw_deg: 5.0,
            trials: Vec::new(),
            plan_path: Some(plan),
            code_path: None,
            dataflow_path: None,
            evaluator: None,
            arp_probe_steps: 0,
            mtime_ms: 0,
        };
        let diff = compute_plan_diff_lines(&[dummy(1, p1), dummy(2, p2)], None, false);
        assert!(diff.iter().any(|l| l.starts_with("- R1:") && l.contains("place(Blue Book -> Table)")));
        assert!(diff.iter().any(|l| l.starts_with("+ R2:") && l.starts_with("+ R2: push(Yellow Crate)")));
        let _ = fs::remove_dir_all(&dir);
    }
}
