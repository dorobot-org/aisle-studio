//! ADR 0004 Pure-Rust Closed-Loop ImageWAM Evaluation Suite & Promotion Gate Runner.
//!
//! Executes a locked evaluation panel (`dev_30.json`, `ood_18.json`, or explicitly unsealed
//! `holdout_60_sealed.json`) against a live AISLE Studio simulator (`nano_sim_server`) and
//! an ImageWAM inference endpoint (`ws://.../v1/oasp/ws` or `http://...`), writes structured
//! per-episode receipts, native 3D Evidence Replays, `decision.json`, `fp_audit_queue.json`,
//! and optional ADR 0004 Gate G1/G2/G3 promotion verdicts (`gate_verdict.json`).

use std::path::{Path, PathBuf};

use dorobot_dora_factory::eval_panel::{
    audit, build_panel_reset_payload, load_panel,
    promotion::{self, GateInputs},
    run::{read, Run},
    EpisodeEvalRecord, GateLevel,
};
use dorobot_dora_factory::imagewam_client::{
    checkpoint_digest, discover_checkpoint, positive_count, run_imagewam_panel_episode,
    AlohaNanoWorkspace, ImageWamActionSpace, ImageWamRolloutConfig,
};
use serde_json::{json, Value};

fn print_usage() {
    eprintln!(
        "Usage: imagewam_eval_suite --panel <PANEL.json> --arena <URL> --endpoint <OASP_OR_HTTP> \
         --model <ID> --out-dir <DIR> [options]\n\
         Options:\n\
         --scenarios-dir <DIR>         Directory containing <scenario_id>.json (default: tools/dora_skill_factory/scenarios)\n\
         --checkpoint-sha256 <HEX>   Pin exact weights (otherwise HTTP /health is required)\n\
         --finalize                   Validate a completed run offline without starting trials\n\
         --token <BEARER>              OASP/HTTP Bearer token\n\
         --action-space <native17_p14|native17|native14|aloha> Action contract (default: native14)\n\
         --hybrid-nav                  Stage-1 Hierarchical Hybrid mode: navigate and verify odometry before each station prompt\n\
         --system2                     System-2 Outer-Loop (onboard-RGB station align + carry lift + dock) x System-1 ImageWAM\n\
         --system2-vlm-endpoint <URL>  System-2 VLM Brain OpenAI endpoint (e.g. http://10.145.202.56:8028 for M3 PAT-orchestrator 27B)\n\
         --system2-vlm-model <ID>      System-2 VLM Brain model ID (default: PAT-orchestrator)\n\
         --stage-prompts               Switch canonical 12-stage sub-task prompts per stage in --system2 mode\n\
         --zero-strafe                 Zero lateral strafe velocity during whole-body 17-DoF execution\n\
         --base-vel-gain <F64>         Linear base velocity gain for whole-body 17-DoF execution (default: 1.0)\n\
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
         --incumbent-dev <PATH>        Matched development (G2) or holdout (G3) decision.json\n\
         --incumbent-ood <PATH>        Incumbent Panel C decision.json for Gate G2\n\
         --latency-tradeoff <PATH>     Document a reviewed, decision-specific G2 exception\n\
         --eligibility-verdict <PATH>  Approved public gate_verdict.json for G3\n\
         Promotion verifies fp_audit.json next to each candidate decision."
    );
}

fn usage() -> ! {
    print_usage();
    std::process::exit(2);
}

fn run_suite() -> Result<(), String> {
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
    let mut system2 = false;
    let mut system2_vlm_endpoint: Option<String> = None;
    let mut system2_vlm_model: Option<String> = None;
    let mut use_stage_prompts = false;
    let mut zero_strafe = false;
    let mut base_vel_gain: f64 = 1.0;
    let mut best_of_k: usize = 1;
    let mut cycles: usize = 40;
    let mut exec_horizon: usize = 8;
    let mut sim_steps: Option<usize> = None;
    let mut flow_steps: usize = 10;
    let mut publish_evidence_dir: Option<PathBuf> = None;
    let mut shard: Option<(usize, usize)> = None;
    let mut unseal_holdout_approved = false;
    let mut gate: Option<GateLevel> = None;
    let mut inputs = GateInputs::default();
    let mut checkpoint = None;
    let mut finalize = false;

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
            "--system2" => system2 = true,
            "--system2-vlm-endpoint" => system2_vlm_endpoint = Some(next(&mut i)),
            "--system2-vlm-model" => system2_vlm_model = Some(next(&mut i)),
            "--stage-prompts" => use_stage_prompts = true,
            "--zero-strafe" => zero_strafe = true,
            "--base-vel-gain" => {
                base_vel_gain = next(&mut i).parse().unwrap_or_else(|_| usage());
            }
            "--best-of-k" => best_of_k = positive_count("--best-of-k", next(&mut i)),
            "--cycles" => cycles = positive_count("--cycles", next(&mut i)),
            "--exec-horizon" => exec_horizon = positive_count("--exec-horizon", next(&mut i)),
            "--sim-steps" => sim_steps = Some(positive_count("--sim-steps", next(&mut i))),
            "--flow-steps" => flow_steps = positive_count("--flow-steps", next(&mut i)),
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
            "--ood-decision" => inputs.ood = Some(PathBuf::from(next(&mut i))),
            "--incumbent-dev" => inputs.incumbent = Some(PathBuf::from(next(&mut i))),
            "--incumbent-ood" => inputs.incumbent_ood = Some(PathBuf::from(next(&mut i))),
            "--fp-rate" => {
                return Err(
                    "Use completed fp_audit.json reviews. A claimed --fp-rate is insufficient"
                        .into(),
                )
            }
            "--finalize" => finalize = true,
            "--checkpoint-sha256" => checkpoint = Some(checkpoint_digest(&next(&mut i))?),
            "--latency-tradeoff" => inputs.latency_tradeoff = Some(next(&mut i).into()),
            "--eligibility-verdict" => inputs.eligibility_verdict = Some(next(&mut i).into()),
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            other => {
                eprintln!("Unknown arg: {other}");
                usage();
            }
        }
        i += 1;
    }

    let panel_path = panel_path.unwrap_or_else(|| usage());
    let out_dir = out_dir.unwrap_or_else(|| usage());
    if model.trim().is_empty() || shard.is_some() && (finalize || gate.is_some()) {
        return Err("Supply a model and finalize or evaluate gates outside shard workers".into());
    }
    if let Some(level) = gate {
        inputs.check(level)?;
    }
    if gate.is_none()
        && (inputs.ood.is_some()
            || inputs.incumbent.is_some()
            || inputs.incumbent_ood.is_some()
            || inputs.latency_tradeoff.is_some())
    {
        return Err("Promotion inputs require --gate".into());
    }
    let sealed = panel_path
        .file_name()
        .is_some_and(|name| name == "holdout_60_sealed.json");
    if sealed != unseal_holdout_approved
        || sealed != inputs.eligibility_verdict.is_some()
        || gate.is_some_and(|g| (g == GateLevel::G3SealedHoldout) != sealed)
    {
        return Err("Sealed evaluations require prior public eligibility and --unseal-holdout-approved. G3 requires the sealed panel".into());
    }
    let public = if sealed {
        None
    } else {
        Some(load_panel(&panel_path, false)?)
    };
    if gate.is_some() && public.as_ref().is_some_and(|p| p.panel_id != "dev_30") {
        return Err("G1 and G2 require the development panel as primary".into());
    }
    let checkpoint = match checkpoint {
        Some(id) => id,
        None if finalize => {
            let existing: Value = read(&out_dir.join("manifest_lock.json"))?;
            checkpoint_digest(
                existing["identity"]["settings"]["checkpoint_sha256"]
                    .as_str()
                    .unwrap_or(""),
            )?
        }
        None => discover_checkpoint(&endpoint, &model)?,
    };
    let sim_steps_per_action = sim_steps.unwrap_or(match action_space {
        ImageWamActionSpace::Native14
        | ImageWamActionSpace::Native17
        | ImageWamActionSpace::Native17P14 => 5,
        ImageWamActionSpace::AlohaRetarget => 8,
    });
    let resolved_vlm_model = system2_vlm_endpoint.as_ref().map(|_| {
        system2_vlm_model
            .clone()
            .unwrap_or_else(|| "PAT-orchestrator".to_owned())
    });
    let mut settings_map = serde_json::Map::new();
    settings_map.insert("kind".into(), json!("imagewam"));
    settings_map.insert("model".into(), json!(model));
    settings_map.insert("checkpoint_sha256".into(), json!(checkpoint));
    settings_map.insert("action_space".into(), json!(action_space.as_str()));
    settings_map.insert("hybrid_nav".into(), json!(hybrid_nav));
    settings_map.insert("system2".into(), json!(system2));
    if let Some(ref vm) = resolved_vlm_model {
        settings_map.insert("system2_vlm_model".into(), json!(vm));
        if system2_vlm_endpoint
            .as_deref()
            .is_some_and(dorobot_dora_factory::pat_brain::is_oasp_ws_endpoint)
        {
            settings_map.insert("system2_vlm_transport".into(), json!("oasp_ws"));
        }
    }
    settings_map.insert("use_stage_prompts".into(), json!(use_stage_prompts));
    settings_map.insert("zero_strafe".into(), json!(zero_strafe));
    settings_map.insert("base_vel_gain".into(), json!(base_vel_gain));
    settings_map.insert("best_of_k".into(), json!(best_of_k));
    settings_map.insert("cycles".into(), json!(cycles));
    settings_map.insert("exec_horizon".into(), json!(exec_horizon));
    settings_map.insert("sim_steps_per_action".into(), json!(sim_steps_per_action));
    settings_map.insert("flow_steps".into(), json!(flow_steps));
    let settings = Value::Object(settings_map);
    let resolve = |id: &str| scenarios_dir.join(format!("{id}.json"));
    let panel = if let Some(public) = public {
        public
    } else {
        inputs.canonicalize()?;
        promotion::authorize_holdout(
            inputs
                .eligibility_verdict
                .as_deref()
                .ok_or("Missing eligibility")?,
            &settings,
            resolve,
            &out_dir,
        )?;
        load_panel(&panel_path, true)?
    };
    let mode_tag = if system2 {
        match (resolved_vlm_model.as_deref(), use_stage_prompts) {
            (Some(vm), true) => format!("sys2-vlm({vm})-subtask"),
            (Some(vm), false) => format!("sys2-vlm({vm})"),
            (None, true) => "sys2-subtask".to_owned(),
            (None, false) => "sys2".to_owned(),
        }
    } else if hybrid_nav {
        "hybrid".to_owned()
    } else {
        "direct".to_owned()
    };
    let controller = format!("imagewam:{model}:{}:{mode_tag}:k={best_of_k}", action_space.as_str());
    let run = Run::open(&out_dir, panel, &controller, settings, resolve)?;
    inputs.canonicalize()?;
    if !finalize {
        let publish = publish_evidence_dir.unwrap_or_else(|| run.root.join("evidence"));
        for entry in &run.panel.entries {
            if shard.is_some_and(|(k, n)| entry.index % n != k) {
                continue;
            }
            let Some(trial) = run.start(entry)? else {
                println!("[eval-wam] SKIP verified trial #{}", entry.index);
                continue;
            };
            let scenario = &run.scenarios[&entry.scenario_id];
            let prompt = scenario["instruction"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| scenario["title"].as_str())
                .unwrap_or(&entry.scenario_id)
                .to_owned();
            let (payload, perturbation) =
                build_panel_reset_payload(scenario, entry, &run.panel.panel_id);
            let cfg = ImageWamRolloutConfig {
                arena_url: arena.clone(),
                imagewam_endpoint: endpoint.clone(),
                bearer_token: token.clone(),
                model: model.clone(),
                checkpoint_sha256: Some(checkpoint.clone()),
                prompt,
                scenario_path: resolve(&entry.scenario_id),
                publish_dir: Some(publish.clone()),
                replan_cycles: cycles,
                exec_horizon,
                sim_steps_per_action,
                flow_steps,
                seed: entry.seed,
                head_tilt_rad: 0.55,
                approach_base_pose: None,
                hybrid_nav,
                system2,
                use_stage_prompts,
                zero_strafe,
                base_vel_gain,
                workspace: AlohaNanoWorkspace::nano_base_tabletop(0.035, 0.44),
                action_space,
                best_of_k,
                custom_reset_payload: Some(payload),
                system2_vlm_endpoint: system2_vlm_endpoint.clone(),
                system2_vlm_model: resolved_vlm_model.clone(),
            };
            let summary = run_imagewam_panel_episode(&cfg, scenario).map_err(|e| {
                format!(
                    "Trial #{} {} seed={} is retryable: {e}",
                    entry.index, entry.scenario_id, entry.seed
                )
            })?;
            let passed = summary.judge_passed.ok_or("Judge unavailable")?;
            let evidence = Path::new(
                summary
                    .published_run_dir
                    .as_deref()
                    .ok_or("Missing evidence")?,
            );
            let row = EpisodeEvalRecord {
                index: entry.index,
                scenario_id: entry.scenario_id.clone(),
                seed: entry.seed,
                passed,
                timed_out: false,
                sim_ticks: summary.sim_ticks,
                sim_time_s: summary.judge["sim_time_s"]
                    .as_f64()
                    .ok_or("Missing simulator time")?,
                wall_time_s: summary.wall_time_s,
                avg_infer_ms: Some(summary.avg_infer_ms),
                max_chunk_ms: Some(summary.max_infer_ms),
                subgoals: summary.subgoals,
                perturbation,
                error: None,
                evidence_dir: None,
                run_sha256: String::new(),
                evidence_sha256: String::new(),
            };
            trial.record(row, &summary.judge, evidence)?;
            println!(
                "[eval-wam] #{} {} seed={} {} mean chunk={:.1}ms wall={:.1}s",
                entry.index,
                entry.scenario_id,
                entry.seed,
                if passed { "PASS" } else { "FAIL" },
                summary.avg_infer_ms,
                summary.wall_time_s
            );
        }
    }
    if shard.is_none() {
        let d = run.decision()?;
        audit::publish(&run.root, &d)?;
        if let Some(level) = gate {
            let proof = promotion::publish(&run, level, &inputs)?;
            println!(
                "[eval-wam] GATE {level:?} {} reasons={}",
                proof["status_label"], proof["reasons"]
            );
        }
        println!(
            "[eval-wam] DONE {} PASS={}/{} subgoals={:.1}%",
            d.panel_id,
            d.episodes_passed,
            d.episodes_total,
            100. * d.mean_subgoal_ratio
        );
    }
    Ok(())
}

fn main() {
    if let Err(e) = run_suite() {
        eprintln!("[imagewam_eval_suite] {e}");
        std::process::exit(1);
    }
}
