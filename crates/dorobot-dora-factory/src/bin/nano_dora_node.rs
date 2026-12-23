//! Pure-Rust Native Dora 1.1.0 Atomic Service Nodes for Adora Nano (`0` Python).
//!
//! One fast native binary supporting all Dora atomic service roles via `--role`:
//!   - `--role arena`:        Pure-Rust HTTP HAL bridge to `nano_sim_server` (onboard routes only).
//!   - `--role perception`:   Atomic perception service (`detect`, `sense`, `snapshot`).
//!   - `--role nav`:          Atomic navigation service (`nav_plan`, `drive_*`, `strafe_*`, `turn_*`, `follow_waypoints`, `stop`).
//!   - `--role manip`:        Atomic manipulation service (`*_posture`, `head_look`, `move_arm_ik`, `arm_relative`, `set_joints`, `*_gripper`, `grasp_*`, `cradle_*`, `push_sweep`).
//!   - `--role motion`:       Legacy combined motion role for backward compatibility with 4-node skills.
//!   - `--role skill-bridge`: Runs a zero-dep pure-Rust skill (via `makepad/relax` JIT or frozen
//!                            `rustc --release` binary) and dispatches every request over real
//!                            Dora 1.1.0 Arrow IPC (`perceive_req`, `nav_req`, `manip_req`, or legacy `motion_req`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;

use dora_node_api::arrow_v59::array::{Array, AsArray, Float32Array, StringArray, UInt8Array};
use dora_node_api::arrow_v59::datatypes::UInt8Type;
use dora_node_api::dora_core::config::DataId;
use dora_node_api::{DoraArray, DoraNode, Event, EventStream, MetadataParameters, Parameter};
use dorobot_dora_factory::http::{http_bytes, http_json};
use dorobot_dora_factory::l2_graph::{
    audit_l2_plan, L2ManipPrimitive, L2Obstacle, L2Plan, L2ReceptacleSpec, L2SkillStep,
};
use dorobot_dora_factory::l2_skills::{
    dist2, exec_face_heading, exec_safe_nav_corridor, exec_visual_align_and_push,
    exec_visual_dock_and_place, exec_visual_dock_and_toss, exec_visual_servo_grasp,
    safe_retreat_from_receptacle, scan_for_color, sense_pose, L2ServiceClient,
};
use dorobot_dora_factory::pose_tree::NanoPoseTree;
use dorobot_dora_factory::real_nano::{
    metric_twist_to_feetech_wheels, monotonic_ns, BaseCommand, FeetechBaseGuard, FeetechBus,
    FeetechTransport, MockFeetechBus, NanoRobotGate, PosixSerialFeetechBus,
    FEETECH_WHEEL_IDS,
};
use dorobot_dora_factory::vlm_bridge::{
    build_vlm_instruction_payload, build_vlm_status_cmd, decode_png_to_rgb8,
    fuse_vlm_with_rgb_detection, parse_vlm_scene_understanding,
    synthesize_dryrun_vlm_understanding,
};
use serde_json::{json, Map, Value};

const BASE_Z_M: f64 = 0.036;
const GRIP_OPEN_RAD: f64 = -0.295;
const GRIP_CLOSED_RAD: f64 = 0.44;
const GRIP_CARRY_RAD: f64 = 0.42;
const GRIP_PUSH_RAD: f64 = 0.65;

fn wrap_angle(a: f64) -> f64 {
    let pi = std::f64::consts::PI;
    let tau = 2.0 * pi;
    let mut r = (a + pi) % tau;
    if r < 0.0 {
        r += tau;
    }
    r - pi
}

fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    v.max(lo).min(hi)
}

fn nav_posture() -> Value {
    json!({
        "head_pan_joint": 0.0,
        "head_tilt_joint": 0.55,
        "left_j1_yaw": 0.0,
        "left_j2_pitch": 0.15,
        "left_j3_pitch": -1.40,
        "left_j4_pitch": -0.65,
        "left_j5_roll": 0.0,
        "left_j6_gripper": -0.25,
        "right_j1_yaw": 0.0,
        "right_j2_pitch": 0.15,
        "right_j3_pitch": -1.40,
        "right_j4_pitch": -0.65,
        "right_j5_roll": 0.0,
        "right_j6_gripper": 0.40,
    })
}

fn observe_posture() -> Value {
    // Active right-arm deep rearward counterweight (`deep_3`: avgX = -0.063m, -13.0 cm behind nav,
    // r_fa = [-0.249, +0.004, 0.478], maxR = 0.255m < nav's 0.278m, ret_nav = 200):
    // shifts combined CoM far behind the 8.2 cm front-wheel fulcrum with zero side protrusion!
    json!({
        "head_pan_joint": 0.0,
        "head_tilt_joint": 0.62,
        "left_j1_yaw": 0.20,
        "left_j2_pitch": 0.0,
        "left_j3_pitch": 0.35,
        "left_j4_pitch": -1.00,
        "left_j5_roll": 0.0,
        "left_j6_gripper": -0.25,
        "right_j1_yaw": -2.55,
        "right_j2_pitch": 1.80,
        "right_j3_pitch": -1.55,
        "right_j4_pitch": -0.40,
        "right_j5_roll": 0.0,
        "right_j6_gripper": 0.40,
    })
}

fn carry_posture() -> Value {
    // Verified torso-clear cradle pose (`grip = [0.195, 0.252, 0.649]`, +9.5 cm forward of chest)
    // paired with deep rearward right-arm counterweight (`deep_3`, r_fa.x = -0.249m, maxR = 0.255m).
    json!({
        "head_pan_joint": 0.0,
        "head_tilt_joint": 0.45,
        "left_j1_yaw": 0.20,
        "left_j2_pitch": 0.65,
        "left_j3_pitch": -0.95,
        "left_j4_pitch": -1.27,
        "left_j5_roll": 1.35,
        "right_j1_yaw": -2.55,
        "right_j2_pitch": 1.80,
        "right_j3_pitch": -1.55,
        "right_j4_pitch": -0.40,
        "right_j5_roll": 0.0,
        "right_j6_gripper": 0.40,
    })
}

fn home_posture() -> Value {
    json!({
        "head_pan_joint": 0.0,
        "head_tilt_joint": 0.0,
        "left_j1_yaw": 0.0,
        "left_j2_pitch": 0.0,
        "left_j3_pitch": 0.0,
        "left_j4_pitch": 0.0,
        "left_j5_roll": 0.0,
        "left_j6_gripper": -0.25,
        "right_j1_yaw": 0.0,
        "right_j2_pitch": 0.0,
        "right_j3_pitch": 0.0,
        "right_j4_pitch": 0.0,
        "right_j5_roll": 0.0,
        "right_j6_gripper": -0.25,
    })
}

fn is_nav_op(op: &str) -> bool {
    matches!(
        op,
        "drive_wheel"
            | "drive_distance"
            | "strafe_distance"
            | "turn_by"
            | "turn_to_yaw"
            | "nav_plan"
            | "drive_to_xy"
            | "follow_waypoints"
            | "stop"
    )
}

fn send_json(node: &mut DoraNode, topic: &str, msg: &Value) -> Result<(), String> {
    let text = serde_json::to_string(msg).map_err(|e| e.to_string())?;
    let arr = StringArray::from(vec![text.as_str()]);
    node.send_output(
        DataId::from(topic.to_owned()),
        MetadataParameters::default(),
        arr,
    )
    .map_err(|e| format!("send_output({topic}) failed: {e}"))
}

fn send_u8(
    node: &mut DoraNode,
    topic: &str,
    bytes: Vec<u8>,
    params: MetadataParameters,
) -> Result<(), String> {
    let arr = UInt8Array::from(bytes);
    node.send_output(DataId::from(topic.to_owned()), params, arr)
        .map_err(|e| format!("send_output({topic}) failed: {e}"))
}

fn send_f32_slice(node: &mut DoraNode, topic: &str, values: &[f32]) -> Result<(), String> {
    let arr = Float32Array::from(values.to_vec());
    node.send_output(
        DataId::from(topic.to_owned()),
        MetadataParameters::default(),
        arr,
    )
    .map_err(|e| format!("send_output({topic}) failed: {e}"))
}

fn expected_req_ports(default_port: &str) -> BTreeSet<String> {
    if let Ok(raw) = std::env::var("DORA_REQ_PORTS") {
        let parsed: BTreeSet<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    let mut set = BTreeSet::new();
    set.insert(default_port.to_owned());
    set
}

fn reply_port_for(in_port: &str, default_res: &str) -> String {
    if let Some(suffix) = in_port.strip_prefix("req_") {
        format!("res_{suffix}")
    } else {
        default_res.to_owned()
    }
}

fn decode_arrow_json(data: &DoraArray) -> Value {
    let data = data.as_array();
    if let Some(arr) = data.as_string_opt::<i32>() {
        if arr.len() > 0 {
            return serde_json::from_str(arr.value(0)).unwrap_or_else(|_| json!({}));
        }
    }
    if let Some(arr) = data.as_string_opt::<i64>() {
        if arr.len() > 0 {
            return serde_json::from_str(arr.value(0)).unwrap_or_else(|_| json!({}));
        }
    }
    if let Some(u8s) = data.as_primitive_opt::<UInt8Type>() {
        if let Ok(s) = std::str::from_utf8(u8s.values()) {
            return serde_json::from_str(s).unwrap_or_else(|_| json!({}));
        }
    }
    json!({})
}

fn run_arena_role(arena_url: &str) -> Result<(), String> {
    let (mut node, mut events) =
        DoraNode::init_from_env().map_err(|e| format!("DoraNode::init_from_env: {e}"))?;
    let atomic_graph = std::env::var("DORA_ATOMIC_GRAPH").as_deref() == Ok("1");
    let mut nav_closed = false;
    let mut manip_closed = false;
    while let Some(ev) = events.recv() {
        match ev {
            Event::Input { id, data, .. } => {
                let res_topic = match id.as_str() {
                    "arena_req" => "arena_res",
                    "nav_arena_req" => "nav_arena_res",
                    "manip_arena_req" => "manip_arena_res",
                    _ => continue,
                };
                let msg = decode_arrow_json(&data);
                let req_id = msg["req_id"].as_str().unwrap_or("").to_owned();
                let op = msg["op"].as_str().unwrap_or("");
                let args = &msg["args"];
                let res = match op {
                    "sense" => http_json(arena_url, "GET", "/sense", None),
                    "act_wheel" => http_json(arena_url, "POST", "/act/wheel", Some(args)),
                    "act_joint" => http_json(arena_url, "POST", "/act/joint", Some(args)),
                    "act_stop" => http_json(arena_url, "POST", "/act/stop", Some(&json!({}))),
                    "act_step" => http_json(arena_url, "POST", "/act/step", Some(args)),
                    "fk" => http_json(arena_url, "POST", "/kinematics/fk", Some(args)),
                    "ik" => http_json(arena_url, "POST", "/kinematics/ik", Some(args)),
                    "nav_plan" => http_json(arena_url, "POST", "/nav/plan", Some(args)),
                    other => Err(std::io::Error::other(format!("Unknown arena op: {other}"))),
                };
                let result_val = match res {
                    Ok(v) => v,
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                };
                send_json(
                    &mut node,
                    res_topic,
                    &json!({ "req_id": req_id, "op": op, "result": result_val }),
                )?;
            }
            Event::InputClosed { id } => match id.as_str() {
                "arena_req" if !atomic_graph => break,
                "nav_arena_req" => {
                    nav_closed = true;
                    if atomic_graph && nav_closed && manip_closed {
                        break;
                    }
                }
                "manip_arena_req" => {
                    manip_closed = true;
                    if atomic_graph && nav_closed && manip_closed {
                        break;
                    }
                }
                _ => {}
            },
            Event::Stop(_) => break,
            _ => {}
        }
    }
    Ok(())
}

/// REUSE #1: Pure-Rust `dorobot-org/dora-pose-tree` SE(3) + `DPT1` transform server node.
fn run_pose_tree_role() -> Result<(), String> {
    let (mut node, mut events) =
        DoraNode::init_from_env().map_err(|e| format!("DoraNode::init_from_env: {e}"))?;
    let expected = expected_req_ports("pose_req");
    let mut closed = BTreeSet::new();
    let mut tree = NanoPoseTree::new();

    while let Some(ev) = events.recv() {
        match ev {
            Event::Input { id, data, .. } => {
                let in_port = id.as_str().to_owned();
                if !expected.contains(&in_port) {
                    continue;
                }
                let msg = decode_arrow_json(&data);
                let req_id = msg["req_id"].as_str().unwrap_or("").to_owned();
                let op = msg["op"].as_str().unwrap_or("frames");
                let args = &msg["args"];
                let result_val = tree.handle_rpc(op, args);

                if (op == "update_odom" || op == "update_sense")
                    && result_val["ok"].as_bool().unwrap_or(false)
                {
                    if let Ok((_m, _s, dyn_pkt)) = tree.encode_dpt1_snapshot() {
                        let _ = send_u8(&mut node, "dpt1_tf", dyn_pkt, MetadataParameters::default());
                    }
                }

                let res_port = reply_port_for(&in_port, "pose_res");
                send_json(
                    &mut node,
                    &res_port,
                    &json!({ "req_id": req_id, "op": op, "result": result_val }),
                )?;
            }
            Event::InputClosed { id } => {
                if expected.contains(id.as_str()) {
                    closed.insert(id.as_str().to_owned());
                    if closed.len() >= expected.len() {
                        break;
                    }
                }
            }
            Event::Stop(_) => break,
            _ => {}
        }
    }
    Ok(())
}

fn run_perception_role(arena_url: &str) -> Result<(), String> {
    let (mut node, mut events) =
        DoraNode::init_from_env().map_err(|e| format!("DoraNode::init_from_env: {e}"))?;
    let expected = expected_req_ports("perceive_req");
    let mut closed = BTreeSet::new();
    let mut pending: VecDeque<(String, Value)> = VecDeque::new();
    let use_pose_tree = std::env::var("DORA_USE_POSE_TREE").as_deref() == Ok("1");
    let perc_mode = std::env::var("PERCEPTION_MODE").unwrap_or_else(|_| "rust".to_owned());
    let vlm_instruction = std::env::var("VLM_INSTRUCTION")
        .unwrap_or_else(|_| "describe workspace objects and obstacles".to_owned());
    let mut sub_seq: u64 = 0;
    let mut vlm_calls: u64 = 0;
    let mut last_vlm_summary: Option<String> = None;

    let mut call_pose_tree =
        |node: &mut DoraNode,
         events: &mut EventStream,
         pending: &mut VecDeque<(String, Value)>,
         closed: &mut BTreeSet<String>,
         op: &str,
         args: Value|
         -> Option<Value> {
            if !use_pose_tree {
                return None;
            }
            sub_seq += 1;
            let rid = format!("pt{:08x}", sub_seq);
            if send_json(
                node,
                "pose_req",
                &json!({ "req_id": rid, "op": op, "args": args }),
            )
            .is_err()
            {
                return None;
            }
            while let Some(ev) = events.recv() {
                match ev {
                    Event::Input { id, data, .. } => {
                        if id.as_str() == "pose_res" {
                            let m = decode_arrow_json(&data);
                            if m["req_id"].as_str() == Some(rid.as_str()) {
                                return Some(m["result"].clone());
                            }
                        } else if expected.contains(id.as_str()) {
                            pending.push_back((id.as_str().to_owned(), decode_arrow_json(&data)));
                        }
                    }
                    Event::InputClosed { id } => {
                        if expected.contains(id.as_str()) {
                            closed.insert(id.as_str().to_owned());
                        } else if id.as_str() == "pose_res" {
                            return None;
                        }
                    }
                    Event::Stop(_) => return None,
                    _ => {}
                }
            }
            None
        };

    let call_dorobot_vlm =
        |node: &mut DoraNode,
         events: &mut EventStream,
         pending: &mut VecDeque<(String, Value)>,
         closed: &mut BTreeSet<String>,
         frame: &dorobot_dora_factory::vlm_bridge::Rgb8Frame,
         req_id: &str|
         -> Option<Value> {
            let mut meta = MetadataParameters::default();
            meta.insert("camera_name".to_owned(), Parameter::String(frame.camera_name.clone()));
            meta.insert("encoding".to_owned(), Parameter::String("rgb8".to_owned()));
            meta.insert("height".to_owned(), Parameter::Integer(frame.height as i64));
            meta.insert("width".to_owned(), Parameter::Integer(frame.width as i64));
            meta.insert("channels".to_owned(), Parameter::Integer(frame.channels as i64));
            meta.insert("timestamp_ms".to_owned(), Parameter::Float(frame.timestamp_ms));
            if send_u8(node, "vlm_image", frame.data.clone(), meta).is_err() {
                return None;
            }
            let instr_payload = build_vlm_instruction_payload(req_id, &vlm_instruction);
            if send_json(node, "vlm_instruction", &instr_payload).is_err() {
                return None;
            }
            while let Some(ev) = events.recv() {
                match ev {
                    Event::Input { id, data, .. } => {
                        if id.as_str() == "vlm_scene_understanding" {
                            return Some(decode_arrow_json(&data));
                        } else if id.as_str() == "vlm_error_event" {
                            let err_v = decode_arrow_json(&data);
                            eprintln!("[perception:vlm] dorobot vlm error_event: {err_v}");
                            return None;
                        } else if expected.contains(id.as_str()) {
                            pending.push_back((id.as_str().to_owned(), decode_arrow_json(&data)));
                        }
                    }
                    Event::InputClosed { id } => {
                        if expected.contains(id.as_str()) {
                            closed.insert(id.as_str().to_owned());
                        } else if id.as_str() == "vlm_scene_understanding" {
                            return None;
                        }
                    }
                    Event::Stop(_) => return None,
                    _ => {}
                }
            }
            None
        };

    loop {
        let next_item = if let Some(item) = pending.pop_front() {
            Some(item)
        } else {
            if closed.len() >= expected.len() {
                break;
            }
            match events.recv() {
                Some(Event::Input { id, data, .. }) if expected.contains(id.as_str()) => {
                    Some((id.as_str().to_owned(), decode_arrow_json(&data)))
                }
                Some(Event::InputClosed { id }) => {
                    if expected.contains(id.as_str()) {
                        closed.insert(id.as_str().to_owned());
                        if closed.len() >= expected.len() {
                            break;
                        }
                    }
                    None
                }
                Some(Event::Stop(_)) | None => break,
                _ => None,
            }
        };

        let Some((in_port, msg)) = next_item else { continue };
        let req_id = msg["req_id"].as_str().unwrap_or("").to_owned();
        let op = msg["op"].as_str().unwrap_or("detect");
        let args = &msg["args"];

        let result_val = match op {
            "sense" => match http_json(arena_url, "GET", "/sense", None) {
                Ok(v) => {
                    let _ = call_pose_tree(
                        &mut node,
                        &mut events,
                        &mut pending,
                        &mut closed,
                        "update_sense",
                        v.clone(),
                    );
                    v
                }
                Err(e) => json!({ "ok": false, "error": e.to_string() }),
            },
            "detect" => match (
                http_json(arena_url, "POST", "/vision/detect", Some(args)),
                http_json(arena_url, "GET", "/sense", None),
            ) {
                (Ok(mut det), Ok(sense)) => {
                    let _ = call_pose_tree(
                        &mut node,
                        &mut events,
                        &mut pending,
                        &mut closed,
                        "update_sense",
                        sense.clone(),
                    );
                    if let Some(m) = det.as_object_mut() {
                        m.insert("ok".to_owned(), json!(true));
                        m.insert("odometry".to_owned(), sense["odometry"].clone());
                        m.insert(
                            "encoders_by_name".to_owned(),
                            sense["encoders_by_name"].clone(),
                        );
                        m.insert("wheel_guard".to_owned(), sense["wheel_guard"].clone());
                    }
                    // Project detected base_xy_m -> world_xy_pose_tree via `dorobot-org/dora-pose-tree`!
                    if use_pose_tree {
                        let color_xy: Vec<(String, [f64; 2])> = det["cubes"]
                            .as_object()
                            .into_iter()
                            .flatten()
                            .filter_map(|(k, v)| {
                                let bx = v["fused"]["base_xy_m"][0].as_f64()?;
                                let by = v["fused"]["base_xy_m"][1].as_f64()?;
                                Some((k.clone(), [bx, by]))
                            })
                            .collect();
                        for (cname, bxy) in color_xy {
                            if let Some(wres) = call_pose_tree(
                                &mut node,
                                &mut events,
                                &mut pending,
                                &mut closed,
                                "base_to_world_xy",
                                json!({ "xy": bxy }),
                            ) {
                                if let Some(wxy) = wres.get("world_xy").cloned() {
                                    if let Some(fused) = det["cubes"][&cname]["fused"].as_object_mut() {
                                        fused.insert("world_xy_pose_tree".to_owned(), wxy);
                                    }
                                }
                            }
                        }
                    }

                    // REUSE #2: Optional `dorobot` VLM open-vocabulary grounding (`vlm` or `vlm-dryrun`).
                    if (perc_mode == "vlm" || perc_mode == "vlm-dryrun") && (vlm_calls == 0 || vlm_calls % 8 == 0) {
                        if let Ok(png_bytes) = http_bytes(arena_url, "/camera/head.png") {
                            if let Ok(rgb) = decode_png_to_rgb8(&png_bytes, "head") {
                                let vlm_rid = format!("vlm-{:04}", vlm_calls + 1);
                                let raw_vlm = if perc_mode == "vlm" {
                                    call_dorobot_vlm(
                                        &mut node,
                                        &mut events,
                                        &mut pending,
                                        &mut closed,
                                        &rgb,
                                        &vlm_rid,
                                    )
                                } else {
                                    Some(synthesize_dryrun_vlm_understanding(
                                        &rgb,
                                        &vlm_rid,
                                        &vlm_instruction,
                                    ))
                                };
                                if let Some(raw) = raw_vlm {
                                    if let Ok(parsed) = parse_vlm_scene_understanding(&raw) {
                                        last_vlm_summary = Some(parsed.summary.clone());
                                        fuse_vlm_with_rgb_detection(&mut det, &parsed);
                                    }
                                }
                            }
                        }
                    }
                    if perc_mode == "vlm" || perc_mode == "vlm-dryrun" {
                        vlm_calls += 1;
                    }
                    det
                }
                (Err(e), _) | (_, Err(e)) => json!({ "ok": false, "error": e.to_string() }),
            },
            "snapshot" => {
                let cam = args["camera"].as_str().unwrap_or("head");
                let out = args["out_path"].as_str().unwrap_or("");
                match http_bytes(arena_url, &format!("/camera/{cam}.png")) {
                    Ok(bytes) => {
                        if !out.is_empty() {
                            let p = PathBuf::from(out);
                            if let Some(parent) = p.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            let _ = std::fs::write(&p, &bytes);
                        }
                        json!({ "ok": true, "camera": cam, "bytes": bytes.len(), "out_path": out })
                    }
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                }
            }
            other => json!({ "ok": false, "error": format!("Unknown perception op: {other}") }),
        };

        let res_port = reply_port_for(&in_port, "perceive_res");
        send_json(
            &mut node,
            &res_port,
            &json!({ "req_id": req_id, "op": op, "result": result_val }),
        )?;
    }

    if perc_mode == "vlm" {
        let _ = send_json(&mut node, "vlm_control_cmd", &build_vlm_status_cmd());
    }
    if let Some(s) = last_vlm_summary {
        println!("[perception:{perc_mode}] VLM grounded ({vlm_calls} queries): {s}");
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MotionServiceScope {
    All,
    NavOnly,
    ManipOnly,
}

struct MotionExecutor {
    node: DoraNode,
    events: EventStream,
    pending_motion: VecDeque<(String, Value)>,
    expected_req_ports: BTreeSet<String>,
    closed_req_ports: BTreeSet<String>,
    stopped: bool,
    seq: u64,
    default_res_out: &'static str,
    arena_req_out: &'static str,
    arena_res_in: &'static str,
    scope: MotionServiceScope,
}

impl MotionExecutor {
    fn arena_call(&mut self, op: &str, args: Value) -> Value {
        self.seq += 1;
        let req_id = format!("m{:08x}", self.seq);
        let payload = json!({ "req_id": req_id, "op": op, "args": args });
        if let Err(e) = send_json(&mut self.node, self.arena_req_out, &payload) {
            self.stopped = true;
            return json!({ "ok": false, "error": e });
        }
        while let Some(ev) = self.events.recv() {
            match ev {
                Event::Input { id, data, .. } => {
                    let msg = decode_arrow_json(&data);
                    if id.as_str() == self.arena_res_in
                        && msg["req_id"].as_str() == Some(req_id.as_str())
                    {
                        return msg["result"].clone();
                    }
                    if self.expected_req_ports.contains(id.as_str()) {
                        self.pending_motion.push_back((id.as_str().to_owned(), msg));
                    }
                }
                Event::InputClosed { id } => {
                    if id.as_str() == self.arena_res_in {
                        self.stopped = true;
                        return json!({ "ok": false, "error": "Dora arena_res closed" });
                    }
                    if self.expected_req_ports.contains(id.as_str()) {
                        self.closed_req_ports.insert(id.as_str().to_owned());
                    }
                }
                Event::Stop(_) => {
                    self.stopped = true;
                    return json!({ "ok": false, "error": "Dora stream stopped" });
                }
                _ => {}
            }
        }
        self.stopped = true;
        json!({ "ok": false, "error": "Dora stream ended" })
    }

    fn get_odom(&mut self) -> (f64, f64, f64) {
        let s = self.arena_call("sense", json!({}));
        let od = &s["odometry"];
        (
            od["x_m"].as_f64().unwrap_or(0.0),
            od["y_m"].as_f64().unwrap_or(0.0),
            od["yaw_rad"].as_f64().unwrap_or(0.0),
        )
    }

    fn act_joint(&mut self, values: Value, steps: usize, settle_steps: usize) -> Value {
        self.arena_call(
            "act_joint",
            json!({ "values": values, "steps": steps, "settle_steps": settle_steps }),
        )
    }

    fn act_wheel(
        &mut self,
        speed_m_s: f64,
        turn_rad_s: f64,
        steps: usize,
        strafe_m_s: f64,
        brake: bool,
    ) -> Value {
        self.arena_call(
            "act_wheel",
            json!({
                "speed_m_s": speed_m_s,
                "strafe_m_s": strafe_m_s,
                "turn_rad_s": turn_rad_s,
                "steps": steps,
                "brake": brake,
            }),
        )
    }

    fn turn_to_yaw(&mut self, target_yaw_rad: f64, turn_rate: f64, tol_deg: f64) -> Value {
        let tol = tol_deg.to_radians();
        let mut last = json!({ "ok": true });
        for _ in 0..45 {
            let (_, _, yaw) = self.get_odom();
            let err = wrap_angle(target_yaw_rad - yaw);
            if err.abs() <= tol {
                break;
            }
            let mut rate = clamp(err * 1.9, -turn_rate.abs(), turn_rate.abs());
            if rate.abs() < 0.14 {
                rate = 0.14 * err.signum();
            }
            let steps = clamp(err.abs() / rate.abs().max(0.12) / 0.01, 5.0, 22.0) as usize;
            last = self.act_wheel(0.0, rate, steps, 0.0, err.abs() < 0.18);
        }
        let (x, y, yaw) = self.get_odom();
        json!({
            "ok": true,
            "odometry": { "x_m": x, "y_m": y, "yaw_rad": yaw, "yaw_deg": yaw.to_degrees() },
            "contacts": last["contacts"],
            "tick": last["tick"],
        })
    }

    fn turn_by(&mut self, angle_deg: f64, turn_rate: f64) -> Value {
        let (_, _, yaw0) = self.get_odom();
        self.turn_to_yaw(wrap_angle(yaw0 + angle_deg.to_radians()), turn_rate, 3.0)
    }

    fn drive_distance(&mut self, distance_m: f64, speed_m_s: f64) -> Value {
        let (x0, y0, yaw0) = self.get_odom();
        let sign = if distance_m >= 0.0 { 1.0 } else { -1.0 };
        let spd_lim = clamp(speed_m_s.abs(), 0.04, if sign > 0.0 { 0.25 } else { 0.18 });
        let mut last = json!({ "ok": true });
        for _ in 0..90 {
            let (x, y, yaw) = self.get_odom();
            let prog = (x - x0) * yaw0.cos() + (y - y0) * yaw0.sin();
            let rem = distance_m - prog;
            if rem * sign <= 0.012 {
                break;
            }
            let v = sign * clamp(rem.abs() * 1.4, 0.045, spd_lim);
            let w = clamp(wrap_angle(yaw0 - yaw) * 1.5, -0.35, 0.35);
            let steps = clamp(rem.abs() / v.abs().max(0.04) / 0.01, 6.0, 20.0) as usize;
            last = self.act_wheel(v, w, steps, 0.0, rem.abs() < 0.06);
        }
        self.act_wheel(0.0, 0.0, 8, 0.0, true);
        let (x, y, yaw) = self.get_odom();
        let moved = (x - x0) * yaw0.cos() + (y - y0) * yaw0.sin();
        json!({
            "ok": true,
            "requested_m": distance_m,
            "moved_m": (moved * 10000.0).round() / 10000.0,
            "odometry": { "x_m": x, "y_m": y, "yaw_rad": yaw, "yaw_deg": yaw.to_degrees() },
            "contacts": last["contacts"],
            "tick": last["tick"],
        })
    }

    fn drive_to_xy(&mut self, tx: f64, ty: f64, speed_m_s: f64, tol_m: f64) -> Value {
        let tol = tol_m.max(0.012);
        let mut last = json!({ "ok": true });
        let mut prev_pose: Option<(f64, f64, f64)> = None;
        let mut stall_iters: usize = 0;
        let mut stalled = false;
        for _ in 0..90 {
            let (x, y, yaw) = self.get_odom();
            if let Some((px, py, pyaw)) = prev_pose {
                let dpos = (x - px).hypot(y - py);
                let dyaw = wrap_angle(yaw - pyaw).abs();
                if dpos < 0.006 && dyaw < 0.04 {
                    stall_iters += 1;
                    if stall_iters >= 6 {
                        stalled = true;
                        break;
                    }
                } else {
                    stall_iters = 0;
                }
            }
            prev_pose = Some((x, y, yaw));
            let dx = tx - x;
            let dy = ty - y;
            let dist = dx.hypot(dy);
            if dist <= tol {
                break;
            }
            let err = wrap_angle(dy.atan2(dx) - yaw);
            if err.abs() > 0.28 {
                let max_w = if speed_m_s <= 0.155 { 0.44 } else { 0.72 };
                let mut w = clamp(err * 1.9, -max_w, max_w);
                if w.abs() < 0.18 {
                    w = 0.18 * err.signum();
                }
                let steps = clamp(err.abs() / w.abs() / 0.01, 10.0, 32.0) as usize;
                last = self.act_wheel(0.0, w, steps, 0.0, false);
            } else {
                let v = clamp(dist * 1.35, 0.06, clamp(speed_m_s, 0.07, 0.25));
                let w = clamp(err * 1.5, -0.42, 0.42);
                let steps = clamp(dist / v / 0.01, 12.0, 35.0) as usize;
                last = self.act_wheel(v, w, steps, 0.0, dist < 0.12);
            }
        }
        self.act_wheel(0.0, 0.0, 10, 0.0, true);
        let (x, y, yaw) = self.get_odom();
        if stalled {
            return json!({
                "ok": false,
                "error": format!("drive_to_xy stalled at [{x:.2}, {y:.2}] targeting [{tx:.2}, {ty:.2}]"),
                "target_xy": [tx, ty],
                "remaining_m": (tx - x).hypot(ty - y),
                "odometry": { "x_m": x, "y_m": y, "yaw_rad": yaw, "yaw_deg": yaw.to_degrees() },
                "contacts": last["contacts"],
                "tick": last["tick"],
            });
        }
        json!({
            "ok": true,
            "target_xy": [tx, ty],
            "remaining_m": (tx - x).hypot(ty - y),
            "odometry": { "x_m": x, "y_m": y, "yaw_rad": yaw, "yaw_deg": yaw.to_degrees() },
            "contacts": last["contacts"],
            "tick": last["tick"],
        })
    }

    fn strafe_distance(&mut self, distance_m: f64, speed_m_s: f64) -> Value {
        let (x0, y0, yaw0) = self.get_odom();
        if distance_m.abs() < 0.015 {
            return json!({
                "ok": true,
                "odometry": { "x_m": x0, "y_m": y0, "yaw_rad": yaw0, "yaw_deg": yaw0.to_degrees() },
                "contacts": {},
            });
        }
        let tx = x0 - yaw0.sin() * distance_m;
        let ty = y0 + yaw0.cos() * distance_m;
        self.drive_to_xy(tx, ty, speed_m_s.abs().max(0.10), 0.015);
        self.turn_to_yaw(yaw0, 0.35, 3.0)
    }

    fn move_arm_ik(
        &mut self,
        xyz: [f64; 3],
        mode: &str,
        cube_width_m: f64,
        steps: usize,
        settle_steps: usize,
        gripper: Option<f64>,
    ) -> Value {
        let mut ik = self.arena_call(
            "ik",
            json!({ "target_xyz": xyz, "mode": mode, "cube_width_m": cube_width_m }),
        );
        if (!ik["ok"].as_bool().unwrap_or(true) || !ik["values"].is_object()) && mode == "nearby" {
            ik = self.arena_call(
                "ik",
                json!({ "target_xyz": xyz, "mode": "down", "cube_width_m": cube_width_m }),
            );
        }
        let Some(mut vals) = ik["values"].as_object().cloned() else {
            return json!({ "ok": false, "error": ik["error"], "ik": ik });
        };
        if let Some(g) = gripper {
            vals.insert("left_j6_gripper".to_owned(), json!(g));
        }
        let ack = self.act_joint(Value::Object(vals), steps, settle_steps);
        json!({
            "ok": ack["ok"].as_bool().unwrap_or(false),
            "ik_error_m": ik["error_m"],
            "achieved_xyz_base": ik["achieved_xyz_base"],
            "tick": ack["tick"],
            "contacts": ack["contacts"],
        })
    }

    /// Exact `left_j6_gripper` closed joint angle (rad) to firmly pinch an object of width `obj_w`
    /// (matching Adora Nano's finger-pad pivot kinematics in `dorobot-nexus-native::kinematics`).
    /// Keeps the proven `GRIP_CLOSED_RAD` (0.44 rad) baseline for `>= 4 cm` objects while closing
    /// snugly onto thin tools, marker pens, plush limbs, and soft garments (`1.5–3.6 cm`, up to 0.84 rad).
    fn grip_pinch_rad(obj_w: f64) -> f64 {
        const Q_REF: f64 = 0.36;
        const N_A: f64 = -0.00971;
        const N_O: f64 = 0.01253;
        const N_REL: f64 = 0.03171 - N_O;
        const Z_REL: f64 = -0.108 - (-0.03681);

        // Keep exact ~4.5 mm squeeze (0.44 rad for >=40 mm objects -> proven 0.07 deg zero-tilt
        // in Nexus GPU multibody solver; tighter only for genuinely narrow <36 mm items like
        // marker pens, wrenches, and folded cloth).
        let w = obj_w.clamp(0.014, 0.080);
        let target_gap = (w - 0.0045).max(0.006);
        let rhs = N_A + target_gap - N_O;
        let r = N_REL.hypot(Z_REL);
        let phi = N_REL.atan2(-Z_REL);
        let dq = phi - (rhs / r).clamp(-1.0, 1.0).asin();
        (Q_REF + dq).clamp(GRIP_CLOSED_RAD, 0.84)
    }

    /// Carry-phase gripper angle: relaxes to proven `GRIP_CARRY_RAD` (0.42) for `>= 38 mm` objects
    /// so `wp1 -> wp2 -> carry` runs at `0.07°` tilt, while keeping thin `< 38 mm` items pinched.
    fn grip_carry_rad(obj_w: f64) -> f64 {
        if obj_w <= 0.038 {
            (Self::grip_pinch_rad(obj_w) - 0.015).max(GRIP_CARRY_RAD)
        } else {
            GRIP_CARRY_RAD
        }
    }

    fn cradle_carry_lift(&mut self, cube_width_m: f64) -> Value {
        let hold_rad = Self::grip_pinch_rad(cube_width_m);
        let carry_rad = Self::grip_carry_rad(cube_width_m);
        let fk = self.arena_call("fk", json!({}));
        let gp = &fk["left_grip_xyz_base"];
        let gx = gp[0].as_f64().unwrap_or(0.31);
        let gy = gp[1].as_f64().unwrap_or(0.17);
        let gz = gp[2].as_f64().unwrap_or(0.0);

        self.move_arm_ik(
            [gx, gy, (gz + 0.045).max(0.035)],
            "nearby",
            cube_width_m,
            40,
            8,
            Some(hold_rad),
        );

        let sense = self.arena_call("sense", json!({}));
        let enc = &sense["encoders_by_name"];
        let j2 = enc["left_j2_pitch"].as_f64().unwrap_or(-0.5);
        let j3 = enc["left_j3_pitch"].as_f64().unwrap_or(0.9);
        // On the elbow-down floor grasp branch (`j2 < -0.5`):
        // 1) Swing shoulder outward to `j1 = -0.11` before curling so wrist/cube clears wheel & chassis.
        // 2) Smooth 4-stage wrist curl+roll into `j4_curl` clamped to `[-0.62, 0.20]` prevents
        //    single-step 120° PD torque spikes that tilt the floating base.
        // 3) Keep calibrated `hold_rad` / `carry_rad` so thin/soft items never slip out on curl/lift.
        if j2 < -0.5 {
            let _ = self.act_joint(
                json!({
                    "left_j1_yaw": -0.11,
                    "left_j6_gripper": hold_rad,
                }),
                40,
                6,
            );
            for (j4v, j5v, gv) in [
                (0.80, 0.40, hold_rad),
                (0.30, 0.80, hold_rad),
                (-0.10, 1.15, hold_rad),
                (-0.57, 1.35, hold_rad),
            ] {
                let _ = self.act_joint(
                    json!({
                        "left_j1_yaw": -0.11,
                        "left_j4_pitch": j4v,
                        "left_j5_roll": j5v,
                        "left_j6_gripper": gv,
                    }),
                    75,
                    6,
                );
            }
            let _ = self.act_joint(
                json!({
                    "left_j1_yaw": -0.11,
                    "left_j2_pitch": -1.89,
                    "left_j3_pitch": 1.94,
                    "left_j4_pitch": -0.57,
                    "left_j5_roll": 1.35,
                    "left_j6_gripper": hold_rad,
                }),
                50,
                8,
            );
            let _ = self.act_joint(
                json!({
                    "left_j1_yaw": -0.11,
                    "left_j2_pitch": 2.34,
                    "left_j3_pitch": -1.08,
                    "left_j4_pitch": -1.58,
                    "left_j5_roll": 1.35,
                    "left_j6_gripper": hold_rad,
                }),
                220,
                12,
            );
            // Midpoint between `wp2` (`j2=+2.34`) and torso-clear `carry` (`j2=+0.65`) with outward `j1=+0.25`.
            // Use 180 steps (vs 100) to cut upward inertial reaction torque by 3.2x at 0.49m reach.
            let _ = self.act_joint(
                json!({
                    "left_j1_yaw": 0.25,
                    "left_j2_pitch": 1.15,
                    "left_j3_pitch": -1.00,
                    "left_j4_pitch": -1.12,
                    "left_j5_roll": 1.35,
                    "left_j6_gripper": hold_rad,
                }),
                180,
                10,
            );
        } else {
            let j4_curl = clamp(-0.84 - j2 - j3, -2.0, 2.0);
            self.act_joint(
                json!({
                    "left_j4_pitch": j4_curl,
                    "left_j5_roll": 1.35,
                    "left_j6_gripper": hold_rad,
                }),
                220,
                10,
            );
        }

        // Torso-clear carry pose (`grip = [0.195, 0.252, 0.649]`) + deep rearward right-arm
        // counterweight (`deep_3`: avgX = -0.063m, r_fa = [-0.249, +0.004, 0.478], maxR = 0.255m):
        // 2.3x deeper rearward CoM shift behind the 8.2 cm front-wheel fulcrum.
        let ack = self.act_joint(
            json!({
                "left_j1_yaw": 0.20,
                "left_j2_pitch": 0.65,
                "left_j3_pitch": -0.95,
                "left_j4_pitch": -1.27,
                "left_j5_roll": 1.35,
                "left_j6_gripper": carry_rad,
                "right_j1_yaw": -2.55,
                "right_j2_pitch": 1.80,
                "right_j3_pitch": -1.55,
                "right_j4_pitch": -0.40,
            }),
            150,
            14,
        );
        json!({
            "ok": ack["ok"].as_bool().unwrap_or(false),
            "tick": ack["tick"],
            "contacts": ack["contacts"],
            "wheel_guard": ack["wheel_guard"],
        })
    }

    fn grasp_floor_object(&mut self, tx: f64, ty: f64, obj_w: f64, obj_h: f64) -> Value {
        // Swing right arm deep behind base_link (`deep_3`: avgX = -0.063m, r_fa.x = -0.249m,
        // maxR = 0.255m) before extending left arm forward — plants rear wheel_1 firmly so
        // floor curl, wp1->wp2->wp2_mid, and carry turns cannot tip the floating base!
        self.act_joint(
            json!({
                "right_j1_yaw": -2.55,
                "right_j2_pitch": 1.80,
                "right_j3_pitch": -1.55,
                "right_j4_pitch": -0.40,
                "right_j5_roll": 0.0,
                "right_j6_gripper": 0.40,
                "left_j6_gripper": GRIP_OPEN_RAD,
            }),
            70,
            10,
        );

        // Center the open 79 mm jaw symmetrically over `target_xy` (`descent_w = obj_w + 26 mm`)
        // so BOTH fixed `left_finger_a` and open `left_finger_b` clear rotated cube corners and
        // oblique RGB centroid bias by +15..19 mm (eliminates 5.14°-6.30° top-edge grazes!).
        // Clamp `z_grasp` >= floor + 24 mm because finger tips extend 18 mm below GRIP_POINT,
        // giving +6 mm floor margin even under suspension sag while still wrapping 12–20 mm items.
        let descent_w = (obj_w + 0.026).clamp(0.060, 0.074);
        let z_grasp = (-BASE_Z_M + obj_h * 0.5).max(-BASE_Z_M + 0.020);
        let grasp_ik = self.arena_call(
            "ik",
            json!({ "target_xyz": [tx, ty, z_grasp], "mode": "down", "cube_width_m": descent_w }),
        );
        let Some(grasp_vals) = grasp_ik["values"].as_object().cloned() else {
            return json!({ "ok": false, "stage": "grasp_ik", "detail": grasp_ik });
        };

        // Collision-free elbow-up pre-hover before descending onto elbow-down grasp branch.
        let _ = self.move_arm_ik([tx, ty, 0.10], "down", descent_w, 55, 6, Some(GRIP_OPEN_RAD));

        let sense = self.arena_call("sense", json!({}));
        let names: Vec<String> = sense["joint_names"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        let base_enc: Vec<f64> = sense["encoders"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_f64()).collect())
            .unwrap_or_default();

        let make_seed = |vals: &Map<String, Value>| -> Vec<f64> {
            let mut s = base_enc.clone();
            for (idx, jn) in names.iter().enumerate() {
                if let Some(v) = vals.get(jn).and_then(|x| x.as_f64()) {
                    if idx < s.len() {
                        s[idx] = v;
                    }
                }
            }
            s
        };

        let mut descent_wps: Vec<Map<String, Value>> = vec![grasp_vals.clone()];
        if !names.is_empty() && base_enc.len() == names.len() {
            let mut prev = grasp_vals;
            for dz in [0.022, 0.044, 0.066, 0.090] {
                let wp_ik = self.arena_call(
                    "ik",
                    json!({
                        "target_xyz": [tx, ty, z_grasp + dz],
                        "mode": "nearby",
                        "cube_width_m": descent_w,
                        "encoders": make_seed(&prev),
                    }),
                );
                if let Some(vals) = wp_ik["values"].as_object().cloned() {
                    prev = vals.clone();
                    descent_wps.push(vals);
                }
            }
        }
        descent_wps.reverse();

        let n = descent_wps.len();
        for (i, mut wp) in descent_wps.into_iter().enumerate() {
            wp.insert("left_j6_gripper".to_owned(), json!(GRIP_OPEN_RAD));
            let steps = if i == 0 { 55 } else { 16 };
            let settle = if i == 0 {
                6
            } else if i + 1 == n {
                12
            } else {
                2
            };
            let ack = self.act_joint(Value::Object(wp), steps, settle);
            if !ack["ok"].as_bool().unwrap_or(false) {
                return json!({ "ok": false, "stage": "descend", "detail": ack });
            }
        }

        // 2-stage smooth compliant pinch: gently sweeps spheres, pens, and tapered toys into
        // center contact without billiard-ball kick, then applies steady hold squeeze.
        let pinch = Self::grip_pinch_rad(obj_w);
        let pre_pinch = (GRIP_OPEN_RAD + (pinch - GRIP_OPEN_RAD) * 0.58).min(pinch);
        self.act_joint(json!({ "left_j6_gripper": pre_pinch }), 28, 12);
        self.act_joint(json!({ "left_j6_gripper": pinch }), 28, 65);
        let mut lift_res = self.cradle_carry_lift(obj_w);
        if let Some(m) = lift_res.as_object_mut() {
            m.insert("grasp_ik_error_m".to_owned(), grasp_ik["error_m"].clone());
        }
        lift_res
    }

    fn cradle_place_on_surface(
        &mut self,
        surface_z_m: f64,
        reach_x_m: f64,
        reach_y_m: f64,
        cube_width_m: f64,
    ) -> Value {
        let carry_rad = Self::grip_carry_rad(cube_width_m);
        let place_z = clamp((surface_z_m + cube_width_m * 0.5 + 0.106) - BASE_Z_M, 0.29, 0.58);
        let hover_z = clamp(place_z + 0.030, 0.33, 0.61);
        let raise_z = clamp(hover_z, 0.54, 0.62);

        let r1 = self.move_arm_ik([0.22, 0.21, raise_z], "supported", cube_width_m, 55, 8, Some(carry_rad));
        if !r1["ok"].as_bool().unwrap_or(false) {
            return json!({ "ok": false, "stage": "raise", "detail": r1 });
        }
        let mid_z = clamp(0.5 * (raise_z + hover_z), 0.44, 0.60);
        let _ = self.move_arm_ik([0.34, 0.5 * (0.21 + reach_y_m), mid_z], "supported", cube_width_m, 40, 4, Some(carry_rad));
        let r2 = self.move_arm_ik([reach_x_m, reach_y_m, hover_z], "supported", cube_width_m, 50, 8, Some(carry_rad));
        if !r2["ok"].as_bool().unwrap_or(false) {
            return json!({ "ok": false, "stage": "hover", "detail": r2 });
        }
        let r3 = self.move_arm_ik([reach_x_m, reach_y_m, place_z], "supported", cube_width_m, 40, 10, Some(carry_rad));
        if !r3["ok"].as_bool().unwrap_or(false) {
            return json!({ "ok": false, "stage": "place", "detail": r3 });
        }
        self.act_joint(json!({ "left_j6_gripper": GRIP_OPEN_RAD }), 35, 8);
        self.act_joint(
            json!({ "left_j5_roll": -1.00, "left_j6_gripper": GRIP_OPEN_RAD }),
            60,
            20,
        );
        self.move_arm_ik(
            [(reach_x_m - 0.14).max(0.20), reach_y_m, (place_z + 0.06).min(0.60)],
            "free",
            cube_width_m,
            45,
            10,
            Some(GRIP_OPEN_RAD),
        );
        let ack = self.act_joint(nav_posture(), 60, 25);
        json!({
            "ok": ack["ok"].as_bool().unwrap_or(false),
            "tick": ack["tick"],
            "contacts": ack["contacts"],
            "wheel_guard": ack["wheel_guard"],
        })
    }

    /// Real-physics ballistic pick-and-toss primitive for TidyBot bins/baskets/storage boxes.
    /// Elevates the held item well above the receptacle rim, extends over the drop target, and
    /// releases with a brisk wrist-roll flick so gravity lands and settles the item cleanly.
    fn toss_object(
        &mut self,
        surface_z_m: f64,
        reach_x_m: f64,
        reach_y_m: f64,
        cube_width_m: f64,
    ) -> Value {
        let carry_rad = Self::grip_carry_rad(cube_width_m);
        let release_z = clamp((surface_z_m + cube_width_m * 0.5 + 0.165) - BASE_Z_M, 0.39, 0.58);
        let prep_z = clamp(release_z + 0.04, 0.54, 0.62);

        let r1 = self.move_arm_ik(
            [0.22, 0.21, prep_z],
            "supported",
            cube_width_m,
            48,
            6,
            Some(carry_rad),
        );
        if !r1["ok"].as_bool().unwrap_or(false) {
            return json!({ "ok": false, "stage": "toss_raise", "detail": r1 });
        }
        let mid_z = clamp(0.5 * (prep_z + release_z), 0.46, 0.60);
        let _ = self.move_arm_ik(
            [0.34, 0.5 * (0.21 + reach_y_m), mid_z],
            "supported",
            cube_width_m,
            38,
            4,
            Some(carry_rad),
        );
        let r2 = self.move_arm_ik(
            [reach_x_m, reach_y_m, release_z],
            "supported",
            cube_width_m,
            45,
            8,
            Some(carry_rad),
        );
        if !r2["ok"].as_bool().unwrap_or(false) {
            return json!({ "ok": false, "stage": "toss_aim", "detail": r2 });
        }
        // Open jaws cleanly before rolling wrist so the item drops straight into the bin under
        // gravity without sideways wrist-flick slingshot!
        self.act_joint(json!({ "left_j6_gripper": GRIP_OPEN_RAD }), 35, 10);
        self.act_joint(
            json!({ "left_j5_roll": -0.95, "left_j6_gripper": GRIP_OPEN_RAD }),
            55,
            30,
        );
        self.move_arm_ik(
            [(reach_x_m - 0.14).max(0.20), reach_y_m, (release_z + 0.05).min(0.60)],
            "free",
            cube_width_m,
            40,
            8,
            Some(GRIP_OPEN_RAD),
        );
        let ack = self.act_joint(nav_posture(), 55, 22);
        json!({
            "ok": ack["ok"].as_bool().unwrap_or(false),
            "tick": ack["tick"],
            "contacts": ack["contacts"],
            "wheel_guard": ack["wheel_guard"],
        })
    }

    fn push_sweep(
        &mut self,
        approach_xyz: [f64; 3],
        push_distance_m: f64,
        push_speed_m_s: f64,
        retreat_m: f64,
    ) -> Value {
        self.act_joint(
            json!({
                "right_j1_yaw": 0.0,
                "right_j2_pitch": 0.15,
                "right_j3_pitch": -1.40,
                "right_j4_pitch": -0.65,
                "right_j5_roll": 0.0,
                "right_j6_gripper": 0.40,
                "left_j6_gripper": GRIP_PUSH_RAD,
            }),
            40,
            8,
        );
        let hover = [0.35, clamp(approach_xyz[1], 0.14, 0.22), 0.10];
        let _ = self.move_arm_ik(hover, "down", 0.04, 45, 6, Some(GRIP_PUSH_RAD));
        let mut r_arm = self.move_arm_ik(approach_xyz, "push", 0.04, 60, 12, Some(GRIP_PUSH_RAD));
        if !r_arm["ok"].as_bool().unwrap_or(false) {
            r_arm = self.move_arm_ik(approach_xyz, "down", 0.04, 60, 12, Some(GRIP_PUSH_RAD));
        }
        if !r_arm["ok"].as_bool().unwrap_or(false) {
            return json!({ "ok": false, "stage": "push_ik", "detail": r_arm });
        }
        let drive_res = self.drive_distance(push_distance_m, push_speed_m_s);
        if retreat_m > 0.01 {
            self.drive_distance(-retreat_m.abs(), 0.08);
        }
        let _ = self.move_arm_ik(hover, "down", 0.04, 55, 6, Some(GRIP_OPEN_RAD));
        self.act_joint(observe_posture(), 55, 12);
        json!({
            "ok": true,
            "moved_m": drive_res["moved_m"],
            "odometry": drive_res["odometry"],
            "contacts": drive_res["contacts"],
            "tick": drive_res["tick"],
        })
    }

    fn handle(&mut self, req: &Value) -> Value {
        let op = req["op"].as_str().unwrap_or("");
        let args = &req["args"];
        match self.scope {
            MotionServiceScope::NavOnly if !is_nav_op(op) => {
                return json!({
                    "ok": false,
                    "error": format!("nav_node refused non-navigation op '{op}' (route to manip_node)")
                });
            }
            MotionServiceScope::ManipOnly if is_nav_op(op) => {
                return json!({
                    "ok": false,
                    "error": format!("manip_node refused navigation op '{op}' (route to nav_node)")
                });
            }
            _ => {}
        }
        match op {
            "nav_posture" => {
                self.act_joint(nav_posture(), args["steps"].as_u64().unwrap_or(55) as usize, 12)
            }
            "observe_posture" => {
                self.act_joint(observe_posture(), args["steps"].as_u64().unwrap_or(55) as usize, 12)
            }
            "carry_posture" => {
                self.act_joint(carry_posture(), args["steps"].as_u64().unwrap_or(55) as usize, 12)
            }
            "home_posture" => {
                self.act_joint(home_posture(), args["steps"].as_u64().unwrap_or(55) as usize, 12)
            }
            "head_look" => {
                let mut m = Map::new();
                if let Some(p) = args["pan_rad"].as_f64() {
                    m.insert("head_pan_joint".to_owned(), json!(p));
                }
                if let Some(t) = args["tilt_rad"].as_f64() {
                    m.insert("head_tilt_joint".to_owned(), json!(t));
                }
                self.act_joint(Value::Object(m), args["steps"].as_u64().unwrap_or(28) as usize, 6)
            }
            "drive_wheel" => self.act_wheel(
                args["speed_m_s"].as_f64().unwrap_or(0.0),
                args["turn_rad_s"].as_f64().unwrap_or(0.0),
                args["steps"].as_u64().unwrap_or(20) as usize,
                args["strafe_m_s"].as_f64().unwrap_or(0.0),
                args["brake"].as_bool().unwrap_or(true),
            ),
            "drive_distance" => self.drive_distance(
                args["distance_m"].as_f64().unwrap_or(0.0),
                args["speed_m_s"].as_f64().unwrap_or(0.11),
            ),
            "strafe_distance" => self.strafe_distance(
                args["distance_m"].as_f64().unwrap_or(0.0),
                args["speed_m_s"].as_f64().unwrap_or(0.08),
            ),
            "turn_by" => self.turn_by(
                args["angle_deg"].as_f64().unwrap_or(0.0),
                args["turn_rate"].as_f64().unwrap_or(0.35),
            ),
            "turn_to_yaw" => self.turn_to_yaw(
                args["target_yaw_deg"].as_f64().unwrap_or(0.0).to_radians(),
                args["turn_rate"].as_f64().unwrap_or(0.35),
                3.0,
            ),
            "nav_plan" => self.arena_call("nav_plan", args.clone()),
            "drive_to_xy" => {
                let xy = &args["target_xy"];
                self.drive_to_xy(
                    xy[0].as_f64().unwrap_or(0.0),
                    xy[1].as_f64().unwrap_or(0.0),
                    args["speed_m_s"].as_f64().unwrap_or(0.12),
                    args["tol_m"].as_f64().unwrap_or(0.06),
                )
            }
            "follow_waypoints" => {
                let spd = args["speed_m_s"].as_f64().unwrap_or(0.12);
                let tol = args["tol_m"].as_f64().unwrap_or(0.07);
                let mut last = json!({ "ok": true });
                if let Some(wps) = args["waypoints"].as_array() {
                    let n = wps.len();
                    for (idx, wp) in wps.iter().enumerate() {
                        let tx = wp[0].as_f64().unwrap_or(0.0);
                        let ty = wp[1].as_f64().unwrap_or(0.0);
                        let wp_tol = if idx + 1 < n { tol.max(0.07) } else { tol };
                        last = self.drive_to_xy(tx, ty, spd, wp_tol);
                        if !last["ok"].as_bool().unwrap_or(false) {
                            return last;
                        }
                    }
                }
                last
            }
            "move_arm_ik" => {
                let xyz = &args["target_xyz"];
                self.move_arm_ik(
                    [
                        xyz[0].as_f64().unwrap_or(0.31),
                        xyz[1].as_f64().unwrap_or(0.17),
                        xyz[2].as_f64().unwrap_or(0.0),
                    ],
                    args["mode"].as_str().unwrap_or("down"),
                    args["cube_width_m"].as_f64().unwrap_or(0.04),
                    args["steps"].as_u64().unwrap_or(60) as usize,
                    args["settle_steps"].as_u64().unwrap_or(12) as usize,
                    args["gripper"].as_f64(),
                )
            }
            "arm_relative" => {
                let dxyz = &args["delta_xyz"];
                let fk = self.arena_call("fk", json!({}));
                let cur = fk["left_grip_xyz_base"]
                    .as_array()
                    .or_else(|| fk["left_ee_xyz"].as_array())
                    .filter(|a| a.len() >= 3)
                    .map(|a| {
                        [
                            a[0].as_f64().unwrap_or(0.30),
                            a[1].as_f64().unwrap_or(0.16),
                            a[2].as_f64().unwrap_or(0.30),
                        ]
                    })
                    .unwrap_or([0.30, 0.16, 0.30]);
                let target = [
                    cur[0] + dxyz[0].as_f64().unwrap_or(0.0),
                    cur[1] + dxyz[1].as_f64().unwrap_or(0.0),
                    cur[2] + dxyz[2].as_f64().unwrap_or(0.0),
                ];
                self.move_arm_ik(
                    target,
                    args["mode"].as_str().unwrap_or("nearby"),
                    args["cube_width_m"].as_f64().unwrap_or(0.04),
                    args["steps"].as_u64().unwrap_or(60) as usize,
                    args["settle_steps"].as_u64().unwrap_or(10) as usize,
                    args["gripper"].as_f64(),
                )
            }
            "open_gripper" => self.act_joint(
                json!({ "left_j6_gripper": args["val"].as_f64().or_else(|| args["value"].as_f64()).unwrap_or(GRIP_OPEN_RAD) }),
                35,
                8,
            ),
            "close_gripper" => self.act_joint(
                json!({ "left_j6_gripper": args["val"].as_f64().unwrap_or(GRIP_CLOSED_RAD) }),
                40,
                16,
            ),
            "set_joints" => self.act_joint(
                args["values"].clone(),
                args["steps"].as_u64().unwrap_or(55) as usize,
                args["settle_steps"].as_u64().unwrap_or(10) as usize,
            ),
            "grasp_floor_object" => {
                let xy = if args["target_xy"].is_array() {
                    &args["target_xy"]
                } else {
                    &args["target_xy_base"]
                };
                self.grasp_floor_object(
                    xy[0].as_f64().unwrap_or(0.31),
                    xy[1].as_f64().unwrap_or(0.17),
                    args["object_width_m"]
                        .as_f64()
                        .or_else(|| args["obj_width_m"].as_f64())
                        .unwrap_or(0.04),
                    args["object_height_m"]
                        .as_f64()
                        .or_else(|| args["obj_height_m"].as_f64())
                        .unwrap_or(0.04),
                )
            }
            "cradle_carry_lift" => self.cradle_carry_lift(args["cube_width_m"].as_f64().unwrap_or(0.04)),
            "cradle_place_on_surface" => self.cradle_place_on_surface(
                args["surface_z_m"].as_f64().unwrap_or(0.44),
                args["reach_x_m"].as_f64().unwrap_or(0.445),
                args["reach_y_m"].as_f64().unwrap_or(0.16),
                args["cube_width_m"].as_f64().unwrap_or(0.04),
            ),
            "toss_object" => self.toss_object(
                args["surface_z_m"].as_f64().unwrap_or(0.24),
                args["reach_x_m"].as_f64().unwrap_or(0.46),
                args["reach_y_m"].as_f64().unwrap_or(0.16),
                args["cube_width_m"].as_f64().unwrap_or(0.04),
            ),
            "push_sweep" => {
                let a = &args["approach_xyz"];
                let xyz = [
                    a[0].as_f64().unwrap_or(0.33),
                    a[1].as_f64().unwrap_or(0.03),
                    a[2].as_f64().unwrap_or(0.055),
                ];
                self.push_sweep(
                    xyz,
                    args["push_distance_m"].as_f64().unwrap_or(0.40),
                    args["push_speed_m_s"].as_f64().unwrap_or(0.09),
                    args["retreat_m"].as_f64().unwrap_or(0.14),
                )
            }
            "fk" => self.arena_call("fk", json!({})),
            "step" => self.arena_call("act_step", json!({ "steps": args["steps"].as_u64().unwrap_or(20) })),
            "stop" => self.arena_call("act_stop", json!({})),
            other => json!({ "ok": false, "error": format!("Unknown motion op: {other}") }),
        }
    }
}

fn run_motion_service_role(
    scope: MotionServiceScope,
    req_in: &'static str,
    res_out: &'static str,
    arena_req_out: &'static str,
    arena_res_in: &'static str,
) -> Result<(), String> {
    let (node, events) =
        DoraNode::init_from_env().map_err(|e| format!("DoraNode::init_from_env: {e}"))?;
    let expected = expected_req_ports(req_in);
    let mut exec = MotionExecutor {
        node,
        events,
        pending_motion: VecDeque::new(),
        expected_req_ports: expected,
        closed_req_ports: BTreeSet::new(),
        stopped: false,
        seq: 0,
        default_res_out: res_out,
        arena_req_out,
        arena_res_in,
        scope,
    };
    while !exec.stopped {
        let next_req = if let Some(m) = exec.pending_motion.pop_front() {
            Some(m)
        } else {
            if exec.closed_req_ports.len() >= exec.expected_req_ports.len() {
                break;
            }
            match exec.events.recv() {
                Some(Event::Input { id, data, .. })
                    if exec.expected_req_ports.contains(id.as_str()) =>
                {
                    Some((id.as_str().to_owned(), decode_arrow_json(&data)))
                }
                Some(Event::InputClosed { id }) => {
                    if id.as_str() == exec.arena_res_in {
                        break;
                    }
                    if exec.expected_req_ports.contains(id.as_str()) {
                        exec.closed_req_ports.insert(id.as_str().to_owned());
                        if exec.closed_req_ports.len() >= exec.expected_req_ports.len() {
                            break;
                        }
                    }
                    None
                }
                Some(Event::Stop(_)) | None => break,
                _ => None,
            }
        };
        if let Some((in_port, req)) = next_req {
            let req_id = req["req_id"].as_str().unwrap_or("").to_owned();
            let op = req["op"].as_str().unwrap_or("").to_owned();
            let result = exec.handle(&req);
            if exec.stopped {
                break;
            }
            let reply_topic = reply_port_for(&in_port, exec.default_res_out);
            send_json(
                &mut exec.node,
                &reply_topic,
                &json!({ "req_id": req_id, "op": op, "result": result }),
            )?;
        }
    }
    Ok(())
}

// ============================================================================
// REUSE #3: Real Adora Nano Hardware Nodes (`feetech-base` & `real-nano-adapter`)
// ============================================================================

fn run_feetech_base_loop<T: FeetechTransport>(
    mut node: DoraNode,
    mut events: EventStream,
    mut bus: FeetechBus<T>,
    mode_label: &str,
) -> Result<(), String> {
    bus.prepare()?;
    let mut guard = FeetechBaseGuard::default();
    let mut seq = 0_u64;
    let mut cmds_ok = 0_u64;

    while let Some(ev) = events.recv() {
        match ev {
            Event::Input { id, data, .. } if id.as_str() == "base_cmd" => {
                let msg = decode_arrow_json(&data);
                let req_id = msg["req_id"].as_str().unwrap_or("").to_owned();
                let stop_req = msg["stop"].as_bool().unwrap_or(false);
                let vx = msg["vx_m_s"].as_f64().unwrap_or(0.0);
                let vy = msg["vy_m_s"].as_f64().unwrap_or(0.0);
                let om = msg["omega_rad_s"].as_f64().unwrap_or(0.0);
                let wheels = if stop_req {
                    [0.0; 3]
                } else {
                    metric_twist_to_feetech_wheels(vx, vy, om)
                };
                seq += 1;
                let now = monotonic_ns();
                let res = guard
                    .accept(
                        BaseCommand {
                            sequence: seq,
                            input_ns: now,
                            connected: true,
                            enabled: !stop_req,
                            enable_held: !stop_req,
                            velocities: wheels,
                            guarded: false,
                        },
                        now,
                    )
                    .and_then(|c| {
                        bus.drive(c.velocities, c.enabled)?;
                        cmds_ok += 1;
                        Ok(c)
                    });
                let status = match res {
                    Ok(c) => json!({
                        "req_id": req_id,
                        "ok": true,
                        "mode": mode_label,
                        "wheel_ids": FEETECH_WHEEL_IDS,
                        "guarded_ticks": c.velocities,
                        "enabled": c.enabled,
                        "acks": bus.acks,
                        "cmds_ok": cmds_ok,
                    }),
                    Err(e) => {
                        let _ = bus.stop();
                        json!({ "req_id": req_id, "ok": false, "mode": mode_label, "error": e })
                    }
                };
                send_json(&mut node, "base_status", &status)?;
            }
            Event::InputClosed { id } if id.as_str() == "base_cmd" => break,
            Event::Stop(_) => break,
            _ => {}
        }
    }
    let _ = bus.stop();
    println!(
        "[feetech_base:{mode_label}] clean shutdown · cmds={cmds_ok} · verified_acks={}",
        bus.acks
    );
    Ok(())
}

fn run_feetech_base_role() -> Result<(), String> {
    let (node, events) =
        DoraNode::init_from_env().map_err(|e| format!("DoraNode::init_from_env: {e}"))?;
    let mock = std::env::var("FEETECH_MOCK").as_deref() != Ok("0");
    if mock {
        run_feetech_base_loop(node, events, FeetechBus::new(MockFeetechBus::default()), "mock-bus")
    } else {
        let port = std::env::var("FEETECH_PORT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                "FEETECH_MOCK=0 requires explicit FEETECH_PORT (fail-closed safety boundary)"
                    .to_owned()
            })?;
        let serial = PosixSerialFeetechBus::open(&port)?;
        run_feetech_base_loop(node, events, FeetechBus::new(serial), &port)
    }
}

fn run_real_nano_adapter_role(arena_url: &str) -> Result<(), String> {
    let (mut node, mut events) =
        DoraNode::init_from_env().map_err(|e| format!("DoraNode::init_from_env: {e}"))?;
    let mock = std::env::var("REAL_NANO_MOCK").as_deref() != Ok("0");
    let sim_shadow = mock && http_json(arena_url, "GET", "/health", None).is_ok();
    let mut gate = NanoRobotGate::default();
    gate.arm()?;
    let mut nav_closed = false;
    let mut manip_closed = false;
    let mut seq = 0_u64;
    let mut pending: VecDeque<(String, Value)> = VecDeque::new();
    let mut base_acks_seen = 0_u64;
    let mut arm_actions_sent = 0_u64;

    let mut send_base =
        |node: &mut DoraNode,
         events: &mut EventStream,
         pending: &mut VecDeque<(String, Value)>,
         nav_closed: &mut bool,
         manip_closed: &mut bool,
         vx: f64,
         vy: f64,
         om: f64,
         stop: bool|
         -> Value {
            seq += 1;
            let rid = format!("fb{:08x}", seq);
            if let Err(e) = send_json(
                node,
                "base_cmd",
                &json!({
                    "req_id": rid,
                    "vx_m_s": vx,
                    "vy_m_s": vy,
                    "omega_rad_s": om,
                    "stop": stop,
                }),
            ) {
                return json!({ "ok": false, "error": e });
            }
            while let Some(ev) = events.recv() {
                match ev {
                    Event::Input { id, data, .. } => {
                        if id.as_str() == "base_status" {
                            let m = decode_arrow_json(&data);
                            if m["req_id"].as_str() == Some(rid.as_str()) {
                                if let Some(a) = m["acks"].as_u64() {
                                    base_acks_seen = a;
                                }
                                return m;
                            }
                        } else if id.as_str() == "nav_arena_req" || id.as_str() == "manip_arena_req"
                        {
                            pending.push_back((id.as_str().to_owned(), decode_arrow_json(&data)));
                        }
                    }
                    Event::InputClosed { id } => {
                        if id.as_str() == "nav_arena_req" {
                            *nav_closed = true;
                        } else if id.as_str() == "manip_arena_req" {
                            *manip_closed = true;
                        } else if id.as_str() == "base_status" {
                            return json!({ "ok": false, "error": "feetech_base_driver closed" });
                        }
                    }
                    Event::Stop(_) => return json!({ "ok": false, "error": "stopped" }),
                    _ => {}
                }
            }
            json!({ "ok": false, "error": "feetech_base_driver stream ended" })
        };

    loop {
        let next = if let Some(item) = pending.pop_front() {
            Some(item)
        } else {
            if nav_closed && manip_closed {
                break;
            }
            match events.recv() {
                Some(Event::Input { id, data, .. })
                    if id.as_str() == "nav_arena_req" || id.as_str() == "manip_arena_req" =>
                {
                    Some((id.as_str().to_owned(), decode_arrow_json(&data)))
                }
                Some(Event::InputClosed { id }) => {
                    if id.as_str() == "nav_arena_req" {
                        nav_closed = true;
                    } else if id.as_str() == "manip_arena_req" {
                        manip_closed = true;
                    }
                    if nav_closed && manip_closed {
                        break;
                    }
                    None
                }
                Some(Event::Stop(_)) | None => break,
                _ => None,
            }
        };
        let Some((in_port, msg)) = next else { continue };
        let res_topic = if in_port == "nav_arena_req" {
            "nav_arena_res"
        } else {
            "manip_arena_res"
        };
        let req_id = msg["req_id"].as_str().unwrap_or("").to_owned();
        let op = msg["op"].as_str().unwrap_or("");
        let args = &msg["args"];

        let result_val = match op {
            "act_wheel" => {
                let vx = args["speed_m_s"].as_f64().unwrap_or(0.0);
                let vy = args["strafe_m_s"].as_f64().unwrap_or(0.0);
                let om = args["turn_rad_s"].as_f64().unwrap_or(0.0);
                let hw_ack = send_base(
                    &mut node,
                    &mut events,
                    &mut pending,
                    &mut nav_closed,
                    &mut manip_closed,
                    vx,
                    vy,
                    om,
                    false,
                );
                if sim_shadow {
                    let mut sim_res = http_json(arena_url, "POST", "/act/wheel", Some(args))
                        .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }));
                    if let Some(m) = sim_res.as_object_mut() {
                        m.insert("feetech_ack".to_owned(), hw_ack);
                    }
                    sim_res
                } else {
                    hw_ack
                }
            }
            "act_stop" => {
                let hw_ack = send_base(
                    &mut node,
                    &mut events,
                    &mut pending,
                    &mut nav_closed,
                    &mut manip_closed,
                    0.0,
                    0.0,
                    0.0,
                    true,
                );
                if sim_shadow {
                    let mut sim_res = http_json(arena_url, "POST", "/act/stop", Some(&json!({})))
                        .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }));
                    if let Some(m) = sim_res.as_object_mut() {
                        m.insert("feetech_ack".to_owned(), hw_ack);
                    }
                    sim_res
                } else {
                    hw_ack
                }
            }
            "act_joint" => {
                let mut targets = BTreeMap::new();
                if let Some(vals) = args["values"].as_object() {
                    for (k, v) in vals {
                        if let Some(f) = v.as_f64() {
                            targets.insert(k.clone(), f);
                        }
                    }
                }
                let mut gate_ok = true;
                if targets.keys().any(|k| k.starts_with("left_")) {
                    if let Ok((arr, _)) = gate.filter_arm_action("left", &targets) {
                        let _ = send_f32_slice(&mut node, "left_arm_action_raw", &arr);
                        arm_actions_sent += 1;
                    } else {
                        gate_ok = false;
                    }
                }
                if targets.keys().any(|k| k.starts_with("right_")) {
                    if let Ok((arr, _)) = gate.filter_arm_action("right", &targets) {
                        let _ = send_f32_slice(&mut node, "right_arm_action", &arr);
                        arm_actions_sent += 1;
                    } else {
                        gate_ok = false;
                    }
                }
                if sim_shadow {
                    let mut sim_res = http_json(arena_url, "POST", "/act/joint", Some(args))
                        .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }));
                    if let Some(m) = sim_res.as_object_mut() {
                        m.insert("robot_gate_ok".to_owned(), json!(gate_ok));
                    }
                    sim_res
                } else {
                    json!({ "ok": gate_ok, "robot_gate": gate.status_json() })
                }
            }
            "sense" if sim_shadow => http_json(arena_url, "GET", "/sense", None)
                .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() })),
            "act_step" if sim_shadow => http_json(arena_url, "POST", "/act/step", Some(args))
                .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() })),
            "fk" if sim_shadow => http_json(arena_url, "POST", "/kinematics/fk", Some(args))
                .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() })),
            "ik" if sim_shadow => http_json(arena_url, "POST", "/kinematics/ik", Some(args))
                .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() })),
            "nav_plan" if sim_shadow => http_json(arena_url, "POST", "/nav/plan", Some(args))
                .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() })),
            other => json!({ "ok": true, "mode": "real-nano", "op": other, "robot_gate": gate.status_json() }),
        };

        send_json(
            &mut node,
            res_topic,
            &json!({ "req_id": req_id, "op": op, "result": result_val }),
        )?;
    }

    println!(
        "[real_nano_adapter] finished (mock={mock}, sim_shadow={sim_shadow}) · feetech_acks={base_acks_seen} · gated_arm_cmds={arm_actions_sent} · gate_accepted={}",
        gate.accepted_cmds
    );
    Ok(())
}

// ============================================================================
// L2 Composable Skill Nodes (`skill_safe_nav`, `skill_visual_grasp`,
// `skill_dock_place`, `skill_dock_toss`, `skill_align_push`) & `skill_orchestrator`
// ============================================================================

struct DoraL2Client {
    node: DoraNode,
    events: EventStream,
    pending_skill_reqs: VecDeque<Value>,
    skill_req_closed: bool,
    stopped: bool,
    seq: u64,
    has_pose_tree: bool,
}

impl DoraL2Client {
    fn new(node: DoraNode, events: EventStream, has_pose_tree: bool) -> Self {
        Self {
            node,
            events,
            pending_skill_reqs: VecDeque::new(),
            skill_req_closed: false,
            stopped: false,
            seq: 0,
            has_pose_tree,
        }
    }

    fn call_port(&mut self, req_topic: &str, res_topic: &str, op: &str, args: Value) -> Result<Value, String> {
        self.seq += 1;
        let rid = format!("l2_{:08x}", self.seq);
        send_json(
            &mut self.node,
            req_topic,
            &json!({ "req_id": rid, "op": op, "args": args }),
        )?;
        while let Some(ev) = self.events.recv() {
            match ev {
                Event::Input { id, data, .. } => {
                    let msg = decode_arrow_json(&data);
                    if id.as_str() == res_topic && msg["req_id"].as_str() == Some(rid.as_str()) {
                        return Ok(msg["result"].clone());
                    }
                    if id.as_str() == "skill_req" {
                        self.pending_skill_reqs.push_back(msg);
                    }
                }
                Event::InputClosed { id } => {
                    if id.as_str() == "skill_req" {
                        self.skill_req_closed = true;
                    } else if id.as_str() == res_topic {
                        self.stopped = true;
                        return Err(format!("Dora reply port '{res_topic}' closed"));
                    }
                }
                Event::Stop(_) => {
                    self.stopped = true;
                    return Err("Dora stream stopped".to_owned());
                }
                _ => {}
            }
        }
        self.stopped = true;
        Err(format!("Dora stream ended waiting on '{res_topic}'"))
    }

    fn next_skill_request(&mut self) -> Option<Value> {
        if let Some(m) = self.pending_skill_reqs.pop_front() {
            return Some(m);
        }
        if self.skill_req_closed || self.stopped {
            return None;
        }
        while let Some(ev) = self.events.recv() {
            match ev {
                Event::Input { id, data, .. } if id.as_str() == "skill_req" => {
                    return Some(decode_arrow_json(&data));
                }
                Event::InputClosed { id } if id.as_str() == "skill_req" => {
                    self.skill_req_closed = true;
                    return None;
                }
                Event::Stop(_) => {
                    self.stopped = true;
                    return None;
                }
                _ => {}
            }
        }
        None
    }
}

impl L2ServiceClient for DoraL2Client {
    fn call_perception(&mut self, op: &str, args: Value) -> Result<Value, String> {
        self.call_port("perceive_req", "perceive_res", op, args)
    }

    fn call_nav(&mut self, op: &str, args: Value) -> Result<Value, String> {
        self.call_port("nav_req", "nav_res", op, args)
    }

    fn call_manip(&mut self, op: &str, args: Value) -> Result<Value, String> {
        self.call_port("manip_req", "manip_res", op, args)
    }

    fn call_pose_tree(&mut self, op: &str, args: Value) -> Result<Value, String> {
        if !self.has_pose_tree {
            return Err("pose_tree not connected on this node".to_owned());
        }
        self.call_port("pose_req", "pose_res", op, args)
    }
}

fn parse_obstacles(val: &Value) -> Vec<L2Obstacle> {
    serde_json::from_value(val.clone()).unwrap_or_default()
}

fn run_l2_skill_node_role(skill_role: &str) -> Result<(), String> {
    let (node, events) =
        DoraNode::init_from_env().map_err(|e| format!("DoraNode::init_from_env: {e}"))?;
    let has_pose_tree = skill_role != "skill-safe-nav";
    let mut client = DoraL2Client::new(node, events, has_pose_tree);

    while let Some(req) = client.next_skill_request() {
        let req_id = req["req_id"].as_str().unwrap_or("").to_owned();
        let op = req["op"].as_str().unwrap_or(skill_role).to_owned();
        let args = &req["args"];

        let result_val = match skill_role {
            "skill-safe-nav" => match op.as_str() {
                "face_heading" => {
                    let yaw = args["target_yaw_deg"].as_f64().unwrap_or(0.0);
                    let rate = args["max_rate"].as_f64().unwrap_or(0.60);
                    match exec_face_heading(&mut client, yaw, rate) {
                        Ok(()) => json!({ "ok": true }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                }
                _ => {
                    let obs = parse_obstacles(&args["obstacles"]);
                    let goal = [
                        args["goal_xy"][0].as_f64().unwrap_or(0.0),
                        args["goal_xy"][1].as_f64().unwrap_or(0.0),
                    ];
                    let clr = args["clearance_m"].as_f64().unwrap_or(0.31);
                    let spd = args["speed_m_s"].as_f64().unwrap_or(0.24);
                    match exec_safe_nav_corridor(&mut client, &obs, goal, clr, spd) {
                        Ok(()) => json!({ "ok": true }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                }
            },
            "skill-visual-grasp" => {
                let obs = parse_obstacles(&args["obstacles"]);
                let color = args["color"].as_str().unwrap_or("red");
                let hint = [
                    args["search_hint_xy"][0].as_f64().unwrap_or(0.3),
                    args["search_hint_xy"][1].as_f64().unwrap_or(0.0),
                ];
                let ow = args["obj_width_m"].as_f64().unwrap_or(0.04);
                let oh = args["obj_height_m"].as_f64().unwrap_or(0.04);
                match exec_visual_servo_grasp(&mut client, &obs, color, hint, ow, oh) {
                    Ok(()) => json!({ "ok": true }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            }
            "skill-dock-place" => {
                let obs = parse_obstacles(&args["obstacles"]);
                let color = args["color"].as_str().unwrap_or("red");
                let slot = args["slot_offset_m"].as_f64().unwrap_or(0.0);
                let ow = args["cube_width_m"].as_f64().unwrap_or(0.04);
                let oh = args["obj_height_m"].as_f64().unwrap_or(0.04);
                match serde_json::from_value::<L2ReceptacleSpec>(args["receptacle"].clone()) {
                    Ok(rec) => match exec_visual_dock_and_place(
                        &mut client,
                        &obs,
                        color,
                        &rec,
                        slot,
                        ow,
                        oh,
                    ) {
                        Ok(delivered) => json!({ "ok": true, "delivered": delivered }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    },
                    Err(e) => json!({ "ok": false, "error": format!("Invalid receptacle: {e}") }),
                }
            }
            "skill-dock-toss" => {
                let obs = parse_obstacles(&args["obstacles"]);
                let color = args["color"].as_str().unwrap_or("red");
                let slot = args["slot_offset_m"].as_f64().unwrap_or(0.0);
                let ow = args["cube_width_m"].as_f64().unwrap_or(0.04);
                let oh = args["obj_height_m"].as_f64().unwrap_or(0.04);
                match serde_json::from_value::<L2ReceptacleSpec>(args["receptacle"].clone()) {
                    Ok(rec) => match exec_visual_dock_and_toss(
                        &mut client,
                        &obs,
                        color,
                        &rec,
                        slot,
                        ow,
                        oh,
                    ) {
                        Ok(delivered) => json!({ "ok": true, "delivered": delivered }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    },
                    Err(e) => json!({ "ok": false, "error": format!("Invalid receptacle: {e}") }),
                }
            }
            "skill-align-push" => {
                let obs = parse_obstacles(&args["obstacles"]);
                let color = args["color"].as_str().unwrap_or("yellow");
                let hint = [
                    args["crate_hint_xy"][0].as_f64().unwrap_or(0.3),
                    args["crate_hint_xy"][1].as_f64().unwrap_or(0.0),
                ];
                let yaw = args["push_yaw_deg"].as_f64().unwrap_or(0.0);
                let ch = args["crate_height_m"].as_f64().unwrap_or(0.10);
                let dist = args["push_dist_m"].as_f64().unwrap_or(0.45);
                let min_along = args["target_min_along_m"].as_f64().unwrap_or(0.75);
                match exec_visual_align_and_push(
                    &mut client,
                    &obs,
                    color,
                    hint,
                    yaw,
                    ch,
                    dist,
                    min_along,
                ) {
                    Ok(()) => json!({ "ok": true }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            }
            other => json!({ "ok": false, "error": format!("Unknown L2 skill role: {other}") }),
        };

        send_json(
            &mut client.node,
            "skill_res",
            &json!({ "req_id": req_id, "op": op, "result": result_val }),
        )?;
    }
    Ok(())
}

/// Zero-Compile Declarative L2 Orchestrator (`--role skill-orchestrator`).
/// Loads `L2_PLAN_PATH` (`plan.json`), validates anti-cheat bounds, and dispatches every task
/// step across independent L2 Dora 1.1.0 skill nodes (`skill_safe_nav`, `skill_visual_grasp`,
/// `skill_dock_place`, `skill_dock_toss`, `skill_align_push`) + `pose_tree_node`!
fn run_l2_orchestrator_role() -> Result<(), String> {
    let plan_path = std::env::var("L2_PLAN_PATH")
        .map_err(|_| "L2_PLAN_PATH env var not set for skill_orchestrator".to_owned())?;
    let plan_text = std::fs::read_to_string(&plan_path)
        .map_err(|e| format!("Read L2 plan {plan_path} failed: {e}"))?;
    let plan: L2Plan = serde_json::from_str(&plan_text)
        .map_err(|e| format!("Parse L2 plan {plan_path} failed: {e}"))?;
    let issues = audit_l2_plan(&plan);
    if !issues.is_empty() {
        return Err(format!("L2 plan anti-cheat audit failed: {issues:?}"));
    }

    let (node, events) =
        DoraNode::init_from_env().map_err(|e| format!("DoraNode::init_from_env: {e}"))?;
    let mut client = DoraL2Client::new(node, events, true);

    // Verify `pose_tree_node` (`dorobot-org/dora-pose-tree`) is alive in the graph.
    let tf_info = client.call_pose_tree("frames", json!({}))?;
    println!(
        "[l2:orchestrator] plan={} rules={} steps={} perception={} target={} pose_tree={}",
        plan.scenario_id,
        plan.rules.len(),
        plan.steps.len(),
        plan.perception_mode.as_str(),
        plan.execution_target.as_str(),
        tf_info["backend"].as_str().unwrap_or("dora-pose-tree"),
    );

    let _ = sense_pose(&mut client)?;
    let _ = client.call_manip("nav_posture", json!({ "steps": 55 }))?;

    // 1. Execute personalized TidyBot sort rules across independent L2 skill nodes.
    for (rule_idx, rule) in plan.rules.iter().enumerate() {
        let mut step_obs = plan.obstacles.clone();
        for rem in &plan.rules[(rule_idx + 1)..] {
            if dist2(rem.search_hint_xy, rule.search_hint_xy) >= 0.62 {
                step_obs.push(L2Obstacle {
                    name: rem.color.clone(),
                    center: rem.search_hint_xy,
                    half: [0.005, 0.005],
                    yaw_deg: 0.0,
                });
            }
        }
        let obs_val = serde_json::to_value(&step_obs).unwrap_or_else(|_| json!([]));

        match rule.primitive {
            L2ManipPrimitive::Place | L2ManipPrimitive::Toss => {
                let rec = rule
                    .receptacle
                    .as_ref()
                    .ok_or_else(|| format!("Rule '{}' missing receptacle", rule.color))?;
                let rec_val = serde_json::to_value(rec).map_err(|e| e.to_string())?;
                let mut delivered = false;
                for delivery_try in 0..2 {
                    let grasp_hint = if delivery_try == 0 {
                        rule.search_hint_xy
                    } else {
                        let _ = safe_retreat_from_receptacle(&mut client, rec.approach_yaw_deg);
                        let _ = client.call_manip("home_posture", json!({ "steps": 55 }))?;
                        let _ = client.call_manip("open_gripper", json!({ "val": -0.295 }))?;
                        let _ = client.call_manip("nav_posture", json!({ "steps": 55 }))?;
                        let _ = client.call_manip("observe_posture", json!({ "steps": 55 }))?;
                        let _ = client.call_manip("head_look", json!({ "pan_rad": 0.0, "tilt_rad": 0.60, "steps": 25 }))?;
                        let (_, w_rec, _) = scan_for_color(&mut client, &rule.color, rule.obj_height_m, None)?;
                        w_rec
                    };

                    let grasp_res = client.call_port(
                        "grasp_req",
                        "grasp_res",
                        "visual_servo_grasp",
                        json!({
                            "obstacles": obs_val,
                            "color": rule.color,
                            "search_hint_xy": grasp_hint,
                            "obj_width_m": rule.obj_width_m,
                            "obj_height_m": rule.obj_height_m,
                        }),
                    )?;
                    if !grasp_res["ok"].as_bool().unwrap_or(false) {
                        return Err(format!(
                            "L2 skill_visual_grasp({}) failed: {}",
                            rule.color,
                            grasp_res["error"].as_str().unwrap_or("unknown")
                        ));
                    }

                    let (req_p, res_p, op_name) = if rule.primitive == L2ManipPrimitive::Toss {
                        ("toss_req", "toss_res", "visual_dock_and_toss")
                    } else {
                        ("place_req", "place_res", "visual_dock_and_place")
                    };
                    let dock_res = client.call_port(
                        req_p,
                        res_p,
                        op_name,
                        json!({
                            "obstacles": obs_val,
                            "color": rule.color,
                            "receptacle": rec_val,
                            "slot_offset_m": rule.slot_offset_m,
                            "cube_width_m": rule.obj_width_m,
                            "obj_height_m": rule.obj_height_m,
                        }),
                    )?;
                    if !dock_res["ok"].as_bool().unwrap_or(false) {
                        return Err(format!(
                            "L2 {op_name}({}) failed: {}",
                            rule.color,
                            dock_res["error"].as_str().unwrap_or("unknown")
                        ));
                    }
                    if dock_res["delivered"].as_bool().unwrap_or(true) {
                        delivered = true;
                        break;
                    }
                }
                if !delivered {
                    return Err(format!("L2 orchestrator failed to deliver '{}'", rule.color));
                }
            }
            L2ManipPrimitive::Push => {
                let [yaw_deg, dist_m, min_along] = rule
                    .push_params
                    .ok_or_else(|| format!("Push rule '{}' missing push_params", rule.color))?;
                let push_res = client.call_port(
                    "push_req",
                    "push_res",
                    "visual_align_and_push",
                    json!({
                        "obstacles": obs_val,
                        "color": rule.color,
                        "crate_hint_xy": rule.search_hint_xy,
                        "push_yaw_deg": yaw_deg,
                        "crate_height_m": rule.obj_height_m,
                        "push_dist_m": dist_m,
                        "target_min_along_m": min_along,
                    }),
                )?;
                if !push_res["ok"].as_bool().unwrap_or(false) {
                    return Err(format!(
                        "L2 skill_align_push({}) failed: {}",
                        rule.color,
                        push_res["error"].as_str().unwrap_or("unknown")
                    ));
                }
            }
        }
    }

    // 2. Execute any explicit free-form L2 skill invocations (`plan.steps`).
    let obs_all = serde_json::to_value(&plan.obstacles).unwrap_or_else(|_| json!([]));
    for step in &plan.steps {
        let res = match step {
            L2SkillStep::SafeNav { goal_xy, clearance_m, speed_m_s } => client.call_port(
                "safe_nav_req",
                "safe_nav_res",
                "safe_nav_corridor",
                json!({
                    "obstacles": obs_all,
                    "goal_xy": goal_xy,
                    "clearance_m": clearance_m,
                    "speed_m_s": speed_m_s,
                }),
            )?,
            L2SkillStep::FaceHeading { target_yaw_deg, max_rate } => client.call_port(
                "safe_nav_req",
                "safe_nav_res",
                "face_heading",
                json!({ "target_yaw_deg": target_yaw_deg, "max_rate": max_rate }),
            )?,
            L2SkillStep::VisualGrasp { color, search_hint_xy, obj_width_m, obj_height_m } => {
                client.call_port(
                    "grasp_req",
                    "grasp_res",
                    "visual_servo_grasp",
                    json!({
                        "obstacles": obs_all,
                        "color": color,
                        "search_hint_xy": search_hint_xy,
                        "obj_width_m": obj_width_m,
                        "obj_height_m": obj_height_m,
                    }),
                )?
            }
            L2SkillStep::DockPlace { color, receptacle, slot_offset_m, cube_width_m } => {
                client.call_port(
                    "place_req",
                    "place_res",
                    "visual_dock_and_place",
                    json!({
                        "obstacles": obs_all,
                        "color": color,
                        "receptacle": receptacle,
                        "slot_offset_m": slot_offset_m,
                        "cube_width_m": cube_width_m,
                        "obj_height_m": cube_width_m,
                    }),
                )?
            }
            L2SkillStep::DockToss { color, receptacle, slot_offset_m, cube_width_m } => {
                client.call_port(
                    "toss_req",
                    "toss_res",
                    "visual_dock_and_toss",
                    json!({
                        "obstacles": obs_all,
                        "color": color,
                        "receptacle": receptacle,
                        "slot_offset_m": slot_offset_m,
                        "cube_width_m": cube_width_m,
                        "obj_height_m": cube_width_m,
                    }),
                )?
            }
            L2SkillStep::AlignPush {
                color,
                crate_hint_xy,
                push_yaw_deg,
                crate_height_m,
                push_dist_m,
                target_min_along_m,
            } => client.call_port(
                "push_req",
                "push_res",
                "visual_align_and_push",
                json!({
                    "obstacles": obs_all,
                    "color": color,
                    "crate_hint_xy": crate_hint_xy,
                    "push_yaw_deg": push_yaw_deg,
                    "crate_height_m": crate_height_m,
                    "push_dist_m": push_dist_m,
                    "target_min_along_m": target_min_along_m,
                }),
            )?,
        };
        if !res["ok"].as_bool().unwrap_or(false) {
            return Err(format!(
                "L2 step {step:?} failed: {}",
                res["error"].as_str().unwrap_or("unknown")
            ));
        }
    }

    let _ = client.call_manip("nav_posture", json!({ "steps": 55 }))?;
    let _ = client.call_nav("stop", json!({}))?;
    let _ = sense_pose(&mut client)?;
    let dpt1 = client.call_pose_tree("dpt1_snapshot", json!({}))?;
    println!(
        "[l2:orchestrator] completed cleanly · dora-pose-tree DPT1 snapshot: manifest={}B dynamic={}B",
        dpt1["manifest_bytes"].as_u64().unwrap_or(0),
        dpt1["dynamic_bytes"].as_u64().unwrap_or(0),
    );
    Ok(())
}

/// Pure-Rust Dora 0.4.1 Skill Bridge: runs a zero-dep pure-Rust skill (via `makepad/relax` JIT or
/// frozen `rustc --release` binary) and dispatches every request over real Dora 0.4.1 Arrow IPC!
fn run_skill_bridge_role() -> Result<(), String> {
    let (mut node, mut events) =
        DoraNode::init_from_env().map_err(|e| format!("DoraNode::init_from_env: {e}"))?;

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("skill-bridge bind failed: {e}"))?;
    let bridge_addr = listener.local_addr().map_err(|e| e.to_string())?.to_string();

    let runtime = std::env::var("SKILL_RUNTIME").unwrap_or_else(|_| "binary".to_owned());
    let mut child = if runtime == "relax" {
        let relax_bin = std::env::var("RELAX_BIN")
            .map_err(|_| "SKILL_RUNTIME=relax requires RELAX_BIN".to_owned())?;
        let pkg_dir = std::env::var("SKILL_PKG_DIR")
            .map_err(|_| "SKILL_RUNTIME=relax requires SKILL_PKG_DIR".to_owned())?;
        let pkg_name = std::env::var("SKILL_PKG_NAME")
            .unwrap_or_else(|_| "nano_dora_skill".to_owned());
        Command::new(&relax_bin)
            .current_dir(&pkg_dir)
            .args(["run", "--quiet", &pkg_name])
            .env("DORA_BRIDGE_ADDR", &bridge_addr)
            .spawn()
            .map_err(|e| format!("Failed to launch Relax JIT ({relax_bin}): {e}"))?
    } else {
        let skill_bin = std::env::var("SKILL_BIN")
            .map_err(|_| "SKILL_RUNTIME=binary requires SKILL_BIN".to_owned())?;
        Command::new(&skill_bin)
            .env("DORA_BRIDGE_ADDR", &bridge_addr)
            .spawn()
            .map_err(|e| format!("Failed to launch frozen Rust skill ({skill_bin}): {e}"))?
    };

    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let stream = loop {
        match listener.accept() {
            Ok((s, _)) => {
                let _ = s.set_nonblocking(false);
                break s;
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                    return Err(format!("Skill process exited before connecting ({status})"));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(format!("accept failed: {e}")),
        }
    };

    let atomic_graph = std::env::var("DORA_ATOMIC_GRAPH").as_deref() == Ok("1");
    let mut writer = stream.try_clone().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let mut seq: u64 = 0;

    loop {
        line.clear();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("Invalid bridge RPC JSON: {e}"))?;
        let topic = req["topic"].as_str().unwrap_or("");
        let op_name = req["op"].as_str().unwrap_or("");
        let (out_topic, in_topic) = if atomic_graph {
            match topic {
                "perceive_req" => ("perceive_req", "perceive_res"),
                "nav_req" => ("nav_req", "nav_res"),
                "manip_req" => ("manip_req", "manip_res"),
                "motion_req" => {
                    if is_nav_op(op_name) {
                        ("nav_req", "nav_res")
                    } else {
                        ("manip_req", "manip_res")
                    }
                }
                other => {
                    let err_line = serde_json::to_string(&json!({
                        "ok": false,
                        "error": format!("Forbidden bridge topic '{other}'")
                    }))
                    .unwrap();
                    let _ = writeln!(writer, "{err_line}");
                    continue;
                }
            }
        } else {
            match topic {
                "perceive_req" => ("perceive_req", "perceive_res"),
                "motion_req" | "nav_req" | "manip_req" => ("motion_req", "motion_res"),
                other => {
                    let err_line = serde_json::to_string(&json!({
                        "ok": false,
                        "error": format!("Forbidden bridge topic '{other}'")
                    }))
                    .unwrap();
                    let _ = writeln!(writer, "{err_line}");
                    continue;
                }
            }
        };
        seq += 1;
        let req_id = format!("s{:08x}", seq);
        let dora_msg = json!({
            "req_id": req_id,
            "op": req["op"],
            "args": req["args"],
        });
        send_json(&mut node, out_topic, &dora_msg)?;

        let mut reply = json!({ "ok": false, "error": "Dora stream closed" });
        while let Some(ev) = events.recv() {
            match ev {
                Event::Input { id, data, .. } if id.as_str() == in_topic => {
                    let msg = decode_arrow_json(&data);
                    if msg["req_id"].as_str() == Some(req_id.as_str()) {
                        reply = msg["result"].clone();
                        break;
                    }
                }
                Event::Stop(_) => break,
                _ => {}
            }
        }
        let out_str = serde_json::to_string(&reply).map_err(|e| e.to_string())?;
        writeln!(writer, "{out_str}").map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
    }

    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("Skill exited with {status}"));
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut role = String::new();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--role" && i + 1 < args.len() {
            role = args[i + 1].clone();
            i += 2;
        } else {
            i += 1;
        }
    }
    let arena_url = std::env::var("ARENA_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:8766".to_owned())
        .trim_end_matches('/')
        .to_owned();

    let res = match role.as_str() {
        "arena" => run_arena_role(&arena_url),
        "pose-tree" => run_pose_tree_role(),
        "perception" => run_perception_role(&arena_url),
        "nav" => run_motion_service_role(
            MotionServiceScope::NavOnly,
            "nav_req",
            "nav_res",
            "nav_arena_req",
            "nav_arena_res",
        ),
        "manip" => run_motion_service_role(
            MotionServiceScope::ManipOnly,
            "manip_req",
            "manip_res",
            "manip_arena_req",
            "manip_arena_res",
        ),
        "motion" => run_motion_service_role(
            MotionServiceScope::All,
            "motion_req",
            "motion_res",
            "arena_req",
            "arena_res",
        ),
        "feetech-base" => run_feetech_base_role(),
        "real-nano-adapter" => run_real_nano_adapter_role(&arena_url),
        "skill-safe-nav"
        | "skill-visual-grasp"
        | "skill-dock-place"
        | "skill-dock-toss"
        | "skill-align-push" => run_l2_skill_node_role(role.as_str()),
        "skill-orchestrator" => run_l2_orchestrator_role(),
        "skill-bridge" => run_skill_bridge_role(),
        other => Err(format!(
            "Usage: nano_dora_node --role <arena|pose-tree|perception|nav|manip|motion|feetech-base|real-nano-adapter|skill-safe-nav|skill-visual-grasp|skill-dock-place|skill-dock-toss|skill-align-push|skill-orchestrator|skill-bridge> (got '{other}')"
        )),
    };
    if let Err(e) = res {
        eprintln!("[nano_dora_node:{role}] ERROR: {e}");
        std::process::exit(1);
    }
}
