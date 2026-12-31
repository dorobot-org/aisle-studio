//! ADR 0004 Pure-Rust Evaluation Panel Locking, Verifier Telemetry, Paired Bootstrap CI,
//! and Quantitative Promotion Gate Engine.
//!
//! Guarantees:
//!   - Cryptographically sealed, deterministic evaluation panels (`dev_30`, `holdout_60_sealed`,
//!     `ood_18`) with programmatic zero-overlap enforcement against training seeds.
//!   - Byte-identical `/reset` payloads shared across pure-Rust baseline ceiling checks and
//!     ImageWAM closed-loop policy rollouts.
//!   - Sub-goal (`S1..S5`) + hard-safety separation and borderline PASS flagging for FP audits.
//!   - Paired bootstrap 95% confidence intervals and ADR 0004 Gate G1/G2/G3 decisions.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::rsi::{build_perturbed_trial_reset_with_seed, GateConfig};

pub mod audit;
pub mod judge;
pub mod promotion;
pub mod run;
pub const JUDGE_CONTRACT_VERSION: &str = "aisle.judge_contract/v2";
pub const PANEL_SCHEMA_VERSION: &str = "aisle.eval_panel/v1";
pub const DECISION_SCHEMA_VERSION: &str = "aisle.eval_decision/v2";

pub const STANDARD_SCENARIOS: [&str; 3] = [
    "tidybot_bimanual_plastic_drawer_open_place_close",
    "tidybot_02_toys_table_box",
    "tidybot_03_three_shelves",
];

// Deterministic ADR 0004 seed namespaces (strictly disjoint from u64 FNV training hashes).
pub const DEV_SEED_BASES: [u64; 3] = [1_000_001, 1_000_101, 1_000_201];
pub const HOLDOUT_SEED_BASES: [u64; 3] = [2_000_001, 2_000_101, 2_000_201];
pub const OOD_SEED_BASES: [u64; 3] = [3_000_001, 3_000_101, 3_000_201];
pub const MINING_SEED_FLOOR: u64 = 4_000_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelKind {
    DevSelection,
    SealedHoldout,
    OodStress,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EvalPanelEntry {
    pub index: usize,
    pub scenario_id: String,
    pub seed: u64,
    pub domain_rand: bool,
    pub perturb_xy_m: f64,
    pub perturb_yaw_deg: f64,
    #[serde(default = "default_one")]
    pub ood_friction_scale: f64,
    #[serde(default)]
    pub ood_distractor: bool,
}

fn default_one() -> f64 {
    1.0
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EvalPanelManifest {
    pub schema: String,
    pub panel_id: String,
    pub kind: PanelKind,
    pub sealed: bool,
    pub judge_contract_version: String,
    pub entries: Vec<EvalPanelEntry>,
    pub entries_sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PanelLockReceipt {
    pub schema: String,
    pub judge_contract_version: String,
    pub training_episodes_checked: usize,
    pub training_seed_overlap: usize,
    pub cross_panel_seed_overlap: usize,
    pub panels: BTreeMap<String, PanelLockEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PanelLockEntry {
    pub file: String,
    pub kind: PanelKind,
    pub sealed: bool,
    pub episode_count: usize,
    pub entries_sha256: String,
    pub file_sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SubgoalMetrics {
    pub binary_passed: bool,
    #[serde(default)]
    pub catastrophic_failure: bool,
    /// A failed trial with an impact can only clear G3 if its severity is known.
    #[serde(default)]
    pub unclassified_contact: bool,
    #[serde(default)]
    pub all_target_objects_in_bounds: bool,
    #[serde(default)]
    pub settle_window_ok: bool,
    pub hard_safety_ok: bool,
    pub contacts_count: usize,
    pub peak_tilt_deg: f64,
    pub subgoal_passed: usize,
    pub subgoal_total: usize,
    pub subgoal_ratio: f64,
    pub failed_checks: Vec<String>,
    pub subgoal_flags: BTreeMap<String, bool>,
    pub borderline_pass: bool,
    pub borderline_reasons: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EpisodeEvalRecord {
    #[serde(default)]
    pub run_sha256: String,
    #[serde(default)]
    pub evidence_sha256: String,
    #[serde(default)]
    pub max_chunk_ms: Option<f64>,
    pub index: usize,
    pub scenario_id: String,
    pub seed: u64,
    pub passed: bool,
    pub timed_out: bool,
    pub sim_ticks: u64,
    pub sim_time_s: f64,
    pub wall_time_s: f64,
    pub avg_infer_ms: Option<f64>,
    pub subgoals: SubgoalMetrics,
    pub perturbation: Value,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub evidence_dir: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScenarioEvalStats {
    pub scenario_id: String,
    pub episodes: usize,
    pub passed: usize,
    pub pass_rate: f64,
    pub mean_subgoal_ratio: f64,
    pub hard_safety_violations: usize,
    pub borderline_passes: usize,
    pub median_wall_time_s: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PanelEvalDecision {
    pub run_sha256: String,
    pub settings: Value,
    pub schema: String,
    pub run_id: String,
    pub panel_id: String,
    pub panel_sha256: String,
    pub judge_contract_version: String,
    pub controller: String,
    pub episodes_total: usize,
    pub episodes_passed: usize,
    pub pass_rate: f64,
    pub mean_subgoal_ratio: f64,
    pub pass_safety_violations: usize,
    pub total_safety_violations: usize,
    pub borderline_pass_indices: Vec<usize>,
    pub mean_infer_ms: Option<f64>,
    pub per_scenario: BTreeMap<String, ScenarioEvalStats>,
    pub records: Vec<EpisodeEvalRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BootstrapCi {
    pub delta_mean: f64,
    pub ci95_low: f64,
    pub ci95_high: f64,
    pub resamples: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateLevel {
    G1Stage1Dev,
    G2Stage2Promotion,
    G3SealedHoldout,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GateVerdict {
    pub gate: GateLevel,
    pub promoted: bool,
    pub status_label: String,
    pub reasons: Vec<String>,
    pub paired_bootstrap: Option<BootstrapCi>,
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(data))
}

pub fn load_training_seeds(episodes_jsonl: &Path) -> Result<BTreeSet<u64>, String> {
    let text = fs::read_to_string(episodes_jsonl)
        .map_err(|e| format!("Read training episodes {}: {e}", episodes_jsonl.display()))?;
    let mut seeds = BTreeSet::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("Parse {}:{} failed: {e}", episodes_jsonl.display(), idx + 1))?;
        let seed = v["seed"].as_u64().ok_or_else(|| {
            format!(
                "Missing u64 seed at {}:{}",
                episodes_jsonl.display(),
                idx + 1
            )
        })?;
        seeds.insert(seed);
    }
    Ok(seeds)
}

fn build_manifest(
    panel_id: &str,
    kind: PanelKind,
    sealed: bool,
    entries: Vec<EvalPanelEntry>,
) -> EvalPanelManifest {
    let canonical = serde_json::to_vec(&entries).unwrap_or_default();
    let entries_sha256 = sha256_hex(&canonical);
    EvalPanelManifest {
        schema: PANEL_SCHEMA_VERSION.to_owned(),
        panel_id: panel_id.to_owned(),
        kind,
        sealed,
        judge_contract_version: JUDGE_CONTRACT_VERSION.to_owned(),
        entries,
        entries_sha256,
    }
}

/// Constructs and verifies the 3 standard ADR 0004 evaluation panels (`dev_30`,
/// `holdout_60_sealed`, `ood_18`), programmatically asserting zero overlap with each other
/// and with `training_seeds`.
pub fn build_standard_panels(
    training_seeds: &BTreeSet<u64>,
) -> Result<(EvalPanelManifest, EvalPanelManifest, EvalPanelManifest), String> {
    let mut dev_entries = Vec::with_capacity(30);
    for (sc_idx, sid) in STANDARD_SCENARIOS.iter().enumerate() {
        for offset in 0..10u64 {
            dev_entries.push(EvalPanelEntry {
                index: dev_entries.len(),
                scenario_id: (*sid).to_owned(),
                seed: DEV_SEED_BASES[sc_idx] + offset,
                domain_rand: true,
                perturb_xy_m: 0.055,
                perturb_yaw_deg: 12.0,
                ood_friction_scale: 1.0,
                ood_distractor: false,
            });
        }
    }

    let mut holdout_entries = Vec::with_capacity(60);
    for (sc_idx, sid) in STANDARD_SCENARIOS.iter().enumerate() {
        for offset in 0..20u64 {
            holdout_entries.push(EvalPanelEntry {
                index: holdout_entries.len(),
                scenario_id: (*sid).to_owned(),
                seed: HOLDOUT_SEED_BASES[sc_idx] + offset,
                domain_rand: true,
                perturb_xy_m: 0.055,
                perturb_yaw_deg: 12.0,
                ood_friction_scale: 1.0,
                ood_distractor: false,
            });
        }
    }

    // Panel C (OOD): 1.5x spawn radius (0.0825m), 1.5x yaw (18 deg), friction jitter (+/-25%),
    // and deterministic neutral-grey visual distractor object.
    const FRICTION_SCALES: [f64; 6] = [0.75, 0.85, 0.92, 1.08, 1.16, 1.25];
    let mut ood_entries = Vec::with_capacity(18);
    for (sc_idx, sid) in STANDARD_SCENARIOS.iter().enumerate() {
        for offset in 0..6u64 {
            ood_entries.push(EvalPanelEntry {
                index: ood_entries.len(),
                scenario_id: (*sid).to_owned(),
                seed: OOD_SEED_BASES[sc_idx] + offset,
                domain_rand: true,
                perturb_xy_m: 0.0825,
                perturb_yaw_deg: 18.0,
                ood_friction_scale: FRICTION_SCALES[offset as usize],
                ood_distractor: true,
            });
        }
    }

    let dev = build_manifest("dev_30", PanelKind::DevSelection, false, dev_entries);
    let holdout = build_manifest(
        "holdout_60_sealed",
        PanelKind::SealedHoldout,
        true,
        holdout_entries,
    );
    let ood = build_manifest("ood_18", PanelKind::OodStress, false, ood_entries);

    verify_disjoint_panels(&[&dev, &holdout, &ood], training_seeds)?;
    Ok((dev, holdout, ood))
}

pub fn verify_disjoint_panels(
    panels: &[&EvalPanelManifest],
    training_seeds: &BTreeSet<u64>,
) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for panel in panels {
        let canonical = serde_json::to_vec(&panel.entries).unwrap_or_default();
        let recomputed = sha256_hex(&canonical);
        if recomputed != panel.entries_sha256 {
            return Err(format!(
                "Panel '{}' SHA-256 mismatch: expected {}, got {recomputed}",
                panel.panel_id, panel.entries_sha256
            ));
        }
        for e in &panel.entries {
            if training_seeds.contains(&e.seed) {
                return Err(format!(
                    "Seed collision: panel '{}' entry #{} seed {} appears in training dataset",
                    panel.panel_id, e.index, e.seed
                ));
            }
            if !seen.insert(e.seed) {
                return Err(format!(
                    "Duplicate seed {} across evaluation panels (panel '{}')",
                    e.seed, panel.panel_id
                ));
            }
        }
    }
    Ok(())
}

/// Writes `dev_30.json`, `holdout_60_sealed.json`, `ood_18.json`, and `panel_lock_receipt.json`
/// into `out_dir` with full SHA-256 integrity hashes.
pub fn write_locked_panels(
    out_dir: &Path,
    training_episodes_jsonl: Option<&Path>,
) -> Result<PanelLockReceipt, String> {
    let training_seeds = match training_episodes_jsonl {
        Some(p) => load_training_seeds(p)?,
        None => BTreeSet::new(),
    };
    let (dev, holdout, ood) = build_standard_panels(&training_seeds)?;
    fs::create_dir_all(out_dir)
        .map_err(|e| format!("Create panel dir {}: {e}", out_dir.display()))?;

    let mut panel_receipts = BTreeMap::new();
    for (filename, manifest) in [
        ("dev_30.json", &dev),
        ("holdout_60_sealed.json", &holdout),
        ("ood_18.json", &ood),
    ] {
        let bytes = serde_json::to_vec_pretty(manifest).map_err(|e| e.to_string())?;
        let file_sha = sha256_hex(&bytes);
        fs::write(out_dir.join(filename), &bytes)
            .map_err(|e| format!("Write {}: {e}", out_dir.join(filename).display()))?;
        panel_receipts.insert(
            manifest.panel_id.clone(),
            PanelLockEntry {
                file: filename.to_owned(),
                kind: manifest.kind.clone(),
                sealed: manifest.sealed,
                episode_count: manifest.entries.len(),
                entries_sha256: manifest.entries_sha256.clone(),
                file_sha256: file_sha,
            },
        );
    }

    let receipt = PanelLockReceipt {
        schema: "aisle.panel_lock_receipt/v1".to_owned(),
        judge_contract_version: JUDGE_CONTRACT_VERSION.to_owned(),
        training_episodes_checked: training_seeds.len(),
        training_seed_overlap: 0,
        cross_panel_seed_overlap: 0,
        panels: panel_receipts,
    };
    let receipt_bytes = serde_json::to_vec_pretty(&receipt).map_err(|e| e.to_string())?;
    fs::write(out_dir.join("panel_lock_receipt.json"), &receipt_bytes)
        .map_err(|e| format!("Write panel_lock_receipt.json: {e}"))?;
    Ok(receipt)
}

pub fn load_and_verify_panel(panel_path: &Path) -> Result<EvalPanelManifest, String> {
    load_panel(panel_path, false)
}

pub fn load_panel(panel_path: &Path, approved: bool) -> Result<EvalPanelManifest, String> {
    if !approved
        && panel_path
            .file_name()
            .is_some_and(|n| n == "holdout_60_sealed.json")
    {
        return Err("Sealed holdout requires prior eligibility and explicit approval".into());
    }
    let bytes =
        fs::read(panel_path).map_err(|e| format!("Read panel {}: {e}", panel_path.display()))?;
    let panel: EvalPanelManifest = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Parse panel {}: {e}", panel_path.display()))?;
    verify_panel(panel, approved)
}

fn verify_panel(panel: EvalPanelManifest, approved: bool) -> Result<EvalPanelManifest, String> {
    let canonical = serde_json::to_vec(&panel.entries).unwrap_or_default();
    let got = sha256_hex(&canonical);
    if got != panel.entries_sha256 {
        return Err(format!(
            "Panel {} integrity check failed: expected {}, computed {got}",
            panel.panel_id, panel.entries_sha256
        ));
    }
    // Panel locks describe trial inputs. The evaluator version belongs to
    // the new run, so upgrading the judge never rewrites the locked seeds.
    let locks: PanelLockReceipt =
        serde_json::from_str(include_str!("../../../eval_panels/panel_lock_receipt.json"))
            .map_err(|e| e.to_string())?;
    let lock = locks
        .panels
        .get(&panel.panel_id)
        .ok_or("Unknown panel role")?;
    if panel.schema != PANEL_SCHEMA_VERSION
        || panel.kind != lock.kind
        || panel.sealed != lock.sealed
        || panel.entries.len() != lock.episode_count
        || got != lock.entries_sha256
        || (lock.sealed && !approved)
        || (panel.judge_contract_version != locks.judge_contract_version
            && panel.judge_contract_version != JUDGE_CONTRACT_VERSION)
    {
        return Err(format!(
            "Panel {} does not match its locked role or approval",
            panel.panel_id
        ));
    }
    Ok(panel)
}

/// Builds the exact deterministic `/reset` payload for one locked `EvalPanelEntry`,
/// including OOD friction scaling and a neutral-grey visual distractor when configured.
pub fn build_panel_reset_payload(
    scenario: &Value,
    entry: &EvalPanelEntry,
    panel_id: &str,
) -> (Value, Value) {
    let cfg = GateConfig {
        trials: 1,
        gate_ratio: 1.0,
        perturb_xy_m: entry.perturb_xy_m,
        perturb_yaw_deg: entry.perturb_yaw_deg,
        early_stop_on_impossible: false,
    };
    let run_source = format!(
        "ADR-0004 {panel_id} #{} (seed={})",
        entry.index + 1,
        entry.seed
    );
    let (_seed, mut payload, mut summary) = build_perturbed_trial_reset_with_seed(
        scenario,
        entry.seed,
        &run_source,
        &cfg,
        entry.domain_rand,
        false,
    );

    if (entry.ood_friction_scale - 1.0).abs() > 1e-6 {
        if let Some(objs) = payload["scene"]["objects"].as_array_mut() {
            for obj in objs.iter_mut() {
                if obj["movable"].as_bool().unwrap_or(false) {
                    let base_f = obj["friction"].as_f64().unwrap_or(0.9);
                    let scaled = (base_f * entry.ood_friction_scale).clamp(0.08, 1.5);
                    obj["friction"] = json!((scaled * 1000.0).round() / 1000.0);
                }
            }
        }
        summary["ood_friction_scale"] = json!(entry.ood_friction_scale);
    }

    if entry.ood_distractor {
        // Inject one neutral-grey distractor cylinder in a guaranteed-clear floor quadrant
        // (tests ImageWAM visual distraction without colliding with color-keyed targets or robot).
        let candidates: [[f64; 2]; 4] =
            [[-0.78, -0.78], [0.82, -0.78], [-0.88, -0.05], [-0.72, 0.56]];
        let robot_x = payload["robot_start"][0].as_f64().unwrap_or(0.0);
        let robot_y = payload["robot_start"][1].as_f64().unwrap_or(0.0);
        let existing: Vec<(f64, f64, f64)> = payload["scene"]["objects"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|o| {
                let x = o["position_m"][0].as_f64().unwrap_or(0.0);
                let y = o["position_m"][1].as_f64().unwrap_or(0.0);
                let r = o["dimensions_m"][0]
                    .as_f64()
                    .unwrap_or(0.05)
                    .max(o["dimensions_m"][1].as_f64().unwrap_or(0.05))
                    * 0.5;
                (x, y, r)
            })
            .collect();
        let start_idx = (entry.seed as usize) % candidates.len();
        let mut chosen = None;
        for step in 0..candidates.len() {
            let [cx, cy] = candidates[(start_idx + step) % candidates.len()];
            let clear_robot = (cx - robot_x).hypot(cy - robot_y) >= 0.50;
            let clear_objs = existing
                .iter()
                .all(|&(ox, oy, r)| (cx - ox).hypot(cy - oy) >= r + 0.22);
            if clear_robot && clear_objs {
                chosen = Some([cx, cy]);
                break;
            }
        }
        if let Some([dx, dy]) = chosen {
            if let Some(objs) = payload["scene"]["objects"].as_array_mut() {
                objs.push(json!({
                    "id": "ood_neutral_distractor",
                    "name": "OOD Neutral Distractor",
                    "asset_id": "toy_block",
                    "shape": "box",
                    "position_m": [dx, dy, 0.0],
                    "dimensions_m": [0.044, 0.044, 0.044],
                    "yaw_deg": ((entry.seed % 90) as f64) - 45.0,
                    "movable": true,
                    "mass_kg": 0.06,
                    "friction": 0.9,
                    "color": "#8C8C8C"
                }));
            }
            summary["ood_distractor_xy"] = json!([dx, dy]);
        }
    }

    (payload, summary)
}

/// Diagnostics for standalone (including MuJoCo) rollouts. Panel decisions
/// additionally require the independent ten-sample verifier in judge.rs.
pub fn extract_subgoal_metrics(judge: &Value) -> SubgoalMetrics {
    let Some(checks) = judge["checks"].as_array().filter(|a| !a.is_empty()) else {
        return SubgoalMetrics::default();
    };
    let mut m = SubgoalMetrics::default();
    let Some(contacts) = judge["eval"]["contacts"].as_object() else {
        return m;
    };
    let Some(tilt) = judge["eval"]["wheel_guard"]["peak_tilt_deg"]
        .as_f64()
        .filter(|v| *v >= 0.0)
    else {
        return m;
    };
    m.peak_tilt_deg = tilt;
    m.catastrophic_failure = tilt >= 90.0 || judge["eval"]["catastrophic_collision"] == true;
    m.contacts_count = contacts.len();
    m.hard_safety_ok = contacts.is_empty() && tilt < 5.0 && !m.catastrophic_failure;
    for c in checks {
        let (Some(name), Some(ok)) = (c["name"].as_str(), c["passed"].as_bool()) else {
            return SubgoalMetrics::default();
        };
        if !ok {
            m.failed_checks.push(name.into());
        }
        if matches!(c["type"].as_str(), Some("zero_contacts" | "wheel_guard_ok")) {
            m.hard_safety_ok &= ok;
        } else if m.subgoal_flags.insert(name.into(), ok).is_some() {
            return SubgoalMetrics::default();
        }
    }
    m.subgoal_passed = m.subgoal_flags.values().filter(|v| **v).count();
    m.subgoal_total = m.subgoal_flags.len();
    m.subgoal_ratio = m.subgoal_passed as f64 / m.subgoal_total.max(1) as f64;
    m.binary_passed = judge["passed"] == true
        && judge["task_success"] == true
        && m.hard_safety_ok
        && m.failed_checks.is_empty()
        && m.subgoal_total > 0;
    m
}

fn summarize_panel_decision(
    run_id: &str,
    panel: &EvalPanelManifest,
    controller: &str,
    mut records: Vec<EpisodeEvalRecord>,
) -> PanelEvalDecision {
    records.sort_by_key(|r| r.index);
    let episodes_total = records.len();
    let episodes_passed = records.iter().filter(|r| r.passed).count();
    let pass_rate = if episodes_total > 0 {
        episodes_passed as f64 / episodes_total as f64
    } else {
        0.0
    };
    let mean_subgoal_ratio = if episodes_total > 0 {
        records
            .iter()
            .map(|r| r.subgoals.subgoal_ratio)
            .sum::<f64>()
            / episodes_total as f64
    } else {
        0.0
    };
    let pass_safety_violations = records
        .iter()
        .filter(|r| r.passed && !r.subgoals.hard_safety_ok)
        .count();
    let total_safety_violations = records
        .iter()
        .filter(|r| !r.subgoals.hard_safety_ok)
        .count();
    let borderline_pass_indices: Vec<usize> = records
        .iter()
        .filter(|r| r.passed && r.subgoals.borderline_pass)
        .map(|r| r.index)
        .collect();
    let infer_vals: Vec<f64> = records.iter().filter_map(|r| r.avg_infer_ms).collect();
    let mean_infer_ms = if !infer_vals.is_empty() {
        Some(infer_vals.iter().sum::<f64>() / infer_vals.len() as f64)
    } else {
        None
    };

    let mut by_sc: BTreeMap<String, Vec<&EpisodeEvalRecord>> = BTreeMap::new();
    for r in &records {
        by_sc.entry(r.scenario_id.clone()).or_default().push(r);
    }
    let mut per_scenario = BTreeMap::new();
    for (sid, rows) in by_sc {
        let n = rows.len();
        let p = rows.iter().filter(|r| r.passed).count();
        let sr = if n > 0 {
            rows.iter().map(|r| r.subgoals.subgoal_ratio).sum::<f64>() / n as f64
        } else {
            0.0
        };
        let sv = rows.iter().filter(|r| !r.subgoals.hard_safety_ok).count();
        let bp = rows.iter().filter(|r| r.subgoals.borderline_pass).count();
        let mut walls: Vec<f64> = rows.iter().map(|r| r.wall_time_s).collect();
        walls.sort_by(|a, b| a.total_cmp(b));
        let med_wall = if walls.is_empty() {
            0.0
        } else {
            walls[walls.len() / 2]
        };
        per_scenario.insert(
            sid.clone(),
            ScenarioEvalStats {
                scenario_id: sid,
                episodes: n,
                passed: p,
                pass_rate: if n > 0 { p as f64 / n as f64 } else { 0.0 },
                mean_subgoal_ratio: sr,
                hard_safety_violations: sv,
                borderline_passes: bp,
                median_wall_time_s: med_wall,
            },
        );
    }

    PanelEvalDecision {
        run_sha256: records
            .first()
            .map(|r| r.run_sha256.clone())
            .unwrap_or_default(),
        settings: Value::Null,
        schema: DECISION_SCHEMA_VERSION.to_owned(),
        run_id: run_id.to_owned(),
        panel_id: panel.panel_id.clone(),
        panel_sha256: panel.entries_sha256.clone(),
        judge_contract_version: JUDGE_CONTRACT_VERSION.to_string(),
        controller: controller.to_owned(),
        episodes_total,
        episodes_passed,
        pass_rate,
        mean_subgoal_ratio,
        pass_safety_violations,
        total_safety_violations,
        borderline_pass_indices,
        mean_infer_ms,
        per_scenario,
        records,
    }
}

/// Deterministic paired bootstrap 95% confidence interval for `candidate_pass - incumbent_pass`.
pub fn paired_bootstrap_ci(
    incumbent: &[bool],
    candidate: &[bool],
    resamples: usize,
    seed: u64,
) -> Option<BootstrapCi> {
    let n = incumbent.len();
    if n == 0 || n != candidate.len() || resamples == 0 {
        return None;
    }
    let diffs: Vec<f64> = incumbent
        .iter()
        .zip(candidate.iter())
        .map(|(&a, &b)| (b as i32 - a as i32) as f64)
        .collect();
    let delta_mean = diffs.iter().sum::<f64>() / n as f64;

    let mut state = seed.wrapping_add(0x9e3779b97f4a7c15);
    let mut next_u64 = || {
        state = state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    };

    let mut samples = Vec::with_capacity(resamples);
    for _ in 0..resamples {
        let mut sum = 0.0;
        for _ in 0..n {
            let idx = (next_u64() as usize) % n;
            sum += diffs[idx];
        }
        samples.push(sum / n as f64);
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let lo_idx = ((resamples as f64 * 0.025).floor() as usize).min(resamples - 1);
    let hi_idx = ((resamples as f64 * 0.975).ceil() as usize).min(resamples - 1);
    Some(BootstrapCi {
        delta_mean,
        ci95_low: samples[lo_idx],
        ci95_high: samples[hi_idx],
        resamples,
    })
}

fn panel_ok(decision: &PanelEvalDecision, id: &str, per_family: usize) -> bool {
    let n = 3 * per_family;
    if decision.schema != DECISION_SCHEMA_VERSION
        || decision.panel_id != id
        || decision.judge_contract_version != JUDGE_CONTRACT_VERSION
        || decision.episodes_total != n
        || decision.records.len() != n
        || decision.per_scenario.len() != 3
        || decision.run_sha256.is_empty()
        || decision.panel_sha256.is_empty()
        || decision.controller.trim().is_empty()
    {
        return false;
    }
    let mut keys = BTreeSet::new();
    let mut indices = BTreeSet::new();
    let mut hits = 0;
    let mut completion = 0.;
    for r in &decision.records {
        let m = &r.subgoals;
        if !keys.insert(r.seed)
            || !indices.insert(r.index)
            || r.index >= n
            || r.scenario_id != STANDARD_SCENARIOS[r.index / per_family]
            || r.run_sha256 != decision.run_sha256
            || r.error.is_some()
            || r.sim_ticks == 0
            || m.subgoal_total == 0
            || m.subgoal_passed > m.subgoal_total
            || !m.peak_tilt_deg.is_finite()
            || m.peak_tilt_deg < 0.0
            || !m.subgoal_ratio.is_finite()
            || (m.subgoal_ratio - m.subgoal_passed as f64 / m.subgoal_total as f64).abs() > 1e-9
            || r.passed != (m.binary_passed && !r.timed_out)
            || (r.passed
                && (!m.hard_safety_ok
                    || !m.all_target_objects_in_bounds
                    || !m.settle_window_ok
                    || m.contacts_count > 0
                    || m.peak_tilt_deg >= 5.0
                    || m.subgoal_passed != m.subgoal_total
                    || !m.failed_checks.is_empty()
                    || m.catastrophic_failure))
        {
            return false;
        }
        hits += usize::from(r.passed);
        completion += m.subgoal_ratio;
    }
    hits == decision.episodes_passed
        && (hits as f64 / n as f64 - decision.pass_rate).abs() < 1e-9
        && (completion / n as f64 - decision.mean_subgoal_ratio).abs() < 1e-9
        && STANDARD_SCENARIOS.iter().all(|id| {
            decision.per_scenario.get(*id).is_some_and(|s| {
                let passed = decision
                    .records
                    .iter()
                    .filter(|r| r.scenario_id == *id && r.passed)
                    .count();
                s.episodes == per_family
                    && s.passed == passed
                    && s.scenario_id == *id
                    && (s.pass_rate - passed as f64 / per_family as f64).abs() < 1e-9
            })
        })
}

fn matched_pass_vectors(
    a: &PanelEvalDecision,
    b: &PanelEvalDecision,
) -> Option<(Vec<bool>, Vec<bool>)> {
    if a.panel_id != b.panel_id
        || a.panel_sha256 != b.panel_sha256
        || a.judge_contract_version != b.judge_contract_version
        || a.settings["scenario_sha256"] != b.settings["scenario_sha256"]
        || a.records.len() != b.records.len()
        || a.records.is_empty()
    {
        return None;
    }
    let rows: BTreeMap<_, _> = a
        .records
        .iter()
        .map(|r| ((r.index, r.scenario_id.as_str(), r.seed), r.passed))
        .collect();
    if rows.len() != a.records.len() {
        return None;
    }
    let mut va = Vec::new();
    let mut vb = Vec::new();
    for r in &b.records {
        va.push(*rows.get(&(r.index, r.scenario_id.as_str(), r.seed))?);
        vb.push(r.passed);
    }
    Some((va, vb))
}

fn latency(decision: &PanelEvalDecision) -> Option<(f64, usize)> {
    let mut sum = 0.0;
    let mut spikes = 0;
    for r in &decision.records {
        let ms = r.avg_infer_ms?;
        let worst = r.max_chunk_ms?;
        if !ms.is_finite() || !worst.is_finite() || ms <= 0. || worst + 1e-6 < ms {
            return None;
        }
        sum += ms;
        if worst > 1500. {
            spikes += 1;
        }
    }
    Some((sum / decision.records.len() as f64, spikes))
}

/// Quantitative rules applied after the CLI verifies the receipt set, audit
/// and any approval artifacts. Never load or open a sealed input here.
#[cfg(test)]
fn evaluate_promotion_gate(
    gate: GateLevel,
    candidate_main: &PanelEvalDecision,
    candidate_ood: Option<&PanelEvalDecision>,
    incumbent_main: Option<&PanelEvalDecision>,
    incumbent_ood: Option<&PanelEvalDecision>,
    audited_fp_rate: Option<f64>,
) -> GateVerdict {
    evaluate_rules(
        gate,
        candidate_main,
        candidate_ood,
        incumbent_main,
        incumbent_ood,
        audited_fp_rate,
        false,
    )
}

fn evaluate_rules(
    gate: GateLevel,
    c: &PanelEvalDecision,
    ood: Option<&PanelEvalDecision>,
    incumbent: Option<&PanelEvalDecision>,
    inc_ood: Option<&PanelEvalDecision>,
    audited_fp_rate: Option<f64>,
    latency_waiver: bool,
) -> GateVerdict {
    let mut reasons = Vec::new();
    let (panel, per_family) = match gate {
        GateLevel::G3SealedHoldout => ("holdout_60_sealed", 20),
        _ => ("dev_30", 10),
    };
    if !panel_ok(c, panel, per_family) || c.pass_safety_violations != 0 {
        reasons.push(format!(
            "Expected a complete, verified {panel} with safe passes"
        ));
    }
    if !audited_fp_rate.is_some_and(|p| (0.0..0.02).contains(&p)) {
        reasons.push("A completed false-positive audit below 2% is required".into());
    }
    let stress_ok = |main: &PanelEvalDecision, stress: &PanelEvalDecision| {
        panel_ok(stress, "ood_18", 6)
            && main.settings == stress.settings
            && main.controller == stress.controller
            && stress.pass_safety_violations == 0
    };
    if gate != GateLevel::G3SealedHoldout && !ood.is_some_and(|s| stress_ok(c, s)) {
        reasons.push("Missing or incompatible OOD evaluation of this controller".into());
    }
    let paired_bootstrap = incumbent
        .and_then(|inc| matched_pass_vectors(inc, c))
        .and_then(|(va, vb)| paired_bootstrap_ci(&va, &vb, 1000, 42));
    if let Some(inc) = incumbent {
        if paired_bootstrap.is_none() || !panel_ok(inc, panel, per_family) {
            reasons.push("Incumbent and candidate must have matching panel, judge, scenarios and trial identities".into());
        }
    }
    let min_successes = |s: &PanelEvalDecision, floor: usize| {
        STANDARD_SCENARIOS
            .iter()
            .all(|id| s.per_scenario.get(*id).is_some_and(|x| x.passed >= floor))
    };
    match gate {
        GateLevel::G1Stage1Dev => {
            if c.episodes_passed < 12 || c.mean_subgoal_ratio + 1e-9 < 0.65 || !min_successes(c, 2)
            {
                reasons.push("G1 requires 12/30, 65% mean subgoals and 2/10 in each family".into());
            }
            if !ood.is_some_and(|s| s.episodes_passed >= 4) {
                reasons.push("G1 requires 4/18 stress passes".into());
            }
        }
        GateLevel::G2Stage2Promotion => {
            if let (Some(inc), Some(stress), Some(old_stress)) = (incumbent, ood, inc_ood) {
                if !stress_ok(inc, old_stress)
                    || matched_pass_vectors(old_stress, stress).is_none()
                    || stress.episodes_passed < old_stress.episodes_passed
                {
                    reasons.push("G2 requires paired stress results with no regression".into());
                }
                if STANDARD_SCENARIOS.iter().any(|id| {
                    let rate =
                        |d: &PanelEvalDecision| d.per_scenario.get(*id).map_or(0., |s| s.pass_rate);
                    rate(c) + 0.05 + 1e-9 < rate(inc)
                }) {
                    reasons.push("Scenario regression exceeds five points".into());
                }
                match (latency(c), latency(inc), latency(stress)) {
                    (Some((now, spikes)), Some((prev, old_spikes)), Some((_, stress_spikes))) => {
                        if (spikes > 0 || stress_spikes > 0) && !latency_waiver {
                            reasons.push(
                                "Chunk latency exceeds 1500 ms without a documented exception"
                                    .into(),
                            );
                        }
                        let efficient =
                            now <= prev * 0.75 || (old_spikes > 0 && spikes * 4 <= old_spikes * 3);
                        if !(c.episodes_passed >= inc.episodes_passed.saturating_add(3)
                            || (c.episodes_passed == inc.episodes_passed && efficient))
                        {
                            reasons.push("Need three additional passes or equal passes with 25% lower latency or fewer spikes".into());
                        }
                    }
                    _ => reasons.push("Missing or invalid end-to-end chunk timing".into()),
                }
            } else {
                reasons
                    .push("G2 requires both incumbent panels and candidate stress results".into());
            }
        }
        GateLevel::G3SealedHoldout => {
            let absolute = c.episodes_passed >= 42;
            let relative = paired_bootstrap
                .as_ref()
                .is_some_and(|ci| ci.delta_mean + 1e-9 >= 0.10 && ci.ci95_low > 0.);
            if !absolute && !relative {
                reasons.push(
                    "Need 42/60 or a paired ten-point gain with a positive 95% lower bound".into(),
                );
            }
            if !min_successes(c, 12) {
                reasons.push("Each G3 family requires 12/20".into());
            }
            if c.records
                .iter()
                .any(|r| r.subgoals.catastrophic_failure || r.subgoals.peak_tilt_deg >= 90.0)
            {
                reasons.push(
                    "Catastrophic contact or flip in holdout, including failed trials".into(),
                );
            }
            if c.records.iter().any(|r| r.subgoals.unclassified_contact) {
                reasons
                    .push("Cannot rule out catastrophic collisions on every holdout trial".into());
            }
        }
    }
    let promoted = reasons.is_empty();
    GateVerdict {
        gate,
        promoted,
        status_label: (if promoted {
            "promoted"
        } else {
            "incumbent retained"
        })
        .into(),
        reasons,
        paired_bootstrap,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_abc_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn standard_panels_are_disjoint_and_reject_training_overlap() {
        let empty = BTreeSet::new();
        let (dev, holdout, ood) = build_standard_panels(&empty).expect("build panels");
        assert_eq!(dev.entries.len(), 30);
        assert_eq!(holdout.entries.len(), 60);
        assert!(holdout.sealed);
        assert_eq!(ood.entries.len(), 18);

        let mut colliding = BTreeSet::new();
        colliding.insert(1_000_005);
        let err = build_standard_panels(&colliding).unwrap_err();
        assert!(err.contains("Seed collision"));
    }

    #[test]
    fn panel_reset_payload_is_deterministic_and_applies_ood_modifiers() {
        let sc = json!({
            "id": "tidybot_02_toys_table_box",
            "title": "Sc2",
            "instruction": "Sort toys",
            "robot_start": [0.0, 0.0, 0.0],
            "dynamic_objects": ["Red Rubiks Cube"],
            "scene": {
                "objects": [
                    {
                        "id": "coffee_table", "name": "Coffee Table",
                        "position_m": [0.55, 1.18, 0.0], "dimensions_m": [0.84, 0.52, 0.44],
                        "yaw_deg": 0.0, "movable": false, "friction": 0.9
                    },
                    {
                        "id": "red_rubiks_cube", "name": "Red Rubiks Cube",
                        "position_m": [0.48, 0.22, 0.0], "dimensions_m": [0.044, 0.044, 0.044],
                        "yaw_deg": 18.0, "movable": true, "friction": 0.9
                    }
                ]
            }
        });
        let entry = EvalPanelEntry {
            index: 0,
            scenario_id: "tidybot_02_toys_table_box".to_owned(),
            seed: 3_000_101,
            domain_rand: true,
            perturb_xy_m: 0.0825,
            perturb_yaw_deg: 18.0,
            ood_friction_scale: 0.75,
            ood_distractor: true,
        };
        let (p1, s1) = build_panel_reset_payload(&sc, &entry, "ood_18");
        let (p2, s2) = build_panel_reset_payload(&sc, &entry, "ood_18");
        assert_eq!(p1, p2);
        assert_eq!(s1, s2);
        let objs = p1["scene"]["objects"].as_array().unwrap();
        assert_eq!(objs.len(), 3); // original 2 + OOD neutral distractor
        assert_eq!(objs[1]["friction"].as_f64().unwrap(), 0.675);
        assert_eq!(objs[2]["id"].as_str().unwrap(), "ood_neutral_distractor");
    }

    pub(super) fn make_rec(panel: &EvalPanelManifest, pass_per_sc: usize) -> PanelEvalDecision {
        let mut per_sc_seen: BTreeMap<String, usize> = BTreeMap::new();
        let recs: Vec<EpisodeEvalRecord> = panel
            .entries
            .iter()
            .map(|e| {
                let c = per_sc_seen.entry(e.scenario_id.clone()).or_insert(0);
                let passed = *c < pass_per_sc;
                *c += 1;
                EpisodeEvalRecord {
                    run_sha256: "test".into(),
                    evidence_sha256: "test".into(),
                    max_chunk_ms: Some(120.0),
                    index: e.index,
                    scenario_id: e.scenario_id.clone(),
                    seed: e.seed,
                    passed,
                    timed_out: false,
                    sim_ticks: 1000,
                    sim_time_s: 10.0,
                    wall_time_s: 5.0,
                    avg_infer_ms: Some(120.0),
                    subgoals: SubgoalMetrics {
                        binary_passed: passed,
                        catastrophic_failure: false,
                        unclassified_contact: false,
                        all_target_objects_in_bounds: true,
                        settle_window_ok: passed,
                        hard_safety_ok: true,
                        contacts_count: 0,
                        peak_tilt_deg: 0.5,
                        subgoal_passed: if passed { 4 } else { 3 },
                        subgoal_total: 4,
                        subgoal_ratio: if passed { 1.0 } else { 0.75 },
                        failed_checks: vec![],
                        subgoal_flags: BTreeMap::new(),
                        borderline_pass: false,
                        borderline_reasons: vec![],
                    },
                    perturbation: json!({}),
                    error: None,
                    evidence_dir: Some(format!("/test/{}", e.index)),
                }
            })
            .collect();
        summarize_panel_decision("run", panel, "wam", recs)
    }

    #[test]
    fn gates_g1_g2_g3_enforce_adr0004_thresholds() {
        let empty = BTreeSet::new();
        let (dev, holdout, ood) = build_standard_panels(&empty).unwrap();
        let dev_pass = make_rec(&dev, 5); // 15/30 = 50% >= 40%
        let ood_pass = make_rec(&ood, 2); // 6/18 = 33% >= 22.2%
        let g1_ok = evaluate_promotion_gate(
            GateLevel::G1Stage1Dev,
            &dev_pass,
            Some(&ood_pass),
            None,
            None,
            Some(0.0),
        );
        assert!(g1_ok.promoted, "{:?}", g1_ok.reasons);

        // G1 rejects missing FP audit
        let g1_no_fp = evaluate_promotion_gate(
            GateLevel::G1Stage1Dev,
            &dev_pass,
            Some(&ood_pass),
            None,
            None,
            None,
        );
        assert!(!g1_no_fp.promoted);

        // G2 promotes +20pp improvement with zero OOD regression
        let dev_better = make_rec(&dev, 7); // 21/30 = 70% (+20 pp)
        let g2_ok = evaluate_promotion_gate(
            GateLevel::G2Stage2Promotion,
            &dev_better,
            Some(&ood_pass),
            Some(&dev_pass),
            Some(&ood_pass),
            Some(0.0),
        );
        assert!(g2_ok.promoted, "{:?}", g2_ok.reasons);
        assert!(g2_ok.paired_bootstrap.as_ref().unwrap().ci95_low > 0.0);

        // G3 promotes 45/60 (75% >= 70%, 15/20 = 75% per scenario >= 60%)
        let hold_pass = make_rec(&holdout, 15);
        let g3_ok = evaluate_promotion_gate(
            GateLevel::G3SealedHoldout,
            &hold_pass,
            None,
            None,
            None,
            Some(0.0),
        );
        assert!(g3_ok.promoted, "{:?}", g3_ok.reasons);
    }

    fn timed(mut decision: PanelEvalDecision, ms: f64) -> PanelEvalDecision {
        decision.mean_infer_ms = Some(ms);
        for r in &mut decision.records {
            r.avg_infer_ms = Some(ms);
            r.max_chunk_ms = Some(ms);
        }
        decision
    }

    #[test]
    fn promotion_review_matrix() {
        use GateLevel::*;
        let (dev, mut synthetic, ood) = build_standard_panels(&BTreeSet::new()).unwrap();
        // No sealed file is read for this test. Give the fixture unrelated IDs.
        for e in &mut synthetic.entries {
            e.seed = 8500001 + e.index as u64;
        }
        synthetic.entries_sha256 = digest_for_test(&synthetic.entries);
        let base = timed(make_rec(&dev, 5), 1200.);
        let candidate = timed(make_rec(&dev, 7), 1200.);
        let stress = timed(make_rec(&ood, 2), 1200.);
        let g1 = |o, rate| {
            evaluate_promotion_gate(G1Stage1Dev, &base, Some(o), None, None, Some(rate)).promoted
        };
        assert!(g1(&stress, 0.));
        assert!(!g1(&stress, -0.1));
        assert!(!g1(&stress, 0.02));
        assert!(!g1(&base, 0.));
        let g2 = |c: &PanelEvalDecision, i: &PanelEvalDecision| {
            evaluate_promotion_gate(
                G2Stage2Promotion,
                c,
                Some(&stress),
                Some(i),
                Some(&stress),
                Some(0.),
            )
            .promoted
        };
        assert!(g2(&candidate, &base));
        assert!(!g2(&base, &base));
        assert!(g2(&timed(base.clone(), 800.), &base));
        assert!(!g2(&timed(candidate.clone(), 12000.), &base));
        let mut other = base.clone();
        other.records[0].seed += 500;
        assert!(!g2(&candidate, &other));
        let absolute = make_rec(&synthetic, 15);
        let prior = make_rec(&synthetic, 10);
        let g3 = |c: &PanelEvalDecision, i: Option<&PanelEvalDecision>| {
            evaluate_promotion_gate(G3SealedHoldout, c, None, i, None, Some(0.)).promoted
        };
        assert!(g3(&absolute, None));
        assert!(g3(&absolute, Some(&absolute)));
        assert!(g3(&make_rec(&synthetic, 13), Some(&prior)));
        let mut flip = absolute.clone();
        flip.records[19].subgoals.peak_tilt_deg = 178.;
        flip.records[19].subgoals.hard_safety_ok = false;
        assert!(!g3(&flip, Some(&prior)));
        assert!(!g3(&make_rec(&synthetic, 11), Some(&prior)));
    }

    fn digest_for_test(entries: &[EvalPanelEntry]) -> String {
        sha256_hex(&serde_json::to_vec(entries).unwrap())
    }

    #[test]
    fn gate_boundaries_and_comparable_inputs() {
        use GateLevel::*;
        let (dev, synthetic, ood) = build_standard_panels(&BTreeSet::new()).unwrap();
        let base = timed(make_rec(&dev, 4), 1200.);
        let stress = make_rec(&ood, 2);
        let g1 = |c: &PanelEvalDecision, o: &PanelEvalDecision| {
            evaluate_promotion_gate(G1Stage1Dev, c, Some(o), None, None, Some(0.01999)).promoted
        };
        assert!(g1(&base, &stress));
        assert!(!g1(&make_rec(&dev, 3), &stress));
        assert!(!g1(&base, &make_rec(&ood, 1)));
        {
            let mut bad = base.clone();
            bad.records[5].index = 6;
            assert!(!g1(&bad, &stress));
        }
        let mut other = stress.clone();
        other.settings = json!({"checkpoint_sha256":"different"});
        assert!(!g1(&base, &other));
        let mut stale = base.clone();
        stale.judge_contract_version = "aisle.judge_contract/v1".into();
        assert!(!g1(&stale, &stress));
        let mut unsafe_pass = base.clone();
        unsafe_pass.records[0].subgoals.peak_tilt_deg = 5.;
        assert!(!g1(&unsafe_pass, &stress));

        let better = make_rec(&dev, 5);
        let g2 = |c: &PanelEvalDecision, o: &PanelEvalDecision, waiver| {
            evaluate_rules(
                G2Stage2Promotion,
                c,
                Some(o),
                Some(&base),
                Some(&stress),
                Some(0.),
                waiver,
            )
            .promoted
        };
        assert!(g2(&timed(base.clone(), 900.), &stress, false));
        assert!(!g2(&timed(base.clone(), 900.01), &stress, false));
        assert!(g2(&timed(better.clone(), 1500.), &stress, false));
        assert!(!g2(&timed(better.clone(), 1500.01), &stress, false));
        assert!(g2(&timed(better.clone(), 1500.01), &stress, true));
        assert!(!g2(&better, &make_rec(&ood, 1), false));
        let mut peak = stress.clone();
        peak.records[1].max_chunk_ms = Some(1620.);
        assert!(!g2(&better, &peak, false));
        let mut records = better.records.clone();
        let weaker = make_rec(&dev, 3);
        records[..10].clone_from_slice(&weaker.records[..10]);
        let stronger = make_rec(&dev, 7);
        records[10..].clone_from_slice(&stronger.records[10..]);
        let regression = summarize_panel_decision("run", &dev, "wam", records);
        assert!(!g2(&regression, &stress, false));

        let g3 = |c: &PanelEvalDecision, i: Option<&PanelEvalDecision>| {
            evaluate_promotion_gate(G3SealedHoldout, c, None, i, None, Some(0.)).promoted
        };
        assert!(!g3(&make_rec(&synthetic, 13), None));
        assert!(g3(&make_rec(&synthetic, 14), None));
        assert!(g3(
            &make_rec(&synthetic, 12),
            Some(&make_rec(&synthetic, 10))
        ));
        let mut bad = make_rec(&synthetic, 15);
        bad.records[17].subgoals.catastrophic_failure = true;
        assert!(!g3(&bad, None));
        bad.records[17].subgoals.catastrophic_failure = false;
        bad.records[17].subgoals.unclassified_contact = true;
        assert!(!g3(&bad, None));
        assert!(!g3(&base, None));
        let mut rows = make_rec(&synthetic, 19).records;
        rows[..20].clone_from_slice(&make_rec(&synthetic, 11).records[..20]);
        assert!(!g3(
            &summarize_panel_decision("run", &synthetic, "wam", rows),
            None
        ));
    }
}
