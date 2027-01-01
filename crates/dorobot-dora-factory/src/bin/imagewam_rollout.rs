//! Pure-Rust AISLE Studio ImageWAM Inner-Loop Rollout CLI.
//!
//! Connects to `ms001` over `OASP/1.0-draft` (`ws://.../v1/oasp/ws`) or HTTP (`/v1/robotics/predict_action`),
//! streams live onboard 3-camera RGB (`head`, `left_wrist`, `right_wrist`) + proprio from a live
//! AISLE Studio simulator (`mujoco_sim_server.py` or `nano_sim_server`), retargets the 14-DoF
//! Aloha-AgileX action chunks to Adora Nano's dual 5-DoF arms, evaluates the independent simulator
//! Judge, and publishes full native 3D Evidence Replay artifacts (`gpu_frames.json`, `result.json`,
//! `imagewam_trace.json`) for AISLE Studio's 2x2 replay screen.

use std::fs;
use std::path::PathBuf;

use dorobot_dora_factory::eval_panel::{build_panel_reset_payload, EvalPanelEntry};
use dorobot_dora_factory::imagewam_client::{
    checkpoint_digest, positive_count, run_imagewam_inner_loop_episode, AlohaNanoWorkspace,
    ImageWamActionSpace, ImageWamRolloutConfig,
};

fn print_usage() {
    eprintln!(
        "Usage: imagewam_rollout --arena <URL> --endpoint <ws://.../v1/oasp/ws|http://...> \
         --model <ID> --scenario <PATH> --prompt <TEXT> [options]\n\
         Options:\n\
         --checkpoint-sha256 <HEX>    Require responses from these exact weights\n\
         --token <BEARER_TOKEN>       OASP/OminiX-API Bearer token\n\
         --publish-dir <DIR>          Evidence Replay output directory (e.g. ~/Library/Application Support/AISLE Studio/aisle)\n\
         --action-space <native17_p14|native17|native14|aloha> Action contract (default: aloha)\n\
         --system2                    Use System-2 Outer-Loop (onboard-RGB nav & align) x System-1 ImageWAM\n\
         --stage-prompts              Switch canonical 12-stage sub-task prompts per stage in --system2 mode\n\
         --zero-strafe                Zero lateral strafe velocity during whole-body 17-DoF execution\n\
         --base-vel-gain <F64>        Linear base velocity gain for whole-body 17-DoF execution (default: 1.0)\n\
         --best-of-k <N>              Stage-2A kinematic safety filter candidates per cycle (default: 1)\n\
         --panel-seed <U64>           Use deterministic ADR 0004 panel reset with this seed\n\
         --domain-rand                Enable domain randomization on --panel-seed reset\n\
         --perturb-xy <M>             Panel XY perturbation radius (default: 0.055)\n\
         --perturb-yaw <DEG>          Panel yaw perturbation deg (default: 12.0)\n\
         --cycles <N>                 Closed-loop replan cycles (default: 10)\n\
         --exec-horizon <N>           Actions executed per 16-step chunk (default: 8)\n\
         --sim-steps <N>              Physics ticks per executed action (default: 5 for native14 20Hz, 8 for aloha)\n\
         --flow-steps <N>             Flow Matching ODE steps (default: 10)\n\
         --seed <U64>                 Base RNG seed (default: 42)\n\
         --workspace <bimanual|nano>  Workspace preset (default: auto from scenario)\n\
         --center-y <F64>             Workbench target Y for bimanual cloth (default: 0.38)\n\
         --approach-base <X,Y,YAW>    Initial base pose `[x_m,y_m,yaw_deg]` for workbench/hybrid nav\n\
         --head-tilt <RAD>            Head tilt angle in rad (default: 0.80)\n\
         --summary-out <PATH>         Write full JSON rollout summary to file"
    );
}

fn usage() -> ! {
    print_usage();
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut arena = String::from("http://127.0.0.1:8767");
    let mut endpoint = String::from("ws://127.0.0.1:8001/v1/oasp/ws");
    let mut checkpoint_sha256 = None;
    let mut token: Option<String> = std::env::var("OMINIX_API_KEY").ok();
    let mut model = String::from("ImageWAM-FLUX.2-9B-RoboTwin");
    let mut scenario: Option<PathBuf> = None;
    let mut prompt = String::from("fold the t-shirt neatly");
    let mut publish_dir: Option<PathBuf> = None;
    let mut action_space = ImageWamActionSpace::AlohaRetarget;
    let mut system2 = false;
    let mut use_stage_prompts = false;
    let mut zero_strafe = false;
    let mut base_vel_gain: f64 = 1.0;
    let mut best_of_k: usize = 1;
    let mut panel_seed: Option<u64> = None;
    let mut domain_rand = false;
    let mut perturb_xy: f64 = 0.055;
    let mut perturb_yaw: f64 = 12.0;
    let mut cycles: usize = 10;
    let mut exec_horizon: usize = 8;
    let mut sim_steps: Option<usize> = None;
    let mut flow_steps: usize = 10;
    let mut seed: u64 = 42;
    let mut ws_mode = String::from("auto");
    let mut center_y: f64 = 0.38;
    let mut approach_base: Option<[f64; 3]> = None;
    let mut head_tilt: f64 = 0.80;
    let mut summary_out: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        let next = |idx: &mut usize| -> String {
            *idx += 1;
            args.get(*idx).cloned().unwrap_or_else(|| usage())
        };
        match args[i].as_str() {
            "--arena" => arena = next(&mut i),
            "--endpoint" => endpoint = next(&mut i),
            "--token" => token = Some(next(&mut i)),
            "--model" => model = next(&mut i),
            "--checkpoint-sha256" => {
                checkpoint_sha256 =
                    Some(checkpoint_digest(&next(&mut i)).unwrap_or_else(|_| usage()))
            }
            "--scenario" => scenario = Some(PathBuf::from(next(&mut i))),
            "--prompt" => prompt = next(&mut i),
            "--publish-dir" => publish_dir = Some(PathBuf::from(next(&mut i))),
            "--action-space" => {
                let raw = next(&mut i);
                action_space = ImageWamActionSpace::parse(&raw).unwrap_or_else(|e| {
                    eprintln!("{e}");
                    std::process::exit(2);
                });
            }
            "--system2" => system2 = true,
            "--stage-prompts" => use_stage_prompts = true,
            "--zero-strafe" => zero_strafe = true,
            "--base-vel-gain" => {
                base_vel_gain = next(&mut i).parse().unwrap_or_else(|_| usage());
            }
            "--best-of-k" => best_of_k = positive_count("--best-of-k", next(&mut i)),
            "--panel-seed" => panel_seed = Some(next(&mut i).parse().unwrap_or_else(|_| usage())),
            "--domain-rand" => domain_rand = true,
            "--perturb-xy" => perturb_xy = next(&mut i).parse().unwrap_or_else(|_| usage()),
            "--perturb-yaw" => perturb_yaw = next(&mut i).parse().unwrap_or_else(|_| usage()),
            "--cycles" => cycles = positive_count("--cycles", next(&mut i)),
            "--exec-horizon" => exec_horizon = positive_count("--exec-horizon", next(&mut i)),
            "--sim-steps" => sim_steps = Some(positive_count("--sim-steps", next(&mut i))),
            "--flow-steps" => flow_steps = positive_count("--flow-steps", next(&mut i)),
            "--seed" => seed = next(&mut i).parse().unwrap_or_else(|_| usage()),
            "--workspace" => ws_mode = next(&mut i),
            "--center-y" => center_y = next(&mut i).parse().unwrap_or_else(|_| usage()),
            "--approach-base" => {
                let raw = next(&mut i);
                let parts: Vec<f64> = raw
                    .split(',')
                    .map(|s| s.trim().parse::<f64>().unwrap_or_else(|_| usage()))
                    .collect();
                if parts.len() != 3 || !parts.iter().all(|p| p.is_finite()) {
                    usage();
                }
                approach_base = Some([parts[0], parts[1], parts[2]]);
            }
            "--head-tilt" => head_tilt = next(&mut i).parse().unwrap_or_else(|_| usage()),
            "--summary-out" => summary_out = Some(PathBuf::from(next(&mut i))),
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

    let scenario_path = scenario.unwrap_or_else(|| usage());
    let sc_text = fs::read_to_string(&scenario_path).expect("read scenario");
    let sc_doc: serde_json::Value = serde_json::from_str(&sc_text).expect("parse scenario");
    let is_mujoco = match ws_mode.as_str() {
        "bimanual" => true,
        "nano" => false,
        _ => sc_doc["physics_engine"].as_str() == Some("mujoco"),
    };
    let workspace = if is_mujoco {
        AlohaNanoWorkspace::bimanual_workbench(center_y, 0.260)
    } else {
        AlohaNanoWorkspace::nano_base_tabletop(0.035, 0.440)
    };
    let custom_reset_payload = panel_seed.map(|pseed| {
        let entry = EvalPanelEntry {
            index: 0,
            scenario_id: sc_doc["id"].as_str().unwrap_or("scenario").to_owned(),
            seed: pseed,
            domain_rand,
            perturb_xy_m: perturb_xy,
            perturb_yaw_deg: perturb_yaw,
            ood_friction_scale: 1.0,
            ood_distractor: false,
        };
        build_panel_reset_payload(&sc_doc, &entry, "adhoc").0
    });
    let sim_steps_per_action = sim_steps.unwrap_or(match action_space {
        ImageWamActionSpace::Native14
        | ImageWamActionSpace::Native17
        | ImageWamActionSpace::Native17P14 => 5, // 100 Hz sim / 5 = exact 20 Hz training fps
        ImageWamActionSpace::AlohaRetarget => 8,
    });

    let cfg = ImageWamRolloutConfig {
        arena_url: arena,
        imagewam_endpoint: endpoint,
        bearer_token: token,
        model,
        checkpoint_sha256,
        prompt,
        scenario_path,
        publish_dir,
        replan_cycles: cycles,
        exec_horizon,
        sim_steps_per_action,
        flow_steps,
        seed: panel_seed.unwrap_or(seed),
        head_tilt_rad: head_tilt,
        approach_base_pose: approach_base,
        hybrid_nav: false,
        system2,
        use_stage_prompts,
        zero_strafe,
        base_vel_gain,
        workspace,
        action_space,
        best_of_k,
        custom_reset_payload,
        system2_vlm_endpoint: None,
        system2_vlm_model: None,
    };

    println!(
        "[imagewam_rollout] model={} endpoint={} scenario={} cycles={} exec_horizon={}",
        cfg.model,
        cfg.imagewam_endpoint,
        cfg.scenario_path.display(),
        cfg.replan_cycles,
        cfg.exec_horizon
    );

    match run_imagewam_inner_loop_episode(&cfg) {
        Ok(summary) => {
            println!(
                "\n[imagewam_rollout] DONE model={} transport={} avg_infer={:.1}ms avg_rt={:.1}ms actions={} ticks={} judge_passed={}",
                summary.model,
                summary.transport,
                summary.avg_infer_ms,
                summary.avg_roundtrip_ms,
                summary.actions_executed,
                summary.sim_ticks,
                summary.judge_passed.map(|passed|passed.to_string()).unwrap_or_else(||"unavailable".into())
            );
            if let Some(ref pub_dir) = summary.published_run_dir {
                println!("[imagewam_rollout] Published 3D Evidence Replay -> {pub_dir}");
            }
            if let Some(out_path) = summary_out {
                if let Err(err) = serde_json::to_vec_pretty(&summary)
                    .map_err(std::io::Error::other)
                    .and_then(|bytes| fs::write(&out_path, bytes))
                {
                    eprintln!(
                        "[imagewam_rollout] Cannot write {}: {err}",
                        out_path.display()
                    );
                    std::process::exit(1);
                }
            }
            if summary.judge_passed.is_none() {
                eprintln!(
                    "[imagewam_rollout] Judge unavailable at tick {}: {}",
                    summary.sim_ticks,
                    summary.judge["error"].as_str().unwrap_or("No verdict")
                );
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("[imagewam_rollout] ERROR: {e}");
            std::process::exit(1);
        }
    }
}
