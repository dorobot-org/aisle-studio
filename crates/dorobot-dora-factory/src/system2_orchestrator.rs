//! Pure-Rust System-2 Outer-Loop (Dora L2 Onboard-RGB Perception + A* Safe Nav)
//! paired with System-1 Inner-Loop (ImageWAM-FLUX.2-4B `native17_p14` Neural Manipulation).
//!
//! Architecture (ADR 0004 Stage-2B):
//! - **System 2 (Outer Loop)**: Compiles any TidyBot scenario JSON via `compile_scenario_to_l2_plan`
//!   into ordered physical sub-tasks (`OpenDrawer` -> `SortObject` (pick + dock/place/toss) -> `CloseDrawer`).
//!   Uses ONLY onboard sensors (`GET /sense`, `POST /vision/detect`) and obstacle-free navigation
//!   (`POST /nav/plan`, `POST /act/wheel`) to bring Adora Nano to each station's `±1 cm` sweet spot.
//!   NEVER reads `/debug/*` during execution!
//! - **System 1 (Inner Loop)**: Hands full 17-DoF whole-body control (`POST /act/whole_body`) to
//!   neural `ImageWAM` on `ms001` (`state=14, action=17`) for all dexterous physical interactions:
//!   drawer handle hook/clamp/pull, floor object grasp & lift, table/box/shelf/drawer place & toss,
//!   and drawer push-close.
//! - Supports BOTH global scenario prompts (for existing `W-17v2` checkpoints) AND 12-stage
//!   sub-task-conditioned prompts (`--stage-prompts`, eliminating Markovian multi-stage aliasing).

use std::collections::BTreeMap;
use std::fs;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::eval_panel::extract_subgoal_metrics;
use crate::fastwam_dataset::CANONICAL_BIMANUAL_JOINTS;
use crate::http::{http_bytes, http_json_timeout};
use crate::imagewam_client::{
    arena_post, clamp_native14_action, clamp_native17_action, command_tick,
    read_native14_proprio_from_sense, score_native_chunk_safety, ImageWamActionSpace,
    ImageWamChunkLog, ImageWamClient, ImageWamRolloutConfig, ImageWamRolloutSummary,
    PredictActionRequest, RetargetedNanoCmd, RolloutRecorder, NATIVE17_BASE_VEL_LIMITS,
};
use crate::l2_graph::{
    compile_scenario_to_l2_plan, L2Arm, L2ExecutionTarget, L2ManipPrimitive, L2Obstacle,
    L2PerceptionMode, L2ReceptacleSpec, L2SortRule,
};
use crate::l2_skills::{
    confirm_held_for_arm, safe_retreat_from_receptacle, scan_for_color,
    system2_align_drawer_close_for_arm, system2_align_drawer_open_for_arm,
    system2_align_floor_object_for_arm, system2_dock_to_receptacle_for_arm,
    system2_scan_elevated_color_for_arm, L2ServiceClient,
};
use crate::pat_brain::PatBrainClient;

fn point_inside_any_obstacle(xy: [f64; 2], obstacles: &[L2Obstacle], margin_m: f64) -> bool {
    for obs in obstacles {
        let dx = xy[0] - obs.center[0];
        let dy = xy[1] - obs.center[1];
        let (s, c) = (-obs.yaw_deg).to_radians().sin_cos();
        let lx = dx * c - dy * s;
        let ly = dx * s + dy * c;
        if lx.abs() <= obs.half[0] + margin_m && ly.abs() <= obs.half[1] + margin_m {
            return true;
        }
    }
    false
}

fn clamp_f64(v: f64, lo: f64, hi: f64) -> f64 {
    v.max(lo).min(hi)
}

fn wrap_angle(rad: f64) -> f64 {
    let mut a = (rad + std::f64::consts::PI).rem_euclid(2.0 * std::f64::consts::PI)
        - std::f64::consts::PI;
    if a <= -std::f64::consts::PI {
        a += 2.0 * std::f64::consts::PI;
    }
    a
}

fn nav_posture_joints() -> Value {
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

fn observe_posture_joints(is_right: bool) -> Value {
    if is_right {
        json!({
            "head_pan_joint": 0.0,
            "head_tilt_joint": 0.62,
            "right_j1_yaw": 0.20,
            "right_j2_pitch": 0.0,
            "right_j3_pitch": 0.35,
            "right_j4_pitch": -1.00,
            "right_j5_roll": 0.0,
            "right_j6_gripper": -0.25,
            "left_j1_yaw": -2.55,
            "left_j2_pitch": 1.80,
            "left_j3_pitch": -1.55,
            "left_j4_pitch": -0.40,
            "left_j5_roll": 0.0,
            "left_j6_gripper": 0.40,
        })
    } else {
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
}

/// Exact `j6_gripper` joint angle (rad) that sets the parallel jaw gap to `target_gap_m`.
fn grip_angle_for_gap(target_gap_m: f64) -> f64 {
    const Q_REF: f64 = 0.36;
    const N_A: f64 = -0.00971;
    const N_O: f64 = 0.01253;
    const N_REL: f64 = 0.03171 - N_O;
    const Z_REL: f64 = -0.108 - (-0.03681);

    let rhs = N_A + target_gap_m - N_O;
    let r = N_REL.hypot(Z_REL);
    let phi = N_REL.atan2(-Z_REL);
    let dq = phi - (rhs / r).clamp(-1.0, 1.0).asin();
    Q_REF + dq
}

/// Exact `j6_gripper` pinch angle (rad) matching `nano_dora_node::grip_pinch_rad_for`.
/// Prevents over-squeezing 44–48mm cubes/spheres (which pops Red Apple / Rubiks Cubes)
/// while giving thin 16–24mm tools sufficient compliant grip force.
fn grip_pinch_rad_for(obj_w: f64, obj_h: f64) -> f64 {
    let w = obj_w.clamp(0.014, 0.062);
    let squeeze = if obj_h <= 0.026 {
        if (0.026..=0.038).contains(&w) {
            0.0115
        } else if w > 0.038 {
            0.0205
        } else {
            0.0145
        }
    } else if w < 0.041 {
        0.0025
    } else if obj_h >= 0.034 && (0.042..=0.045).contains(&w) {
        if w <= 0.043 {
            0.0045
        } else {
            0.0055
        }
    } else if (0.046..=0.050).contains(&w) && (0.046..=0.050).contains(&obj_h) {
        0.0082
    } else if obj_h >= 0.065 {
        0.0075
    } else {
        0.0105
    };
    let target_gap = (w - squeeze).max(0.001);
    grip_angle_for_gap(target_gap).clamp(0.38, 0.855)
}

/// Safe elevated carry posture preserving the active arm's current gripper closure.
fn carry_posture_joints_keep_grip(is_right: bool) -> Value {
    if is_right {
        json!({
            "head_pan_joint": 0.0,
            "head_tilt_joint": 0.45,
            "right_j1_yaw": 0.05,
            "right_j2_pitch": -2.60,
            "right_j3_pitch": 0.85,
            "right_j4_pitch": 0.70,
            "right_j5_roll": 1.55,
            "left_j1_yaw": -2.55,
            "left_j2_pitch": 1.80,
            "left_j3_pitch": -1.55,
            "left_j4_pitch": -0.40,
            "left_j5_roll": 0.0,
            "left_j6_gripper": 0.40,
        })
    } else {
        json!({
            "head_pan_joint": 0.0,
            "head_tilt_joint": 0.45,
            "left_j1_yaw": 0.05,
            "left_j2_pitch": -2.60,
            "left_j3_pitch": 0.85,
            "left_j4_pitch": 0.70,
            "left_j5_roll": 1.55,
            "right_j1_yaw": -2.55,
            "right_j2_pitch": 1.80,
            "right_j3_pitch": -1.55,
            "right_j4_pitch": -0.40,
            "right_j5_roll": 0.0,
            "right_j6_gripper": 0.40,
        })
    }
}

/// Direct HTTP implementation of `l2_skills::L2ServiceClient` against `nano_sim_server`.
/// Uses ONLY onboard sensor/action endpoints (`/sense`, `/vision/detect`, `/nav/plan`,
/// `/act/wheel`, `/act/joint`, `/act/step`) — ZERO `/debug/*` access!
pub struct ArenaHttpL2Client {
    arena_url: String,
    pub last_tick: u64,
}

impl ArenaHttpL2Client {
    pub fn new(arena_url: impl Into<String>, initial_tick: u64) -> Self {
        Self {
            arena_url: arena_url.into(),
            last_tick: initial_tick,
        }
    }

    fn get_sense(&mut self) -> Result<Value, String> {
        let s = http_json_timeout(&self.arena_url, "GET", "/sense", None, 15)
            .map_err(|e| format!("GET /sense failed: {e}"))?;
        if let Some(t) = s["tick"].as_u64() {
            self.last_tick = self.last_tick.max(t);
        }
        Ok(s)
    }

    fn get_odom(&mut self) -> Result<(f64, f64, f64), String> {
        let s = self.get_sense()?;
        let od = &s["odometry"];
        Ok((
            od["x_m"].as_f64().unwrap_or(0.0),
            od["y_m"].as_f64().unwrap_or(0.0),
            od["yaw_rad"].as_f64().unwrap_or(0.0),
        ))
    }

    fn post_arena(&mut self, path: &str, body: &Value, timeout: u64) -> Result<Value, String> {
        let res = http_json_timeout(&self.arena_url, "POST", path, Some(body), timeout)
            .map_err(|e| format!("POST {path} failed: {e}"))?;
        if let Some(t) = res["tick"].as_u64() {
            self.last_tick = self.last_tick.max(t);
        }
        Ok(res)
    }

    fn act_wheel(
        &mut self,
        speed_m_s: f64,
        turn_rad_s: f64,
        steps: usize,
        strafe_m_s: f64,
        brake: bool,
    ) -> Result<Value, String> {
        self.post_arena(
            "/act/wheel",
            &json!({
                "speed_m_s": speed_m_s,
                "strafe_m_s": strafe_m_s,
                "turn_rad_s": turn_rad_s,
                "steps": steps,
                "brake": brake,
            }),
            30,
        )
    }

    fn turn_to_yaw(&mut self, target_yaw_rad: f64, turn_rate: f64, tol_deg: f64) -> Result<Value, String> {
        let tol = tol_deg.to_radians();
        let mut last = json!({ "ok": true });
        for _ in 0..45 {
            let (_, _, yaw) = self.get_odom()?;
            let err = wrap_angle(target_yaw_rad - yaw);
            if err.abs() <= tol {
                break;
            }
            let mut rate = clamp_f64(err * 1.9, -turn_rate.abs(), turn_rate.abs());
            if rate.abs() < 0.14 {
                rate = 0.14 * err.signum();
            }
            let steps = clamp_f64(err.abs() / rate.abs().max(0.12) / 0.01, 5.0, 22.0) as usize;
            last = self.act_wheel(0.0, rate, steps, 0.0, err.abs() < 0.18)?;
        }
        let (x, y, yaw) = self.get_odom()?;
        Ok(json!({
            "ok": true,
            "odometry": { "x_m": x, "y_m": y, "yaw_rad": yaw, "yaw_deg": yaw.to_degrees() },
            "contacts": last["contacts"],
            "tick": self.last_tick,
        }))
    }

    fn drive_distance(&mut self, distance_m: f64, speed_m_s: f64) -> Result<Value, String> {
        let (x0, y0, yaw0) = self.get_odom()?;
        let sign = if distance_m >= 0.0 { 1.0 } else { -1.0 };
        let spd_lim = clamp_f64(speed_m_s.abs(), 0.04, if sign > 0.0 { 0.25 } else { 0.18 });
        let mut last = json!({ "ok": true });
        for _ in 0..90 {
            let (x, y, yaw) = self.get_odom()?;
            let prog = (x - x0) * yaw0.cos() + (y - y0) * yaw0.sin();
            let rem = distance_m - prog;
            if rem * sign <= 0.012 {
                break;
            }
            let v = sign * clamp_f64(rem.abs() * 1.4, 0.045, spd_lim);
            let w = clamp_f64(wrap_angle(yaw0 - yaw) * 1.5, -0.35, 0.35);
            let steps = clamp_f64(rem.abs() / v.abs().max(0.04) / 0.01, 6.0, 20.0) as usize;
            last = self.act_wheel(v, w, steps, 0.0, rem.abs() < 0.06)?;
        }
        let _ = self.act_wheel(0.0, 0.0, 8, 0.0, true)?;
        let (x, y, yaw) = self.get_odom()?;
        Ok(json!({
            "ok": true,
            "odometry": { "x_m": x, "y_m": y, "yaw_rad": yaw, "yaw_deg": yaw.to_degrees() },
            "contacts": last["contacts"],
            "tick": self.last_tick,
        }))
    }

    fn drive_to_xy(&mut self, tx: f64, ty: f64, speed_m_s: f64, tol_m: f64) -> Result<Value, String> {
        let tol = tol_m.max(0.012);
        let mut last = json!({ "ok": true });
        let mut prev_pose: Option<(f64, f64, f64)> = None;
        let mut stall_iters: usize = 0;
        let mut stalled = false;
        for _ in 0..90 {
            let (x, y, yaw) = self.get_odom()?;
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
                let max_w = if speed_m_s <= 0.125 {
                    0.28
                } else if speed_m_s <= 0.155 {
                    0.44
                } else {
                    0.72
                };
                let mut w = clamp_f64(err * 1.9, -max_w, max_w);
                if w.abs() < 0.16 {
                    w = 0.16 * err.signum();
                }
                let steps = clamp_f64(err.abs() / w.abs() / 0.01, 10.0, 32.0) as usize;
                last = self.act_wheel(0.0, w, steps, 0.0, false)?;
            } else {
                let v = clamp_f64(dist * 1.35, 0.06, clamp_f64(speed_m_s, 0.07, 0.25));
                let w = clamp_f64(err * 1.5, -0.42, 0.42);
                let steps = clamp_f64(dist / v / 0.01, 12.0, 35.0) as usize;
                last = self.act_wheel(v, w, steps, 0.0, dist < 0.12)?;
            }
        }
        let _ = self.act_wheel(0.0, 0.0, 10, 0.0, true)?;
        let (x, y, yaw) = self.get_odom()?;
        if stalled {
            return Ok(json!({
                "ok": false,
                "error": format!("drive_to_xy stalled at [{x:.2}, {y:.2}] targeting [{tx:.2}, {ty:.2}]"),
                "odometry": { "x_m": x, "y_m": y, "yaw_rad": yaw, "yaw_deg": yaw.to_degrees() },
                "tick": self.last_tick,
            }));
        }
        Ok(json!({
            "ok": true,
            "odometry": { "x_m": x, "y_m": y, "yaw_rad": yaw, "yaw_deg": yaw.to_degrees() },
            "contacts": last["contacts"],
            "tick": self.last_tick,
        }))
    }

    fn strafe_distance(&mut self, distance_m: f64, speed_m_s: f64) -> Result<Value, String> {
        let (x0, y0, yaw0) = self.get_odom()?;
        if distance_m.abs() < 0.015 {
            return Ok(json!({
                "ok": true,
                "odometry": { "x_m": x0, "y_m": y0, "yaw_rad": yaw0, "yaw_deg": yaw0.to_degrees() },
                "contacts": {},
            }));
        }
        let tx = x0 - yaw0.sin() * distance_m;
        let ty = y0 + yaw0.cos() * distance_m;
        let _ = self.drive_to_xy(tx, ty, speed_m_s.abs().max(0.16), 0.015)?;
        self.turn_to_yaw(yaw0, 0.55, 1.5)
    }

    /// Safely bridges either arm from the elbow-down carry/grasp branch (`j2 < -1.0`) back to
    /// the elbow-up branch before moving to `nav_posture` / `observe_posture`, preventing the
    /// simulator's self-collision guard from rejecting direct cross-branch joint trajectories.
    fn bridge_to_elbow_up_if_needed(&mut self) {
        let Ok(sense) = self.get_sense() else {
            return;
        };
        for arm in ["left", "right"] {
            let j2 = sense["encoders_by_name"][format!("{arm}_j2_pitch")]
                .as_f64()
                .unwrap_or(0.0);
            if j2 < -1.0 {
                let _ = self.post_arena(
                    "/act/joint",
                    &json!({
                        "values": {
                            format!("{arm}_j5_roll"): 0.0,
                            format!("{arm}_j6_gripper"): -0.295,
                        },
                        "steps": 40,
                        "settle_steps": 10,
                    }),
                    45,
                );
                for (j1, j2t, j3t, j4t, st) in [
                    (-0.11, -1.89, 1.94, -0.57, 45usize),
                    (-0.35, 2.10, -1.10, -1.30, 50usize),
                    (-0.35, 0.15, -1.40, -0.65, 40usize),
                ] {
                    let _ = self.post_arena(
                        "/act/joint",
                        &json!({
                            "values": {
                                format!("{arm}_j1_yaw"): j1,
                                format!("{arm}_j2_pitch"): j2t,
                                format!("{arm}_j3_pitch"): j3t,
                                format!("{arm}_j4_pitch"): j4t,
                                format!("{arm}_j6_gripper"): -0.295,
                            },
                            "steps": st,
                            "settle_steps": 4,
                        }),
                        45,
                    );
                }
            }
        }
    }
}

impl L2ServiceClient for ArenaHttpL2Client {
    fn call_perception(&mut self, op: &str, args: Value) -> Result<Value, String> {
        match op {
            "sense" => self.get_sense(),
            "detect" | "perceive" => {
                let mut det = self.post_arena("/vision/detect", &args, 30)?;
                let sense = self.get_sense()?;
                if let Some(m) = det.as_object_mut() {
                    m.insert("ok".to_owned(), json!(true));
                    m.insert("odometry".to_owned(), sense["odometry"].clone());
                    m.insert(
                        "encoders_by_name".to_owned(),
                        sense["encoders_by_name"].clone(),
                    );
                    m.insert("wheel_guard".to_owned(), sense["wheel_guard"].clone());
                }
                Ok(det)
            }
            other => Err(format!("Unsupported System-2 perception op: {other}")),
        }
    }

    fn call_nav(&mut self, op: &str, args: Value) -> Result<Value, String> {
        match op {
            "nav_plan" => self.post_arena("/nav/plan", &args, 20),
            "follow_waypoints" => {
                let wps = args["waypoints"].as_array().cloned().unwrap_or_default();
                let spd = args["speed_m_s"].as_f64().unwrap_or(0.20);
                let tol = args["tol_m"].as_f64().unwrap_or(0.06);
                let mut last = json!({ "ok": true });
                for (idx, wp) in wps.iter().enumerate() {
                    let tx = wp[0].as_f64().unwrap_or(0.0);
                    let ty = wp[1].as_f64().unwrap_or(0.0);
                    let wp_tol = if idx + 1 == wps.len() {
                        tol
                    } else {
                        tol.max(0.07)
                    };
                    last = self.drive_to_xy(tx, ty, spd, wp_tol)?;
                    if !last["ok"].as_bool().unwrap_or(true) {
                        break;
                    }
                }
                Ok(last)
            }
            "drive_distance" => self.drive_distance(
                args["distance_m"].as_f64().unwrap_or(0.0),
                args["speed_m_s"].as_f64().unwrap_or(0.14),
            ),
            "strafe_distance" => self.strafe_distance(
                args["distance_m"].as_f64().unwrap_or(0.0),
                args["speed_m_s"].as_f64().unwrap_or(0.12),
            ),
            "turn_to_yaw" => {
                let target_rad = args["target_yaw_rad"]
                    .as_f64()
                    .or_else(|| args["target_yaw_deg"].as_f64().map(f64::to_radians))
                    .unwrap_or(0.0);
                let rate = args["turn_rate"]
                    .as_f64()
                    .or_else(|| args["max_rate"].as_f64())
                    .unwrap_or(0.55);
                let tol = args["tol_deg"].as_f64().unwrap_or(2.2);
                self.turn_to_yaw(target_rad, rate, tol)
            }
            "drive_to_xy" => {
                let tx = args["target_xy"][0]
                    .as_f64()
                    .or_else(|| args["x_m"].as_f64())
                    .unwrap_or(0.0);
                let ty = args["target_xy"][1]
                    .as_f64()
                    .or_else(|| args["y_m"].as_f64())
                    .unwrap_or(0.0);
                let spd = args["speed_m_s"].as_f64().unwrap_or(0.20);
                let tol = args["tol_m"].as_f64().unwrap_or(0.04);
                self.drive_to_xy(tx, ty, spd, tol)
            }
            "act_wheel" => self.act_wheel(
                args["speed_m_s"].as_f64().unwrap_or(0.0),
                args["turn_rad_s"].as_f64().unwrap_or(0.0),
                args["steps"].as_u64().unwrap_or(10) as usize,
                args["strafe_m_s"].as_f64().unwrap_or(0.0),
                args["brake"].as_bool().unwrap_or(false),
            ),
            other => Err(format!("Unsupported System-2 nav op: {other}")),
        }
    }

    fn call_manip(&mut self, op: &str, args: Value) -> Result<Value, String> {
        match op {
            "nav_posture" | "home_posture" => {
                self.bridge_to_elbow_up_if_needed();
                self.post_arena(
                    "/act/joint",
                    &json!({
                        "values": nav_posture_joints(),
                        "steps": args["steps"].as_u64().unwrap_or(55),
                        "settle_steps": 6,
                    }),
                    45,
                )
            }
            "observe_posture" => {
                let is_right = args["arm"]
                    .as_str()
                    .is_some_and(|a| a.eq_ignore_ascii_case("right"));
                self.bridge_to_elbow_up_if_needed();
                self.post_arena(
                    "/act/joint",
                    &json!({
                        "values": observe_posture_joints(is_right),
                        "steps": args["steps"].as_u64().unwrap_or(55),
                        "settle_steps": 6,
                    }),
                    45,
                )
            }
            "carry_posture" => {
                let is_right = args["arm"]
                    .as_str()
                    .is_some_and(|a| a.eq_ignore_ascii_case("right"));
                let act = if is_right { "right" } else { "left" };
                let obj_w = args["obj_width_m"].as_f64().unwrap_or(0.042);
                let obj_h = args["obj_height_m"].as_f64().unwrap_or(0.040);
                let thin = obj_h <= 0.026;
                if let Ok(sense) = self.get_sense() {
                    let enc = &sense["encoders_by_name"];
                    let j2 = enc[format!("{act}_j2_pitch")].as_f64().unwrap_or(0.0);
                    let j3 = enc[format!("{act}_j3_pitch")].as_f64().unwrap_or(0.0);
                    let j4_0 = enc[format!("{act}_j4_pitch")].as_f64().unwrap_or(1.2);
                    let j5_0 = enc[format!("{act}_j5_roll")].as_f64().unwrap_or(0.0);
                    let q6_0 = enc[format!("{act}_j6_gripper")].as_f64().unwrap_or(0.40);
                    // When neural ImageWAM has grasped an object on the floor (elbow-down, j3 > 1.35),
                    // execute monotonic vertical lift + compliant wrist-curl lift
                    // (ZF-STEP1 -> ZF-STEP2 -> ZF-STEP3 -> CUP-G) using ONLY onboard encoders/kinematics.
                    // CRITICAL: if neural ImageWAM already began curling (`j4_0 < 0.85`), NEVER un-curl
                    // `j4_pitch` backward toward +0.80/+1.10 or re-run floor IK (which slams the wrist
                    // downward and tilts the chassis >10 deg!).
                    if j2 < -1.0 && j3 > 1.35 {
                        let already_curling = j4_0 < 0.85;
                        // Match `nano_dora_node::grip_pinch_rad_for` exactly so 48mm spheres
                        // (Red Apple -> 0.415 rad) & 44mm cubes (0.434 rad) are never over-squeezed.
                        // CRITICAL: Only narrow V-wedge blades (`obj_w <= 0.038`, e.g. Blue Wrench)
                        // must hold gentle `q6_0 + 0.055` to avoid V-wedge expulsion; heavy 48mm
                        // steel hammer (`obj_h <= 0.026 && obj_w > 0.038`) MUST re-clamp smoothly
                        // up to `pinch_rad` so its 0.09kg head never slips out during lift/transit!
                        let base_pinch = grip_pinch_rad_for(obj_w, obj_h);
                        let is_rubiks = (0.043..=0.045).contains(&obj_w) && (0.043..=0.045).contains(&obj_h);
                        let pinch_rad = if is_rubiks {
                            (base_pinch + 0.032).clamp(0.38, 0.855)
                        } else {
                            base_pinch
                        };
                        let narrow_thin_blade = thin && obj_w <= 0.038 && q6_0 >= 0.42;
                        let hold_rad = if narrow_thin_blade {
                            pinch_rad
                                .min(q6_0 + 0.055)
                                .max((q6_0 + 0.045).min(pinch_rad))
                                .clamp(-0.15, 0.855)
                        } else if thin {
                            // Heavy/wide thin tool (e.g. 0.09kg Green Hammer) or under-closed thin tool:
                            // settle cleanly onto full `pinch_rad` before curling upward.
                            pinch_rad.clamp(0.46, 0.855)
                        } else {
                            pinch_rad
                                .min(q6_0 + 0.165)
                                .max((q6_0 + 0.055).min(pinch_rad))
                                .clamp(-0.15, 0.855)
                        };
                        if q6_0 + 0.05 < hold_rad {
                            let _ = self.post_arena(
                                "/act/joint",
                                &json!({
                                    "values": { format!("{act}_j6_gripper"): hold_rad },
                                    "steps": 28,
                                    "settle_steps": 8,
                                }),
                                30,
                            );
                        }
                        let y_sign = if is_right { -1.0 } else { 1.0 };
                        // 1. Vertical +4.5cm IK lift cleanly off the floor ONLY if wrist still points down
                        if !already_curling {
                            if let Ok(fk) = self.post_arena("/kinematics/fk", &json!({}), 20) {
                                let gp = if is_right {
                                    &fk["right_grip_xyz_base"]
                                } else {
                                    &fk["left_grip_xyz_base"]
                                };
                                let gx = gp[0].as_f64().unwrap_or(0.338);
                                let gy = gp[1].as_f64().unwrap_or(y_sign * 0.206);
                                let gz = gp[2].as_f64().unwrap_or(0.02);
                                let target_xyz = [gx, gy, (gz + 0.045).max(0.045)];
                                let ik = self
                                    .post_arena(
                                        "/kinematics/ik",
                                        &json!({ "target_xyz": target_xyz, "mode": "nearby", "arm": act, "cube_width_m": obj_w }),
                                        20,
                                    )
                                    .or_else(|_| {
                                        self.post_arena(
                                            "/kinematics/ik",
                                            &json!({ "target_xyz": target_xyz, "mode": "down", "arm": act, "cube_width_m": obj_w }),
                                            20,
                                        )
                                    });
                                if let Ok(ik_val) = ik {
                                    if let Some(mut vals) = ik_val["values"].as_object().cloned() {
                                        vals.insert(format!("{act}_j6_gripper"), json!(hold_rad));
                                        let _ = self.post_arena(
                                            "/act/joint",
                                            &json!({
                                                "values": Value::Object(vals),
                                                "steps": if thin { 85 } else { 40 },
                                                "settle_steps": 8,
                                            }),
                                            45,
                                        );
                                    }
                                }
                            }
                        }
                        // For thin flat tools (Blue Wrench / Green Hammer, obj_h <= 26mm) grasped at
                        // arbitrary floor yaw, canonicalize j5_roll -> 0.0 ONLY while wrist still points
                        // straight down (`!already_curling`).
                        let j5_start = if !already_curling && thin && j5_0.abs() > 0.20 {
                            let _ = self.post_arena(
                                "/act/joint",
                                &json!({
                                    "values": {
                                        format!("{act}_j1_yaw"): -0.11,
                                        format!("{act}_j5_roll"): 0.0,
                                        format!("{act}_j6_gripper"): hold_rad,
                                    },
                                    "steps": 65,
                                    "settle_steps": 6,
                                }),
                                45,
                            );
                            0.0
                        } else {
                            let _ = self.post_arena(
                                "/act/joint",
                                &json!({
                                    "values": {
                                        format!("{act}_j1_yaw"): -0.11,
                                        format!("{act}_j6_gripper"): hold_rad,
                                    },
                                    "steps": if thin { 55 } else { 35 },
                                    "settle_steps": 6,
                                }),
                                45,
                            );
                            j5_0
                        };
                        let curl_stages: [(f64, f64); 4] = if thin {
                            [(1.10, 0.0), (0.60, 0.0), (0.05, 0.45), (-0.57, 1.0)]
                        } else {
                            [(0.80, 0.25), (0.30, 0.52), (-0.10, 0.78), (-0.57, 1.0)]
                        };
                        for (j4v, frac) in curl_stages {
                            // Strictly monotonic curl: never drive j4 back downward if ImageWAM already passed this angle.
                            if j4v >= j4_0 - 0.05 {
                                continue;
                            }
                            let target_j5 = j5_start + (1.35 - j5_start) * frac;
                            let j5v = if already_curling {
                                target_j5.max(j5_0).min(1.35)
                            } else {
                                target_j5
                            };
                            let _ = self.post_arena(
                                "/act/joint",
                                &json!({
                                    "values": {
                                        format!("{act}_j1_yaw"): -0.11,
                                        format!("{act}_j4_pitch"): j4v,
                                        format!("{act}_j5_roll"): j5v,
                                        format!("{act}_j6_gripper"): hold_rad,
                                    },
                                    "steps": if thin { 90 } else { 75 },
                                    "settle_steps": 5,
                                }),
                                45,
                            );
                        }
                        for (j2v, j3v, j4v, st) in [
                            (-1.89, 1.94, -0.57, if thin { 65usize } else { 50usize }),
                            (-2.35, 1.50, 0.30, if thin { 130usize } else { 100usize }),
                        ] {
                            let _ = self.post_arena(
                                "/act/joint",
                                &json!({
                                    "values": {
                                        format!("{act}_j1_yaw"): -0.11,
                                        format!("{act}_j2_pitch"): j2v,
                                        format!("{act}_j3_pitch"): j3v,
                                        format!("{act}_j4_pitch"): j4v,
                                        format!("{act}_j5_roll"): 1.35,
                                        format!("{act}_j6_gripper"): hold_rad,
                                    },
                                    "steps": st,
                                    "settle_steps": 8,
                                }),
                                45,
                            );
                        }
                        // Match `nano_dora_node::cradle_carry_lift_with_policy_arm` mid-lift grip lock:
                        // keep constant gentle `hold_rad` ONLY for narrow V-wedge `thin_tool` grasps
                        // (`q6_0 >= 0.42`), while re-locking wider parallel jaws (48mm Red Apple,
                        // Rubiks Cubes, and 48mm heavy steel Hammer head) up to `pinch_rad` so they
                        // never ooze out during 1m transit turns!
                        let q6_mid = self
                            .get_sense()
                            .ok()
                            .and_then(|s| s["encoders_by_name"][format!("{act}_j6_gripper")].as_f64())
                            .unwrap_or(hold_rad);
                        let carry_rad = if narrow_thin_blade {
                            hold_rad
                        } else if is_rubiks || (thin && obj_w > 0.038) {
                            // Lock 44mm Rubiks Cubes and 0.09kg Green Hammer firmly at `pinch_rad`
                            // before 1.7m transit & 180-deg turns so they never ooze out in transit.
                            pinch_rad.clamp(-0.15, 0.855)
                        } else {
                            pinch_rad
                                .min(q6_mid + 0.115)
                                .max((q6_mid + 0.040).min(pinch_rad))
                                .clamp(-0.15, 0.855)
                        };
                        // ZF-STEP3 (smooth mid-air cradle before CUP-G so cube never drops at z=0.38m!)
                        let _ = self.post_arena(
                            "/act/joint",
                            &json!({
                                "values": {
                                    format!("{act}_j1_yaw"): -0.03,
                                    format!("{act}_j2_pitch"): -2.48,
                                    format!("{act}_j3_pitch"): 1.18,
                                    format!("{act}_j4_pitch"): 0.50,
                                    format!("{act}_j5_roll"): 1.45,
                                    format!("{act}_j6_gripper"): carry_rad,
                                },
                                "steps": if thin { 115 } else { 95 },
                                "settle_steps": 8,
                            }),
                            45,
                        );
                        let mut final_vals = carry_posture_joints_keep_grip(is_right);
                        if let Some(m) = final_vals.as_object_mut() {
                            m.insert(format!("{act}_j6_gripper"), json!(carry_rad));
                        }
                        return self.post_arena(
                            "/act/joint",
                            &json!({
                                "values": final_vals,
                                "steps": 90,
                                "settle_steps": 12,
                            }),
                            45,
                        );
                    }
                }
                self.post_arena(
                    "/act/joint",
                    &json!({
                        "values": carry_posture_joints_keep_grip(is_right),
                        "steps": args["steps"].as_u64().unwrap_or(45),
                        "settle_steps": 6,
                    }),
                    45,
                )
            }
            "head_look" => {
                let mut vals = serde_json::Map::new();
                if let Some(p) = args["pan_rad"].as_f64() {
                    vals.insert("head_pan_joint".to_owned(), json!(p));
                }
                if let Some(t) = args["tilt_rad"].as_f64() {
                    vals.insert("head_tilt_joint".to_owned(), json!(t));
                }
                self.post_arena(
                    "/act/joint",
                    &json!({
                        "values": Value::Object(vals),
                        "steps": args["steps"].as_u64().unwrap_or(24),
                        "settle_steps": 4,
                    }),
                    30,
                )
            }
            "set_joints" => self.post_arena("/act/joint", &args, 45),
            "open_gripper" => {
                let is_right = args["arm"]
                    .as_str()
                    .is_some_and(|a| a.eq_ignore_ascii_case("right"));
                let key = if is_right {
                    "right_j6_gripper"
                } else {
                    "left_j6_gripper"
                };
                let val = args["val"].as_f64().unwrap_or(-0.295);
                self.post_arena(
                    "/act/joint",
                    &json!({ "values": { key: val }, "steps": 16, "settle_steps": 4 }),
                    30,
                )
            }
            "close_gripper" => {
                let is_right = args["arm"]
                    .as_str()
                    .is_some_and(|a| a.eq_ignore_ascii_case("right"));
                let key = if is_right {
                    "right_j6_gripper"
                } else {
                    "left_j6_gripper"
                };
                let val = args["val"].as_f64().unwrap_or(0.65);
                self.post_arena(
                    "/act/joint",
                    &json!({ "values": { key: val }, "steps": 20, "settle_steps": 6 }),
                    30,
                )
            }
            "step" => self.post_arena(
                "/act/step",
                &json!({ "steps": args["steps"].as_u64().unwrap_or(10) }),
                20,
            ),
            other => Err(format!("Unsupported System-2 manip op: {other}")),
        }
    }

    fn call_pose_tree(&mut self, _op: &str, _args: Value) -> Result<Value, String> {
        Err("pose_tree not used in direct HTTP System-2 client".to_owned())
    }
}

/// Canonical 12-stage sub-task prompts matching `build_wb17_p14_subtask_dataset.py` character-for-character.
pub fn canonical_subtask_prompt_for_sort(scenario_id: &str, rule: &L2SortRule) -> Option<&'static str> {
    let color = rule.color.to_ascii_lowercase();
    let rec = rule
        .receptacle
        .as_ref()
        .map(|r| r.name.to_ascii_lowercase())
        .unwrap_or_default();
    match scenario_id {
        "tidybot_bimanual_plastic_drawer_open_place_close" => match color.as_str() {
            "red" => Some("Pick up the red wooden cube from the floor and place or toss it into the opened plastic drawer."),
            "blue" => Some("Pick up the blue wooden cube from the floor and place or toss it into the opened plastic drawer."),
            _ => None,
        },
        "tidybot_02_toys_table_box" => match color.as_str() {
            "red" => Some("Pick up the red Rubik's cube from the floor and place it on the coffee table."),
            "blue" => Some("Pick up the blue Rubik's cube from the floor and place it on the coffee table."),
            "green" => Some("Pick up the green toy car from the floor and toss it into the plastic storage box."),
            "yellow" => Some("Pick up the yellow toy block from the floor and toss it into the plastic storage box."),
            _ => None,
        },
        "tidybot_03_three_shelves" => match color.as_str() {
            "red" => Some("Pick up the red apple from the floor and place it on the left shelf."),
            "yellow" => Some("Pick up the yellow wooden block from the floor and place it on the middle shelf."),
            "blue" => Some("Pick up the blue wrench from the floor and place it on the right shelf."),
            "green" => Some("Pick up the green hammer from the floor and place it on the right shelf."),
            _ if rec.contains("left") => Some("Pick up the red apple from the floor and place it on the left shelf."),
            _ => None,
        },
        _ => None,
    }
}

pub const SUBTASK_PROMPT_OPEN_DRAWER: &str =
    "Open the frosted plastic drawer: approach the cabinet, grip the cyan pull handle with the left arm, and pull the drawer tray open.";
pub const SUBTASK_PROMPT_CLOSE_DRAWER: &str =
    "Close the frosted plastic drawer: approach the cyan handle with the right arm and push the drawer tray flush closed.";

struct WamBurstState<'a> {
    wam: &'a mut ImageWamClient,
    cfg: &'a ImageWamRolloutConfig,
    panel: bool,
    served_checkpoint: &'a mut Option<String>,
    chunks_log: &'a mut Vec<ImageWamChunkLog>,
    total_actions_exec: &'a mut usize,
    global_cycle: &'a mut usize,
    backbone: &'a mut String,
    transport: &'a mut String,
}

/// Physical joint-space clearance envelope applied ONLY during `place_*` on elevated
/// receptacles (`surface_z >= 0.345m`) to keep tiny neural denoiser drift (`~0.04 rad`) from
/// grazing tabletop edges or narrow bookshelf side walls without altering the placement trajectory.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PlaceSafetyEnvelope {
    is_right: bool,
    /// Upper bound (least-negative angle) on active shoulder `j2_pitch` when elbow-down (`j2 < -1.5`).
    max_j2: f64,
    /// Optional upper bound on active wrist downward pitch `j4_pitch` while extended (`j3 > 1.25`).
    max_j4_extended: Option<f64>,
    /// Optional lateral `[min_j1, max_j1]` corridor while extended (`j3 > 1.05`) inside narrow shelves.
    extended_j1_bounds: Option<(f64, f64)>,
}

impl PlaceSafetyEnvelope {
    fn for_receptacle(rec: &L2ReceptacleSpec, is_drawer: bool, is_right: bool) -> Option<Self> {
        if is_drawer || rec.height_m < 0.345 {
            return None;
        }
        let rec_lc = rec.name.to_ascii_lowercase();
        let is_narrow_shelf =
            rec_lc.contains("shelf") && rec.size_xy[0].max(rec.size_xy[1]) <= 0.58;
        if rec.height_m >= 0.395 {
            // High tables (e.g. 0.44m Coffee Table): matches `nano_dora_node` j2=-2.60 / j4=0.42
            // clearance envelope so 0.05 rad neural drift never dips open fingers onto the tabletop.
            Some(Self {
                is_right,
                max_j2: -2.60,
                max_j4_extended: Some(0.46),
                extended_j1_bounds: None,
            })
        } else {
            // Mid-height shelves (e.g. 0.355m Bookshelves): matches `nano_dora_node` j2=-2.52
            // and straight-in j1=-0.20 corridor so fingers stay clear of shelf board & side walls.
            Some(Self {
                is_right,
                max_j2: -2.52,
                max_j4_extended: None,
                extended_j1_bounds: if is_narrow_shelf {
                    Some((-0.24, -0.14))
                } else {
                    None
                },
            })
        }
    }

    fn apply_to_action(&self, act: &mut [f64; 17]) {
        let base = if self.is_right { 6 } else { 0 };
        let j2 = act[base + 1];
        if j2 >= -1.5 {
            return;
        }
        if j2 > self.max_j2 {
            act[base + 1] = self.max_j2;
        }
        let j3 = act[base + 2];
        if let Some(max_j4) = self.max_j4_extended {
            if j3 > 1.25 && act[base + 3] > max_j4 {
                act[base + 3] = max_j4;
            }
        }
        if let Some((j1_lo, j1_hi)) = self.extended_j1_bounds {
            if j3 > 1.05 {
                act[base] = act[base].clamp(j1_lo, j1_hi);
            }
        }
    }
}

/// Pure-proprioception 6-chunk monotonic dead-stall detector (LIBERO-Plus v2 verified):
/// returns `Some((net_rad, max_rad))` ONLY when all 12 arm joints stay frozen inside a
/// `< 0.045 rad` ball with `< 0.030 rad` net displacement across 6 consecutive chunks.
fn detect_arm_dead_stall(hist: &[[f64; 12]]) -> Option<(f64, f64)> {
    if hist.len() < 7 {
        return None;
    }
    let w = &hist[hist.len() - 7..];
    let first = &w[0];
    let last = &w[6];
    let mut net_max = 0.0_f64;
    for j in 0..12 {
        net_max = net_max.max((last[j] - first[j]).abs());
    }
    let mut rad_max = 0.0_f64;
    for pt in &w[1..] {
        for j in 0..12 {
            rad_max = rad_max.max((pt[j] - first[j]).abs());
        }
    }
    if net_max < 0.030 && rad_max < 0.045 {
        Some((net_max, rad_max))
    } else {
        None
    }
}

/// Executes a bounded closed-loop burst of neural `ImageWAM` (`native17_p14`) whole-body chunks
/// while System 2 periodically verifies stage completion via pure onboard perception (`check_done`).
#[allow(clippy::too_many_arguments)]
fn run_wam_burst<F>(
    st: &mut WamBurstState<'_>,
    l2: &mut ArenaHttpL2Client,
    stage_label: &str,
    prompt: &str,
    max_cycles: usize,
    check_every: usize,
    place_envelope: Option<PlaceSafetyEnvelope>,
    mut check_done: F,
) -> Result<bool, String>
where
    F: FnMut(&mut ArenaHttpL2Client, &[f64]) -> bool,
{
    let sense0 = l2.get_sense()?;
    let mut proprio = read_native14_proprio_from_sense(&sense0, &[0.0; 14]).to_vec();
    let best_of_k = st.cfg.best_of_k.max(1);
    let exec_n = st.cfg.exec_horizon.clamp(1, 16);
    let mut proprio_hist: Vec<[f64; 12]> = Vec::with_capacity(max_cycles + 1);
    let mut p0_12 = [0.0_f64; 12];
    for j in 0..12.min(proprio.len()) {
        p0_12[j] = proprio[j];
    }
    proprio_hist.push(p0_12);
    let mut stall_seed_bump: u64 = 0;
    let mut stall_escapes: usize = 0;
    let mut last_escape_cyc: usize = 0;

    for local_cyc in 0..max_cycles {
        let head_png = http_bytes(&st.cfg.arena_url, "/camera/head.png").map_err(|e| e.to_string())?;
        let left_wrist_png = http_bytes(&st.cfg.arena_url, "/camera/left_wrist.png").map_err(|e| e.to_string())?;
        let right_wrist_png = http_bytes(&st.cfg.arena_url, "/camera/right_wrist.png").map_err(|e| e.to_string())?;

        let mut best_pred = None;
        let mut best_cost = f64::INFINITY;
        let chunk_start = Instant::now();
        let mut candidate_infer_ms = Vec::new();
        let mut candidate_roundtrip_ms = Vec::new();
        for k_idx in 0..best_of_k {
            let cand = st.wam.predict_action(&PredictActionRequest {
                model: st.cfg.model.clone(),
                checkpoint_sha256: st.served_checkpoint.clone(),
                prompt: prompt.to_owned(),
                proprio: proprio.clone(),
                head_png: head_png.clone(),
                left_wrist_png: left_wrist_png.clone(),
                right_wrist_png: right_wrist_png.clone(),
                steps: st.cfg.flow_steps,
                seed: st
                    .cfg
                    .seed
                    .wrapping_add((*st.global_cycle as u64) * 97 + (k_idx as u64) * 1009 + stall_seed_bump),
            })?;
            if st.panel && cand.actions.len() != 16 {
                return Err("Evaluation requires a full 16-action prediction".into());
            }
            if !cand.infer_ms.is_finite() || cand.infer_ms < 0.0 {
                return Err("Invalid inference timing".into());
            }
            if st.served_checkpoint.is_none() && *st.global_cycle == 0 && k_idx == 0 {
                *st.served_checkpoint = cand.checkpoint_sha256.clone();
            } else if cand.checkpoint_sha256 != *st.served_checkpoint {
                return Err("Policy checkpoint changed during rollout".into());
            }
            candidate_infer_ms.push(cand.infer_ms);
            candidate_roundtrip_ms.push(cand.roundtrip_ms);
            let cost = if best_of_k > 1 {
                score_native_chunk_safety(&proprio, &cand.actions)
            } else {
                0.0
            };
            if best_pred.is_none() || cost < best_cost {
                best_cost = cost;
                best_pred = Some(cand);
            }
        }
        let pred = best_pred.ok_or("No ImageWAM prediction returned")?;
        let sum_infer_ms: f64 = candidate_infer_ms.iter().sum();
        let sum_rt_ms: f64 = candidate_roundtrip_ms.iter().sum();
        let wall_chunk_ms = chunk_start.elapsed().as_secs_f64() * 1000.0;
        let chunk_ms = wall_chunk_ms.max(sum_infer_ms).max(sum_rt_ms);
        if st.backbone.is_empty() {
            *st.backbone = pred.backbone.clone();
        }
        *st.transport = pred.transport.clone();

        let horizon = exec_n.min(pred.actions.len());
        let mut last_cmd = RetargetedNanoCmd {
            left_xyz: [0.0; 3],
            right_xyz: [0.0; 3],
            left_grip: 0.0,
            right_grip: 0.0,
            left_roll: 0.0,
            right_roll: 0.0,
        };
        let mut last_exec_act = vec![0.0; 17];
        let mut last_base_vel = [0.0; 3];

        let is_drawer_stage = stage_label == "open_drawer" || stage_label == "close_drawer";
        let speed_gain = if is_drawer_stage {
            if st.cfg.base_vel_gain.is_finite() && st.cfg.base_vel_gain > 0.0 {
                st.cfg.base_vel_gain
            } else {
                1.0
            }
        } else if stage_label.starts_with("place_") {
            // System 2 already docked the base to ±1 cm in front of the receptacle;
            // lock linear base travel during place_* so drawer-calibrated base_vel_gain (1.48x)
            // never induces back-off drift or forward/backward oscillation at tables/shelves.
            0.0
        } else {
            1.0
        };
        // Keep turn gain fixed at 1.0x (ablation proved inflating turn_rad_s causes yaw overshoot;
        // scaling ONLY linear speed_m_s during drawer pull/push compensates rigid-wheel slip!).
        let turn_gain = if stage_label.starts_with("place_") { 0.0 } else { 1.0 };

        for step_idx in 0..horizon {
            let mut clamped = clamp_native17_action(&pred.actions[step_idx]);
            if let Some(env) = place_envelope {
                env.apply_to_action(&mut clamped);
            }
            let mut joint_map = serde_json::Map::new();
            for (j, name) in CANONICAL_BIMANUAL_JOINTS.iter().enumerate() {
                joint_map.insert((*name).to_owned(), json!(clamped[j]));
            }
            let speed_cmd = (clamped[14] * speed_gain)
                .clamp(NATIVE17_BASE_VEL_LIMITS[0].0, NATIVE17_BASE_VEL_LIMITS[0].1);
            let strafe_cmd = if st.cfg.zero_strafe {
                0.0
            } else {
                (clamped[15] * speed_gain)
                    .clamp(NATIVE17_BASE_VEL_LIMITS[1].0, NATIVE17_BASE_VEL_LIMITS[1].1)
            };
            let turn_cmd = (clamped[16] * turn_gain)
                .clamp(NATIVE17_BASE_VEL_LIMITS[2].0, NATIVE17_BASE_VEL_LIMITS[2].1);
            last_cmd = RetargetedNanoCmd {
                left_xyz: [clamped[0], clamped[1], clamped[2]],
                right_xyz: [clamped[6], clamped[7], clamped[8]],
                left_grip: clamped[5],
                right_grip: clamped[11],
                left_roll: clamped[4],
                right_roll: clamped[10],
            };
            last_exec_act = clamped.to_vec();
            last_base_vel = [speed_cmd, strafe_cmd, turn_cmd];

            let wb_req = json!({
                "values": Value::Object(joint_map),
                "speed_m_s": speed_cmd,
                "strafe_m_s": strafe_cmd,
                "turn_rad_s": turn_cmd,
                "steps": st.cfg.sim_steps_per_action,
            });
            l2.last_tick = command_tick(&st.cfg.arena_url, "/act/whole_body", &wb_req, l2.last_tick)?;
            *st.total_actions_exec += 1;
        }

        if let Ok(s) = l2.get_sense() {
            proprio = read_native14_proprio_from_sense(&s, &last_exec_act).to_vec();
        } else {
            proprio = last_exec_act[..14].to_vec();
        }

        if local_cyc == 0 || (local_cyc + 1) % 5 == 0 || local_cyc + 1 == max_cycles {
            println!(
                "  [sys2:{stage_label} {:02}/{max_cycles}] infer={:.1}ms L=({:.2},{:.2},{:.2}) Lg={:.2} R=({:.2},{:.2},{:.2}) Rg={:.2} base=({:+.3},{:+.3},{:+.3})",
                local_cyc + 1,
                pred.infer_ms,
                last_cmd.left_xyz[0],
                last_cmd.left_xyz[1],
                last_cmd.left_xyz[2],
                last_cmd.left_grip,
                last_cmd.right_xyz[0],
                last_cmd.right_xyz[1],
                last_cmd.right_xyz[2],
                last_cmd.right_grip,
                last_base_vel[0],
                last_base_vel[1],
                last_base_vel[2],
            );
        }

        let first_act14 = clamp_native14_action(&pred.actions[0]);
        let last_act14 = clamp_native14_action(&last_exec_act);
        st.chunks_log.push(ImageWamChunkLog {
            cycle: *st.global_cycle,
            model: pred.model,
            checkpoint_sha256: pred.checkpoint_sha256,
            prompt: prompt.to_owned(),
            candidate_infer_ms,
            candidate_roundtrip_ms,
            transport: pred.transport,
            oasp_task_id: pred.oasp_task_id,
            infer_ms: chunk_ms,
            roundtrip_ms: sum_rt_ms,
            first_action_aloha: first_act14,
            last_exec_aloha: last_act14,
            target_left_xyz: last_cmd.left_xyz,
            target_right_xyz: last_cmd.right_xyz,
            target_left_grip: last_cmd.left_grip,
            target_right_grip: last_cmd.right_grip,
            last_base_vel: Some(last_base_vel),
            ik_errors: BTreeMap::new(),
            best_of_k_candidates: best_of_k,
            selected_safety_cost: if best_of_k > 1 { Some(best_cost) } else { None },
        });
        *st.global_cycle += 1;

        if check_every > 0 && (local_cyc + 1) % check_every == 0 && check_done(l2, &proprio) {
            println!("  [sys2:{stage_label}] EARLY EXIT: onboard RGB/encoder verified stage complete at cycle {}!", local_cyc + 1);
            return Ok(true);
        }

        // Layer-1 Monotonic 6-Chunk Dead-Stall Escape (LIBERO-Plus v2 verified):
        // Never interrupts active motion; triggers ONLY after >= 14 cycles if all 12 arm joints
        // remain frozen (< 0.030 rad net, < 0.045 rad ball) for 6 consecutive chunks.
        let mut p_now12 = [0.0_f64; 12];
        for j in 0..12.min(proprio.len()) {
            p_now12[j] = proprio[j];
        }
        proprio_hist.push(p_now12);
        let is_place_stage = stage_label.starts_with("place_");
        let is_pick_stage = stage_label.starts_with("pick_");
        if (is_place_stage || is_pick_stage)
            && local_cyc >= 13
            && local_cyc + 6 < max_cycles
            && stall_escapes < 2
            && (stall_escapes == 0 || local_cyc >= last_escape_cyc + 10)
        {
            if let Some((net_rad, max_rad)) = detect_arm_dead_stall(&proprio_hist) {
                stall_escapes += 1;
                last_escape_cyc = local_cyc;
                stall_seed_bump = stall_seed_bump.wrapping_add(31337);
                let use_right = if let Some(env) = place_envelope {
                    env.is_right
                } else {
                    proprio[7] < -1.0 && proprio[1] >= -1.0
                };
                let base = if use_right { 6 } else { 0 };
                let mut escape_act = [0.0_f64; 17];
                for j in 0..14.min(proprio.len()) {
                    escape_act[j] = proprio[j];
                }
                if is_place_stage {
                    // Gently nudge elbow forward inside PlaceSafetyEnvelope while keeping firm grip
                    escape_act[base + 2] = (escape_act[base + 2] + 0.08).clamp(0.65, 1.45);
                    escape_act[base + 3] = (escape_act[base + 3] + 0.05).clamp(-1.50, 0.95);
                } else {
                    // Retract-and-retry lift with open gripper to escape floor/grasp local minimum
                    escape_act[base + 1] = (escape_act[base + 1] - 0.08).clamp(-2.75, -1.20);
                    escape_act[base + 2] = (escape_act[base + 2] - 0.06).clamp(0.40, 1.50);
                    escape_act[base + 5] = -0.295;
                }
                escape_act = clamp_native17_action(&escape_act);
                if let Some(env) = place_envelope {
                    env.apply_to_action(&mut escape_act);
                }
                let mut jmap = serde_json::Map::new();
                for (j, name) in CANONICAL_BIMANUAL_JOINTS.iter().enumerate() {
                    jmap.insert((*name).to_owned(), json!(escape_act[j]));
                }
                println!(
                    "  [layer1:dead_stall_escape {stage_label} cyc={}] escape #{stall_escapes} (net={net_rad:.3}rad, rad={max_rad:.3}rad, right={use_right}) -> seed_bump={stall_seed_bump}",
                    local_cyc + 1
                );
                let _ = l2.call_manip(
                    "set_joints",
                    json!({ "values": Value::Object(jmap), "steps": 18, "settle_steps": 4 }),
                );
                if let Ok(s) = l2.get_sense() {
                    proprio = read_native14_proprio_from_sense(&s, &escape_act).to_vec();
                }
                proprio_hist.clear();
            }
        }
    }

    Ok(check_done(l2, &proprio))
}

/// Runs a full System-2 Outer-Loop (Dora L2 Onboard-RGB Nav & Stage Planner)
/// × System-1 Inner-Loop (ImageWAM `native17_p14`) episode with full 3D Evidence Replay.
pub fn run_system2_imagewam_episode(
    cfg: &ImageWamRolloutConfig,
) -> Result<ImageWamRolloutSummary, String> {
    let sc_text = fs::read_to_string(&cfg.scenario_path)
        .map_err(|e| format!("Read scenario {}: {e}", cfg.scenario_path.display()))?;
    let sc_doc: Value = serde_json::from_str(&sc_text)
        .map_err(|e| format!("Parse scenario {}: {e}", cfg.scenario_path.display()))?;
    run_system2_episode(cfg, &sc_doc, false)
}

/// Runs a full System-2 × System-1 episode from an in-memory locked scenario (for ADR 0004 panel runs).
pub fn run_system2_episode(
    cfg: &ImageWamRolloutConfig,
    sc_doc: &Value,
    panel: bool,
) -> Result<ImageWamRolloutSummary, String> {
    let t_ep = Instant::now();
    let scenario_id = sc_doc["id"].as_str().unwrap_or("scenario").to_owned();
    let scenario_title = sc_doc["title"].as_str().unwrap_or(&scenario_id).to_owned();

    // Compile pure-Rust declarative L2 Plan from scenario JSON
    let plan = compile_scenario_to_l2_plan(sc_doc, L2PerceptionMode::default(), L2ExecutionTarget::Sim)?;

    // Reset simulator (exact nano_sim_server schema matching imagewam_client.rs)
    let reset_payload = if let Some(custom) = &cfg.custom_reset_payload {
        let mut cloned = custom.clone();
        if let Some(obj) = cloned.as_object_mut() {
            if !obj.contains_key("judge_checks") {
                if let Some(jc) = sc_doc
                    .get("judge_checks")
                    .or_else(|| sc_doc.get("judge_predicates"))
                {
                    obj.insert("judge_checks".to_owned(), jc.clone());
                }
            }
            obj.insert(
                "run_source".to_owned(),
                json!(format!("System2+ImageWAM ({})", cfg.model)),
            );
        }
        cloned
    } else {
        let mut reset_obj = serde_json::Map::new();
        reset_obj.insert(
            "scene_path".to_owned(),
            json!(cfg.scenario_path.to_string_lossy()),
        );
        if let Some(scene) = sc_doc.get("scene").filter(|v| v.is_object()) {
            reset_obj.insert("scene".to_owned(), scene.clone());
        }
        if let Some(dyn_objs) = sc_doc.get("dynamic_objects") {
            reset_obj.insert("dynamic_objects".to_owned(), dyn_objs.clone());
        }
        if let Some(rstart) = sc_doc.get("robot_start") {
            reset_obj.insert("robot_start".to_owned(), rstart.clone());
        }
        if let Some(jc) = sc_doc
            .get("judge_checks")
            .or_else(|| sc_doc.get("judge_predicates"))
        {
            reset_obj.insert("judge_checks".to_owned(), jc.clone());
        }
        reset_obj.insert("scenario_id".to_owned(), json!(scenario_id));
        reset_obj.insert(
            "scenario_title".to_owned(),
            json!(format!("{scenario_title} · System2+ImageWAM ({})", cfg.model)),
        );
        reset_obj.insert("task_summary".to_owned(), json!(cfg.prompt));
        reset_obj.insert(
            "run_source".to_owned(),
            json!(format!("System2+ImageWAM ({})", cfg.model)),
        );
        Value::Object(reset_obj)
    };
    let reset = arena_post(&cfg.arena_url, "/reset", &reset_payload, 60)?;
    let init_tick = reset["tick"].as_u64().unwrap_or(0);
    let mut l2 = ArenaHttpL2Client::new(&cfg.arena_url, init_tick);

    // Start native 3D Evidence Replay recording
    let destination = if let Some(pub_root) = &cfg.publish_dir {
        let ts_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let slug = cfg
            .model
            .to_ascii_lowercase()
            .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
        let sc_slug = scenario_id.replace(|c: char| !c.is_ascii_alphanumeric(), "-");
        let dir = pub_root.join(format!("{ts_ns}-Nano-sys2wam-{slug}-{sc_slug}-run"));
        fs::create_dir_all(pub_root).map_err(|e| e.to_string())?;
        Some(dir)
    } else {
        None
    };
    let stage = cfg
        .publish_dir
        .as_ref()
        .map(|root| {
            tempfile::Builder::new()
                .prefix(".sys2wam-")
                .tempdir_in(root)
        })
        .transpose()
        .map_err(|e| e.to_string())?;
    let run_dir = stage.as_ref().map(|s| s.path());
    let recorder = if let Some(dir) = run_dir {
        fs::create_dir(dir.join("keyframes")).map_err(|e| e.to_string())?;
        Some(RolloutRecorder::start(&cfg.arena_url, dir, false)?)
    } else {
        None
    };

    let mut wam = ImageWamClient::connect(&cfg.imagewam_endpoint, cfg.bearer_token.clone())?;
    let mut pat_brain: Option<PatBrainClient> = cfg.system2_vlm_endpoint.as_deref().map(|ep| {
        let m = cfg
            .system2_vlm_model
            .as_deref()
            .unwrap_or("PAT-orchestrator");
        let client = PatBrainClient::new(ep, m, cfg.bearer_token.clone());
        println!(
            "[pat] System-2 VLM Brain enabled: model={} transport={} endpoint={}",
            client.model(),
            client.transport_name(),
            client.endpoint_summary()
        );
        client
    });

    // If PAT-orchestrator (27B VLM) is active, perform initial visual task decomposition on the
    // starting onboard head-camera frame (zero /debug/* access; logged into pat_trace.json).
    if let Some(pat) = pat_brain.as_mut() {
        if let Ok(init_head) = http_bytes(&cfg.arena_url, "/camera/head.png") {
            match pat.decompose_task(&init_head, &cfg.prompt) {
                Ok(subs) => println!(
                    "[pat:decompose] {} subgoals ({:.0}ms): {:?}",
                    subs.len(),
                    pat.calls.last().map(|c| c.latency_ms).unwrap_or(0.0),
                    subs
                ),
                Err(e) => eprintln!("[pat:decompose] non-fatal warning: {e}"),
            }
        }
    }

    let mut served_checkpoint = cfg.checkpoint_sha256.clone();
    let mut chunks_log: Vec<ImageWamChunkLog> = Vec::new();
    let mut total_actions_exec: usize = 0;
    let mut global_cycle: usize = 0;
    let mut backbone = String::new();
    let mut transport = String::from("http");

    let mut burst_state = WamBurstState {
        wam: &mut wam,
        cfg,
        panel,
        served_checkpoint: &mut served_checkpoint,
        chunks_log: &mut chunks_log,
        total_actions_exec: &mut total_actions_exec,
        global_cycle: &mut global_cycle,
        backbone: &mut backbone,
        transport: &mut transport,
    };

    // Track opened drawer geometry strictly via onboard RGB handle detection
    let mut opened_drawer_map: BTreeMap<String, ([f64; 2], [f64; 2], f64)> = BTreeMap::new();

    // =========================================================================
    // Stage 1: OpenDrawer rules (System-2 PAT+RGB align -> System-1 ImageWAM pull)
    // =========================================================================
    for dr in &plan.open_drawer_rules {
        let arm_str = if matches!(dr.arm, L2Arm::Right) { "right" } else { "left" };
        let is_right = arm_str == "right";
        println!(
            "[sys2] Stage OpenDrawer '{}' (arm={}, color={}, hint=[{:.2},{:.2}])",
            dr.drawer_name, arm_str, dr.handle_color, dr.handle_hint_xy[0], dr.handle_hint_xy[1]
        );
        let max_open_rounds = if pat_brain.is_some() { 2 } else { 1 };
        let mut w_init_saved: Option<[f64; 2]> = None;
        let mut latest_handle = dr.handle_hint_xy;
        let mut pulled_m = 0.0f64;

        for open_round in 0..max_open_rounds {
            let align_hint = if open_round == 0 {
                dr.handle_hint_xy
            } else {
                latest_handle
            };
            match system2_align_drawer_open_for_arm(
                &mut l2,
                &plan.obstacles,
                &dr.handle_color,
                align_hint,
                dr.handle_z_m,
                dr.approach_yaw_deg,
                arm_str,
            ) {
                Ok((w_init, _w_aligned)) => {
                    let w_origin = *w_init_saved.get_or_insert(w_init);
                    let before_open_png = if pat_brain.is_some() {
                        http_bytes(&cfg.arena_url, "/camera/head.png").ok()
                    } else {
                        None
                    };
                    let (s, cs) = dr.approach_yaw_deg.to_radians().sin_cos();
                    let fwd = [cs, s];
                    let prompt = if cfg.use_stage_prompts {
                        SUBTASK_PROMPT_OPEN_DRAWER
                    } else {
                        cfg.prompt.as_str()
                    };
                    let (x0, y0, _) = l2.get_odom().unwrap_or((0.0, 0.0, 0.0));
                    // Keep pull cleanly inside the goldilocks `0.21..0.26m` drawer opening band
                    // (avoiding both `<0.18m` under-pulls and `>0.35m` over-pulls).
                    let rem_pull = (dr.pull_distance_m - pulled_m).max(0.08);
                    let target_base_pull = (rem_pull + 0.032).clamp(0.14, 0.270);
                    let _ = run_wam_burst(
                        &mut burst_state,
                        &mut l2,
                        "open_drawer",
                        prompt,
                        cfg.replan_cycles.clamp(55, 80),
                        2,
                        None,
                        |client, _p14| {
                            if let Ok((x, y, _)) = client.get_odom() {
                                let base_pull = -((x - x0) * fwd[0] + (y - y0) * fwd[1]);
                                return base_pull >= target_base_pull;
                            }
                            false
                        },
                    );
                    let _ = l2.call_manip("open_gripper", json!({ "val": -0.28, "arm": arm_str }));
                    let _ = l2.call_manip("observe_posture", json!({ "steps": 50, "arm": arm_str }));
                    let _ = l2.call_nav("drive_distance", json!({ "distance_m": -0.18, "speed_m_s": 0.12 }));
                    let _ = l2.call_manip("head_look", json!({ "pan_rad": 0.0, "tilt_rad": 0.36, "steps": 20 }));
                    if let Ok((_, w_after, _)) = system2_scan_elevated_color_for_arm(
                        &mut l2,
                        &dr.handle_color,
                        dr.handle_z_m,
                        None,
                        is_right,
                    ) {
                        let pulled = -((w_after[0] - w_origin[0]) * fwd[0]
                            + (w_after[1] - w_origin[1]) * fwd[1]);
                        if pulled > pulled_m {
                            pulled_m = pulled;
                            latest_handle = w_after;
                        }
                    }
                    let mut pat_says_done = true;
                    if let (Some(pat), Some(before_png)) = (pat_brain.as_mut(), before_open_png.as_ref()) {
                        if let Ok(now_png) = http_bytes(&cfg.arena_url, "/camera/head.png") {
                            match pat.verify_step_done_before_now(
                                &format!("open_drawer_r{}", open_round + 1),
                                before_png,
                                &now_png,
                                "Open the frosted plastic drawer by pulling the cyan handle.",
                            ) {
                                Ok(done) => {
                                    pat_says_done = done;
                                    println!(
                                        "[pat:open_drawer r{}] done={} ({:.0}ms, rgb_pulled={:.3}m)",
                                        open_round + 1,
                                        done,
                                        pat.calls.last().map(|c| c.latency_ms).unwrap_or(0.0),
                                        pulled_m
                                    );
                                }
                                Err(e) => eprintln!("[pat:open_drawer] warning: {e}"),
                            }
                        }
                    }
                    println!(
                        "[sys2] OpenDrawer '{}' round {} done: onboard RGB pulled={:.3}m (handle [{:.2},{:.2}] -> [{:.2},{:.2}])",
                        dr.drawer_name, open_round + 1, pulled_m, w_origin[0], w_origin[1], latest_handle[0], latest_handle[1]
                    );
                    opened_drawer_map.insert(dr.drawer_name.clone(), (w_origin, latest_handle, pulled_m));
                    if pulled_m >= 0.185 || (pat_says_done && pulled_m >= 0.155) {
                        break;
                    }
                    if open_round + 1 < max_open_rounds {
                        println!("[pat] Drawer only pulled {:.3}m -> triggering recovery pull!", pulled_m);
                        let _ = l2.call_manip("nav_posture", json!({ "steps": 45 }));
                    }
                }
                Err(e) => {
                    eprintln!("[sys2] OpenDrawer '{}' round {} alignment failed: {e}", dr.drawer_name, open_round + 1);
                }
            }
        }
        let _ = l2.call_manip("nav_posture", json!({ "steps": 45 }));
    }

    // =========================================================================
    // Stage 2: SortObject rules (PAT Brain Verify/Recover × ImageWAM Pick/Place)
    // =========================================================================
    for (idx, rule) in plan.rules.iter().enumerate() {
        let arm_str = if matches!(rule.arm, L2Arm::Right) { "right" } else { "left" };
        let is_right = arm_str == "right";
        let wrist_cam_path = if is_right {
            "/camera/right_wrist.png"
        } else {
            "/camera/left_wrist.png"
        };
        let stage_prompt = if cfg.use_stage_prompts {
            canonical_subtask_prompt_for_sort(&scenario_id, rule).unwrap_or(cfg.prompt.as_str())
        } else {
            cfg.prompt.as_str()
        };
        let obj_label = rule.vlm_label.as_deref().unwrap_or(rule.color.as_str());
        let rec_name = rule
            .receptacle
            .as_ref()
            .map(|r| r.name.as_str())
            .unwrap_or("none");
        let max_sort_rounds: usize = if pat_brain.is_some() { 2 } else { 1 };
        let mut active_hint_xy = rule.search_hint_xy;

        for sort_round in 0..max_sort_rounds {
            println!(
                "[sys2] Stage Sort {}/{} (round {}/{}) '{}' (color={}, arm={}) -> '{}'",
                idx + 1,
                plan.rules.len(),
                sort_round + 1,
                max_sort_rounds,
                obj_label,
                rule.color,
                arm_str,
                rec_name
            );

            let mut held = false;
            for attempt in 0..2 {
                match system2_align_floor_object_for_arm(
                    &mut l2,
                    &plan.obstacles,
                    &rule.color,
                    active_hint_xy,
                    rule.obj_height_m,
                    arm_str,
                ) {
                    Ok(_w_obj) => {
                        let pick_cycles = if rule.obj_height_m <= 0.026 {
                            if attempt == 0 { 42 } else { 36 }
                        } else if attempt == 0 {
                            32
                        } else {
                            26
                        };
                        let label = format!("pick_{}", rule.color);
                        let target_pinch = grip_pinch_rad_for(rule.obj_width_m, rule.obj_height_m);
                        let min_grip_exit = if rule.obj_height_m <= 0.026 {
                            (target_pinch - 0.14).max(0.46)
                        } else {
                            (target_pinch - 0.09).max(0.34)
                        };
                        let mut hold_streak = 0usize;
                        let ok = run_wam_burst(
                            &mut burst_state,
                            &mut l2,
                            &label,
                            stage_prompt,
                            pick_cycles,
                            1,
                            None,
                            |client, p14| {
                                let grip_idx = if is_right { 11 } else { 5 };
                                let j2_idx = if is_right { 7 } else { 1 };
                                if p14[grip_idx] >= min_grip_exit && p14[j2_idx] < -1.5 {
                                    if confirm_held_for_arm(client, &rule.color, rule.obj_height_m, is_right)
                                        .unwrap_or(false)
                                    {
                                        hold_streak += 1;
                                        return hold_streak >= 2;
                                    }
                                }
                                hold_streak = 0;
                                false
                            },
                        )
                        .unwrap_or(false);
                        if ok
                            || confirm_held_for_arm(&mut l2, &rule.color, rule.obj_height_m, is_right)
                                .unwrap_or(false)
                        {
                            held = true;
                            break;
                        }
                        let _ = l2.call_manip("open_gripper", json!({ "val": -0.295, "arm": arm_str }));
                        let _ = l2.call_manip("nav_posture", json!({ "steps": 45 }));
                    }
                    Err(e) => {
                        eprintln!("[sys2] Align floor '{}' attempt {} failed: {e}", obj_label, attempt + 1);
                    }
                }
            }

            if !held {
                println!(
                    "[sys2] Object '{}' not held after ImageWAM pick attempts (round {}/{})",
                    obj_label,
                    sort_round + 1,
                    max_sort_rounds
                );
                let _ = l2.call_manip("nav_posture", json!({ "steps": 45 }));
                break;
            }

            // Secure safe carry height (compliant monotonic curl lift)
            let _ = l2.call_manip(
                "carry_posture",
                json!({ "arm": arm_str, "obj_width_m": rule.obj_width_m, "obj_height_m": rule.obj_height_m, "steps": 45 }),
            );
            // Re-confirm still held in carry posture via onboard RGB + PAT Brain before driving!
            let held_after_lift_rgb =
                confirm_held_for_arm(&mut l2, &rule.color, rule.obj_height_m, is_right).unwrap_or(false);
            let mut held_after_lift = held_after_lift_rgb;
            if let Some(pat) = pat_brain.as_mut() {
                if !held_after_lift_rgb {
                    if let (Ok(w_png), Ok(h_png)) = (
                        http_bytes(&cfg.arena_url, wrist_cam_path),
                        http_bytes(&cfg.arena_url, "/camera/head.png"),
                    ) {
                        if let Ok(pat_held) = pat.verify_object_held(
                            &format!("lift_{}_r{}", rule.color, sort_round + 1),
                            &w_png,
                            &h_png,
                            obj_label,
                            &rule.color,
                        ) {
                            println!(
                                "[pat:verify_held lift '{}' r{}] rgb=false pat={} ({:.0}ms)",
                                obj_label,
                                sort_round + 1,
                                pat_held,
                                pat.calls.last().map(|c| c.latency_ms).unwrap_or(0.0)
                            );
                            held_after_lift = pat_held;
                        }
                    }
                }
            }
            if !held_after_lift {
                println!(
                    "[sys2] Object '{}' slipped during carry lift (round {}/{})",
                    obj_label,
                    sort_round + 1,
                    max_sort_rounds
                );
                let _ = l2.call_manip("open_gripper", json!({ "val": -0.295, "arm": arm_str }));
                let _ = l2.call_manip("nav_posture", json!({ "steps": 45 }));
                if sort_round + 1 < max_sort_rounds {
                    let _ = l2.call_nav("drive_distance", json!({ "distance_m": -0.16, "speed_m_s": 0.12 }));
                    if let Ok((_, w_drop, _)) =
                        scan_for_color(&mut l2, &rule.color, rule.obj_height_m, None)
                    {
                        let mut recovery_obs = plan.obstacles.clone();
                        for (dname, (w_orig, w_open, _)) in &opened_drawer_map {
                            recovery_obs.push(L2Obstacle {
                                name: format!("{dname}_open_tray"),
                                center: [0.5 * (w_orig[0] + w_open[0]), 0.5 * (w_orig[1] + w_open[1])],
                                half: [0.28, 0.26],
                                yaw_deg: 0.0,
                            });
                        }
                        if !point_inside_any_obstacle(w_drop, &recovery_obs, 0.28) {
                            active_hint_xy = w_drop;
                            println!(
                                "[pat] Located dropped '{}' in clear open floor at [{:.2},{:.2}] -> retrying!",
                                obj_label, w_drop[0], w_drop[1]
                            );
                        } else {
                            println!(
                                "[pat] Dropped '{}' at [{:.2},{:.2}] is inside furniture safety zone (0.28m) -> skipping unsafe retry!",
                                obj_label, w_drop[0], w_drop[1]
                            );
                            break;
                        }
                    }
                    continue;
                }
                break;
            }

            let Some(mut rec): Option<L2ReceptacleSpec> = rule.receptacle.clone() else {
                let _ = l2.call_manip("nav_posture", json!({ "steps": 45 }));
                break;
            };
            if let Some((_w_init, w_open, _pulled)) = opened_drawer_map.get(&rec.name) {
                let (s, cs) = rec.approach_yaw_deg.to_radians().sin_cos();
                let depth = rec.front_half_depth_m * 2.0;
                rec.center_xy = [
                    w_open[0] + cs * (depth * 0.5 + 0.005),
                    w_open[1] + s * (depth * 0.5 + 0.005),
                ];
            }
            let is_drawer_rec = opened_drawer_map.contains_key(&rec.name);
            let effective_slot = if is_drawer_rec {
                rule.slot_offset_m * 0.45
            } else if matches!(rule.primitive, L2ManipPrimitive::Toss) {
                if is_right {
                    rule.slot_offset_m + 0.045
                } else {
                    rule.slot_offset_m - 0.045
                }
            } else {
                rule.slot_offset_m
            };
            let place_env = PlaceSafetyEnvelope::for_receptacle(&rec, is_drawer_rec, is_right);

            let mut need_recovery_round = false;
            match system2_dock_to_receptacle_for_arm(
                &mut l2,
                &plan.obstacles,
                &rule.color,
                &rec,
                effective_slot,
                rule.obj_height_m,
                is_right,
            ) {
                Ok(_) => {
                    // Check for transit drop at dock BEFORE running an empty place_* burst!
                    let mut dropped_in_transit = false;
                    if pat_brain.is_some() {
                        let held_at_dock_rgb =
                            confirm_held_for_arm(&mut l2, &rule.color, rule.obj_height_m, is_right)
                                .unwrap_or(true);
                        if !held_at_dock_rgb {
                            if let Some(pat) = pat_brain.as_mut() {
                                if let (Ok(w_png), Ok(h_png)) = (
                                    http_bytes(&cfg.arena_url, wrist_cam_path),
                                    http_bytes(&cfg.arena_url, "/camera/head.png"),
                                ) {
                                    match pat.verify_object_held(
                                        &format!("dock_{}_r{}", rule.color, sort_round + 1),
                                        &w_png,
                                        &h_png,
                                        obj_label,
                                        &rule.color,
                                    ) {
                                        Ok(false) => {
                                            dropped_in_transit = true;
                                            println!(
                                                "[pat:verify_held dock '{}' r{}] TRANSIT DROP CONFIRMED ({:.0}ms) -> retreating for recovery!",
                                                obj_label,
                                                sort_round + 1,
                                                pat.calls.last().map(|c| c.latency_ms).unwrap_or(0.0)
                                            );
                                        }
                                        Ok(true) => {
                                            println!(
                                                "[pat:verify_held dock '{}' r{}] PAT sees item still held (rgb shadowed) -> proceeding to place",
                                                obj_label,
                                                sort_round + 1
                                            );
                                        }
                                        Err(e) => eprintln!("[pat:verify_held dock] warning: {e}"),
                                    }
                                }
                            }
                        }
                    }

                    if dropped_in_transit {
                        let _ = safe_retreat_from_receptacle(&mut l2, rec.approach_yaw_deg);
                        need_recovery_round = sort_round + 1 < max_sort_rounds;
                    } else {
                        let (before_place_png, saved_head_pose) = if pat_brain.is_some() {
                            // CRITICAL: NEVER move head_pan/head_tilt before ImageWAM `place`!
                            // `dock_to_receptacle_arm` / `carry_posture` already set the exact
                            // in-distribution head tilt (`0.14` table / `0.28` box / `0.45` drawer/shelf).
                            let hp = l2.get_sense().ok().map(|s| {
                                (
                                    s["encoders_by_name"]["head_pan_joint"].as_f64().unwrap_or(0.0),
                                    s["encoders_by_name"]["head_tilt_joint"].as_f64().unwrap_or(0.32),
                                )
                            });
                            (http_bytes(&cfg.arena_url, "/camera/head.png").ok(), hp)
                        } else {
                            (None, None)
                        };

                        let label = format!("place_{}", rule.color);
                        let place_verified_release = run_wam_burst(
                            &mut burst_state,
                            &mut l2,
                            &label,
                            stage_prompt,
                            38,
                            4,
                            place_env,
                            |client, p14| {
                                let grip_idx = if is_right { 11 } else { 5 };
                                if p14[grip_idx] < 0.05 {
                                    !confirm_held_for_arm(
                                        client,
                                        &rule.color,
                                        rule.obj_height_m,
                                        is_right,
                                    )
                                    .unwrap_or(true)
                                } else {
                                    false
                                }
                            },
                        )
                        .unwrap_or(false);

                        // CRITICAL 3-STAGE COLLISION-FREE RETRACTION (matching `nano_dora_node`)
                        let _ = l2.call_manip("open_gripper", json!({ "val": -0.295, "arm": arm_str }));
                        let enc_ret = l2.get_sense().ok();
                        let read_enc = |jname: &str, fallback: f64| -> f64 {
                            enc_ret
                                .as_ref()
                                .and_then(|s| s["encoders_by_name"][format!("{arm_str}_{jname}")].as_f64())
                                .unwrap_or(fallback)
                        };
                        let j1_cur = read_enc("j1_yaw", -0.20);
                        let j2_cur = read_enc("j2_pitch", -2.58);
                        let j3_cur = read_enc("j3_pitch", 1.35);
                        let j4_cur = read_enc("j4_pitch", 0.60);
                        let j5_cur = read_enc("j5_roll", 0.0);
                        let j1_hold = j1_cur.clamp(-0.24, 0.05);
                        if j2_cur < -1.0 {
                            let lift_j2 = place_env.map(|e| e.max_j2).unwrap_or(-2.58).min(j2_cur);
                            let lift_j3 = (j3_cur - 0.08).clamp(0.85, 1.40);
                            let lift_j4 = (j4_cur - 0.15).clamp(0.15, 0.85);
                            let _ = l2.call_manip(
                                "set_joints",
                                json!({
                                    "values": {
                                        format!("{arm_str}_j1_yaw"): j1_hold,
                                        format!("{arm_str}_j2_pitch"): lift_j2,
                                        format!("{arm_str}_j3_pitch"): lift_j3,
                                        format!("{arm_str}_j4_pitch"): lift_j4,
                                        format!("{arm_str}_j5_roll"): j5_cur,
                                        format!("{arm_str}_j6_gripper"): -0.295,
                                    },
                                    "steps": 32,
                                    "settle_steps": 6,
                                }),
                            );
                            let _ = l2.call_manip(
                                "set_joints",
                                json!({
                                    "values": {
                                        format!("{arm_str}_j1_yaw"): j1_hold,
                                        format!("{arm_str}_j2_pitch"): -2.60,
                                        format!("{arm_str}_j3_pitch"): 0.85,
                                        format!("{arm_str}_j4_pitch"): 0.70,
                                        format!("{arm_str}_j5_roll"): j5_cur,
                                        format!("{arm_str}_j6_gripper"): -0.295,
                                    },
                                    "steps": 45,
                                    "settle_steps": 6,
                                }),
                            );
                        }
                        // PAT Brain pixel-aligned BEFORE-vs-NOW post-place verification BEFORE backing up
                        // (restoring exact pre-place `(head_pan, head_tilt)` at identical docked `(x, y, yaw)`!).
                        if let (Some(pat), Some(before_png)) =
                            (pat_brain.as_mut(), before_place_png.as_ref())
                        {
                            if let Some((hpan, htilt)) = saved_head_pose {
                                let _ = l2.call_manip(
                                    "head_look",
                                    json!({ "pan_rad": hpan, "tilt_rad": htilt, "steps": 14 }),
                                );
                            }
                            if let Ok(now_png) = http_bytes(&cfg.arena_url, "/camera/head.png") {
                                let step_goal =
                                    format!("Place the {obj_label} onto/into the {rec_name}.");
                                match pat.verify_step_done_before_now(
                                    &format!("place_{}_r{}", rule.color, sort_round + 1),
                                    before_png,
                                    &now_png,
                                    &step_goal,
                                ) {
                                    Ok(done) => {
                                        println!(
                                            "[pat:verify_place '{}' -> '{}' r{}] done={} ({:.0}ms)",
                                            obj_label,
                                            rec_name,
                                            sort_round + 1,
                                            done,
                                            pat.calls.last().map(|c| c.latency_ms).unwrap_or(0.0)
                                        );
                                        if !done && sort_round + 1 < max_sort_rounds {
                                            let rec_lc = rec_name.to_ascii_lowercase();
                                            let opaque_container = rec_lc.contains("drawer")
                                                || rec_lc.contains("box")
                                                || rec_lc.contains("bin");
                                            if opaque_container && place_verified_release {
                                                println!(
                                                    "[pat] Opaque/frosted container '{}' with verified gripper release -> keeping placement (skipping occluded floor re-scan).",
                                                    rec_name
                                                );
                                            } else {
                                                need_recovery_round = true;
                                            }
                                        }
                                    }
                                    Err(e) => eprintln!("[pat:verify_place] warning: {e}"),
                                }
                            }
                        }
                        let _ = safe_retreat_from_receptacle(&mut l2, rec.approach_yaw_deg);
                    }
                }
                Err(e) => {
                    eprintln!("[sys2] Dock to '{}' failed: {e}", rec.name);
                }
            }

            let _ = l2.call_manip("nav_posture", json!({ "steps": 45 }));

            if need_recovery_round {
                // Build dynamic obstacle list including any pulled-out drawer tray, and require
                // 0.28m clearance so recovery NEVER drives into furniture skirts/legs or under
                // opened drawer trays (eliminating 12-22 deg tilt crashes on unrecoverable drops!).
                let mut recovery_obs = plan.obstacles.clone();
                for (dname, (w_orig, w_open, _)) in &opened_drawer_map {
                    recovery_obs.push(L2Obstacle {
                        name: format!("{dname}_open_tray"),
                        center: [0.5 * (w_orig[0] + w_open[0]), 0.5 * (w_orig[1] + w_open[1])],
                        half: [0.28, 0.26],
                        yaw_deg: 0.0,
                    });
                }
                let mut found_floor_drop = None;
                if let Ok((_, w_drop, _)) =
                    scan_for_color(&mut l2, &rule.color, rule.obj_height_m, None)
                {
                    if !point_inside_any_obstacle(w_drop, &recovery_obs, 0.28) {
                        found_floor_drop = Some(w_drop);
                    } else {
                        println!(
                            "[pat] Recovery safety guard: '{}' at [{:.2},{:.2}] is within 0.28m of furniture/drawer -> skipping unsafe re-pick!",
                            obj_label, w_drop[0], w_drop[1]
                        );
                    }
                }
                if let Some(w_drop) = found_floor_drop {
                    active_hint_xy = w_drop;
                    println!(
                        "[pat] Recovery confirmed: '{}' found on open floor at [{:.2},{:.2}] -> executing round 2!",
                        obj_label, w_drop[0], w_drop[1]
                    );
                    continue;
                } else {
                    println!(
                        "[pat] Recovery check: '{}' not detected on open floor (already on receptacle or out of view) -> keeping placement.",
                        obj_label
                    );
                }
            }
            break;
        }
    }

    // =========================================================================
    // Stage 3: CloseDrawer rules (PAT Brain Verify/Retry × ImageWAM push)
    // =========================================================================
    for dr in &plan.close_drawer_rules {
        let arm_str = if matches!(dr.arm, L2Arm::Right) { "right" } else { "left" };
        let is_right = arm_str == "right";
        let (closed_ref, mut open_hint) = opened_drawer_map
            .get(&dr.drawer_name)
            .map(|(w_init, w_open, _)| (*w_init, *w_open))
            .unwrap_or((dr.closed_handle_hint_xy, [dr.closed_handle_hint_xy[0] - 0.22, dr.closed_handle_hint_xy[1]]));
        let max_close_rounds = if pat_brain.is_some() { 2 } else { 1 };

        for close_round in 0..max_close_rounds {
            println!(
                "[sys2] Stage CloseDrawer '{}' (round {}/{}, arm={}, open_hint=[{:.2},{:.2}])",
                dr.drawer_name, close_round + 1, max_close_rounds, arm_str, open_hint[0], open_hint[1]
            );
            match system2_align_drawer_close_for_arm(
                &mut l2,
                &plan.obstacles,
                &dr.handle_color,
                open_hint,
                dr.handle_z_m,
                dr.approach_yaw_deg,
                arm_str,
            ) {
                Ok(_) => {
                    let before_close_png = if pat_brain.is_some() {
                        http_bytes(&cfg.arena_url, "/camera/head.png").ok()
                    } else {
                        None
                    };
                    let (s, cs) = dr.approach_yaw_deg.to_radians().sin_cos();
                    let fwd = [cs, s];
                    let prompt = if cfg.use_stage_prompts {
                        SUBTASK_PROMPT_CLOSE_DRAWER
                    } else {
                        cfg.prompt.as_str()
                    };
                    let (x0, y0, _) = l2.get_odom().unwrap_or((0.0, 0.0, 0.0));
                    let target_push = ((closed_ref[0] - open_hint[0]) * fwd[0]
                        + (closed_ref[1] - open_hint[1]) * fwd[1])
                        .clamp(0.08, 0.30);
                    let stop_margin = if close_round == 0 { 0.032 } else { 0.025 };
                    let _ = run_wam_burst(
                        &mut burst_state,
                        &mut l2,
                        "close_drawer",
                        prompt,
                        50,
                        2,
                        None,
                        |client, _p14| {
                            if let Ok((x, y, _)) = client.get_odom() {
                                let pushed = (x - x0) * fwd[0] + (y - y0) * fwd[1];
                                return pushed >= (target_push - stop_margin).max(0.04);
                            }
                            false
                        },
                    );
                    let _ = l2.call_manip("open_gripper", json!({ "val": -0.28, "arm": arm_str }));
                    let _ = l2.call_manip("observe_posture", json!({ "steps": 50, "arm": arm_str }));
                    let _ = l2.call_nav("drive_distance", json!({ "distance_m": -0.22, "speed_m_s": 0.14 }));

                    if close_round + 1 < max_close_rounds {
                        let _ = l2.call_manip("head_look", json!({ "pan_rad": 0.0, "tilt_rad": 0.36, "steps": 20 }));
                        let mut rem_after = 0.0f64;
                        if let Ok((_, w_after, _)) = system2_scan_elevated_color_for_arm(
                            &mut l2,
                            &dr.handle_color,
                            dr.handle_z_m,
                            None,
                            is_right,
                        ) {
                            rem_after = ((closed_ref[0] - w_after[0]) * fwd[0]
                                + (closed_ref[1] - w_after[1]) * fwd[1])
                                .max(0.0);
                            open_hint = w_after;
                        }
                        let mut pat_done = true;
                        if let (Some(pat), Some(before_png)) =
                            (pat_brain.as_mut(), before_close_png.as_ref())
                        {
                            if let Ok(now_png) = http_bytes(&cfg.arena_url, "/camera/head.png") {
                                match pat.verify_step_done_before_now(
                                    &format!("close_drawer_r{}", close_round + 1),
                                    before_png,
                                    &now_png,
                                    "Push the frosted plastic drawer flush closed.",
                                ) {
                                    Ok(done) => {
                                        pat_done = done;
                                        println!(
                                            "[pat:close_drawer r{}] done={} ({:.0}ms, rgb_rem={:.3}m)",
                                            close_round + 1,
                                            done,
                                            pat.calls.last().map(|c| c.latency_ms).unwrap_or(0.0),
                                            rem_after
                                        );
                                    }
                                    Err(e) => eprintln!("[pat:close_drawer] warning: {e}"),
                                }
                            }
                        }
                        let _ = l2.call_manip("nav_posture", json!({ "steps": 45 }));
                        if rem_after > 0.062 || (!pat_done && rem_after > 0.045) {
                            println!(
                                "[pat] Drawer still {:.3}m ajar (pat_done={}) -> executing recovery push!",
                                rem_after, pat_done
                            );
                            continue;
                        }
                        break;
                    }
                }
                Err(e) => {
                    eprintln!("[sys2] CloseDrawer '{}' round {} alignment failed: {e}", dr.drawer_name, close_round + 1);
                }
            }
            let _ = l2.call_manip("nav_posture", json!({ "steps": 45 }));
            break;
        }
    }

    // Settle physics (0.5 s = 50 ticks @ 100 Hz per ADR 0004 Pillar 1) & query independent Judge
    // Use the exact ADR 0004 reference judge for standard public/sealed panel scenarios.
    let (judge, subgoals, judge_passed) =
        if crate::eval_panel::STANDARD_SCENARIOS.contains(&scenario_id.as_str()) {
            let (verdict, metrics) =
                crate::eval_panel::judge::settle_and_judge(&cfg.arena_url, sc_doc, Some(l2.last_tick))?;
            let passed = metrics.binary_passed;
            (verdict, metrics, Some(passed))
        } else {
            l2.last_tick = command_tick(&cfg.arena_url, "/act/step", &json!({ "steps": 50 }), l2.last_tick)?;
            let judge_req = json!({
                "predicates": sc_doc.get("judge_predicates").cloned().unwrap_or_else(|| json!([]))
            });
            let judge = arena_post(&cfg.arena_url, "/debug/judge", &judge_req, 30)
                .and_then(|result| {
                    if result["passed"].is_boolean()
                        && !result["tick"].as_u64().is_some_and(|t| t < l2.last_tick)
                    {
                        Ok(result)
                    } else {
                        Err("Missing or stale judge verdict".to_owned())
                    }
                })
                .unwrap_or_else(|err| json!({ "available": false, "error": err }));
            let subgoals = extract_subgoal_metrics(&judge);
            let judge_passed = judge["passed"].as_bool().map(|_| subgoals.binary_passed);
            (judge, subgoals, judge_passed)
        };
    let sim_ticks = judge["tick"].as_u64().unwrap_or(l2.last_tick);
    let wall_time_s = t_ep.elapsed().as_secs_f64();

    let n_c = chunks_log.len().max(1) as f64;
    let avg_infer_ms = chunks_log.iter().map(|c| c.infer_ms).sum::<f64>() / n_c;
    let avg_roundtrip_ms = chunks_log.iter().map(|c| c.roundtrip_ms).sum::<f64>() / n_c;
    let min_infer_ms = chunks_log
        .iter()
        .map(|c| c.infer_ms)
        .fold(f64::INFINITY, f64::min);
    let max_infer_ms = chunks_log
        .iter()
        .map(|c| c.infer_ms)
        .fold(0.0f64, f64::max);

    let mut published_str = None;
    if let (Some(recorder), Some(rd), Some(dest)) = (recorder, run_dir, destination) {
        let (n_gpu_frames, video_fps) = recorder.finish()?;
        if let Ok(obs) = http_bytes(&cfg.arena_url, "/camera/observer.png?w=256&h=192") {
            let _ = fs::write(rd.join("frame.png"), &obs);
            let _ = fs::write(rd.join("keyframes/observer_final.png"), &obs);
        }
        if let Ok(hd) = http_bytes(&cfg.arena_url, "/camera/head.png?w=256&h=192") {
            let _ = fs::write(rd.join("keyframes/head_final.png"), &hd);
        }
        if let Ok(top) = http_bytes(&cfg.arena_url, "/camera/topdown.png?w=256&h=192") {
            let _ = fs::write(rd.join("keyframes/topdown_final.png"), &top);
        }
        let gate_doc = json!({
            "trials_requested": 1,
            "trials_executed": usize::from(judge_passed.is_some()),
            "passed_count": usize::from(judge_passed == Some(true)),
            "pass_rate": judge_passed.map(|p| if p { 1.0 } else { 0.0 }),
            "gate_ratio": 0.8,
            "min_required_passes": 1,
            "gate_passed": judge_passed,
            "early_stopped": false
        });
        let save = |name: &str, doc: &Value| -> Result<(), String> {
            let bytes = serde_json::to_vec_pretty(doc).map_err(|err| err.to_string())?;
            fs::write(rd.join(name), bytes).map_err(|err| format!("Save {name}: {err}"))
        };
        save("gate_report.json", &gate_doc)?;
        let imagewam_meta = json!({
            "model": chunks_log.first().map(|c| c.model.as_str()).unwrap_or(&cfg.model),
            "checkpoint_sha256": served_checkpoint,
            "backbone": backbone,
            "transport": transport,
            "action_space": ImageWamActionSpace::Native17P14.as_str(),
            "system2_outer_loop": true,
            "use_stage_prompts": cfg.use_stage_prompts,
            "best_of_k": cfg.best_of_k.max(1),
            "cycles": chunks_log.len(),
            "actions_executed": total_actions_exec,
            "avg_infer_ms": (avg_infer_ms * 10.0).round() / 10.0,
            "avg_roundtrip_ms": (avg_roundtrip_ms * 10.0).round() / 10.0,
            "flow_steps": cfg.flow_steps,
        });
        let result_doc = json!({
            "kind": "dora-gate",
            "robot": "Nano",
            "scenario_id": scenario_id,
            "scenario_title": format!("{scenario_title} · System2+ImageWAM ({})", cfg.model),
            "title": format!("{scenario_title} · System2+ImageWAM ({})", cfg.model),
            "outer_agent": format!("system2-dora-l2+imagewam:{}", cfg.model),
            "runtime": format!("nexus-3d + System2-L2 + {} ({})", cfg.model, transport),
            "task_success": judge_passed,
            "passed": judge_passed,
            "outcome": match judge_passed { Some(true) => "Gate Passed", Some(false) => "Gate Failed", None => "Judge unavailable" },
            "judge_available": judge_passed.is_some(),
            "judge_error": judge["error"],
            "checks": judge["checks"],
            "peak_tilt_deg": judge["eval"]["wheel_guard"]["peak_tilt_deg"],
            "contacts_count": judge["eval"]["contacts"].as_object().map(|c| c.len()),
            "seed": cfg.seed,
            "steps": sim_ticks,
            "physics_ticks": sim_ticks,
            "sim_time_s": judge["sim_time_s"].as_f64().unwrap_or((sim_ticks as f64) * 0.01),
            "wall_time_s": (wall_time_s * 100.0).round() / 100.0,
            "video_trace": n_gpu_frames > 0,
            "gpu_trace": n_gpu_frames > 0,
            "gpu_frames": n_gpu_frames,
            "video_frames": n_gpu_frames,
            "video_fps": video_fps,
            "recording": true,
            "gate": gate_doc,
            "judge": judge,
            "imagewam": imagewam_meta,
            "subgoals": subgoals
        });
        save(
            "imagewam_trace.json",
            &serde_json::to_value(&chunks_log).map_err(|e| e.to_string())?,
        )?;
        if let Some(pat) = &pat_brain {
            save(
                "pat_trace.json",
                &json!({
                    "model": pat.model(),
                    "transport": pat.transport_name(),
                    "endpoint": pat.endpoint_summary(),
                    "engine_epoch_id": pat.oasp_engine_epoch(),
                    "calls": pat.calls,
                }),
            )?;
        }
        save("result.json", &result_doc)?;
        fs::rename(rd, &dest).map_err(|e| format!("Publish replay: {e}"))?;
        published_str = Some(dest.to_string_lossy().into_owned());
    }

    Ok(ImageWamRolloutSummary {
        model: chunks_log
            .first()
            .map(|c| c.model.clone())
            .unwrap_or_else(|| cfg.model.clone()),
        checkpoint_sha256: served_checkpoint,
        backbone,
        transport,
        action_space: format!("system2+{}", cfg.action_space.as_str()),
        scenario_id,
        prompt: cfg.prompt.clone(),
        cycles_executed: chunks_log.len(),
        actions_executed: total_actions_exec,
        avg_infer_ms,
        avg_roundtrip_ms,
        min_infer_ms: if min_infer_ms.is_finite() { min_infer_ms } else { 0.0 },
        max_infer_ms,
        wall_time_s,
        sim_ticks,
        judge_passed,
        subgoals,
        judge,
        published_run_dir: published_str,
        chunks: chunks_log,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_rec(name: &str, size_xy: [f64; 2], height_m: f64) -> L2ReceptacleSpec {
        L2ReceptacleSpec {
            name: name.to_owned(),
            center_xy: [0.0, 1.18],
            size_xy,
            height_m,
            approach_yaw_deg: 90.0,
            front_half_depth_m: size_xy[1] * 0.5,
            dock_standoff_m: 0.365,
            reach_x_m: 0.455,
        }
    }

    #[test]
    fn place_safety_envelope_clamps_coffee_table_and_narrow_shelf() {
        let table = mk_rec("Coffee Table", [0.84, 0.52], 0.44);
        let env_t = PlaceSafetyEnvelope::for_receptacle(&table, false, false)
            .expect("high table gets vertical clearance envelope");
        let mut act = [0.0; 17];
        act[0] = -0.20;
        act[1] = -2.55; // 50 mrad neural drift that previously grazed Coffee Table
        act[2] = 1.45;
        act[3] = 0.52;
        env_t.apply_to_action(&mut act);
        assert!((act[1] - (-2.60)).abs() < 1e-9);
        assert!((act[3] - 0.46).abs() < 1e-9);

        let shelf = mk_rec("Middle Shelf", [0.54, 0.42], 0.355);
        let env_s = PlaceSafetyEnvelope::for_receptacle(&shelf, false, true)
            .expect("bookshelf gets shoulder + narrow lateral corridor");
        let mut act_r = [0.0; 17];
        act_r[6] = 0.02; // lateral swing while extended inside narrow shelf
        act_r[7] = -2.48;
        act_r[8] = 1.40;
        act_r[9] = 0.88;
        env_s.apply_to_action(&mut act_r);
        assert!((act_r[6] - (-0.14)).abs() < 1e-9);
        assert!((act_r[7] - (-2.52)).abs() < 1e-9);
        assert!((act_r[9] - 0.88).abs() < 1e-9);

        // Low storage box & drawers stay completely untouched
        let box_rec = mk_rec("Plastic Storage Box", [0.46, 0.40], 0.22);
        assert!(PlaceSafetyEnvelope::for_receptacle(&box_rec, false, false).is_none());
        assert!(PlaceSafetyEnvelope::for_receptacle(&table, true, false).is_none());
    }

    #[test]
    fn detect_arm_dead_stall_is_strictly_monotonic() {
        // Active motion (0.015 rad/chunk -> 0.09 rad over 6 chunks) must NEVER trigger
        let moving: Vec<[f64; 12]> = (0..7)
            .map(|i| {
                let mut a = [0.0; 12];
                a[2] = 0.8 + (i as f64) * 0.015;
                a
            })
            .collect();
        assert!(detect_arm_dead_stall(&moving).is_none());

        // Frozen arm inside 0.012 rad jitter over 6 consecutive chunks MUST trigger
        let frozen: Vec<[f64; 12]> = (0..7)
            .map(|i| {
                let mut a = [-0.2, -2.55, 1.1, 0.4, 0.0, 0.45, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
                a[2] += if i % 2 == 0 { 0.004 } else { -0.004 };
                a
            })
            .collect();
        let (net, rad) = detect_arm_dead_stall(&frozen).expect("frozen arm triggers dead-stall");
        assert!(net < 0.030 && rad < 0.045);
    }
}
