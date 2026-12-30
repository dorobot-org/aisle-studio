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

pub const JUDGE_CONTRACT_VERSION: &str = "aisle.judge_contract/v1";
pub const PANEL_SCHEMA_VERSION: &str = "aisle.eval_panel/v1";
pub const DECISION_SCHEMA_VERSION: &str = "aisle.eval_decision/v1";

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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubgoalMetrics {
    pub binary_passed: bool,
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

/// Pure-Rust FIPS 180-4 SHA-256 hex digest (zero external crate dependency).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(((data.len() + 9 + 63) / 64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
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
        let seed = v["seed"]
            .as_u64()
            .ok_or_else(|| format!("Missing u64 seed at {}:{}", episodes_jsonl.display(), idx + 1))?;
        seeds.insert(seed);
    }
    Ok(seeds)
}

fn build_manifest(panel_id: &str, kind: PanelKind, sealed: bool, entries: Vec<EvalPanelEntry>) -> EvalPanelManifest {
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
    let bytes = fs::read(panel_path)
        .map_err(|e| format!("Read panel {}: {e}", panel_path.display()))?;
    let panel: EvalPanelManifest = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Parse panel {}: {e}", panel_path.display()))?;
    let canonical = serde_json::to_vec(&panel.entries).unwrap_or_default();
    let got = sha256_hex(&canonical);
    if got != panel.entries_sha256 {
        return Err(format!(
            "Panel {} integrity check failed: expected {}, computed {got}",
            panel_path.display(),
            panel.entries_sha256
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
        let candidates: [[f64; 2]; 4] = [
            [-0.78, -0.78],
            [0.82, -0.78],
            [-0.88, -0.05],
            [-0.72, 0.56],
        ];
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

/// Extracts standardized sub-goal (`S1..S5`) and hard-safety metrics from `/debug/judge` output,
/// separating safety invariants from task sub-goals and flagging borderline PASS episodes for
/// mandatory ADR 0004 False-Positive Audit.
pub fn extract_subgoal_metrics(judge: &Value) -> SubgoalMetrics {
    let binary_passed = judge["passed"].as_bool().unwrap_or(false);
    let contacts_count = judge["eval"]["contacts"]
        .as_object()
        .map_or(0, |m| m.len());
    let peak_tilt_deg = judge["eval"]["wheel_guard"]["peak_tilt_deg"]
        .as_f64()
        .unwrap_or(0.0);

    let mut subgoal_flags = BTreeMap::new();
    let mut failed_checks = Vec::new();
    let mut safety_check_failed = false;
    let mut borderline_reasons = Vec::new();

    if let Some(checks) = judge["checks"].as_array() {
        for chk in checks {
            let name = chk["name"].as_str().unwrap_or("unnamed").to_owned();
            let ok = chk["passed"].as_bool().unwrap_or(false);
            if !ok {
                failed_checks.push(name.clone());
            }
            let is_safety = name == "zero_furniture_contacts" || name == "upright_supported";
            if is_safety {
                if !ok {
                    safety_check_failed = true;
                }
            } else {
                subgoal_flags.insert(name.clone(), ok);
            }
            // Flag tight PASS margins (within 10% of threshold) for FP audit queue.
            if binary_passed && ok {
                if let (Some(actual), Some(max_v)) =
                    (chk["distance_m"].as_f64(), chk["max_distance_m"].as_f64())
                {
                    if max_v > 0.0 && actual >= max_v * 0.90 {
                        borderline_reasons.push(format!("{name}: {actual:.4}m >= 90% of {max_v:.4}m"));
                    }
                }
                if let (Some(peak), Some(min_v)) = (
                    chk["peak_distance_m"].as_f64(),
                    chk["min_distance_m"].as_f64(),
                ) {
                    if min_v > 0.0 && peak <= min_v * 1.10 {
                        borderline_reasons.push(format!("{name}: {peak:.4}m <= 110% of {min_v:.4}m"));
                    }
                }
            }
        }
    }

    if binary_passed && peak_tilt_deg >= 4.0 {
        borderline_reasons.push(format!("peak_tilt_deg={peak_tilt_deg:.2} >= 4.0"));
    }

    let hard_safety_ok = !safety_check_failed && contacts_count == 0 && peak_tilt_deg < 5.0;
    let subgoal_total = subgoal_flags.len();
    let subgoal_passed = subgoal_flags.values().filter(|&&v| v).count();
    let subgoal_ratio = if subgoal_total > 0 {
        subgoal_passed as f64 / subgoal_total as f64
    } else if binary_passed {
        1.0
    } else {
        0.0
    };

    SubgoalMetrics {
        binary_passed: binary_passed && hard_safety_ok,
        hard_safety_ok,
        contacts_count,
        peak_tilt_deg,
        subgoal_passed,
        subgoal_total,
        subgoal_ratio,
        failed_checks,
        subgoal_flags,
        borderline_pass: binary_passed && hard_safety_ok && !borderline_reasons.is_empty(),
        borderline_reasons,
    }
}

pub fn summarize_panel_decision(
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
        records.iter().map(|r| r.subgoals.subgoal_ratio).sum::<f64>() / episodes_total as f64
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
        .filter(|r| r.subgoals.borderline_pass)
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
        schema: DECISION_SCHEMA_VERSION.to_owned(),
        run_id: run_id.to_owned(),
        panel_id: panel.panel_id.clone(),
        panel_sha256: panel.entries_sha256.clone(),
        judge_contract_version: panel.judge_contract_version.clone(),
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

fn matched_pass_vectors(a: &PanelEvalDecision, b: &PanelEvalDecision) -> Option<(Vec<bool>, Vec<bool>)> {
    if a.records.len() != b.records.len() || a.records.is_empty() {
        return None;
    }
    let map_a: BTreeMap<u64, bool> = a.records.iter().map(|r| (r.seed, r.passed)).collect();
    let mut va = Vec::with_capacity(b.records.len());
    let mut vb = Vec::with_capacity(b.records.len());
    for rb in &b.records {
        let pa = *map_a.get(&rb.seed)?;
        va.push(pa);
        vb.push(rb.passed);
    }
    Some((va, vb))
}

/// Evaluates ADR 0004 quantitative promotion Gates G1 / G2 / G3.
pub fn evaluate_promotion_gate(
    gate: GateLevel,
    candidate_main: &PanelEvalDecision,
    candidate_ood: Option<&PanelEvalDecision>,
    incumbent_main: Option<&PanelEvalDecision>,
    incumbent_ood: Option<&PanelEvalDecision>,
    audited_fp_rate: Option<f64>,
) -> GateVerdict {
    let mut reasons = Vec::new();
    let paired_bootstrap = incumbent_main
        .and_then(|inc| matched_pass_vectors(inc, candidate_main))
        .and_then(|(va, vb)| paired_bootstrap_ci(&va, &vb, 1000, 42));

    match gate {
        GateLevel::G1Stage1Dev => {
            if candidate_main.pass_rate + 1e-9 < 0.40 {
                reasons.push(format!(
                    "Dev PASS {:.1}% < 40.0% threshold",
                    candidate_main.pass_rate * 100.0
                ));
            }
            if candidate_main.mean_subgoal_ratio + 1e-9 < 0.65 {
                reasons.push(format!(
                    "Dev mean sub-goal {:.1}% < 65.0% threshold",
                    candidate_main.mean_subgoal_ratio * 100.0
                ));
            }
            for sid in STANDARD_SCENARIOS {
                let sc_pass = candidate_main
                    .per_scenario
                    .get(sid)
                    .map_or(0.0, |s| s.pass_rate);
                if sc_pass + 1e-9 < 0.20 {
                    reasons.push(format!(
                        "Scenario {sid} PASS {:.1}% < 20.0% floor",
                        sc_pass * 100.0
                    ));
                }
            }
            if candidate_main.pass_safety_violations > 0 {
                reasons.push(format!(
                    "{} safety violations inside PASS episodes",
                    candidate_main.pass_safety_violations
                ));
            }
            match candidate_ood {
                Some(ood) if ood.pass_rate + 1e-9 >= (4.0 / 18.0) => {}
                Some(ood) => reasons.push(format!(
                    "OOD Panel C PASS {:.1}% ({}/{}) < 22.2% (4/18)",
                    ood.pass_rate * 100.0,
                    ood.episodes_passed,
                    ood.episodes_total
                )),
                None => reasons.push("Missing mandatory OOD Panel C evaluation".to_owned()),
            }
            match audited_fp_rate {
                Some(fp) if fp < 0.02 => {}
                Some(fp) => reasons.push(format!("Audited FP rate {:.2}% >= 2.0% ceiling", fp * 100.0)),
                None => reasons.push("Missing mandatory False-Positive Audit (< 2%)".to_owned()),
            }
        }
        GateLevel::G2Stage2Promotion => {
            let Some(inc) = incumbent_main else {
                reasons.push("Missing incumbent Dev Panel A baseline for G2 comparison".to_owned());
                return GateVerdict {
                    gate,
                    promoted: false,
                    status_label: "incumbent retained".to_owned(),
                    reasons,
                    paired_bootstrap,
                };
            };
            let delta = candidate_main.pass_rate - inc.pass_rate;
            if delta + 1e-9 < 0.10 {
                reasons.push(format!(
                    "Dev PASS delta {:+.1} pp < +10.0 pp promotion threshold",
                    delta * 100.0
                ));
            }
            for sid in STANDARD_SCENARIOS {
                let inc_r = inc.per_scenario.get(sid).map_or(0.0, |s| s.pass_rate);
                let cand_r = candidate_main
                    .per_scenario
                    .get(sid)
                    .map_or(0.0, |s| s.pass_rate);
                if cand_r + 0.05 + 1e-9 < inc_r {
                    reasons.push(format!(
                        "Scenario {sid} regressed by {:.1} pp (> 5.0 pp floor)",
                        (cand_r - inc_r) * 100.0
                    ));
                }
            }
            if let (Some(c_ood), Some(i_ood)) = (candidate_ood, incumbent_ood) {
                if c_ood.pass_rate + 1e-9 < i_ood.pass_rate {
                    reasons.push(format!(
                        "OOD Panel C regressed: {:.1}% < incumbent {:.1}%",
                        c_ood.pass_rate * 100.0,
                        i_ood.pass_rate * 100.0
                    ));
                }
            } else {
                reasons.push("Missing OOD Panel C comparison against incumbent".to_owned());
            }
            if candidate_main.pass_safety_violations > 0 {
                reasons.push(format!(
                    "{} safety violations inside PASS episodes",
                    candidate_main.pass_safety_violations
                ));
            }
        }
        GateLevel::G3SealedHoldout => {
            if candidate_main.pass_rate + 1e-9 < 0.70 {
                reasons.push(format!(
                    "Sealed Holdout PASS {:.1}% < 70.0% release threshold",
                    candidate_main.pass_rate * 100.0
                ));
            }
            for sid in STANDARD_SCENARIOS {
                let sc_pass = candidate_main
                    .per_scenario
                    .get(sid)
                    .map_or(0.0, |s| s.pass_rate);
                if sc_pass + 1e-9 < 0.60 {
                    reasons.push(format!(
                        "Sealed Holdout {sid} PASS {:.1}% < 60.0% per-scenario floor",
                        sc_pass * 100.0
                    ));
                }
            }
            if candidate_main.pass_safety_violations > 0 {
                reasons.push(format!(
                    "{} safety violations inside PASS episodes",
                    candidate_main.pass_safety_violations
                ));
            }
            if let Some(ref ci) = paired_bootstrap {
                if ci.ci95_low <= 0.0 {
                    reasons.push(format!(
                        "Paired bootstrap 95% CI [{:+.1} pp, {:+.1} pp] does not exclude 0",
                        ci.ci95_low * 100.0,
                        ci.ci95_high * 100.0
                    ));
                }
            }
        }
    }

    let promoted = reasons.is_empty();
    let status_label = if promoted {
        "promoted".to_owned()
    } else {
        "incumbent retained".to_owned()
    };
    GateVerdict {
        gate,
        promoted,
        status_label,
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

    #[test]
    fn gates_g1_g2_g3_enforce_adr0004_thresholds() {
        let empty = BTreeSet::new();
        let (dev, holdout, ood) = build_standard_panels(&empty).unwrap();
        let make_rec = |panel: &EvalPanelManifest, pass_per_sc: usize| {
            let mut per_sc_seen: BTreeMap<String, usize> = BTreeMap::new();
            let recs: Vec<EpisodeEvalRecord> = panel
                .entries
                .iter()
                .map(|e| {
                    let c = per_sc_seen.entry(e.scenario_id.clone()).or_insert(0);
                    let passed = *c < pass_per_sc;
                    *c += 1;
                    EpisodeEvalRecord {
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
                        evidence_dir: None,
                    }
                })
                .collect();
            summarize_panel_decision("run", panel, "wam", recs)
        };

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
}
