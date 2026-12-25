//! Pure-Rust ARP `robot-exec/2` Execution Control Plane + Visual Keyframe Observation (`robot_v2_observe`)
//! for Adora Nano simulation (`nano_sim_server`) inside AISLE Studio.
//!
//! Aligned with `dorobot-org/arp-sdk` (`robot-exec/2` wire invariants):
//! - Canonical component lock ordering: `base` < `arm` < `gripper` (all-or-none claim).
//! - Explicit sessions with liveness keeper (`keepalive_idle_s`) or monotonic `heartbeat`.
//! - Fail-closed software stop latch (`stop` increments `control_epoch`, revokes claims, calls `/act/stop`;
//!   `rearm` requires `expected_epoch` and never releases a hardware e-stop).
//! - `dry_run` supported on `open_session`, `claim`, `submit_motion`, `rearm`; strictly refused on
//!   `stop`, `heartbeat`, `release_session`, `request_cancel`.
//! - Idempotent `request_id` deduplication (`lookup_submission`, `get_task`) & sliding token-bucket rate limits.
//! - Native MCP visual observation (`robot_v2_observe`) returning downscaled PNG camera frames (`_mcp_images`)
//!   with `capture_utc_ns` freshness timestamps + live pose/vision summary so Codex/Antigravity/Claude/Octos
//!   can visually close the loop on Adora Nano without writing `.rs` per task.
//! - Direct skill distillation (`robot_v2_distill_skill`) converting recorded successful ARP motions into
//!   a reusable pure-Rust Dora 1.1.0 skill scenario + `skill_node.rs` in `user_data()/aisle/dora_skill_factory/`.

use super::scene_store::{spec_compute, spec_mut, spec_ro};
use crate::api::dora_factory;
use crate::runtime;
use crate::survey::Survey;
use dorobot_agent_bridge::{
    arp_v2::{
        build_adora_nano_manifest, scan_frozen_skills_as_arp_capabilities, validate_arp_lock_order,
        write_arp_capabilities_registry, ARP_DEFAULT_ROBOT_ID, ARP_RESOURCE_ORDER,
    },
    AgentCommand, AgentControllable, AgentError, CommandResult, ToolSpec, UiInvalidation,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_ROBOT_ID: &str = ARP_DEFAULT_ROBOT_ID;
pub const RESOURCE_ORDER: [&str; 3] = ARP_RESOURCE_ORDER;
const DEFAULT_ARENA_URL: &str = "http://127.0.0.1:8766";
const DEFAULT_KEEPALIVE_IDLE_S: f64 = 60.0;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArpSession {
    pub session_id: String,
    pub robot_id: String,
    pub control_epoch: u64,
    pub claimed_resources: Vec<String>,
    pub heartbeat_sequence: u64,
    pub keepalive_idle_s: f64,
    pub active: bool,
    #[serde(skip)]
    pub last_touch: Option<Instant>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArpTaskRecord {
    pub task_id: String,
    pub request_id: String,
    pub robot_id: String,
    pub session_id: String,
    pub resource: String,
    pub control_epoch: u64,
    pub motion: Value,
    pub plan_only: bool,
    pub phase: String, // "SUCCEEDED" | "FAILED" | "CANCELLED"
    pub result: Value,
    pub error: Option<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArpStopRecord {
    pub stop_request_id: String,
    pub robot_id: String,
    pub scope: Value,
    pub affected_resources: Vec<String>,
    pub control_epoch_after: u64,
    pub timestamp_utc_ns: u128,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordedArpMotion {
    pub task_id: String,
    pub resource: String,
    pub motion: Value,
    pub outcome_summary: Value,
}

struct TokenBucket {
    balance: f64,
    capacity: f64,
    refill_per_sec: f64,
    last: Instant,
}

impl TokenBucket {
    fn new(capacity: f64, refill_per_sec: f64) -> Self {
        Self {
            balance: capacity,
            capacity,
            refill_per_sec,
            last: Instant::now(),
        }
    }

    fn take(&mut self) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        self.balance = (self.balance + dt * self.refill_per_sec).min(self.capacity);
        if self.balance >= 1.0 {
            self.balance -= 1.0;
            true
        } else {
            false
        }
    }
}

pub struct ArpExecStore {
    aisle_root: PathBuf,
    pub arena_url: String,
    managed_arena: Option<Child>,
    loaded_scene_sha: Option<String>,
    state_rev: u64,
    control_epoch: u64,
    next_session: u64,
    next_task: u64,
    sessions: BTreeMap<String, ArpSession>,
    latched_resources: BTreeMap<String, String>, // resource -> latch_reason
    tasks: BTreeMap<String, ArpTaskRecord>,
    request_index: BTreeMap<String, String>, // request_id -> task_id
    stops: BTreeMap<String, ArpStopRecord>,
    pub recorded_motions: Vec<RecordedArpMotion>,
    rate_limiter: TokenBucket,
    next_rsi_job: u64,
    rsi_jobs: Arc<Mutex<BTreeMap<String, Value>>>,
}

impl Drop for ArpExecStore {
    fn drop(&mut self) {
        if let Some(mut child) = self.managed_arena.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl ArpExecStore {
    pub fn new(aisle_root: PathBuf) -> Self {
        let arena_url = std::env::var("AISLE_ARP_ARENA_URL")
            .or_else(|_| std::env::var("ARENA_URL"))
            .unwrap_or_else(|_| DEFAULT_ARENA_URL.to_owned());
        Self {
            aisle_root,
            arena_url: arena_url.trim_end_matches('/').to_owned(),
            managed_arena: None,
            loaded_scene_sha: None,
            state_rev: 1,
            control_epoch: 1,
            next_session: 1,
            next_task: 1,
            sessions: BTreeMap::new(),
            latched_resources: BTreeMap::new(),
            tasks: BTreeMap::new(),
            request_index: BTreeMap::new(),
            stops: BTreeMap::new(),
            recorded_motions: Vec::new(),
            rate_limiter: TokenBucket::new(12.0, 20.0),
            next_rsi_job: 1,
            rsi_jobs: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    pub fn trigger_emergency_stop(&mut self, reason: &str) {
        self.control_epoch += 1;
        for &res in &RESOURCE_ORDER {
            self.latched_resources
                .insert(res.to_owned(), reason.to_owned());
        }
        for s in self.sessions.values_mut() {
            s.claimed_resources.clear();
            s.active = false;
        }
        let _ = http_json(&self.arena_url, "POST", "/act/stop", Some(&json!({})));
        self.state_rev += 1;
    }

    fn utc_now_ns() -> u128 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    }

    fn sweep_expired_sessions(&mut self) {
        let now = Instant::now();
        let mut expired_any = false;
        for s in self.sessions.values_mut() {
            if !s.active {
                continue;
            }
            let expired = s
                .last_touch
                .is_some_and(|t| now.duration_since(t).as_secs_f64() > s.keepalive_idle_s);
            if expired {
                s.active = false;
                s.claimed_resources.clear();
                expired_any = true;
            }
        }
        if expired_any {
            let _ = http_json(&self.arena_url, "POST", "/act/stop", Some(&json!({})));
        }
    }

    fn ensure_arena_online(&mut self) -> Result<(), AgentError> {
        let already_up = http_json(&self.arena_url, "GET", "/health", None).is_ok();
        if !already_up {
            let mut waited_existing = false;
            if let Some(child) = self.managed_arena.as_mut() {
                if child.try_wait().ok().flatten().is_none() {
                    waited_existing = true;
                    let deadline = Instant::now() + Duration::from_secs(15);
                    while Instant::now() < deadline {
                        if http_json(&self.arena_url, "GET", "/health", None).is_ok() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(120));
                    }
                }
            }
            if !waited_existing || http_json(&self.arena_url, "GET", "/health", None).is_err() {
                let studio_root = runtime::root();
                let mut cmd = dora_factory::build_start_arena_command(&studio_root, &self.arena_url)
                    .map_err(|e| AgentError::Protocol(format!("Cannot auto-start nano_sim_server: {e}")))?;
                cmd.stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let child = cmd
                    .spawn()
                    .map_err(|e| AgentError::Protocol(format!("Failed to spawn nano_sim_server: {e}")))?;
                self.managed_arena = Some(child);
                let deadline = Instant::now() + Duration::from_secs(15);
                let mut healthy = false;
                while Instant::now() < deadline {
                    if http_json(&self.arena_url, "GET", "/health", None).is_ok() {
                        healthy = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(120));
                }
                if !healthy {
                    return Err(AgentError::Protocol(format!(
                        "nano_sim_server did not become healthy at {} within 15s",
                        self.arena_url
                    )));
                }
            }
        }
        // Auto-sync the active Studio scene whenever nexus-env.json changed and no session is actively executing.
        let has_active_session = self.sessions.values().any(|s| s.active);
        if !has_active_session {
            let env_path = self.aisle_root.join("nexus-env.json");
            if let Ok(bytes) = fs::read(&env_path) {
                let sha = format!("{:x}", Sha256::digest(&bytes));
                if self.loaded_scene_sha.as_deref() != Some(sha.as_str()) {
                    if self.sync_scene_from_studio_env(None).is_ok() {
                        self.loaded_scene_sha = Some(sha);
                    }
                }
            }
        }
        Ok(())
    }

    /// Returns the active AISLE Studio scene & bound task context so every `robot_v2_observe` /
    /// `robot_v2_discover` / `robot_v2_read_state` call is grounded in the exact room and mission.
    /// Static furniture poses are included for A* planning; movable object ground-truth positions
    /// are intentionally omitted so perception stays strictly onboard-RGB.
    fn active_context_json(&self) -> Value {
        let survey = Survey::new(self.aisle_root.join("survey"));
        let bound = survey.active_bound_task_for("Nano").ok().flatten();
        let saved = survey.active_saved_task_for("Nano");
        let task_name = saved
            .as_ref()
            .map(|t| t.name.clone())
            .filter(|n| !n.trim().is_empty());
        let env_val = fs::read(self.aisle_root.join("nexus-env.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        let mut movable_objects = Vec::new();
        let mut static_furniture = Vec::new();
        if let Some(objs) = env_val.as_ref().and_then(|v| v["objects"].as_array()) {
            for o in objs {
                let name = o["name"].as_str().unwrap_or("");
                let low = name.to_ascii_lowercase();
                if o["movable"].as_bool().unwrap_or(false) {
                    movable_objects.push(json!({
                        "name": name,
                        "dimensions_m": o["dimensions_m"],
                        "color": o["color"],
                    }));
                } else if !low.contains("wall") && !low.contains("floor") && !low.contains("ceiling") {
                    static_furniture.push(json!({
                        "name": name,
                        "position_m": o["position_m"],
                        "dimensions_m": o["dimensions_m"],
                        "yaw_deg": o["yaw_deg"],
                    }));
                }
            }
        }
        let (target_objects, target_surfaces) = match bound.as_ref().map(|b| &b.goal) {
            Some(crate::survey::task::SceneGoal::General {
                target_objects,
                target_surfaces,
                ..
            }) => (target_objects.clone(), target_surfaces.clone()),
            _ => saved
                .as_ref()
                .map(|s| (s.target_objects.clone(), s.target_surfaces.clone()))
                .unwrap_or_default(),
        };
        json!({
            "scene_name": bound.as_ref().map(|b| b.scene.name.as_str()).unwrap_or("Active Studio Scene"),
            "scene_revision": bound.as_ref().map(|b| b.scene.revision).unwrap_or(0),
            "scene_synced": self.loaded_scene_sha.is_some(),
            "task_name": task_name,
            "task_instruction": bound.as_ref().map(|b| b.instruction.as_str()).or_else(|| saved.as_ref().map(|s| s.instruction.as_str())),
            "target_objects": target_objects,
            "target_surfaces": target_surfaces,
            "success_criteria": bound.as_ref().map(|b| &b.success_criteria).or_else(|| saved.as_ref().map(|s| &s.success_criteria)),
            "movable_objects": movable_objects,
            "static_furniture": static_furniture,
        })
    }

    fn sync_scene_from_studio_env(&self, robot_start: Option<[f64; 3]>) -> Result<Value, AgentError> {
        let env_path = self.aisle_root.join("nexus-env.json");
        if !env_path.is_file() {
            return Err(AgentError::InvalidArgs(format!(
                "No active Studio scene found at {}",
                env_path.display()
            )));
        }
        let raw = fs::read(&env_path)
            .map_err(|e| AgentError::Protocol(format!("Read {}: {e}", env_path.display())))?;
        let env: Value = serde_json::from_slice(&raw)
            .map_err(|e| AgentError::Protocol(format!("Parse nexus-env.json: {e}")))?;
        let dyn_objs: Vec<String> = env["objects"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|o| o["movable"].as_bool().unwrap_or(false))
            .filter_map(|o| o["name"].as_str().map(str::to_owned))
            .collect();
        let req = json!({
            "scene": env,
            "dynamic_objects": dyn_objs,
            "robot_start": robot_start.map(|s| json!(s)).unwrap_or_else(|| json!([0.0, 0.0, 0.0])),
        });
        http_json(&self.arena_url, "POST", "/reset", Some(&req))
            .map_err(|e| AgentError::Protocol(format!("Arena /reset failed: {e}")))
    }

    fn skill_registry_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![dora_factory::user_factory_dir_in(&self.aisle_root).join("skills")];
        let builtin = dora_factory::factory_dir(&runtime::root()).join("skills");
        if builtin.is_dir() && !dirs.contains(&builtin) {
            dirs.push(builtin);
        }
        dirs
    }

    fn live_arp_manifest(&self) -> dorobot_agent_bridge::arp_v2::ArpRobotManifest {
        let dirs = self.skill_registry_dirs();
        let refs: Vec<&std::path::Path> = dirs.iter().map(PathBuf::as_path).collect();
        let skills = scan_frozen_skills_as_arp_capabilities(&refs);
        build_adora_nano_manifest(DEFAULT_ROBOT_ID, skills)
    }

    fn robot_definition(&self) -> Value {
        let manifest = self.live_arp_manifest();
        json!({
            "robot_id": DEFAULT_ROBOT_ID,
            "schema": "robot-exec/2",
            "capabilities_schema": manifest.schema,
            "definition_version": manifest.definition_version,
            "display_name": manifest.display_name,
            "resource_order": RESOURCE_ORDER,
            "sensors": manifest.sensors,
            "native_capabilities": manifest.native_capabilities,
            "brain_responsibilities": manifest.brain_responsibilities,
            "safety_envelope": manifest.safety_envelope,
            "registered_skills": manifest.registered_skills,
            "components": {
                "base": {
                    "type": "mobile_base",
                    "kinematics": "omni_diff",
                    "max_linear_m_s": 0.40,
                    "max_angular_rad_s": 1.20,
                    "operations": ["move_to"]
                },
                "arm": {
                    "type": "dual_arm_5dof_plus_head",
                    "joints": [
                        "head_pan_joint", "head_tilt_joint",
                        "left_j1_yaw", "left_j2_pitch", "left_j3_pitch", "left_j4_pitch", "left_j5_roll",
                        "right_j1_yaw", "right_j2_pitch", "right_j3_pitch", "right_j4_pitch", "right_j5_roll"
                    ],
                    "named_poses": ["nav", "observe", "home", "carry"],
                    "operations": ["arm_named", "arm_joints", "arm_pose", "arm_relative"],
                    "left_arm_workspace_base_link": {
                        "frame": "base_link (+X forward, +Y left, +Z up; base_link sits at z_world=0.036m)",
                        "floor_grasp_safe_xyz_m": {"x": [0.29, 0.36], "y": [0.18, 0.26], "z": [-0.015, 0.025]},
                        "elevated_elbow_up_xyz_m": {"x": [0.24, 0.42], "y": [0.12, 0.30], "z": [0.08, 0.62]},
                        "self_collision_guard": true
                    }
                },
                "gripper": {
                    "type": "parallel_jaw",
                    "joints": ["left_j6_gripper", "right_j6_gripper"],
                    "normalized_range": [0.0, 1.0],
                    "open_rad": -0.295,
                    "closed_rad": 0.42,
                    "operations": ["gripper"]
                }
            },
            "cameras": ["head", "left_wrist", "right_wrist", "observer"],
            "safety": {
                "software_stop_is_not_hardware_estop": true,
                "wheel_guard_max_tilt_deg": 5.0
            }
        })
    }

    fn validate_robot_id(args: &Value, allow_null: bool) -> Result<String, AgentError> {
        match args.get("robot_id").and_then(Value::as_str) {
            None | Some("") if allow_null => Ok(DEFAULT_ROBOT_ID.to_owned()),
            None | Some("") => Ok(DEFAULT_ROBOT_ID.to_owned()),
            Some(id) if id == DEFAULT_ROBOT_ID || id.eq_ignore_ascii_case("nano") => {
                Ok(DEFAULT_ROBOT_ID.to_owned())
            }
            Some(other) => Err(AgentError::InvalidArgs(format!(
                "Unknown robot_id '{other}' (available: '{DEFAULT_ROBOT_ID}')"
            ))),
        }
    }

    fn validate_resource_order(resources: &[String]) -> Result<Vec<String>, AgentError> {
        validate_arp_lock_order(resources).map_err(AgentError::InvalidArgs)
    }

    fn named_arm_joints(pose: &str) -> Result<Map<String, Value>, AgentError> {
        let obj = match pose.trim().to_ascii_lowercase().as_str() {
            "nav" => json!({
                "head_pan_joint": 0.0, "head_tilt_joint": 0.55,
                "left_j1_yaw": 0.0, "left_j2_pitch": 0.15, "left_j3_pitch": -1.40, "left_j4_pitch": -0.65, "left_j5_roll": 0.0,
                "right_j1_yaw": 0.0, "right_j2_pitch": 0.15, "right_j3_pitch": -1.40, "right_j4_pitch": -0.65, "right_j5_roll": 0.0,
            }),
            "observe" => json!({
                "head_pan_joint": 0.0, "head_tilt_joint": 0.62,
                "left_j1_yaw": 0.20, "left_j2_pitch": 0.0, "left_j3_pitch": 0.35, "left_j4_pitch": -1.00, "left_j5_roll": 0.0,
                "right_j1_yaw": -0.20, "right_j2_pitch": 0.0, "right_j3_pitch": 0.35, "right_j4_pitch": -1.00, "right_j5_roll": 0.0,
            }),
            "carry" => json!({
                "head_pan_joint": 0.0, "head_tilt_joint": 0.45,
                "left_j1_yaw": 0.0, "left_j2_pitch": 0.05, "left_j3_pitch": -0.95, "left_j4_pitch": -0.67, "left_j5_roll": 1.35,
                "right_j1_yaw": 0.0, "right_j2_pitch": 0.15, "right_j3_pitch": -1.40, "right_j4_pitch": -0.65, "right_j5_roll": 0.0,
            }),
            "home" => json!({
                "head_pan_joint": 0.0, "head_tilt_joint": 0.0,
                "left_j1_yaw": 0.0, "left_j2_pitch": 0.0, "left_j3_pitch": 0.0, "left_j4_pitch": 0.0, "left_j5_roll": 0.0,
                "right_j1_yaw": 0.0, "right_j2_pitch": 0.0, "right_j3_pitch": 0.0, "right_j4_pitch": 0.0, "right_j5_roll": 0.0,
            }),
            other => {
                return Err(AgentError::InvalidArgs(format!(
                    "Unknown arm_named pose '{other}' (expected nav, observe, carry, or home)"
                )))
            }
        };
        Ok(obj.as_object().cloned().unwrap_or_default())
    }

    fn execute_motion_on_arena(
        &self,
        resource: &str,
        motion: &Value,
        plan_only: bool,
    ) -> Result<Value, String> {
        let kind = motion
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| "motion.kind required".to_owned())?;
        match (resource, kind) {
            ("base", "move_to") => {
                let target_x = motion["x_m"]
                    .as_f64()
                    .or_else(|| motion["target_xy"][0].as_f64())
                    .ok_or_else(|| "move_to requires `x_m` (or `target_xy`)".to_owned())?;
                let target_y = motion["y_m"]
                    .as_f64()
                    .or_else(|| motion["target_xy"][1].as_f64())
                    .ok_or_else(|| "move_to requires `y_m` (or `target_xy`)".to_owned())?;
                let target_yaw = motion["yaw_rad"].as_f64().or_else(|| {
                    motion["yaw_deg"].as_f64().map(|d| d.to_radians())
                });
                let speed = motion["speed_m_s"].as_f64().unwrap_or(0.18).clamp(0.05, 0.35);
                let sense0 = http_json(&self.arena_url, "GET", "/sense", None)
                    .map_err(|e| format!("GET /sense failed: {e}"))?;
                let sx = sense0["odometry"]["x_m"].as_f64().unwrap_or(0.0);
                let sy = sense0["odometry"]["y_m"].as_f64().unwrap_or(0.0);
                let plan_res = http_json(
                    &self.arena_url,
                    "POST",
                    "/nav/plan",
                    Some(&json!({
                        "start": [sx, sy],
                        "goal": [target_x, target_y],
                        "clearance_m": motion["clearance_m"].as_f64().unwrap_or(0.24),
                    })),
                )
                .ok();
                let waypoints: Vec<[f64; 2]> = plan_res
                    .as_ref()
                    .and_then(|v| v["waypoints"].as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|p| Some([p.get(0)?.as_f64()?, p.get(1)?.as_f64()?]))
                            .collect::<Vec<_>>()
                    })
                    .filter(|w| !w.is_empty())
                    .unwrap_or_else(|| vec![[target_x, target_y]]);
                if plan_only {
                    return Ok(json!({
                        "plan_only": true,
                        "start_xy": [sx, sy],
                        "goal_xy": [target_x, target_y],
                        "waypoints": waypoints,
                    }));
                }
                for wp in &waypoints {
                    self.drive_to_xy_closed_loop(*wp, speed, 0.045)?;
                }
                if let Some(yaw) = target_yaw {
                    self.turn_to_yaw_closed_loop(yaw, 0.65)?;
                }
                let _ = http_json(&self.arena_url, "POST", "/act/stop", Some(&json!({})));
                let sense1 = http_json(&self.arena_url, "GET", "/sense", None)
                    .map_err(|e| format!("GET /sense failed: {e}"))?;
                Ok(json!({
                    "waypoints_followed": waypoints.len(),
                    "final_odometry": sense1["odometry"],
                    "wheel_guard": sense1["wheel_guard"],
                }))
            }
            ("base", "follow_waypoints") => {
                let waypoints: Vec<[f64; 2]> = motion["waypoints"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| Some([p.get(0)?.as_f64()?, p.get(1)?.as_f64()?]))
                    .collect();
                if waypoints.is_empty() {
                    return Err("follow_waypoints requires non-empty `waypoints`".into());
                }
                if plan_only {
                    return Ok(json!({ "plan_only": true, "waypoints": waypoints }));
                }
                let speed = motion["speed_m_s"].as_f64().unwrap_or(0.16).clamp(0.05, 0.30);
                let tol = motion["tol_m"].as_f64().unwrap_or(0.055).clamp(0.02, 0.15);
                for wp in &waypoints {
                    self.drive_to_xy_closed_loop(*wp, speed, tol)?;
                }
                let _ = http_json(&self.arena_url, "POST", "/act/stop", Some(&json!({})));
                let sense1 = http_json(&self.arena_url, "GET", "/sense", None)
                    .map_err(|e| format!("GET /sense failed: {e}"))?;
                Ok(json!({
                    "waypoints_followed": waypoints.len(),
                    "final_odometry": sense1["odometry"],
                    "wheel_guard": sense1["wheel_guard"],
                }))
            }
            ("base", "turn_to_yaw") => {
                let yaw_rad = motion["yaw_rad"]
                    .as_f64()
                    .or_else(|| motion["yaw_deg"].as_f64().map(|d| d.to_radians()))
                    .ok_or_else(|| "turn_to_yaw requires `yaw_deg` or `yaw_rad`".to_owned())?;
                if plan_only {
                    return Ok(json!({ "plan_only": true, "yaw_rad": yaw_rad }));
                }
                let rate = motion["turn_rate"].as_f64().unwrap_or(0.65).clamp(0.15, 1.0);
                self.turn_to_yaw_closed_loop(yaw_rad, rate)?;
                let sense1 = http_json(&self.arena_url, "GET", "/sense", None)
                    .map_err(|e| format!("GET /sense failed: {e}"))?;
                Ok(json!({ "final_odometry": sense1["odometry"] }))
            }
            ("base", "turn_by") => {
                let delta_rad = motion["delta_rad"]
                    .as_f64()
                    .or_else(|| motion["delta_deg"].as_f64().map(|d| d.to_radians()))
                    .ok_or_else(|| "turn_by requires `delta_deg` or `delta_rad`".to_owned())?;
                let sense0 = http_json(&self.arena_url, "GET", "/sense", None)
                    .map_err(|e| format!("GET /sense failed: {e}"))?;
                let cur_yaw = sense0["odometry"]["yaw_rad"].as_f64().unwrap_or(0.0);
                let target_yaw = wrap_angle(cur_yaw + delta_rad);
                if plan_only {
                    return Ok(json!({ "plan_only": true, "target_yaw_rad": target_yaw }));
                }
                self.turn_to_yaw_closed_loop(target_yaw, 0.65)?;
                let sense1 = http_json(&self.arena_url, "GET", "/sense", None)
                    .map_err(|e| format!("GET /sense failed: {e}"))?;
                Ok(json!({ "final_odometry": sense1["odometry"] }))
            }
            ("base", "drive_distance") => {
                let dist = motion["distance_m"]
                    .as_f64()
                    .ok_or_else(|| "drive_distance requires `distance_m`".to_owned())?;
                let speed = motion["speed_m_s"].as_f64().unwrap_or(0.12).clamp(0.04, 0.28);
                let sense0 = http_json(&self.arena_url, "GET", "/sense", None)
                    .map_err(|e| format!("GET /sense failed: {e}"))?;
                let x0 = sense0["odometry"]["x_m"].as_f64().unwrap_or(0.0);
                let y0 = sense0["odometry"]["y_m"].as_f64().unwrap_or(0.0);
                let yaw0 = sense0["odometry"]["yaw_rad"].as_f64().unwrap_or(0.0);
                let goal = [x0 + dist * yaw0.cos(), y0 + dist * yaw0.sin()];
                if plan_only {
                    return Ok(json!({ "plan_only": true, "goal_xy": goal }));
                }
                if dist >= 0.0 {
                    self.drive_to_xy_closed_loop(goal, speed, 0.03)?;
                } else {
                    let steps = ((dist.abs() / speed) * 100.0).clamp(10.0, 220.0) as u64;
                    http_json(
                        &self.arena_url,
                        "POST",
                        "/act/wheel",
                        Some(&json!({ "speed_m_s": -speed, "turn_rad_s": 0.0, "steps": steps, "brake": true })),
                    )
                    .map_err(|e| format!("POST /act/wheel failed: {e}"))?;
                }
                let _ = http_json(&self.arena_url, "POST", "/act/stop", Some(&json!({})));
                let sense1 = http_json(&self.arena_url, "GET", "/sense", None)
                    .map_err(|e| format!("GET /sense failed: {e}"))?;
                Ok(json!({ "final_odometry": sense1["odometry"], "wheel_guard": sense1["wheel_guard"] }))
            }
            ("arm", "head_look") => {
                let pan = motion["pan"].as_f64().unwrap_or(0.0);
                let tilt = motion["tilt"].as_f64().unwrap_or(0.55);
                if plan_only {
                    return Ok(json!({ "plan_only": true, "pan": pan, "tilt": tilt }));
                }
                let steps = motion["steps"].as_u64().unwrap_or(35).clamp(10, 120);
                let res = http_json(
                    &self.arena_url,
                    "POST",
                    "/act/joint",
                    Some(&json!({ "values": { "head_pan_joint": pan, "head_tilt_joint": tilt }, "steps": steps })),
                )
                .map_err(|e| format!("POST /act/joint failed: {e}"))?;
                Ok(json!({ "pan": pan, "tilt": tilt, "ack": res }))
            }
            ("arm", "arm_named") => {
                let pose = motion["pose"]
                    .as_str()
                    .or_else(|| motion["name"].as_str())
                    .ok_or_else(|| "arm_named requires `pose`".to_owned())?;
                let joints = Self::named_arm_joints(pose).map_err(|e| e.to_string())?;
                if plan_only {
                    return Ok(json!({ "plan_only": true, "pose": pose, "joints": joints }));
                }
                let steps = motion["steps"].as_u64().unwrap_or(75).clamp(10, 300);
                let res = http_json(
                    &self.arena_url,
                    "POST",
                    "/act/joint",
                    Some(&json!({ "values": joints, "steps": steps })),
                )
                .map_err(|e| format!("POST /act/joint failed: {e}"))?;
                Ok(json!({ "pose": pose, "ack": res }))
            }
            ("arm", "arm_joints") => {
                let joints = motion["joints"]
                    .as_object()
                    .or_else(|| motion["values"].as_object())
                    .or_else(|| motion["targets"].as_object())
                    .ok_or_else(|| "arm_joints requires `joints` map".to_owned())?;
                if plan_only {
                    return Ok(json!({ "plan_only": true, "joints": joints }));
                }
                let steps = motion["steps"].as_u64().unwrap_or(60).clamp(5, 300);
                let res = http_json(
                    &self.arena_url,
                    "POST",
                    "/act/joint",
                    Some(&json!({ "values": joints, "steps": steps })),
                )
                .map_err(|e| format!("POST /act/joint failed: {e}"))?;
                Ok(json!({ "ack": res }))
            }
            ("arm", "arm_pose") => {
                let xyz = extract_xyz(motion, "xyz_m")
                    .or_else(|| extract_xyz(motion, "target_xyz"))
                    .ok_or_else(|| "arm_pose requires `xyz_m`: [x, y, z]".to_owned())?;
                let mode = motion["mode"].as_str().unwrap_or("down");
                let ik = http_json(
                    &self.arena_url,
                    "POST",
                    "/kinematics/ik",
                    Some(&json!({ "target_xyz": xyz, "mode": mode })),
                )
                .map_err(|e| format!("POST /kinematics/ik failed: {e}"))?;
                let values = ik["values"]
                    .as_object()
                    .or_else(|| ik["targets"].as_object())
                    .or_else(|| ik["joints"].as_object())
                    .cloned()
                    .ok_or_else(|| format!("IK returned no joint values: {ik}"))?;
                if plan_only {
                    return Ok(json!({ "plan_only": true, "target_xyz": xyz, "ik": ik }));
                }
                let steps = motion["steps"].as_u64().unwrap_or(80).clamp(10, 300);
                let res = http_json(
                    &self.arena_url,
                    "POST",
                    "/act/joint",
                    Some(&json!({ "values": values, "steps": steps })),
                )
                .map_err(|e| format!("POST /act/joint failed: {e}"))?;
                Ok(json!({ "target_xyz": xyz, "ik_error_m": ik["error_m"], "ack": res }))
            }
            ("arm", "arm_relative") => {
                let dxyz = extract_xyz(motion, "delta_xyz_m")
                    .or_else(|| extract_xyz(motion, "delta_xyz"))
                    .ok_or_else(|| "arm_relative requires `delta_xyz_m`: [dx, dy, dz]".to_owned())?;
                let mode = motion["mode"].as_str().unwrap_or("nearby");
                let fk = http_json(&self.arena_url, "POST", "/kinematics/fk", Some(&json!({})))
                    .map_err(|e| format!("POST /kinematics/fk failed: {e}"))?;
                let cur = extract_xyz(&fk, "left_grip_xyz_base")
                    .or_else(|| extract_xyz(&fk, "left_ee_xyz"))
                    .unwrap_or([0.30, 0.16, 0.35]);
                let target = [cur[0] + dxyz[0], cur[1] + dxyz[1], cur[2] + dxyz[2]];
                let ik = http_json(
                    &self.arena_url,
                    "POST",
                    "/kinematics/ik",
                    Some(&json!({ "target_xyz": target, "mode": mode })),
                )
                .map_err(|e| format!("POST /kinematics/ik failed: {e}"))?;
                let values = ik["values"]
                    .as_object()
                    .or_else(|| ik["targets"].as_object())
                    .or_else(|| ik["joints"].as_object())
                    .cloned()
                    .ok_or_else(|| format!("IK returned no joint values: {ik}"))?;
                if plan_only {
                    return Ok(json!({
                        "plan_only": true,
                        "current_xyz": cur,
                        "target_xyz": target,
                        "ik": ik,
                    }));
                }
                let steps = motion["steps"].as_u64().unwrap_or(65).clamp(10, 300);
                let res = http_json(
                    &self.arena_url,
                    "POST",
                    "/act/joint",
                    Some(&json!({ "values": values, "steps": steps })),
                )
                .map_err(|e| format!("POST /act/joint failed: {e}"))?;
                Ok(json!({ "current_xyz": cur, "target_xyz": target, "ik_error_m": ik["error_m"], "ack": res }))
            }
            ("gripper", "gripper") => {
                let arm = motion["arm"].as_str().unwrap_or("left");
                let joint = if arm.eq_ignore_ascii_case("right") {
                    "right_j6_gripper"
                } else {
                    "left_j6_gripper"
                };
                let target_rad = if let Some(w_m) = motion["width_m"].as_f64() {
                    // Adaptive gripper pinch aligned with pickup.rs small-cube support.
                    if w_m <= 0.036 {
                        0.72
                    } else if w_m <= 0.045 {
                        0.55
                    } else {
                        0.42
                    }
                } else {
                    let opening = motion["opening"]
                        .as_f64()
                        .or_else(|| motion["position"].as_f64())
                        .unwrap_or(1.0)
                        .clamp(0.0, 1.0);
                    // 1.0 => fully open (-0.295 rad), 0.0 => firmly closed (0.65 rad)
                    0.65 - opening * (0.65 - (-0.295))
                };
                if plan_only {
                    return Ok(json!({ "plan_only": true, "joint": joint, "target_rad": target_rad }));
                }
                let steps = motion["steps"].as_u64().unwrap_or(45).clamp(10, 200);
                let res = http_json(
                    &self.arena_url,
                    "POST",
                    "/act/joint",
                    Some(&json!({ "values": { joint: target_rad }, "steps": steps })),
                )
                .map_err(|e| format!("POST /act/joint failed: {e}"))?;
                Ok(json!({ "joint": joint, "target_rad": target_rad, "ack": res }))
            }
            (r, k) => Err(format!(
                "Motion kind '{k}' is not valid on resource '{r}'"
            )),
        }
    }

    fn drive_to_xy_closed_loop(&self, goal: [f64; 2], speed: f64, tol: f64) -> Result<(), String> {
        for _ in 0..40 {
            let s = http_json(&self.arena_url, "GET", "/sense", None)
                .map_err(|e| format!("GET /sense failed: {e}"))?;
            if !s["wheel_guard"]["ok"].as_bool().unwrap_or(true) {
                let _ = http_json(&self.arena_url, "POST", "/act/stop", Some(&json!({})));
                return Err("wheel_guard tripped during move_to".into());
            }
            let x = s["odometry"]["x_m"].as_f64().unwrap_or(0.0);
            let y = s["odometry"]["y_m"].as_f64().unwrap_or(0.0);
            let yaw = s["odometry"]["yaw_rad"].as_f64().unwrap_or(0.0);
            let dx = goal[0] - x;
            let dy = goal[1] - y;
            let dist = dx.hypot(dy);
            if dist <= tol {
                return Ok(());
            }
            let desired_yaw = dy.atan2(dx);
            let err_yaw = wrap_angle(desired_yaw - yaw);
            if err_yaw.abs() > 0.25 {
                let omega = err_yaw.clamp(-0.65, 0.65);
                let steps = ((err_yaw.abs() / omega.abs()) * 100.0).clamp(8.0, 45.0) as u64;
                http_json(
                    &self.arena_url,
                    "POST",
                    "/act/wheel",
                    Some(&json!({ "speed_m_s": 0.0, "turn_rad_s": omega, "steps": steps })),
                )
                .map_err(|e| format!("POST /act/wheel failed: {e}"))?;
            } else {
                let v = speed.min((dist * 1.4).max(0.06));
                let omega = (err_yaw * 1.6).clamp(-0.5, 0.5);
                let steps = ((dist / v) * 100.0).clamp(8.0, 50.0) as u64;
                http_json(
                    &self.arena_url,
                    "POST",
                    "/act/wheel",
                    Some(&json!({ "speed_m_s": v, "turn_rad_s": omega, "steps": steps })),
                )
                .map_err(|e| format!("POST /act/wheel failed: {e}"))?;
            }
        }
        Err("move_to did not converge within 40 control iterations".into())
    }

    fn turn_to_yaw_closed_loop(&self, target_yaw: f64, max_rate: f64) -> Result<(), String> {
        for _ in 0..20 {
            let s = http_json(&self.arena_url, "GET", "/sense", None)
                .map_err(|e| format!("GET /sense failed: {e}"))?;
            let yaw = s["odometry"]["yaw_rad"].as_f64().unwrap_or(0.0);
            let err = wrap_angle(target_yaw - yaw);
            if err.abs() <= 0.05 {
                return Ok(());
            }
            let omega = err.clamp(-max_rate, max_rate);
            let steps = ((err.abs() / omega.abs()) * 100.0).clamp(6.0, 40.0) as u64;
            http_json(
                &self.arena_url,
                "POST",
                "/act/wheel",
                Some(&json!({ "speed_m_s": 0.0, "turn_rad_s": omega, "steps": steps })),
            )
            .map_err(|e| format!("POST /act/wheel failed: {e}"))?;
        }
        Ok(())
    }

    /// Generates a zero-no-op, anti-cheat-clean Pure-Rust Dora 1.1.0 `NanoSkill` `skill_node.rs`
    /// composing atomic services (`perception_node`, `nav_node`, `manip_node`) from recorded ARP motions.
    pub fn generate_skill_source_from_motions(
        title: &str,
        motions: &[RecordedArpMotion],
    ) -> String {
        let mut body = String::new();
        body.push_str(&format!(
            "//! Distilled Pure-Rust Dora 1.1.0 Atomic Skill from ARP `robot-exec/2` session: {title}\n\n"
        ));
        body.push_str("use crate::sdk::NanoSkill;\n\n");
        body.push_str("pub fn run(skill: &NanoSkill) -> Result<(), String> {\n");
        body.push_str("    let _ = skill.sense()?;\n");
        for rec in motions {
            let kind = rec.motion["kind"].as_str().unwrap_or("");
            match kind {
                "perceive" | "observe" => {
                    let colors: Vec<String> = rec.motion["colors"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_str().map(|s| format!("\"{}\"", s.replace('"', ""))))
                        .collect();
                    let colors_lit = if colors.is_empty() {
                        "\"red\", \"blue\"".to_owned()
                    } else {
                        colors.join(", ")
                    };
                    body.push_str(&format!(
                        "    let _ = skill.perceive(&[{colors_lit}], 0.04, &[], false, false)?;\n"
                    ));
                }
                "move_to" => {
                    let x = rec.motion["x_m"]
                        .as_f64()
                        .or_else(|| rec.motion["target_xy"][0].as_f64())
                        .unwrap_or(0.0);
                    let y = rec.motion["y_m"]
                        .as_f64()
                        .or_else(|| rec.motion["target_xy"][1].as_f64())
                        .unwrap_or(0.0);
                    let spd = rec.motion["speed_m_s"].as_f64().unwrap_or(0.16);
                    body.push_str(&format!(
                        "    skill.drive_to_xy([{x:.4}, {y:.4}], {spd:.3}, 0.045)?;\n"
                    ));
                    if let Some(yaw_deg) = rec.motion["yaw_deg"]
                        .as_f64()
                        .or_else(|| rec.motion["yaw_rad"].as_f64().map(|r| r.to_degrees()))
                    {
                        body.push_str(&format!(
                            "    skill.turn_to_yaw({yaw_deg:.2}, 0.65)?;\n"
                        ));
                    }
                }
                "follow_waypoints" => {
                    if let Some(arr) = rec.motion["waypoints"].as_array() {
                        let pts: Vec<String> = arr
                            .iter()
                            .filter_map(|p| Some(format!("[{:.4}, {:.4}]", p[0].as_f64()?, p[1].as_f64()?)))
                            .collect();
                        if !pts.is_empty() {
                            let spd = rec.motion["speed_m_s"].as_f64().unwrap_or(0.15);
                            let tol = rec.motion["tol_m"].as_f64().unwrap_or(0.055);
                            body.push_str(&format!(
                                "    skill.follow_waypoints(&[{}], {spd:.3}, {tol:.3})?;\n",
                                pts.join(", ")
                            ));
                        }
                    }
                }
                "turn_to_yaw" => {
                    let yaw_deg = rec.motion["yaw_deg"]
                        .as_f64()
                        .or_else(|| rec.motion["yaw_rad"].as_f64().map(|r| r.to_degrees()))
                        .unwrap_or(0.0);
                    body.push_str(&format!("    skill.turn_to_yaw({yaw_deg:.2}, 0.65)?;\n"));
                }
                "turn_by" => {
                    let deg = rec.motion["delta_deg"]
                        .as_f64()
                        .or_else(|| rec.motion["delta_rad"].as_f64().map(|r| r.to_degrees()))
                        .unwrap_or(0.0);
                    body.push_str(&format!("    skill.turn_by({deg:.2}, 0.65)?;\n"));
                }
                "drive_distance" => {
                    let d = rec.motion["distance_m"].as_f64().unwrap_or(0.15);
                    let spd = rec.motion["speed_m_s"].as_f64().unwrap_or(0.12);
                    body.push_str(&format!("    skill.drive_distance({d:.4}, {spd:.3})?;\n"));
                }
                "head_look" => {
                    let pan = rec.motion["pan"].as_f64().unwrap_or(0.0);
                    let tilt = rec.motion["tilt"].as_f64().unwrap_or(0.55);
                    body.push_str(&format!("    skill.head_look({pan:.3}, {tilt:.3})?;\n"));
                }
                "arm_named" => {
                    let pose = rec.motion["pose"]
                        .as_str()
                        .or_else(|| rec.motion["name"].as_str())
                        .unwrap_or("nav");
                    match pose.trim().to_ascii_lowercase().as_str() {
                        "observe" => body.push_str("    skill.observe_posture()?;\n"),
                        "carry" => body.push_str("    skill.carry_posture()?;\n"),
                        "home" => body.push_str("    skill.home_posture()?;\n"),
                        _ => body.push_str("    skill.nav_posture()?;\n"),
                    }
                }
                "arm_pose" => {
                    if let Some(xyz) = extract_xyz(&rec.motion, "xyz_m")
                        .or_else(|| extract_xyz(&rec.motion, "target_xyz"))
                    {
                        let mode = rec.motion["mode"].as_str().unwrap_or("down").replace('"', "");
                        let cw = rec.motion["cube_width_m"].as_f64().unwrap_or(0.04);
                        let steps = rec.motion["steps"].as_u64().unwrap_or(75).clamp(10, 250);
                        body.push_str(&format!(
                            "    skill.move_arm_ik([{:.4}, {:.4}, {:.4}], \"{mode}\", {cw:.4}, {steps})?;\n",
                            xyz[0], xyz[1], xyz[2]
                        ));
                    }
                }
                "arm_relative" => {
                    if let Some(dxyz) = extract_xyz(&rec.motion, "delta_xyz_m")
                        .or_else(|| extract_xyz(&rec.motion, "delta_xyz"))
                    {
                        let mode = rec.motion["mode"].as_str().unwrap_or("nearby").replace('"', "");
                        let steps = rec.motion["steps"].as_u64().unwrap_or(65).clamp(10, 250);
                        body.push_str(&format!(
                            "    skill.arm_relative([{:.4}, {:.4}, {:.4}], \"{mode}\", {steps})?;\n",
                            dxyz[0], dxyz[1], dxyz[2]
                        ));
                    }
                }
                "arm_joints" => {
                    let map = rec.motion["joints"]
                        .as_object()
                        .or_else(|| rec.motion["values"].as_object())
                        .or_else(|| rec.motion["targets"].as_object());
                    if let Some(m) = map {
                        let pairs: Vec<String> = m
                            .iter()
                            .filter_map(|(k, v)| {
                                Some(format!("(\"{}\", {:.5})", k.replace('"', ""), v.as_f64()?))
                            })
                            .collect();
                        if !pairs.is_empty() {
                            let steps = rec.motion["steps"].as_u64().unwrap_or(60).clamp(5, 250);
                            body.push_str(&format!(
                                "    skill.set_joints(&[{}], {steps})?;\n",
                                pairs.join(", ")
                            ));
                        }
                    }
                }
                "gripper" => {
                    let arm = rec.motion["arm"].as_str().unwrap_or("left");
                    let target_rad = if let Some(w_m) = rec.motion["width_m"].as_f64() {
                        if w_m <= 0.036 {
                            0.72
                        } else if w_m <= 0.045 {
                            0.55
                        } else {
                            0.42
                        }
                    } else {
                        let opening = rec.motion["opening"]
                            .as_f64()
                            .or_else(|| rec.motion["position"].as_f64())
                            .unwrap_or(1.0)
                            .clamp(0.0, 1.0);
                        0.65 - opening * (0.65 - (-0.295))
                    };
                    if arm.eq_ignore_ascii_case("right") {
                        body.push_str(&format!(
                            "    skill.set_joints(&[(\"right_j6_gripper\", {target_rad:.4})], 45)?;\n"
                        ));
                    } else if target_rad < 0.0 {
                        body.push_str(&format!("    skill.open_gripper({target_rad:.4})?;\n"));
                    } else {
                        body.push_str(&format!("    skill.close_gripper({target_rad:.4})?;\n"));
                    }
                }
                _ => {}
            }
        }
        body.push_str("    skill.stop()?;\n");
        body.push_str("    Ok(())\n");
        body.push_str("}\n");
        body
    }

    /// Exports recorded ARP session steps as a canonical `dorobot.rsi.trajectory/1` JSON document
    /// consumed directly by `dora_skill_factory --rsi --trajectory <path>`.
    pub fn build_rsi_trajectory_json(
        scenario_id: &str,
        outer_agent: &str,
        motions: &[RecordedArpMotion],
    ) -> Value {
        let steps: Vec<Value> = motions
            .iter()
            .enumerate()
            .map(|(idx, rec)| {
                let kind = rec.motion["kind"].as_str().unwrap_or("step");
                let service = match (rec.resource.as_str(), kind) {
                    ("perception", _) | (_, "perceive" | "observe") => "perception_node",
                    ("base", _) | (_, "move_to") => "nav_node",
                    _ => "manip_node",
                };
                let post_odom = rec.outcome_summary["final_odometry"]
                    .as_object()
                    .or_else(|| rec.outcome_summary["odometry"].as_object())
                    .map(|od| {
                        json!([
                            od.get("x_m").and_then(Value::as_f64).unwrap_or(0.0),
                            od.get("y_m").and_then(Value::as_f64).unwrap_or(0.0),
                            od.get("yaw_rad").and_then(Value::as_f64).unwrap_or(0.0),
                        ])
                    });
                json!({
                    "seq": idx + 1,
                    "service": service,
                    "op": kind,
                    "args": rec.motion,
                    "pre_odom": Value::Null,
                    "post_odom": post_odom,
                    "ok": true,
                    "observation_summary": if kind == "perceive" || kind == "observe" {
                        rec.outcome_summary.clone()
                    } else {
                        Value::Null
                    },
                    "wall_ms": 0
                })
            })
            .collect();
        json!({
            "schema": "dorobot.rsi.trajectory/1",
            "scenario_id": scenario_id,
            "outer_agent": outer_agent,
            "steps": steps,
        })
    }
}

impl AgentControllable for ArpExecStore {
    fn snapshot(&self) -> Value {
        json!({
            "state_rev": self.state_rev,
            "robot_id": DEFAULT_ROBOT_ID,
            "schema": "robot-exec/2",
            "arena_url": self.arena_url,
            "control_epoch": self.control_epoch,
            "latched_resources": self.latched_resources,
            "active_sessions": self.sessions.values().filter(|s| s.active).count(),
            "task_count": self.tasks.len(),
            "recorded_motion_count": self.recorded_motions.len(),
        })
    }

    fn state_rev(&self) -> u64 {
        self.state_rev
    }

    fn tool_specs(&self) -> Vec<ToolSpec> {
        let robot_prop = json!({"type": "string", "description": "Robot ID (default: adora-nano-sim)"});
        vec![
            spec_ro(
                "robot_v2_discover",
                "arp",
                "ARP robot-exec/2 discover: list robots served by AISLE Studio's ARP control plane and their component definitions.",
                json!({"type":"object","properties":{"robot_id": robot_prop}}),
            ),
            spec_ro(
                "robot_v2_describe",
                "arp",
                "ARP robot-exec/2 describe: return real sensors (TF/intrinsics), safety envelopes, native capabilities, and hot-registered frozen Dora/MuJoCo skills.",
                json!({"type":"object","properties":{"robot_id": robot_prop}}),
            ),
            spec_ro(
                "robot_v2_capabilities",
                "arp",
                "ARP v2 capability self-description (dorobot.arp.capabilities/2): honest real-hardware sensors, OEM safety envelope, native Dora L2 inner-loop nodes, and dynamically hot-registered frozen skills.",
                json!({"type":"object","properties":{"robot_id": robot_prop}}),
            ),
            spec_mut(
                "robot_v2_refresh_capabilities",
                "arp",
                "Hot-register newly frozen Dora L2 / MuJoCo skills into arp_capabilities.json and return the updated ARP v2 capability manifest without restarting.",
                json!({"type":"object","properties":{"robot_id": robot_prop}}),
            ),
            spec_ro(
                "robot_v2_read_state",
                "arp",
                "ARP robot-exec/2 read_state: live odometry, joint encoders, wheel_guard status, control_epoch, and stop latch state.",
                json!({"type":"object","properties":{"robot_id": robot_prop}}),
            ),
            spec_ro(
                "robot_v2_observe",
                "arp",
                "ARP visual observation: capture live onboard camera keyframes (head, left_wrist, right_wrist, observer) as MCP image blocks with capture_utc_ns timestamp, live pose, and optional RGB object detections.",
                json!({
                    "type": "object",
                    "properties": {
                        "robot_id": robot_prop,
                        "cameras": {"type": "array", "items": {"type": "string"}, "description": "Camera names: head, left_wrist, right_wrist, observer (default: [\"head\", \"left_wrist\"])"},
                        "max_side": {"type": "integer", "description": "Max image dimension in px (default: 448)"},
                        "detect_colors": {"type": "array", "items": {"type": "string"}, "description": "Optional color names (e.g. [\"red\", \"blue\"]) to run onboard RGB detection"}
                    }
                }),
            ),
            spec_mut(
                "robot_v2_open_session",
                "arp",
                "ARP robot-exec/2 open_session: open a robot control session with idle deadman lease (keepalive_idle_s). Supports dry_run.",
                json!({
                    "type": "object",
                    "properties": {
                        "robot_id": robot_prop,
                        "keepalive_idle_s": {"type": "number", "description": "Idle lease timeout in seconds (default 60)"},
                        "dry_run": {"type": "boolean"}
                    }
                }),
            ),
            spec_mut(
                "robot_v2_claim",
                "arp",
                "ARP robot-exec/2 claim: claim resources in canonical lock order base < arm < gripper (all-or-none). Supports dry_run.",
                json!({
                    "type": "object",
                    "properties": {
                        "robot_id": robot_prop,
                        "session_id": {"type": "string"},
                        "resources": {"type": "array", "items": {"type": "string"}},
                        "dry_run": {"type": "boolean"}
                    },
                    "required": ["session_id", "resources"]
                }),
            ),
            spec_mut(
                "robot_v2_heartbeat",
                "arp",
                "ARP robot-exec/2 heartbeat: renew session liveness with strictly increasing sequence. Refuses dry_run.",
                json!({
                    "type": "object",
                    "properties": {
                        "robot_id": robot_prop,
                        "session_id": {"type": "string"},
                        "sequence": {"type": "integer"},
                        "dry_run": {"type": "boolean"}
                    },
                    "required": ["session_id", "sequence"]
                }),
            ),
            spec_ro(
                "robot_v2_get_session",
                "arp",
                "ARP robot-exec/2 get_session: inspect session claims, epoch, and liveness.",
                json!({
                    "type": "object",
                    "properties": {"robot_id": robot_prop, "session_id": {"type": "string"}},
                    "required": ["session_id"]
                }),
            ),
            spec_mut(
                "robot_v2_release_session",
                "arp",
                "ARP robot-exec/2 release_session: revoke claims and safe-stop claimed resources. Refuses dry_run.",
                json!({
                    "type": "object",
                    "properties": {"robot_id": robot_prop, "session_id": {"type": "string"}, "dry_run": {"type": "boolean"}},
                    "required": ["session_id"]
                }),
            ),
            spec_compute(
                "robot_v2_submit_motion",
                "arp",
                "ARP robot-exec/2 submit_motion: execute an idempotent motion on base (move_to), arm (arm_named, arm_joints, arm_pose, arm_relative), or gripper (gripper). For arm_pose, xyz_m is in base_link frame (+X forward, +Y left, +Z up; base_link is at z_world=0.036m). Safe floor-grasp targets lie in x=[0.29,0.36], y=[0.18,0.26], z=[-0.015,0.025]; self-colliding IK/joint commands are rejected. Supports plan_only and dry_run.",
                json!({
                    "type": "object",
                    "properties": {
                        "robot_id": robot_prop,
                        "session_id": {"type": "string"},
                        "resource": {"type": "string", "enum": ["base", "arm", "gripper"]},
                        "request_id": {"type": "string"},
                        "control_epoch": {"type": "integer"},
                        "plan_only": {"type": "boolean"},
                        "dry_run": {"type": "boolean"},
                        "motion": {"type": "object"}
                    },
                    "required": ["session_id", "resource", "request_id", "motion"]
                }),
                "Executes a safe ARP robot-exec/2 motion on Adora Nano simulation",
            ),
            spec_ro(
                "robot_v2_lookup_submission",
                "arp",
                "ARP robot-exec/2 lookup_submission: look up the task created for a given idempotency request_id.",
                json!({
                    "type": "object",
                    "properties": {"robot_id": robot_prop, "request_id": {"type": "string"}},
                    "required": ["request_id"]
                }),
            ),
            spec_ro(
                "robot_v2_get_task",
                "arp",
                "ARP robot-exec/2 get_task: return task phase, result, and error.",
                json!({
                    "type": "object",
                    "properties": {"robot_id": robot_prop, "task_id": {"type": "string"}},
                    "required": ["task_id"]
                }),
            ),
            spec_mut(
                "robot_v2_request_cancel",
                "arp",
                "ARP robot-exec/2 request_cancel: request cancellation of a task. Refuses dry_run.",
                json!({
                    "type": "object",
                    "properties": {"robot_id": robot_prop, "task_id": {"type": "string"}, "dry_run": {"type": "boolean"}},
                    "required": ["task_id"]
                }),
            ),
            spec_mut(
                "robot_v2_stop",
                "arp",
                "ARP robot-exec/2 stop: latch software stop on {\"robot\": true} or {\"resource\": r}, revoke claims, and call /act/stop. Refuses dry_run. Software stop is not hardware e-stop.",
                json!({
                    "type": "object",
                    "properties": {
                        "robot_id": robot_prop,
                        "scope": {"type": "object"},
                        "stop_request_id": {"type": "string"},
                        "dry_run": {"type": "boolean"}
                    },
                    "required": ["scope"]
                }),
            ),
            spec_ro(
                "robot_v2_get_stop",
                "arp",
                "ARP robot-exec/2 get_stop: inspect a stop record or current latched resources.",
                json!({
                    "type": "object",
                    "properties": {"robot_id": robot_prop, "stop_request_id": {"type": "string"}}
                }),
            ),
            spec_mut(
                "robot_v2_rearm",
                "arp",
                "ARP robot-exec/2 rearm: clear software stop latch using matching expected_epoch. Never releases a hardware e-stop. Supports dry_run.",
                json!({
                    "type": "object",
                    "properties": {
                        "robot_id": robot_prop,
                        "resource": {"type": "string"},
                        "expected_epoch": {"type": "integer"},
                        "reason": {"type": "string"},
                        "dry_run": {"type": "boolean"}
                    },
                    "required": ["expected_epoch"]
                }),
            ),
            spec_mut(
                "robot_v2_sync_scene",
                "arp",
                "Load the current AISLE Studio Scene Editor room (nexus-env.json) into the ARP simulation arena via POST /reset.",
                json!({
                    "type": "object",
                    "properties": {
                        "robot_start": {"type": "array", "items": {"type": "number"}}
                    }
                }),
            ),
            spec_compute(
                "robot_v2_exec",
                "arp",
                "Host-managed ARP robot-exec/2 motion executor: automatically manages session/claims (base < arm < gripper) and executes a motion on base (move_to), arm (arm_named, arm_joints, arm_pose, arm_relative), or gripper (gripper). Enforces stop-latch, control_epoch, and self-collision limits.",
                json!({
                    "type": "object",
                    "properties": {
                        "robot_id": robot_prop,
                        "resource": {"type": "string", "enum": ["base", "arm", "gripper"]},
                        "motion": {"type": "object"},
                        "request_id": {"type": "string", "description": "Optional idempotency key (auto-generated if omitted)"},
                        "plan_only": {"type": "boolean"},
                        "dry_run": {"type": "boolean"}
                    },
                    "required": ["resource", "motion"]
                }),
                "Executes a safe host-managed ARP robot-exec/2 motion on Adora Nano simulation",
            ),
            spec_ro(
                "robot_v2_rsi_status",
                "arp",
                "Poll status and Gate verification report of a background robot_v2_run_auto_rsi or robot_v2_distill_skill job (or list all jobs if job_id is omitted).",
                json!({
                    "type": "object",
                    "properties": {
                        "job_id": {"type": "string", "description": "Optional job_id returned by robot_v2_run_auto_rsi or robot_v2_distill_skill"}
                    }
                }),
            ),
            spec_compute(
                "robot_v2_distill_skill",
                "arp",
                "Distill the current ARP session's recorded trajectory into a 5-node atomic Dora 1.1.0 skill AND automatically run multi-trial same-simulation Gate verification (freezing ONLY when pass_rate >= gate_ratio).",
                json!({
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "title": {"type": "string"},
                        "instruction": {"type": "string"},
                        "verify_gate": {"type": "boolean", "description": "Run real Dora 1.1.0 multi-trial same-sim Gate verification (default: true). When false, saves as unverified draft."},
                        "gate_trials": {"type": "integer", "description": "Number of Gate simulation trials (default: 3)"},
                        "gate_ratio": {"type": "number", "description": "Minimum pass ratio in (0, 1] required to freeze (default: 0.80)"},
                        "perturb_xy_m": {"type": "number", "description": "Deterministic XY perturbation in meters on trials 2..N (default: 0.02)"},
                        "outer_agent": {"type": "string", "description": "Agent for closed-loop generalization/repair: codex | agy | claude | octos"},
                        "distill_mode": {"type": "string", "description": "auto (agent closed-loop generalization) | deterministic (direct trajectory compile)"},
                        "judge_predicates": {"type": "array", "description": "Optional explicit simulator judge predicates; auto-inferred from scene + eval if omitted"}
                    },
                    "required": ["id", "title"]
                }),
                "Distills recorded ARP trajectory into atomic Dora 1.1.0 services and verifies multi-trial Gate",
            ),
            spec_compute(
                "robot_v2_run_auto_rsi",
                "arp",
                "Run the complete 5-stage Full-Auto Gate RSI loop (Phase 1 Agent Exploration -> Phase 2 Atomic Dora 1.1.0 Service Distillation -> Phase 3 Multi-Trial Same-Sim Gate -> Phase 4 Auto-Repair -> Phase 5 Auto-Freeze) on a Dora Factory scenario.",
                json!({
                    "type": "object",
                    "properties": {
                        "scenario_id": {"type": "string", "description": "Scenario ID in Dora Skill Factory (or active imported scene)"},
                        "outer_agent": {"type": "string", "description": "codex | agy | claude | octos (default: codex)"},
                        "gate_trials": {"type": "integer", "description": "Number of same-sim Gate trials (default: 5)"},
                        "gate_ratio": {"type": "number", "description": "Required Gate pass ratio (default: 0.80)"},
                        "perturb_xy_m": {"type": "number", "description": "Deterministic XY jitter on Gate trials 2..N (default: 0.02)"},
                        "max_rounds": {"type": "integer", "description": "Maximum Gate repair iterations (default: 4)"}
                    },
                    "required": ["scenario_id"]
                }),
                "Runs full-auto 5-stage Gate RSI loop (Explore -> Atomic Dora -> Multi-Trial Gate -> Freeze)",
            ),
        ]
    }

    fn execute_command(&mut self, cmd: &AgentCommand) -> Result<CommandResult, AgentError> {
        self.sweep_expired_sessions();
        let mut inv = UiInvalidation {
            pages: vec!["aisle_run".into()],
            refresh_pipeline_badges: false,
            refresh_viewport: false,
        };
        let dry_run = cmd
            .args
            .get("dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let payload = match cmd.op.as_str() {
            "robot_v2_discover" => {
                let _ = Self::validate_robot_id(&cmd.args, true)?;
                json!({
                    "status": "ok",
                    "schema": "robot-exec/2",
                    "robots": [self.robot_definition()],
                    "control_epoch": self.control_epoch,
                    "context": self.active_context_json(),
                })
            }
            "robot_v2_describe" => {
                let _ = Self::validate_robot_id(&cmd.args, false)?;
                json!({
                    "status": "ok",
                    "definition": self.robot_definition(),
                    "control_epoch": self.control_epoch,
                    "latched_resources": self.latched_resources,
                })
            }
            "robot_v2_capabilities" => {
                let _ = Self::validate_robot_id(&cmd.args, false)?;
                let manifest = self.live_arp_manifest();
                json!({
                    "status": "ok",
                    "manifest": manifest,
                    "control_epoch": self.control_epoch,
                    "latched_resources": self.latched_resources,
                })
            }
            "robot_v2_refresh_capabilities" => {
                let _ = Self::validate_robot_id(&cmd.args, false)?;
                let dirs = self.skill_registry_dirs();
                let refs: Vec<&std::path::Path> = dirs.iter().map(PathBuf::as_path).collect();
                let user_factory = dora_factory::user_factory_dir_in(&self.aisle_root);
                let (path, manifest) = write_arp_capabilities_registry(&user_factory, &refs)
                    .map_err(|e| AgentError::Protocol(format!("Hot-register ARP capabilities failed: {e}")))?;
                self.state_rev += 1;
                inv.refresh_pipeline_badges = true;
                json!({
                    "status": "ok",
                    "registry_path": path.display().to_string(),
                    "registered_skill_count": manifest.registered_skills.len(),
                    "manifest": manifest,
                })
            }
            "robot_v2_read_state" => {
                let robot_id = Self::validate_robot_id(&cmd.args, false)?;
                self.ensure_arena_online()?;
                let sense = http_json(&self.arena_url, "GET", "/sense", None)
                    .map_err(|e| AgentError::Protocol(format!("GET /sense failed: {e}")))?;
                json!({
                    "status": "ok",
                    "robot_id": robot_id,
                    "schema": "robot-exec/2",
                    "control_epoch": self.control_epoch,
                    "capture_utc_ns": Self::utc_now_ns().to_string(),
                    "latched_resources": self.latched_resources,
                    "context": self.active_context_json(),
                    "state": sense,
                })
            }
            "robot_v2_observe" => {
                let robot_id = Self::validate_robot_id(&cmd.args, false)?;
                self.ensure_arena_online()?;
                let cameras: Vec<String> = cmd
                    .args
                    .get("cameras")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
                            .collect::<Vec<_>>()
                    })
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| vec!["head".into(), "left_wrist".into()]);
                let max_side = cmd
                    .args
                    .get("max_side")
                    .and_then(Value::as_u64)
                    .unwrap_or(448)
                    .clamp(128, 1280) as u32;
                let sense = http_json(&self.arena_url, "GET", "/sense", None)
                    .map_err(|e| AgentError::Protocol(format!("GET /sense failed: {e}")))?;
                let capture_utc_ns = Self::utc_now_ns();
                let mut mcp_images = Vec::new();
                let mut cam_meta = Vec::new();
                for cam in &cameras {
                    let safe_cam = match cam.as_str() {
                        "head" | "left_wrist" | "right_wrist" | "observer" => cam.as_str(),
                        other => {
                            return Err(AgentError::InvalidArgs(format!(
                                "Unknown camera '{other}' (expected head, left_wrist, right_wrist, observer)"
                            )))
                        }
                    };
                    let raw_png =
                        http_bytes(&self.arena_url, "GET", &format!("/camera/{safe_cam}.png"), None)
                            .map_err(|e| {
                                AgentError::Protocol(format!("GET /camera/{safe_cam}.png failed: {e}"))
                            })?;
                    let (png_bytes, w, h) = downscale_png_if_needed(&raw_png, max_side);
                    mcp_images.push(json!({
                        "label": safe_cam,
                        "mime_type": "image/png",
                        "data_base64": encode_base64(&png_bytes),
                    }));
                    cam_meta.push(json!({
                        "camera": safe_cam,
                        "width": w,
                        "height": h,
                        "bytes": png_bytes.len(),
                    }));
                }
                let detections = cmd
                    .args
                    .get("detect_colors")
                    .and_then(Value::as_array)
                    .filter(|a| !a.is_empty())
                    .and_then(|colors| {
                        http_json(
                            &self.arena_url,
                            "POST",
                            "/vision/detect",
                            Some(&json!({ "colors": colors })),
                        )
                        .ok()
                    });
                if let Some(det_val) = &detections {
                    self.recorded_motions.push(RecordedArpMotion {
                        task_id: format!("obs-{:05}", self.recorded_motions.len() + 1),
                        resource: "perception".into(),
                        motion: json!({
                            "kind": "perceive",
                            "colors": cmd.args.get("detect_colors").cloned().unwrap_or_else(|| json!([])),
                        }),
                        outcome_summary: json!({
                            "odometry": sense["odometry"],
                            "cubes": det_val["cubes"],
                            "table_edge": det_val["table_edge"],
                        }),
                    });
                }
                json!({
                    "status": "ok",
                    "robot_id": robot_id,
                    "capture_utc_ns": capture_utc_ns.to_string(),
                    "control_epoch": self.control_epoch,
                    "context": self.active_context_json(),
                    "cameras": cam_meta,
                    "odometry": sense["odometry"],
                    "wheel_guard": sense["wheel_guard"],
                    "detections": detections,
                    "_mcp_images": mcp_images,
                })
            }
            "robot_v2_open_session" => {
                let robot_id = Self::validate_robot_id(&cmd.args, false)?;
                let keepalive_idle_s = cmd
                    .args
                    .get("keepalive_idle_s")
                    .and_then(Value::as_f64)
                    .unwrap_or(DEFAULT_KEEPALIVE_IDLE_S)
                    .clamp(5.0, 600.0);
                if dry_run {
                    json!({
                        "status": "ok",
                        "dry_run": true,
                        "would_open": {
                            "robot_id": robot_id,
                            "keepalive_idle_s": keepalive_idle_s,
                            "control_epoch": self.control_epoch,
                        }
                    })
                } else {
                    let id = format!("sess-{:04}", self.next_session);
                    self.next_session += 1;
                    let sess = ArpSession {
                        session_id: id.clone(),
                        robot_id,
                        control_epoch: self.control_epoch,
                        claimed_resources: Vec::new(),
                        heartbeat_sequence: 0,
                        keepalive_idle_s,
                        active: true,
                        last_touch: Some(Instant::now()),
                    };
                    let val = serde_json::to_value(&sess).unwrap_or_else(|_| json!({}));
                    self.sessions.insert(id, sess);
                    self.state_rev += 1;
                    json!({ "status": "ok", "session": val })
                }
            }
            "robot_v2_claim" => {
                let _ = Self::validate_robot_id(&cmd.args, false)?;
                let sid = cmd
                    .args
                    .get("session_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AgentError::InvalidArgs("missing `session_id`".into()))?;
                let resources: Vec<String> = cmd
                    .args
                    .get("resources")
                    .and_then(Value::as_array)
                    .ok_or_else(|| AgentError::InvalidArgs("missing `resources` array".into()))?
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                let ordered = Self::validate_resource_order(&resources)?;
                // Verify session exists and is active.
                if !self.sessions.get(sid).is_some_and(|s| s.active) {
                    return Err(AgentError::InvalidArgs(format!(
                        "Session '{sid}' not found or inactive"
                    )));
                }
                // Check latched stops and competing claims (all-or-none).
                for r in &ordered {
                    if let Some(reason) = self.latched_resources.get(r) {
                        return Err(AgentError::InvalidArgs(format!(
                            "Resource '{r}' is stop-latched ({reason}); call robot_v2_rearm with expected_epoch={}",
                            self.control_epoch
                        )));
                    }
                    if let Some(holder) = self
                        .sessions
                        .values()
                        .find(|s| s.active && s.session_id != sid && s.claimed_resources.contains(r))
                    {
                        return Err(AgentError::InvalidArgs(format!(
                            "Resource '{r}' already claimed by session '{}'",
                            holder.session_id
                        )));
                    }
                }
                if dry_run {
                    json!({
                        "status": "ok",
                        "dry_run": true,
                        "session_id": sid,
                        "would_claim": ordered,
                        "control_epoch": self.control_epoch,
                    })
                } else {
                    let s = self.sessions.get_mut(sid).unwrap();
                    s.claimed_resources = ordered.clone();
                    s.control_epoch = self.control_epoch;
                    s.last_touch = Some(Instant::now());
                    let val = serde_json::to_value(s).unwrap_or_else(|_| json!({}));
                    self.state_rev += 1;
                    json!({ "status": "ok", "session": val })
                }
            }
            "robot_v2_heartbeat" => {
                if dry_run {
                    return Err(AgentError::InvalidArgs(
                        "robot_v2_heartbeat refuses `dry_run: true`".into(),
                    ));
                }
                let sid = cmd
                    .args
                    .get("session_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AgentError::InvalidArgs("missing `session_id`".into()))?;
                let seq = cmd
                    .args
                    .get("sequence")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| AgentError::InvalidArgs("missing integer `sequence`".into()))?;
                let s = self
                    .sessions
                    .get_mut(sid)
                    .filter(|s| s.active)
                    .ok_or_else(|| AgentError::InvalidArgs(format!("Session '{sid}' not active")))?;
                if seq <= s.heartbeat_sequence {
                    return Err(AgentError::InvalidArgs(format!(
                        "Heartbeat sequence must strictly increase (got {seq}, last {})",
                        s.heartbeat_sequence
                    )));
                }
                s.heartbeat_sequence = seq;
                s.last_touch = Some(Instant::now());
                json!({
                    "status": "ok",
                    "session_id": sid,
                    "sequence": seq,
                    "control_epoch": s.control_epoch,
                })
            }
            "robot_v2_get_session" => {
                let sid = cmd
                    .args
                    .get("session_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AgentError::InvalidArgs("missing `session_id`".into()))?;
                let s = self
                    .sessions
                    .get(sid)
                    .ok_or_else(|| AgentError::InvalidArgs(format!("Session '{sid}' not found")))?;
                json!({ "status": "ok", "session": s })
            }
            "robot_v2_release_session" => {
                if dry_run {
                    return Err(AgentError::InvalidArgs(
                        "robot_v2_release_session refuses `dry_run: true`".into(),
                    ));
                }
                let sid = cmd
                    .args
                    .get("session_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AgentError::InvalidArgs("missing `session_id`".into()))?;
                let s = self
                    .sessions
                    .get_mut(sid)
                    .ok_or_else(|| AgentError::InvalidArgs(format!("Session '{sid}' not found")))?;
                let released = std::mem::take(&mut s.claimed_resources);
                s.active = false;
                if !released.is_empty() {
                    let _ = http_json(&self.arena_url, "POST", "/act/stop", Some(&json!({})));
                }
                self.state_rev += 1;
                json!({
                    "status": "ok",
                    "session_id": sid,
                    "released_resources": released,
                })
            }
            "robot_v2_exec" => {
                let robot_id = Self::validate_robot_id(&cmd.args, false)?;
                let resource = cmd
                    .args
                    .get("resource")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .ok_or_else(|| AgentError::InvalidArgs("missing `resource`".into()))?;
                if let Some(reason) = self.latched_resources.get(&resource) {
                    return Err(AgentError::InvalidArgs(format!(
                        "Resource '{resource}' is stop-latched ({reason}); call robot_v2_rearm with expected_epoch={}",
                        self.control_epoch
                    )));
                }
                // Reuse an active session holding `resource`, or open/claim a host-managed session
                // in canonical lock order (`base < arm < gripper`).
                let sid = if let Some(existing_id) = self
                    .sessions
                    .values()
                    .find(|s| s.active && s.claimed_resources.contains(&resource))
                    .map(|s| s.session_id.clone())
                {
                    if let Some(s) = self.sessions.get_mut(&existing_id) {
                        s.last_touch = Some(Instant::now());
                    }
                    existing_id
                } else {
                    let existing_empty = self
                        .sessions
                        .values()
                        .find(|s| s.active && s.claimed_resources.is_empty())
                        .map(|s| s.session_id.clone());
                    let sid = if let Some(id) = existing_empty {
                        id
                    } else {
                        let id = format!("sess-{:04}", self.next_session);
                        self.next_session += 1;
                        self.sessions.insert(
                            id.clone(),
                            ArpSession {
                                session_id: id.clone(),
                                robot_id: robot_id.clone(),
                                control_epoch: self.control_epoch,
                                claimed_resources: Vec::new(),
                                heartbeat_sequence: 0,
                                keepalive_idle_s: 300.0,
                                active: true,
                                last_touch: Some(Instant::now()),
                            },
                        );
                        id
                    };
                    // Claim all unlatched/unclaimed resources in canonical order (`base < arm < gripper`).
                    let mut to_claim: Vec<String> = Vec::new();
                    for &r in &RESOURCE_ORDER {
                        let r_s = r.to_owned();
                        let latched = self.latched_resources.contains_key(&r_s);
                        let held_by_other = self
                            .sessions
                            .values()
                            .any(|s| s.active && s.session_id != sid && s.claimed_resources.contains(&r_s));
                        if !latched && !held_by_other {
                            to_claim.push(r_s);
                        }
                    }
                    if !to_claim.contains(&resource) {
                        return Err(AgentError::InvalidArgs(format!(
                            "Resource '{resource}' is currently unavailable (held by another active session or stop-latched)"
                        )));
                    }
                    if let Some(s) = self.sessions.get_mut(&sid) {
                        s.claimed_resources = to_claim;
                        s.control_epoch = self.control_epoch;
                        s.last_touch = Some(Instant::now());
                    }
                    sid
                };
                let req_id = cmd
                    .args
                    .get("request_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("auto-exec-{}-{}", self.state_rev, self.next_task));
                let mut forwarded_args = cmd.args.as_object().cloned().unwrap_or_default();
                forwarded_args.insert("session_id".into(), Value::String(sid));
                forwarded_args.insert("request_id".into(), Value::String(req_id));
                let mut forwarded = cmd.clone();
                forwarded.op = "robot_v2_submit_motion".into();
                forwarded.args = Value::Object(forwarded_args);
                return self.execute_command(&forwarded);
            }
            "robot_v2_rsi_status" => {
                inv.refresh_pipeline_badges = false;
                inv.refresh_viewport = false;
                let jobs = self.rsi_jobs.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(jid) = cmd.args.get("job_id").and_then(Value::as_str) {
                    let job = jobs.get(jid).cloned().ok_or_else(|| {
                        AgentError::InvalidArgs(format!("Unknown RSI job_id '{jid}'"))
                    })?;
                    json!({ "status": "ok", "job": job })
                } else {
                    let list: Vec<Value> = jobs.values().cloned().collect();
                    json!({ "status": "ok", "jobs": list })
                }
            }
            "robot_v2_submit_motion" => {
                let robot_id = Self::validate_robot_id(&cmd.args, false)?;
                let sid = cmd
                    .args
                    .get("session_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AgentError::InvalidArgs("missing `session_id`".into()))?;
                let resource = cmd
                    .args
                    .get("resource")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .ok_or_else(|| AgentError::InvalidArgs("missing `resource`".into()))?;
                let request_id = cmd
                    .args
                    .get("request_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| AgentError::InvalidArgs("missing `request_id`".into()))?;
                let motion = cmd
                    .args
                    .get("motion")
                    .filter(|v| v.is_object())
                    .ok_or_else(|| AgentError::InvalidArgs("missing `motion` object".into()))?;
                let plan_only = cmd
                    .args
                    .get("plan_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                // Deduplication precedes rate limiting & execution!
                if let Some(existing_task_id) = self.request_index.get(request_id) {
                    if let Some(task) = self.tasks.get(existing_task_id) {
                        return Ok(CommandResult {
                            payload: json!({
                                "status": "ok",
                                "deduplicated": true,
                                "task": task,
                            }),
                            state_rev: self.state_rev,
                            invalidation: inv,
                        });
                    }
                }

                // Validate session, claim, stop latch, and control_epoch fencing.
                let sess = self
                    .sessions
                    .get(sid)
                    .filter(|s| s.active)
                    .ok_or_else(|| AgentError::InvalidArgs(format!("Session '{sid}' not active")))?;
                if !sess.claimed_resources.contains(&resource) {
                    return Err(AgentError::InvalidArgs(format!(
                        "Session '{sid}' has not claimed resource '{resource}'"
                    )));
                }
                if let Some(reason) = self.latched_resources.get(&resource) {
                    return Err(AgentError::InvalidArgs(format!(
                        "Resource '{resource}' is stop-latched ({reason}); rearm first"
                    )));
                }
                if let Some(epoch) = cmd.args.get("control_epoch").and_then(Value::as_u64) {
                    if epoch != self.control_epoch {
                        return Err(AgentError::InvalidArgs(format!(
                            "Stale control_epoch {epoch} (current {})",
                            self.control_epoch
                        )));
                    }
                }

                if dry_run {
                    json!({
                        "status": "ok",
                        "dry_run": true,
                        "robot_id": robot_id,
                        "session_id": sid,
                        "resource": resource,
                        "request_id": request_id,
                        "control_epoch": self.control_epoch,
                        "plan_only": plan_only,
                        "motion": motion,
                    })
                } else {
                    if !self.rate_limiter.take() {
                        return Err(AgentError::InvalidArgs("RATE_LIMITED: motion quota exceeded".into()));
                    }
                    if let Some(s) = self.sessions.get_mut(sid) {
                        s.last_touch = Some(Instant::now());
                    }
                    self.ensure_arena_online()?;
                    let task_id = format!("task-{:05}", self.next_task);
                    self.next_task += 1;
                    let exec_res = self.execute_motion_on_arena(&resource, motion, plan_only);
                    let record = match exec_res {
                        Ok(res_val) => {
                            if !plan_only {
                                self.recorded_motions.push(RecordedArpMotion {
                                    task_id: task_id.clone(),
                                    resource: resource.clone(),
                                    motion: motion.clone(),
                                    outcome_summary: res_val.clone(),
                                });
                            }
                            ArpTaskRecord {
                                task_id: task_id.clone(),
                                request_id: request_id.to_owned(),
                                robot_id,
                                session_id: sid.to_owned(),
                                resource,
                                control_epoch: self.control_epoch,
                                motion: motion.clone(),
                                plan_only,
                                phase: "SUCCEEDED".into(),
                                result: res_val,
                                error: None,
                            }
                        }
                        Err(err_msg) => ArpTaskRecord {
                            task_id: task_id.clone(),
                            request_id: request_id.to_owned(),
                            robot_id,
                            session_id: sid.to_owned(),
                            resource,
                            control_epoch: self.control_epoch,
                            motion: motion.clone(),
                            plan_only,
                            phase: "FAILED".into(),
                            result: Value::Null,
                            error: Some(json!({ "code": "BACKEND_ABORTED", "detail": err_msg })),
                        },
                    };
                    let out = serde_json::to_value(&record).unwrap_or_else(|_| json!({}));
                    self.request_index.insert(request_id.to_owned(), task_id.clone());
                    self.tasks.insert(task_id, record);
                    self.state_rev += 1;
                    json!({ "status": "ok", "task": out })
                }
            }
            "robot_v2_lookup_submission" => {
                let req_id = cmd
                    .args
                    .get("request_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AgentError::InvalidArgs("missing `request_id`".into()))?;
                let task = self
                    .request_index
                    .get(req_id)
                    .and_then(|tid| self.tasks.get(tid));
                json!({ "status": "ok", "request_id": req_id, "task": task })
            }
            "robot_v2_get_task" => {
                let tid = cmd
                    .args
                    .get("task_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AgentError::InvalidArgs("missing `task_id`".into()))?;
                let task = self
                    .tasks
                    .get(tid)
                    .ok_or_else(|| AgentError::InvalidArgs(format!("Task '{tid}' not found")))?;
                json!({ "status": "ok", "task": task })
            }
            "robot_v2_request_cancel" => {
                if dry_run {
                    return Err(AgentError::InvalidArgs(
                        "robot_v2_request_cancel refuses `dry_run: true`".into(),
                    ));
                }
                let tid = cmd
                    .args
                    .get("task_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AgentError::InvalidArgs("missing `task_id`".into()))?;
                let _ = http_json(&self.arena_url, "POST", "/act/stop", Some(&json!({})));
                let task = self
                    .tasks
                    .get(tid)
                    .ok_or_else(|| AgentError::InvalidArgs(format!("Task '{tid}' not found")))?;
                json!({ "status": "ok", "task": task })
            }
            "robot_v2_stop" => {
                if dry_run {
                    return Err(AgentError::InvalidArgs(
                        "robot_v2_stop refuses `dry_run: true`".into(),
                    ));
                }
                let robot_id = Self::validate_robot_id(&cmd.args, false)?;
                let scope = cmd
                    .args
                    .get("scope")
                    .cloned()
                    .unwrap_or_else(|| json!({"robot": true}));
                let stop_id = cmd
                    .args
                    .get("stop_request_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("stop-{}", Self::utc_now_ns()));
                let affected: Vec<String> = if scope.get("robot").and_then(Value::as_bool) == Some(true) {
                    RESOURCE_ORDER.iter().map(|s| (*s).to_owned()).collect()
                } else if let Some(res) = scope.get("resource").and_then(Value::as_str) {
                    let r = res.trim().to_ascii_lowercase();
                    if !RESOURCE_ORDER.contains(&r.as_str()) {
                        return Err(AgentError::InvalidArgs(format!("Unknown stop resource '{res}'")));
                    }
                    vec![r]
                } else {
                    RESOURCE_ORDER.iter().map(|s| (*s).to_owned()).collect()
                };
                self.control_epoch += 1;
                for r in &affected {
                    self.latched_resources
                        .insert(r.clone(), format!("stop:{stop_id}"));
                }
                for s in self.sessions.values_mut() {
                    if s.claimed_resources.iter().any(|r| affected.contains(r)) {
                        s.claimed_resources.clear();
                        s.active = false;
                    }
                }
                let _ = http_json(&self.arena_url, "POST", "/act/stop", Some(&json!({})));
                let rec = ArpStopRecord {
                    stop_request_id: stop_id.clone(),
                    robot_id,
                    scope,
                    affected_resources: affected,
                    control_epoch_after: self.control_epoch,
                    timestamp_utc_ns: Self::utc_now_ns(),
                };
                let val = serde_json::to_value(&rec).unwrap_or_else(|_| json!({}));
                self.stops.insert(stop_id, rec);
                self.state_rev += 1;
                json!({
                    "status": "ok",
                    "stop": val,
                    "note": "Software stop applied. Stop is not a hardware e-stop."
                })
            }
            "robot_v2_get_stop" => {
                let stop_rec = cmd
                    .args
                    .get("stop_request_id")
                    .and_then(Value::as_str)
                    .and_then(|id| self.stops.get(id));
                json!({
                    "status": "ok",
                    "stop": stop_rec,
                    "control_epoch": self.control_epoch,
                    "latched_resources": self.latched_resources,
                })
            }
            "robot_v2_rearm" => {
                let expected = cmd
                    .args
                    .get("expected_epoch")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| AgentError::InvalidArgs("missing integer `expected_epoch`".into()))?;
                if expected != self.control_epoch {
                    return Err(AgentError::InvalidArgs(format!(
                        "expected_epoch mismatch: got {expected}, current control_epoch is {}",
                        self.control_epoch
                    )));
                }
                let resource_opt = cmd
                    .args
                    .get("resource")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase());
                if dry_run {
                    json!({
                        "status": "ok",
                        "dry_run": true,
                        "expected_epoch": expected,
                        "resource": resource_opt,
                    })
                } else {
                    if let Some(res) = resource_opt {
                        self.latched_resources.remove(&res);
                    } else {
                        self.latched_resources.clear();
                    }
                    self.control_epoch += 1;
                    self.state_rev += 1;
                    json!({
                        "status": "ok",
                        "control_epoch": self.control_epoch,
                        "latched_resources": self.latched_resources,
                        "note": "Software stop cleared; this never releases a hardware e-stop."
                    })
                }
            }
            "robot_v2_sync_scene" => {
                self.ensure_arena_online()?;
                let start = cmd.args.get("robot_start").and_then(|v| {
                    let a = v.as_array()?;
                    if a.len() >= 2 {
                        Some([
                            a[0].as_f64().unwrap_or(0.0),
                            a[1].as_f64().unwrap_or(0.0),
                            a.get(2).and_then(Value::as_f64).unwrap_or(0.0),
                        ])
                    } else {
                        None
                    }
                });
                let ack = self.sync_scene_from_studio_env(start)?;
                if let Ok(bytes) = fs::read(self.aisle_root.join("nexus-env.json")) {
                    self.loaded_scene_sha = Some(format!("{:x}", Sha256::digest(&bytes)));
                }
                self.recorded_motions.clear();
                self.state_rev += 1;
                json!({ "status": "ok", "reset": ack, "context": self.active_context_json() })
            }
            "robot_v2_distill_skill" => {
                let raw_id = cmd
                    .args
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        let survey = Survey::new(self.aisle_root.join("survey"));
                        survey
                            .active_saved_task_for("Nano")
                            .map(|t| format!("task_{}", t.id.replace('-', "_")))
                    })
                    .ok_or_else(|| AgentError::InvalidArgs("missing `id` (and no active Studio task found)".into()))?;
                let id = dora_factory::sanitize_scenario_id(&raw_id);
                if id.is_empty() {
                    return Err(AgentError::InvalidArgs("Invalid scenario `id`".into()));
                }
                let title = cmd
                    .args
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(&id)
                    .to_owned();
                let instruction = cmd
                    .args
                    .get("instruction")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        Survey::new(self.aisle_root.join("survey"))
                            .active_bound_task_for("Nano")
                            .ok()
                            .flatten()
                            .map(|b| b.instruction)
                            .unwrap_or_else(|| title.clone())
                    });
                if self.recorded_motions.is_empty() {
                    return Err(AgentError::InvalidArgs(
                        "No recorded ARP motions in this session yet — execute motions via robot_v2_submit_motion first.".into(),
                    ));
                }
                let outer_agent = cmd
                    .args
                    .get("outer_agent")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| cmd.provenance.runtime.default_binary().to_owned());
                let verify_gate = cmd
                    .args
                    .get("verify_gate")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let gate_trials = cmd
                    .args
                    .get("gate_trials")
                    .and_then(Value::as_u64)
                    .unwrap_or(3)
                    .clamp(1, 20) as usize;
                let gate_ratio = cmd
                    .args
                    .get("gate_ratio")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.80)
                    .clamp(0.01, 1.0);
                let perturb_xy = cmd
                    .args
                    .get("perturb_xy_m")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.02)
                    .clamp(0.0, 0.20);
                let distill_mode = cmd
                    .args
                    .get("distill_mode")
                    .and_then(Value::as_str)
                    .unwrap_or("auto")
                    .to_owned();
                let explicit_preds = cmd
                    .args
                    .get("judge_predicates")
                    .and_then(Value::as_array)
                    .cloned();

                let eval_snap = http_json(&self.arena_url, "GET", "/debug/eval", None).ok();
                let traj_json = Self::build_rsi_trajectory_json(
                    &id,
                    &outer_agent,
                    &self.recorded_motions,
                );
                let skill_src =
                    Self::generate_skill_source_from_motions(&title, &self.recorded_motions);
                let (scenario_path, trajectory_path, pkg) =
                    dora_factory::save_distilled_arp_skill_with_trajectory(
                        &self.aisle_root,
                        &id,
                        &title,
                        &instruction,
                        &skill_src,
                        &traj_json,
                        explicit_preds,
                        eval_snap.as_ref(),
                        &outer_agent,
                    )
                    .map_err(|e| AgentError::Protocol(format!("Distill draft failed: {e}")))?;

                if !verify_gate {
                    self.state_rev += 1;
                    json!({
                        "status": "ok",
                        "skill_id": id,
                        "skill_dir": pkg.display().to_string(),
                        "scenario_path": scenario_path.display().to_string(),
                        "trajectory_path": trajectory_path.display().to_string(),
                        "recorded_motions": self.recorded_motions.len(),
                        "verification_tier": "draft-unverified",
                        "passed": false,
                        "dora_version": "1.1.0",
                    })
                } else {
                    self.ensure_arena_online()?;
                    let studio_root = runtime::root();
                    let run_async = cmd
                        .args
                        .get("async")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let traj_arg = trajectory_path.to_string_lossy().into_owned();
                    let trials_s = gate_trials.to_string();
                    let ratio_s = format!("{gate_ratio:.3}");
                    let pert_s = format!("{perturb_xy:.4}");
                    let owned_args: Vec<String> = vec![
                        "--rsi".into(),
                        "--scenario".into(),
                        id.clone(),
                        "--trajectory".into(),
                        traj_arg,
                        "--outer-agent".into(),
                        outer_agent.clone(),
                        "--distill-mode".into(),
                        distill_mode,
                        "--gate-trials".into(),
                        trials_s,
                        "--gate-ratio".into(),
                        ratio_s,
                        "--gate-perturb-xy".into(),
                        pert_s,
                    ];
                    if run_async {
                        let job_id = format!("rsi-job-{:04}", self.next_rsi_job);
                        self.next_rsi_job += 1;
                        let jobs_ref = Arc::clone(&self.rsi_jobs);
                        let arena_url = self.arena_url.clone();
                        let aisle_root = self.aisle_root.clone();
                        let id_bg = id.clone();
                        let pkg_bg = pkg.clone();
                        let sc_path_bg = scenario_path.clone();
                        let tr_path_bg = trajectory_path.clone();
                        let rec_n = self.recorded_motions.len();
                        let jid_bg = job_id.clone();
                        {
                            let mut jobs = jobs_ref.lock().unwrap_or_else(|e| e.into_inner());
                            jobs.insert(
                                job_id.clone(),
                                json!({
                                    "job_id": job_id,
                                    "kind": "distill_skill",
                                    "scenario_id": id,
                                    "status": "running",
                                    "started_unix_ms": Self::utc_now_ns() / 1_000_000,
                                }),
                            );
                        }
                        let _ = std::thread::Builder::new()
                            .name(format!("aisle-{jid_bg}"))
                            .spawn(move || {
                                let t0 = Instant::now();
                                let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
                                let mut proc_cmd = dora_factory::build_orchestrate_command(
                                    &studio_root,
                                    &arena_url,
                                    &arg_refs,
                                );
                                let final_entry = match proc_cmd.output() {
                                    Ok(out) => {
                                        let gate_report = fs::read(pkg_bg.join("gate_report.json"))
                                            .or_else(|_| {
                                                fs::read(
                                                    dora_factory::user_factory_dir_in(&aisle_root)
                                                        .join("runs")
                                                        .join(format!("{id_bg}_r1"))
                                                        .join("gate_report.json"),
                                                )
                                            })
                                            .ok()
                                            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
                                        let gate_passed = out.status.success()
                                            && gate_report
                                                .as_ref()
                                                .and_then(|g| g["gate_passed"].as_bool())
                                                .unwrap_or(false);
                                        let stderr_tail = String::from_utf8_lossy(&out.stderr)
                                            .lines()
                                            .rev()
                                            .take(15)
                                            .collect::<Vec<_>>()
                                            .into_iter()
                                            .rev()
                                            .collect::<Vec<_>>()
                                            .join("\n");
                                        json!({
                                            "job_id": jid_bg,
                                            "kind": "distill_skill",
                                            "scenario_id": id_bg,
                                            "status": if gate_passed { "ok" } else { "gate_failed" },
                                            "passed": gate_passed,
                                            "verification_tier": if gate_passed { "gate-verified" } else { "gate-failed" },
                                            "elapsed_s": (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                                            "skill_dir": pkg_bg.display().to_string(),
                                            "scenario_path": sc_path_bg.display().to_string(),
                                            "trajectory_path": tr_path_bg.display().to_string(),
                                            "recorded_motions": rec_n,
                                            "gate_report": gate_report,
                                            "stderr_tail": stderr_tail,
                                        })
                                    }
                                    Err(e) => json!({
                                        "job_id": jid_bg,
                                        "kind": "distill_skill",
                                        "scenario_id": id_bg,
                                        "status": "error",
                                        "elapsed_s": (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                                        "error": format!("Failed to launch dora_skill_factory: {e}"),
                                    }),
                                };
                                let mut jobs = jobs_ref.lock().unwrap_or_else(|e| e.into_inner());
                                jobs.insert(jid_bg, final_entry);
                            });
                        self.state_rev += 1;
                        json!({
                            "status": "running",
                            "job_id": job_id,
                            "skill_id": id,
                            "skill_dir": pkg.display().to_string(),
                            "scenario_path": scenario_path.display().to_string(),
                            "trajectory_path": trajectory_path.display().to_string(),
                            "recorded_motions": self.recorded_motions.len(),
                            "poll_tool": "robot_v2_rsi_status",
                            "note": "Gate verification launched asynchronously; poll robot_v2_rsi_status(job_id) for results.",
                        })
                    } else {
                        let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
                        let mut proc_cmd = dora_factory::build_orchestrate_command(
                            &studio_root,
                            &self.arena_url,
                            &arg_refs,
                        );
                        let out = proc_cmd.output().map_err(|e| {
                            AgentError::Protocol(format!("Failed to launch dora_skill_factory RSI Gate: {e}"))
                        })?;
                        let gate_report = fs::read(pkg.join("gate_report.json"))
                            .or_else(|_| {
                                fs::read(
                                    dora_factory::user_factory_dir_in(&self.aisle_root)
                                        .join("runs")
                                        .join(format!("{id}_r1"))
                                        .join("gate_report.json"),
                                )
                            })
                            .ok()
                            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
                        let gate_passed = out.status.success()
                            && gate_report
                                .as_ref()
                                .and_then(|g| g["gate_passed"].as_bool())
                                .unwrap_or(false);
                        let verification_tier = if gate_passed {
                            "gate-verified"
                        } else {
                            "gate-failed"
                        };
                        self.state_rev += 1;
                        json!({
                            "status": if gate_passed { "ok" } else { "gate_failed" },
                            "skill_id": id,
                            "skill_dir": pkg.display().to_string(),
                            "scenario_path": scenario_path.display().to_string(),
                            "trajectory_path": trajectory_path.display().to_string(),
                            "recorded_motions": self.recorded_motions.len(),
                            "verification_tier": verification_tier,
                            "passed": gate_passed,
                            "gate_report": gate_report,
                            "dora_version": "1.1.0",
                            "stderr_tail": String::from_utf8_lossy(&out.stderr)
                                .lines()
                                .rev()
                                .take(15)
                                .collect::<Vec<_>>()
                                .into_iter()
                                .rev()
                                .collect::<Vec<_>>()
                                .join("\n"),
                        })
                    }
                }
            }
            "robot_v2_run_auto_rsi" => {
                let raw_id = cmd
                    .args
                    .get("scenario_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AgentError::InvalidArgs("missing `scenario_id`".into()))?;
                let id = dora_factory::sanitize_scenario_id(raw_id);
                if id.is_empty() {
                    return Err(AgentError::InvalidArgs("Invalid `scenario_id`".into()));
                }
                let outer_agent = cmd
                    .args
                    .get("outer_agent")
                    .and_then(Value::as_str)
                    .unwrap_or("codex")
                    .to_owned();
                let gate_trials = cmd
                    .args
                    .get("gate_trials")
                    .and_then(Value::as_u64)
                    .unwrap_or(5)
                    .clamp(1, 50);
                let gate_ratio = cmd
                    .args
                    .get("gate_ratio")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.80)
                    .clamp(0.01, 1.0);
                let perturb_xy = cmd
                    .args
                    .get("perturb_xy_m")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.02)
                    .clamp(0.0, 0.25);
                let max_rounds = cmd
                    .args
                    .get("max_rounds")
                    .and_then(Value::as_u64)
                    .unwrap_or(4)
                    .clamp(1, 10);
                let run_async = cmd
                    .args
                    .get("async")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);

                self.ensure_arena_online()?;
                let studio_root = runtime::root();
                let owned_args: Vec<String> = vec![
                    "--rsi".into(),
                    "--scenario".into(),
                    id.clone(),
                    "--outer-agent".into(),
                    outer_agent.clone(),
                    "--gate-trials".into(),
                    gate_trials.to_string(),
                    "--gate-ratio".into(),
                    format!("{gate_ratio:.3}"),
                    "--gate-perturb-xy".into(),
                    format!("{perturb_xy:.4}"),
                    "--max-rounds".into(),
                    max_rounds.to_string(),
                ];
                if run_async {
                    let job_id = format!("rsi-job-{:04}", self.next_rsi_job);
                    self.next_rsi_job += 1;
                    let jobs_ref = Arc::clone(&self.rsi_jobs);
                    let arena_url = self.arena_url.clone();
                    let aisle_root = self.aisle_root.clone();
                    let id_bg = id.clone();
                    let agent_bg = outer_agent.clone();
                    let jid_bg = job_id.clone();
                    {
                        let mut jobs = jobs_ref.lock().unwrap_or_else(|e| e.into_inner());
                        jobs.insert(
                            job_id.clone(),
                            json!({
                                "job_id": job_id,
                                "kind": "auto_rsi",
                                "scenario_id": id,
                                "outer_agent": outer_agent,
                                "status": "running",
                                "started_unix_ms": Self::utc_now_ns() / 1_000_000,
                            }),
                        );
                    }
                    let _ = std::thread::Builder::new()
                        .name(format!("aisle-{jid_bg}"))
                        .spawn(move || {
                            let t0 = Instant::now();
                            let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
                            let mut proc_cmd = dora_factory::build_orchestrate_command(
                                &studio_root,
                                &arena_url,
                                &arg_refs,
                            );
                            let final_entry = match proc_cmd.output() {
                                Ok(out) => {
                                    let user_dir = dora_factory::user_factory_dir_in(&aisle_root);
                                    let gate_report = fs::read(
                                        user_dir.join("skills").join(&id_bg).join("gate_report.json"),
                                    )
                                    .ok()
                                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
                                    let passed = out.status.success()
                                        && gate_report
                                            .as_ref()
                                            .and_then(|g| g["gate_passed"].as_bool())
                                            .unwrap_or(false);
                                    let stderr_tail = String::from_utf8_lossy(&out.stderr)
                                        .lines()
                                        .rev()
                                        .take(15)
                                        .collect::<Vec<_>>()
                                        .into_iter()
                                        .rev()
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    json!({
                                        "job_id": jid_bg,
                                        "kind": "auto_rsi",
                                        "scenario_id": id_bg,
                                        "outer_agent": agent_bg,
                                        "status": if passed { "ok" } else { "gate_failed" },
                                        "passed": passed,
                                        "verification_tier": if passed { "gate-verified" } else { "gate-failed" },
                                        "elapsed_s": (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                                        "gate_report": gate_report,
                                        "stderr_tail": stderr_tail,
                                    })
                                }
                                Err(e) => json!({
                                    "job_id": jid_bg,
                                    "kind": "auto_rsi",
                                    "scenario_id": id_bg,
                                    "status": "error",
                                    "elapsed_s": (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                                    "error": format!("Failed to launch Auto-RSI orchestrator: {e}"),
                                }),
                            };
                            let mut jobs = jobs_ref.lock().unwrap_or_else(|e| e.into_inner());
                            jobs.insert(jid_bg, final_entry);
                        });
                    self.state_rev += 1;
                    json!({
                        "status": "running",
                        "job_id": job_id,
                        "scenario_id": id,
                        "outer_agent": outer_agent,
                        "poll_tool": "robot_v2_rsi_status",
                        "note": "Auto-RSI launched asynchronously; poll robot_v2_rsi_status(job_id) for progress and final gate report.",
                    })
                } else {
                    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
                    let mut proc_cmd = dora_factory::build_orchestrate_command(
                        &studio_root,
                        &self.arena_url,
                        &arg_refs,
                    );
                    let out = proc_cmd.output().map_err(|e| {
                        AgentError::Protocol(format!("Failed to launch Auto-RSI orchestrator: {e}"))
                    })?;
                    let user_dir = dora_factory::user_factory_dir_in(&self.aisle_root);
                    let gate_report = fs::read(user_dir.join("skills").join(&id).join("gate_report.json"))
                        .ok()
                        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
                    let passed = out.status.success()
                        && gate_report
                            .as_ref()
                            .and_then(|g| g["gate_passed"].as_bool())
                            .unwrap_or(false);
                    self.state_rev += 1;
                    json!({
                        "status": if passed { "ok" } else { "gate_failed" },
                        "scenario_id": id,
                        "outer_agent": outer_agent,
                        "passed": passed,
                        "verification_tier": if passed { "gate-verified" } else { "gate-failed" },
                        "gate_report": gate_report,
                        "dora_version": "1.1.0",
                    })
                }
            }
            other => {
                return Err(AgentError::UnknownTool(format!(
                    "ArpExecStore unknown op `{other}`"
                )))
            }
        };

        Ok(CommandResult {
            payload,
            state_rev: self.state_rev,
            invalidation: inv,
        })
    }

    fn resolve_tx(
        &mut self,
        tx_id: &str,
        _expected_state_rev: u64,
        commit: bool,
    ) -> Result<CommandResult, AgentError> {
        Ok(CommandResult {
            payload: json!({ "tx_id": tx_id, "committed": commit, "state_rev": self.state_rev }),
            state_rev: self.state_rev,
            invalidation: UiInvalidation::default(),
        })
    }
}

fn wrap_angle(a: f64) -> f64 {
    let pi = std::f64::consts::PI;
    let tau = 2.0 * pi;
    let mut r = (a + pi) % tau;
    if r < 0.0 {
        r += tau;
    }
    r - pi
}

fn extract_xyz(v: &Value, key: &str) -> Option<[f64; 3]> {
    let arr = v.get(key)?.as_array()?;
    if arr.len() < 3 {
        return None;
    }
    Some([arr[0].as_f64()?, arr[1].as_f64()?, arr[2].as_f64()?])
}

fn downscale_png_if_needed(raw_png: &[u8], max_side: u32) -> (Vec<u8>, u32, u32) {
    let Ok(img) = image::load_from_memory(raw_png) else {
        return (raw_png.to_vec(), 0, 0);
    };
    let (w, h) = (img.width(), img.height());
    if w <= max_side && h <= max_side {
        return (raw_png.to_vec(), w, h);
    }
    let resized = img.resize(max_side, max_side, image::imageops::FilterType::Triangle);
    let (rw, rh) = (resized.width(), resized.height());
    let mut out = std::io::Cursor::new(Vec::new());
    if resized.write_to(&mut out, image::ImageFormat::Png).is_ok() {
        (out.into_inner(), rw, rh)
    } else {
        (raw_png.to_vec(), w, h)
    }
}

pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn parse_host_port(base_url: &str) -> io::Result<(String, String)> {
    let stripped = base_url
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    let (host_port, prefix) = match stripped.find('/') {
        Some(idx) => (&stripped[..idx], stripped[idx..].trim_end_matches('/')),
        None => (stripped, ""),
    };
    Ok((host_port.to_owned(), prefix.to_owned()))
}

fn http_bytes(
    base_url: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> io::Result<Vec<u8>> {
    let (host_port, prefix) = parse_host_port(base_url)?;
    let addr = host_port
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::other(format!("Cannot resolve '{host_port}'")))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let full_path = format!("{prefix}{path}");
    let payload = body.unwrap_or(&[]);
    let mut req = format!(
        "{method} {full_path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\nContent-Length: {}\r\n",
        payload.len()
    );
    if !payload.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes())?;
    if !payload.is_empty() {
        stream.write_all(payload)?;
    }
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| io::Error::other("Malformed HTTP response from Arena"))?;
    let head = String::from_utf8_lossy(&raw[..sep]);
    let status_line = head.lines().next().unwrap_or("");
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body_bytes = raw[sep + 4..].to_vec();
    if !(200..300).contains(&status_code) {
        return Err(io::Error::other(format!(
            "HTTP {status_code} from {full_path}: {}",
            String::from_utf8_lossy(&body_bytes)
        )));
    }
    Ok(body_bytes)
}

fn http_json(
    base_url: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> io::Result<Value> {
    let encoded = match body {
        Some(v) => Some(serde_json::to_vec(v).map_err(io::Error::other)?),
        None => None,
    };
    let bytes = http_bytes(base_url, method, path, encoded.as_deref())?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_agent_bridge::{AgentOrigin, ApplyMode, RuntimeKind};

    fn cmd(op: &str, args: Value) -> AgentCommand {
        AgentCommand {
            tx_id: "tx-test".into(),
            target_page: "arp".into(),
            op: op.into(),
            args,
            mode: ApplyMode::AutoCommitWithUndo,
            expected_state_rev: None,
            provenance: AgentOrigin {
                runtime: RuntimeKind::Codex,
                model: "test".into(),
                session_id: "s".into(),
                turn_id: "t".into(),
                prompt_sha256: String::new(),
            },
        }
    }

    #[test]
    fn arp_enforces_lock_order_dry_run_and_stop_rearm_epoch() {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = ArpExecStore::new(tmp.path().to_path_buf());

        // Discover & describe work offline
        let disc = store
            .execute_command(&cmd("robot_v2_discover", json!({})))
            .unwrap();
        assert_eq!(disc.payload["robots"][0]["robot_id"], DEFAULT_ROBOT_ID);

        // Open session
        let opened = store
            .execute_command(&cmd("robot_v2_open_session", json!({ "keepalive_idle_s": 30.0 })))
            .unwrap();
        let sid = opened.payload["session"]["session_id"]
            .as_str()
            .unwrap()
            .to_owned();

        // Out-of-order claim (arm before base) is rejected!
        assert!(store
            .execute_command(&cmd(
                "robot_v2_claim",
                json!({ "session_id": sid, "resources": ["arm", "base"] })
            ))
            .is_err());

        // Canonical order base < arm < gripper succeeds
        store
            .execute_command(&cmd(
                "robot_v2_claim",
                json!({ "session_id": sid, "resources": ["base", "arm", "gripper"] }),
            ))
            .unwrap();

        // dry_run refused on stop & heartbeat, allowed on submit_motion & rearm
        assert!(store
            .execute_command(&cmd(
                "robot_v2_stop",
                json!({ "scope": { "robot": true }, "dry_run": true })
            ))
            .is_err());
        assert!(store
            .execute_command(&cmd(
                "robot_v2_heartbeat",
                json!({ "session_id": sid, "sequence": 1, "dry_run": true })
            ))
            .is_err());
        let dry_motion = store
            .execute_command(&cmd(
                "robot_v2_submit_motion",
                json!({
                    "session_id": sid,
                    "resource": "base",
                    "request_id": "req-dry-1",
                    "dry_run": true,
                    "motion": { "kind": "move_to", "x_m": 0.5, "y_m": 0.0 }
                }),
            ))
            .unwrap();
        assert_eq!(dry_motion.payload["dry_run"], true);

        // Stop latches resources and increments control_epoch; wrong expected_epoch rearm fails
        let stopped = store
            .execute_command(&cmd(
                "robot_v2_stop",
                json!({ "scope": { "robot": true }, "stop_request_id": "estop-test" }),
            ))
            .unwrap();
        let epoch_after = stopped.payload["stop"]["control_epoch_after"]
            .as_u64()
            .unwrap();
        assert!(epoch_after >= 2);
        assert!(store
            .execute_command(&cmd("robot_v2_rearm", json!({ "expected_epoch": 1 })))
            .is_err());
        let rearmed = store
            .execute_command(&cmd(
                "robot_v2_rearm",
                json!({ "expected_epoch": epoch_after, "reason": "cleared" }),
            ))
            .unwrap();
        assert!(rearmed.payload["latched_resources"].as_object().unwrap().is_empty());
    }

    #[test]
    fn base64_and_arp_skill_code_generation_are_clean() {
        assert_eq!(encode_base64(b"hello"), "aGVsbG8=");
        assert_eq!(encode_base64(b"hi"), "aGk=");
        let motions = vec![
            RecordedArpMotion {
                task_id: "obs-00001".into(),
                resource: "perception".into(),
                motion: json!({"kind": "perceive", "colors": ["red", "blue"]}),
                outcome_summary: json!({"odometry": {"x_m": 0.0, "y_m": 0.0, "yaw_rad": 0.0}}),
            },
            RecordedArpMotion {
                task_id: "task-00001".into(),
                resource: "arm".into(),
                motion: json!({"kind": "arm_named", "pose": "nav"}),
                outcome_summary: json!({}),
            },
            RecordedArpMotion {
                task_id: "task-00002".into(),
                resource: "base".into(),
                motion: json!({"kind": "move_to", "x_m": 0.4, "y_m": -0.2, "yaw_deg": 45.0}),
                outcome_summary: json!({}),
            },
            RecordedArpMotion {
                task_id: "task-00003".into(),
                resource: "arm".into(),
                motion: json!({"kind": "arm_pose", "xyz_m": [0.31, 0.17, 0.04], "mode": "down"}),
                outcome_summary: json!({}),
            },
            RecordedArpMotion {
                task_id: "task-00004".into(),
                resource: "gripper".into(),
                motion: json!({"kind": "gripper", "opening": 0.0}),
                outcome_summary: json!({}),
            },
            RecordedArpMotion {
                task_id: "task-00005".into(),
                resource: "arm".into(),
                motion: json!({"kind": "arm_relative", "delta_xyz_m": [0.0, 0.0, 0.12]}),
                outcome_summary: json!({}),
            },
        ];
        let src = ArpExecStore::generate_skill_source_from_motions("Test Move", &motions);
        assert!(src.contains("pub fn run(skill: &NanoSkill)"));
        assert!(src.contains("skill.perceive(&[\"red\", \"blue\"]"));
        assert!(src.contains("skill.nav_posture()?"));
        assert!(src.contains("skill.drive_to_xy([0.4000, -0.2000]"));
        assert!(src.contains("skill.move_arm_ik([0.3100, 0.1700, 0.0400]"));
        assert!(src.contains("skill.close_gripper("));
        assert!(src.contains("skill.arm_relative([0.0000, 0.0000, 0.1200]"));
        assert!(!src.contains("println!(\"[skill] step"));
        assert!(!src.contains("/debug/"));
        assert!(!src.contains("unsafe"));

        let traj = ArpExecStore::build_rsi_trajectory_json("test_move", "codex", &motions);
        assert_eq!(traj["schema"], "dorobot.rsi.trajectory/1");
        assert_eq!(traj["steps"].as_array().unwrap().len(), 6);
        assert_eq!(traj["steps"][0]["service"], "perception_node");
        assert_eq!(traj["steps"][2]["service"], "nav_node");
        assert_eq!(traj["steps"][3]["service"], "manip_node");
    }
}
