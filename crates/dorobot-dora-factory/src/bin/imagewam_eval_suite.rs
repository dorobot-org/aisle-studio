//! ADR 0004 Pure-Rust Closed-Loop ImageWAM Evaluation Suite & Promotion Gate Runner.
//!
//! Executes a locked evaluation panel (`dev_30.json`, `ood_18.json`, or explicitly unsealed
//! `holdout_60_sealed.json`) against a live AISLE Studio simulator (`nano_sim_server`) and
//! an ImageWAM inference endpoint (`ws://.../v1/oasp/ws` or `http://...`), writes structured
//! per-episode receipts, native 3D Evidence Replays, `decision.json`, `fp_audit_queue.json`,
//! and optional ADR 0004 Gate G1/G2/G3 promotion verdicts (`gate_verdict.json`).

use std::fs;
use std::path::{Path, PathBuf};

use dorobot_dora_factory::eval_panel::{
    build_panel_reset_payload, evaluate_promotion_gate, load_and_verify_panel,
    summarize_panel_decision, EpisodeEvalRecord, GateLevel, PanelEvalDecision,
};
use dorobot_dora_factory::imagewam_client::{
    run_imagewam_inner_loop_episode, AlohaNanoWorkspace, ImageWamActionSpace,
    ImageWamRolloutConfig,
};
use serde_json::{json, Value};

fn usage() -> ! {
    eprintln!(
        "Usage: imagewam_eval_suite --panel <PANEL.json> --arena <URL> --endpoint <OASP_OR_HTTP> \
         --model <ID> --out-dir <DIR> [options]\n\
         Options:\n\
         --scenarios-dir <DIR>         Directory containing <scenario_id>.json (default: tools/dora_skill_factory/scenarios)\n\
         --token <BEARER>              OASP/HTTP Bearer token\n\
         --action-space <native14|aloha> Action contract (default: native14)\n\
         --hybrid-nav                  Stage-1 Hierarchical Hybrid mode: position base at task station before WAM cycles\n\
         --best-of-k <N>               Stage-2A kinematic safety filter candidate count (default: 1)\n\
         --cycles <N>                  Closed-loop replan cycles per episode (default: 40)\n\
         --exec-horizon <N>            Actions executed per 16-step chunk (default: 8)\n\
         --sim-steps <N>               Physics ticks per action (default: 5 = 20 Hz for native14)\n\
         --flow-steps <N>              ODE steps (default: 10)\n\
         --publish-evidence-dir <DIR>  Publish native 3D Evidence Replays into DIR\n\
         --shard <K/N>                 Run shard K of N (0-based)\n\
         --unseal-holdout-approved     Required to execute a sealed holdout panel\n\
         --gate <g1|g2|g3>             Evaluate ADR 0004 promotion gate after scoring\n\
         --ood-decision <PATH>         Panel C OOD decision.json for Gate G1/G2\n\
         --incumbent-dev <PATH>        Incumbent Panel A decision.json for Gate G2/G3\n\
         --incumbent-ood <PATH>        Incumbent Panel C decision.json for Gate G2\n\
         --fp-rate <F64>               Audited false-positive rate (e.g. 0.0) for Gate G1"
    );
    std::process::exit(2);
}

/// Deterministic Stage-1 outer-loop initial station pose `[x_m, y_m, yaw_deg]` aligned with
/// each scenario's first manipulation station (`--hybrid-nav`).
fn hybrid_initial_station_pose(scenario_id: &str) -> Option<[f64; 3]> {
    match scenario_id {
        // Face Plastic Drawer Cabinet (x=1.42, y=0.05, facing -X) from ~0.62 m clear standoff
        "tidybot_bimanual_plastic_drawer_open_place_close" => Some([0.78, 0.05, 0.0]),
        // Center floor object pickup zone facing Coffee Table / Storage Box (+Y)
        "tidybot_02_toys_table_box" => Some([0.05, 0.05, 90.0]),
        // Center floor pickup zone facing 3-section shelves (+Y)
        "tidybot_03_three_shelves" => Some([0.0, 0.0, 90.0]),
        _ => None,
    }
}

fn load_decision(path: &Path) -> Result<PanelEvalDecision, String> {
    let bytes = fs::read(path).map_err(|e| format!("Read {}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("Parse {}: {e}", path.display()))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut panel_path: Option<PathBuf> = None;
    let mut arena = String::from("http://127.0.0.1:8767");
    let mut endpoint = String::from("ws://127.0.0.1:8001/v1/oasp/ws");
    let mut token: Option<String> = std::env::var("OMINIX_API_KEY").ok();
    let mut model = String::from("ImageWAM-FLUX.2-4B-AdoraNano");
    let mut out_dir: Option<PathBuf> = None;
    let mut scenarios_dir = PathBuf::from("tools/dora_skill_factory/scenarios");
    let mut action_space = ImageWamActionSpace::Native14;
    let mut hybrid_nav = false;
    let mut best_of_k: usize = 1;
    let mut cycles: usize = 40;
    let mut exec_horizon: usize = 8;
    let mut sim_steps: Option<usize> = None;
    let mut flow_steps: usize = 10;
    let mut publish_evidence_dir: Option<PathBuf> = None;
    let mut shard: Option<(usize, usize)> = None;
    let mut unseal_holdout_approved = false;
    let mut gate: Option<GateLevel> = None;
    let mut ood_decision_path: Option<PathBuf> = None;
    let mut incumbent_dev_path: Option<PathBuf> = None;
    let mut incumbent_ood_path: Option<PathBuf> = None;
    let mut fp_rate: Option<f64> = None;

    let mut i = 0;
    while i < args.len() {
        let next = |idx: &mut usize| -> String {
            *idx += 1;
            args.get(*idx).cloned().unwrap_or_else(|| usage())
        };
        match args[i].as_str() {
            "--panel" => panel_path = Some(PathBuf::from(next(&mut i))),
            "--arena" => arena = next(&mut i),
            "--endpoint" => endpoint = next(&mut i),
            "--token" => token = Some(next(&mut i)),
            "--model" => model = next(&mut i),
            "--out-dir" => out_dir = Some(PathBuf::from(next(&mut i))),
            "--scenarios-dir" => scenarios_dir = PathBuf::from(next(&mut i)),
            "--action-space" => {
                action_space = ImageWamActionSpace::parse(&next(&mut i)).unwrap_or_else(|e| {
                    eprintln!("{e}");
                    std::process::exit(2);
                });
            }
            "--hybrid-nav" => hybrid_nav = true,
            "--best-of-k" => best_of_k = next(&mut i).parse().unwrap_or(1).max(1),
            "--cycles" => cycles = next(&mut i).parse().unwrap_or(40).max(1),
            "--exec-horizon" => exec_horizon = next(&mut i).parse().unwrap_or(8).max(1),
            "--sim-steps" => sim_steps = next(&mut i).parse().ok(),
            "--flow-steps" => flow_steps = next(&mut i).parse().unwrap_or(10).max(1),
            "--publish-evidence-dir" => publish_evidence_dir = Some(PathBuf::from(next(&mut i))),
            "--shard" => {
                let raw = next(&mut i);
                let (ks, ns) = raw.split_once('/').unwrap_or_else(|| usage());
                let k: usize = ks.parse().unwrap_or_else(|_| usage());
                let n: usize = ns.parse().unwrap_or_else(|_| usage());
                if n == 0 || k >= n {
                    usage();
                }
                shard = Some((k, n));
            }
            "--unseal-holdout-approved" => unseal_holdout_approved = true,
            "--gate" => {
                gate = match next(&mut i).to_ascii_lowercase().as_str() {
                    "g1" | "g1_stage1_dev" => Some(GateLevel::G1Stage1Dev),
                    "g2" | "g2_stage2_promotion" => Some(GateLevel::G2Stage2Promotion),
                    "g3" | "g3_sealed_holdout" => Some(GateLevel::G3SealedHoldout),
                    other => {
                        eprintln!("Invalid --gate '{other}'");
                        std::process::exit(2);
                    }
                };
            }
            "--ood-decision" => ood_decision_path = Some(PathBuf::from(next(&mut i))),
            "--incumbent-dev" => incumbent_dev_path = Some(PathBuf::from(next(&mut i))),
            "--incumbent-ood" => incumbent_ood_path = Some(PathBuf::from(next(&mut i))),
            "--fp-rate" => fp_rate = next(&mut i).parse().ok(),
            "-h" | "--help" => usage(),
            other => {
                eprintln!("Unknown arg: {other}");
                usage();
            }
        }
        i += 1;
    }

    let panel_path = panel_path.unwrap_or_else(|| usage());
    let out_dir = out_dir.unwrap_or_else(|| usage());
    let panel = load_and_verify_panel(&panel_path).unwrap_or_else(|e| {
        eprintln!("[imagewam_eval_suite] {e}");
        std::process::exit(1);
    });
    if panel.sealed && !unseal_holdout_approved {
        eprintln!(
            "[imagewam_eval_suite] REFUSED: '{}' is SEALED per ADR 0004 Pillar 2. Pass --unseal-holdout-approved ONLY after Dev+OOD promotion gates pass.",
            panel.panel_id
        );
        std::process::exit(2);
    }

    let ep_dir = out_dir.join("episodes");
    fs::create_dir_all(&ep_dir).expect("create episodes out dir");
    let sim_steps_per_action = sim_steps.unwrap_or(match action_space {
        ImageWamActionSpace::Native14 => 5,
        ImageWamActionSpace::AlohaRetarget => 8,
    });

    let manifest_lock = json!({
        "schema": "aisle.eval_manifest_lock/v1",
        "panel_id": panel.panel_id,
        "panel_sha256": panel.entries_sha256,
        "judge_contract_version": panel.judge_contract_version,
        "model": model,
        "endpoint": endpoint,
        "action_space": action_space.as_str(),
        "hybrid_nav": hybrid_nav,
        "best_of_k": best_of_k,
        "replan_cycles": cycles,
        "exec_horizon": exec_horizon,
        "sim_steps_per_action": sim_steps_per_action,
        "flow_steps": flow_steps,
    });
    let _ = fs::write(
        out_dir.join("manifest_lock.json"),
        serde_json::to_vec_pretty(&manifest_lock).unwrap_or_default(),
    );

    for entry in &panel.entries {
        if let Some((k, n)) = shard {
            if entry.index % n != k {
                continue;
            }
        }
        let rec_file = ep_dir.join(format!(
            "{:03}_{}_seed{}.json",
            entry.index, entry.scenario_id, entry.seed
        ));
        if rec_file.is_file() {
            println!(
                "[eval-wam] SKIP #{} {} seed={}",
                entry.index, entry.scenario_id, entry.seed
            );
            continue;
        }
        let sc_path = scenarios_dir.join(format!("{}.json", entry.scenario_id));
        let sc_doc: Value = fs::read_to_string(&sc_path)
            .and_then(|s| serde_json::from_str(&s).map_err(|e| std::io::Error::other(e.to_string())))
            .unwrap_or_else(|e| {
                eprintln!("[eval-wam] Read scenario {}: {e}", sc_path.display());
                std::process::exit(1);
            });
        let prompt = sc_doc["instruction"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| sc_doc["title"].as_str())
            .unwrap_or(&entry.scenario_id)
            .to_owned();
        let (reset_payload, perturb_summary) =
            build_panel_reset_payload(&sc_doc, entry, &panel.panel_id);
        let cfg = ImageWamRolloutConfig {
            arena_url: arena.clone(),
            imagewam_endpoint: endpoint.clone(),
            bearer_token: token.clone(),
            model: model.clone(),
            prompt,
            scenario_path: sc_path,
            publish_dir: publish_evidence_dir.clone(),
            replan_cycles: cycles,
            exec_horizon,
            sim_steps_per_action,
            flow_steps,
            seed: entry.seed,
            head_tilt_rad: 0.55,
            approach_base_pose: if hybrid_nav {
                hybrid_initial_station_pose(&entry.scenario_id)
            } else {
                None
            },
            workspace: AlohaNanoWorkspace::nano_base_tabletop(0.035, 0.440),
            action_space,
            best_of_k,
            custom_reset_payload: Some(reset_payload),
        };
        let record = match run_imagewam_inner_loop_episode(&cfg) {
            Ok(sum) => {
                let passed = sum.judge_passed == Some(true);
                println!(
                    "[eval-wam] #{:02}/{} {} seed={} -> {} subgoals={}/{} infer={:.1}ms wall={:.1}s",
                    entry.index + 1,
                    panel.entries.len(),
                    entry.scenario_id,
                    entry.seed,
                    if passed { "PASS" } else { "FAIL" },
                    sum.subgoals.subgoal_passed,
                    sum.subgoals.subgoal_total,
                    sum.avg_infer_ms,
                    sum.wall_time_s
                );
                EpisodeEvalRecord {
                    index: entry.index,
                    scenario_id: entry.scenario_id.clone(),
                    seed: entry.seed,
                    passed,
                    timed_out: false,
                    sim_ticks: sum.sim_ticks,
                    sim_time_s: sum.judge["sim_time_s"]
                        .as_f64()
                        .unwrap_or((sum.sim_ticks as f64) * 0.01),
                    wall_time_s: (sum.wall_time_s * 100.0).round() / 100.0,
                    avg_infer_ms: Some((sum.avg_infer_ms * 10.0).round() / 10.0),
                    subgoals: sum.subgoals,
                    perturbation: perturb_summary,
                    error: None,
                    evidence_dir: sum.published_run_dir,
                }
            }
            Err(err) => {
                eprintln!(
                    "[eval-wam] ERROR #{} {} seed={}: {err}",
                    entry.index, entry.scenario_id, entry.seed
                );
                EpisodeEvalRecord {
                    index: entry.index,
                    scenario_id: entry.scenario_id.clone(),
                    seed: entry.seed,
                    passed: false,
                    timed_out: false,
                    sim_ticks: 0,
                    sim_time_s: 0.0,
                    wall_time_s: 0.0,
                    avg_infer_ms: None,
                    subgoals: dorobot_dora_factory::eval_panel::extract_subgoal_metrics(
                        &json!({"passed": false}),
                    ),
                    perturbation: perturb_summary,
                    error: Some(err),
                    evidence_dir: None,
                }
            }
        };
        let _ = fs::write(
            &rec_file,
            serde_json::to_vec_pretty(&record).unwrap_or_default(),
        );
    }

    if shard.is_none() {
        let mut records = Vec::new();
        for entry in &panel.entries {
            let rec_file = ep_dir.join(format!(
                "{:03}_{}_seed{}.json",
                entry.index, entry.scenario_id, entry.seed
            ));
            if let Ok(bytes) = fs::read(&rec_file) {
                if let Ok(rec) = serde_json::from_slice::<EpisodeEvalRecord>(&bytes) {
                    records.push(rec);
                }
            }
        }
        let run_id = out_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("wam_eval")
            .to_owned();
        let controller = format!(
            "imagewam:{}:{}:k={}",
            model,
            action_space.as_str(),
            best_of_k
        );
        let decision = summarize_panel_decision(&run_id, &panel, &controller, records);
        let _ = fs::write(
            out_dir.join("decision.json"),
            serde_json::to_vec_pretty(&decision).unwrap_or_default(),
        );

        // Emit ADR 0004 Pillar 1 FP Audit queue: 100% of borderline PASS + >=10% sampled PASS.
        let mut fp_queue: Vec<Value> = Vec::new();
        let mut normal_passes: Vec<&EpisodeEvalRecord> = Vec::new();
        for r in &decision.records {
            if r.passed {
                if r.subgoals.borderline_pass {
                    fp_queue.push(json!({
                        "index": r.index, "scenario_id": r.scenario_id, "seed": r.seed,
                        "reason": "borderline_pass", "details": r.subgoals.borderline_reasons,
                        "evidence_dir": r.evidence_dir
                    }));
                } else {
                    normal_passes.push(r);
                }
            }
        }
        let sample_n = ((normal_passes.len() + 9) / 10).min(normal_passes.len());
        let stride = if sample_n > 0 {
            (normal_passes.len() / sample_n).max(1)
        } else {
            1
        };
        for r in normal_passes.into_iter().step_by(stride).take(sample_n) {
            fp_queue.push(json!({
                "index": r.index, "scenario_id": r.scenario_id, "seed": r.seed,
                "reason": "random_10pct_audit", "details": [],
                "evidence_dir": r.evidence_dir
            }));
        }
        let _ = fs::write(
            out_dir.join("fp_audit_queue.json"),
            serde_json::to_vec_pretty(&json!({
                "schema": "aisle.fp_audit_queue/v1",
                "panel_id": decision.panel_id,
                "total_passes": decision.episodes_passed,
                "audit_items": fp_queue
            }))
            .unwrap_or_default(),
        );

        println!(
            "[eval-wam] DONE {}: PASS={}/{} ({:.1}%) subgoals={:.1}% fp_queue={}",
            decision.panel_id,
            decision.episodes_passed,
            decision.episodes_total,
            decision.pass_rate * 100.0,
            decision.mean_subgoal_ratio * 100.0,
            fp_queue.len()
        );

        if let Some(gate_level) = gate {
            let ood_dec = ood_decision_path.as_deref().and_then(|p| load_decision(p).ok());
            let inc_dev = incumbent_dev_path.as_deref().and_then(|p| load_decision(p).ok());
            let inc_ood = incumbent_ood_path.as_deref().and_then(|p| load_decision(p).ok());
            let verdict = evaluate_promotion_gate(
                gate_level,
                &decision,
                ood_dec.as_ref(),
                inc_dev.as_ref(),
                inc_ood.as_ref(),
                fp_rate,
            );
            let _ = fs::write(
                out_dir.join("gate_verdict.json"),
                serde_json::to_vec_pretty(&verdict).unwrap_or_default(),
            );
            println!(
                "[eval-wam] GATE {:?}: {} (promoted={}) reasons={:?}",
                verdict.gate, verdict.status_label, verdict.promoted, verdict.reasons
            );
        }
    }
}
