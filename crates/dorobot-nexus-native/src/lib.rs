//! Pure-Rust in-process Nexus 3D (`nexus3d` + `rapier3d-urdf`) physics backend for AISLE Studio.
//!
//! Runs URDF inspection, controller preparation, and closed-loop GPU (Apple Metal) / CPU
//! multibody physics stepping natively in Rust with ZERO Python and ZERO MCP.

use khal::backend::{Backend as _, GpuBackend};
use nexus3d::prelude::{NexusPipeline, NexusPipelineMask, NexusState};
use rapier3d::prelude as rp;
use rapier3d_urdf::{UrdfLoaderOptions, UrdfMultibodyOptions, UrdfRobot};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JointLimitSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lower: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upper: Option<f64>,
    pub velocity: f64,
    pub effort: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JointSummary {
    pub name: String,
    #[serde(rename = "type")]
    pub joint_type: String,
    pub parent: String,
    pub child: String,
    pub limits: JointLimitSummary,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SceneInspection {
    pub robot: String,
    pub model: String,
    pub model_hash: String,
    pub mesh_count: usize,
    pub joint_count: usize,
    pub joints: Vec<JointSummary>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NativeController {
    pub joint: String,
    pub delta_rad: f64,
    pub robot: String,
    pub task: String,
    pub provider: String,
    pub model_hash: String,
    #[serde(default = "default_kp")]
    pub kp: f32,
    #[serde(default = "default_kd")]
    pub kd: f32,
    #[serde(default = "default_steps")]
    pub steps: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_rationale: Option<String>,
}

fn default_kp() -> f32 {
    14.0
}
fn default_kd() -> f32 {
    0.45
}
fn default_steps() -> usize {
    121
}

#[derive(Clone, Debug)]
pub struct NativeSimRequest {
    pub robot: String,
    pub urdf_path: PathBuf,
    pub controller_path: PathBuf,
    pub fixture: String,
    pub out_dir: PathBuf,
    pub bound_scene_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NativeSimOutcome {
    pub backend: String,
    pub task_success: bool,
    pub joint: String,
    pub requested_delta: f64,
    pub measured_delta: f64,
    pub within_limits: bool,
    pub steps: usize,
    pub frames: usize,
    pub result_json: Value,
}

pub fn default_joint_for_robot(robot: &str) -> &'static str {
    if robot.eq_ignore_ascii_case("G1") {
        "left_shoulder_pitch_joint"
    } else {
        "left_j2_pitch"
    }
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let bytes = fs::read(path)?;
    Ok(hex_lower(&Sha256::digest(&bytes)))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn atomic_write_json(path: &Path, value: &Value) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
    fs::write(&tmp, body)?;
    fs::rename(&tmp, path)
}

/// Inspects a URDF robot purely in Rust (`urdf-rs`) and writes `scene.json` into `out_dir`.
pub fn inspect_urdf(
    robot: &str,
    urdf_path: &Path,
    out_dir: &Path,
) -> io::Result<SceneInspection> {
    let parsed = urdf_rs::read_file(urdf_path)
        .map_err(|e| io::Error::other(format!("URDF parse failed for {}: {e}", urdf_path.display())))?;
    let model_hash = sha256_file(urdf_path)?;

    let mut mesh_count = 0usize;
    for link in &parsed.links {
        for v in &link.visual {
            if matches!(v.geometry, urdf_rs::Geometry::Mesh { .. }) {
                mesh_count += 1;
            }
        }
        for c in &link.collision {
            if matches!(c.geometry, urdf_rs::Geometry::Mesh { .. }) {
                mesh_count += 1;
            }
        }
    }

    let mut joints = Vec::new();
    for j in &parsed.joints {
        let jtype = match j.joint_type {
            urdf_rs::JointType::Revolute => "revolute",
            urdf_rs::JointType::Continuous => "continuous",
            urdf_rs::JointType::Prismatic => "prismatic",
            _ => continue,
        };
        let (lower, upper) = if jtype == "continuous" {
            (None, None)
        } else {
            (Some(j.limit.lower), Some(j.limit.upper))
        };
        joints.push(JointSummary {
            name: j.name.clone(),
            joint_type: jtype.to_owned(),
            parent: j.parent.link.clone(),
            child: j.child.link.clone(),
            limits: JointLimitSummary {
                lower,
                upper,
                velocity: if j.limit.velocity > 0.0 { j.limit.velocity } else { 5.0 },
                effort: if j.limit.effort > 0.0 { j.limit.effort } else { 10.0 },
            },
        });
    }

    let inspection = SceneInspection {
        robot: robot.to_owned(),
        model: urdf_path.to_string_lossy().into_owned(),
        model_hash,
        mesh_count,
        joint_count: joints.len(),
        joints,
    };
    let val = serde_json::to_value(&inspection).map_err(io::Error::other)?;
    atomic_write_json(&out_dir.join("scene.json"), &val)?;
    Ok(inspection)
}

/// Prepares a deterministic or agent-parameterized native controller (`scene.json` + `controller.json`).
pub fn prepare_controller(
    robot: &str,
    urdf_path: &Path,
    task: &str,
    provider: &str,
    out_dir: &Path,
    custom_joint: Option<&str>,
    custom_delta: Option<f64>,
    kp: Option<f32>,
    kd: Option<f32>,
    rationale: Option<String>,
) -> io::Result<NativeController> {
    let scene = inspect_urdf(robot, urdf_path, out_dir)?;
    let desired_joint = custom_joint
        .filter(|j| scene.joints.iter().any(|sj| sj.name == *j))
        .unwrap_or_else(|| {
            let def = default_joint_for_robot(robot);
            if scene.joints.iter().any(|sj| sj.name == def) {
                def
            } else {
                scene.joints.first().map_or(def, |j| j.name.as_str())
            }
        });

    let mut delta = custom_delta.unwrap_or_else(|| {
        if task.to_lowercase().contains("negative") || task.contains("-") {
            -0.1
        } else {
            0.1
        }
    });
    if let Some(js) = scene.joints.iter().find(|j| j.name == desired_joint) {
        if let (Some(lo), Some(hi)) = (js.limits.lower, js.limits.upper) {
            delta = delta.clamp(lo * 0.9, hi * 0.9);
        }
    }

    let default_gain = if robot.eq_ignore_ascii_case("G1") {
        26.0
    } else {
        default_kp()
    };
    let controller = NativeController {
        joint: desired_joint.to_owned(),
        delta_rad: delta,
        robot: robot.to_owned(),
        task: task.to_owned(),
        provider: provider.to_owned(),
        model_hash: scene.model_hash,
        kp: kp.unwrap_or(default_gain),
        kd: kd.unwrap_or_else(default_kd),
        steps: default_steps(),
        agent_rationale: rationale,
    };
    let val = serde_json::to_value(&controller).map_err(io::Error::other)?;
    atomic_write_json(&out_dir.join("controller.json"), &val)?;
    Ok(controller)
}

fn select_nexus_backend() -> (GpuBackend, &'static str) {
    #[cfg(target_os = "macos")]
    {
        if std::env::var_os("DOROBOT_NEXUS_FORCE_CPU").is_none() {
            if let Ok(metal) = khal::backend::metal::Metal::new() {
                return (GpuBackend::Metal(metal), "metal");
            }
        }
    }
    (GpuBackend::Cpu, "cpu")
}

/// Runs a real closed-loop multibody simulation directly in `nexus3d` (Metal GPU or CPU),
/// recording live joint angles, tracking error, operator preview frames, and full AISLE evidence.
pub fn run_native_simulation(req: &NativeSimRequest) -> io::Result<NativeSimOutcome> {
    fs::create_dir_all(&req.out_dir)?;
    let cam_dir = req.out_dir.join("camera");
    fs::create_dir_all(&cam_dir)?;

    let scene = inspect_urdf(&req.robot, &req.urdf_path, &req.out_dir)?;
    let ctrl_bytes = fs::read(&req.controller_path)?;
    let controller_hash = hex_lower(&Sha256::digest(&ctrl_bytes));
    let ctrl: NativeController = serde_json::from_slice(&ctrl_bytes)
        .map_err(|e| io::Error::other(format!("Invalid controller.json: {e}")))?;
    fs::write(req.out_dir.join("controller.json"), &ctrl_bytes)?;

    let (backend, backend_name) = select_nexus_backend();

    // Load real robot URDF into NexusState via rapier3d-urdf.
    // Convert high-poly STL collision meshes (e.g. G1's 380k-triangle CAD STLs) to fast OBB
    // proxy colliders so Nexus3D Metal GPU narrow-phase stays fast and hang-free.
    let opts = UrdfLoaderOptions {
        create_colliders_from_collision_shapes: true,
        create_colliders_from_visual_shapes: false,
        apply_imported_mass_props: true,
        make_roots_fixed: true,
        enable_joint_collisions: false,
        mesh_converter: Some(rp::MeshConverter::Obb),
        scale: 1.0,
        shift: rp::Pose::IDENTITY,
        ..Default::default()
    };
    let (mut urdf_robot, parsed_urdf) =
        UrdfRobot::from_file(&req.urdf_path, opts, None).map_err(|e| {
            io::Error::other(format!(
                "rapier3d-urdf failed to load {}: {e}",
                req.urdf_path.display()
            ))
        })?;

    // Configure acceleration-based motors on the exact free axis of every articulated URDF joint.
    let compliant = req.fixture.eq_ignore_ascii_case("compliant");
    let motor_damping = if compliant { 12.0 } else { 32.0 };
    let free_axis_of = |joint: &rp::GenericJoint| -> rp::JointAxis {
        let locked = joint.locked_axes;
        for ax in [
            rp::JointAxis::AngX,
            rp::JointAxis::AngY,
            rp::JointAxis::AngZ,
            rp::JointAxis::LinX,
            rp::JointAxis::LinY,
            rp::JointAxis::LinZ,
        ] {
            if !locked.contains(ax.into()) {
                return ax;
            }
        }
        rp::JointAxis::AngX
    };
    for (rj, uj) in urdf_robot.joints.iter_mut().zip(parsed_urdf.joints.iter()) {
        if matches!(
            uj.joint_type,
            urdf_rs::JointType::Revolute
                | urdf_rs::JointType::Continuous
                | urdf_rs::JointType::Prismatic
        ) {
            let ax = free_axis_of(&rj.joint);
            let max_force = (uj.limit.effort as f32).max(150.0);
            rj.joint
                .set_motor_model(ax, rp::MotorModel::AccelerationBased);
            rj.joint.set_motor_velocity(ax, 0.0, motor_damping);
            rj.joint.set_motor_max_force(ax, max_force);
        }
    }

    let mut state = NexusState::default();
    // Always insert a non-empty ground plane collider well below both Nano (z >= -0.05m)
    // and G1 humanoid feet (z >= -0.82m) so fixed-root inspection never spawns intersecting
    // the floor while keeping Nexus LBVH broad-phase well-conditioned.
    {
        let floor_body = rp::RigidBodyBuilder::fixed()
            .translation(rp::Vector::new(0.0, 0.0, -1.5))
            .build();
        let floor_col = rp::ColliderBuilder::cuboid(5.0, 5.0, 0.05).build();
        state.insert_rigid_body(floor_body, floor_col);
    }
    let world = state.rbd_world_mut(0);
    let handles = urdf_robot.insert_using_multibody_joints(
        &mut world.bodies,
        &mut world.colliders,
        &mut world.multibody_joints,
        UrdfMultibodyOptions::DISABLE_SELF_CONTACTS,
    );

    // Build parent-child body index edges (offset by +1 for the floor body at index 0)
    // so the operator camera renders a true articulated robot skeleton.
    let body_index_by_handle: std::collections::HashMap<rp::RigidBodyHandle, usize> = world
        .bodies
        .iter()
        .enumerate()
        .map(|(idx, (h, _))| (h, idx))
        .collect();
    let body_edges: Vec<(usize, usize, bool)> = handles
        .joints
        .iter()
        .zip(parsed_urdf.joints.iter())
        .filter_map(|(jh, uj)| {
            let p = *body_index_by_handle.get(&jh.link1)?;
            let c = *body_index_by_handle.get(&jh.link2)?;
            Some((p, c, uj.name == ctrl.joint))
        })
        .collect();

    // Map rigid body handle -> URDF joint name (for child link of each URDF joint).
    let mut name_by_body: std::collections::HashMap<rp::RigidBodyHandle, String> =
        std::collections::HashMap::new();
    for (jh, uj) in handles.joints.iter().zip(parsed_urdf.joints.iter()) {
        name_by_body.insert(jh.link2, uj.name.clone());
    }

    // Mirror `multibody_from_rapier.rs` exact link_id & assembly_counter layout (dropping fixed root's 6 DoFs)!
    let mut target_link_id: u32 = 1;
    let mut target_dof_idx: usize = 0;
    let mut target_axis = rp::JointAxis::AngX;
    let mut mb_dof_by_joint: Vec<(String, u32, usize, rp::JointAxis)> = Vec::new();
    let mut global_link_id = 0u32;
    let mut global_dof_idx = 0usize;
    for mb in world.multibody_joints.multibodies() {
        let root_is_dynamic = mb
            .link(0)
            .and_then(|r| world.bodies.get(r.rigid_body_handle()))
            .map(|rb| rb.is_dynamic())
            .unwrap_or(false);
        for (link_idx, link) in mb.links().enumerate() {
            let link_ndofs = if link_idx == 0 && !root_is_dynamic {
                0usize
            } else {
                link.joint().ndofs()
            };
            if link_ndofs > 0 {
                if let Some(jname) = name_by_body.get(&link.rigid_body_handle()) {
                    let ax = free_axis_of(&link.joint().data);
                    mb_dof_by_joint.push((jname.clone(), global_link_id, global_dof_idx, ax));
                    if jname == &ctrl.joint {
                        target_link_id = global_link_id;
                        target_dof_idx = global_dof_idx;
                        target_axis = ax;
                    }
                }
            }
            global_link_id += 1;
            global_dof_idx += link_ndofs;
        }
    }

    // Optional: insert bound SceneDocument objects as static/dynamic colliders into NexusState!
    if let Some(scene_path) = &req.bound_scene_path {
        if let Ok(raw) = fs::read_to_string(scene_path) {
            if let Ok(doc) = serde_json::from_str::<Value>(&raw) {
                let instances = doc
                    .get("scene")
                    .and_then(|s| s.get("instances"))
                    .or_else(|| doc.get("instances"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for inst in instances {
                    let pos = inst.get("position_m").and_then(Value::as_array);
                    let dims = inst.get("dimensions_m").and_then(Value::as_array);
                    if let (Some(p), Some(d)) = (pos, dims) {
                        let px = p.first().and_then(Value::as_f64).unwrap_or(0.8) as f32;
                        let py = p.get(1).and_then(Value::as_f64).unwrap_or(0.0) as f32;
                        let pz = p.get(2).and_then(Value::as_f64).unwrap_or(0.0) as f32;
                        let dx = d.first().and_then(Value::as_f64).unwrap_or(0.2) as f32;
                        let dy = d.get(1).and_then(Value::as_f64).unwrap_or(0.2) as f32;
                        let dz = d.get(2).and_then(Value::as_f64).unwrap_or(0.2) as f32;
                        let body = rp::RigidBodyBuilder::fixed()
                            .translation(rp::Vector::new(px, py, pz + dz * 0.5))
                            .build();
                        let col = rp::ColliderBuilder::cuboid(dx * 0.5, dy * 0.5, dz * 0.5).build();
                        state.insert_rigid_body(body, col);
                    }
                }
            }
        }
    }

    let dt = 0.01f32;
    let mut pipeline = NexusPipeline::default();
    let total_steps = ctrl.steps.max(61);
    let ramp_steps = (total_steps / 2).max(20) as f32;
    let requested = ctrl.delta_rad as f32;

    let target_limits = scene
        .joints
        .iter()
        .find(|j| j.name == ctrl.joint)
        .map(|j| {
            (
                j.limits.lower.unwrap_or(-std::f64::consts::PI) as f32,
                j.limits.upper.unwrap_or(std::f64::consts::PI) as f32,
                j.limits.velocity.max(0.5) as f32,
            )
        })
        .unwrap_or((-3.14, 3.14, 5.0));

    let scene_joint_names: Vec<String> = scene.joints.iter().map(|j| j.name.clone()).collect();
    let target_scene_idx = scene_joint_names
        .iter()
        .position(|n| n == &ctrl.joint)
        .unwrap_or(0);

    let ndofs_total = global_dof_idx.max(1);
    let (trajectory, samples, measured_final, within_limits) = pollster::block_on(async {
        state
            .finalize(&backend)
            .await
            .map_err(|e| io::Error::other(format!("Nexus finalize failed ({backend_name}): {e:?}")))?;
        pipeline
            .preload_pipelines(&backend, NexusPipelineMask::RBD)
            .map_err(|e| io::Error::other(format!("Nexus pipeline init failed: {e:?}")))?;

        if let Some(rbd) = state.rbd.as_mut() {
            rbd.set_gravity(&backend, [0.0, 0.0, 0.0]);
            rbd.multibodies_mut().set_gravity(&backend, [0.0, 0.0, 0.0]);
            rbd.multibodies_mut().set_dt(&backend, dt);
        }

        let mut traj = Vec::new();
        let mut samples = Vec::new();
        let mut q_dofs = vec![0.0f32; ndofs_total];
        let mut v_dofs = vec![0.0f32; ndofs_total];
        let mut within_limits = true;
        let mut frame_idx = 0usize;
        let mut last_measured = 0.0f32;

        for step in 1..=total_steps {
            let alpha = ((step - 1) as f32 / ramp_steps).clamp(0.0, 1.0);
            // Smooth cubic ramp target trajectory
            let target_rel = requested * (3.0 * alpha * alpha - 2.0 * alpha * alpha * alpha);

            let q_rel = q_dofs.get(target_dof_idx).copied().unwrap_or(0.0);
            let qd = v_dofs.get(target_dof_idx).copied().unwrap_or(0.0);
            last_measured = q_rel;

            if q_rel < target_limits.0 - 0.02 || q_rel > target_limits.1 + 0.02 {
                within_limits = false;
            }

            // Closed-loop PD velocity command driven into Nexus GPU multibody motor constraint.
            let err = target_rel - q_rel;
            let kp = if compliant { ctrl.kp * 0.72 } else { ctrl.kp };
            let cmd_vel = (kp * err - ctrl.kd * qd).clamp(-target_limits.2, target_limits.2);
            let _ = state.set_multibody_motor_velocity(
                &backend,
                0,
                target_link_id,
                target_axis,
                cmd_vel,
            );

            // Record every 5th step (25 synchronized observations: step 1, 6, ..., 121).
            if (step - 1) % 5 == 0 || step == total_steps {
                traj.push(json!({
                    "step": step,
                    "target_rad": target_rel as f64,
                    "measured_rad": q_rel as f64,
                }));

                // Build full joint-angle state & action vectors aligned with scene.joints.
                let mut j_state = vec![0.0f64; scene_joint_names.len()];
                let mut j_action = vec![0.0f64; scene_joint_names.len()];
                for (name, _, dof_off, _) in &mb_dof_by_joint {
                    if let Some(pos) = scene_joint_names.iter().position(|n| n == name) {
                        j_state[pos] = q_dofs.get(*dof_off).copied().unwrap_or(0.0) as f64;
                    }
                }
                if target_scene_idx < j_state.len() {
                    j_state[target_scene_idx] = q_rel as f64;
                    j_action[target_scene_idx] = target_rel as f64;
                }
                samples.push(json!({
                    "step": step,
                    "state": j_state,
                    "action": j_action,
                }));

                // Read live 3D body poses from Nexus GPU and render an operator camera frame!
                let body_poses = if let Some(rbd) = state.rbd.as_ref() {
                    backend
                        .slow_read_vec(rbd.body_poses().buffer())
                        .await
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                render_operator_frame(
                    &body_poses,
                    &body_edges,
                    q_rel,
                    target_rel,
                    &req.robot,
                    backend_name,
                    frame_idx,
                    &cam_dir.join(format!("{frame_idx:06}.png")),
                    &req.out_dir.join("frame.png"),
                    &req.out_dir.join("preview.rgb"),
                );
                let _ = atomic_write_json(
                    &req.out_dir.join("progress.json"),
                    &json!({
                        "step": step,
                        "target_rad": target_rel as f64,
                        "measured_rad": q_rel as f64,
                    }),
                );
                frame_idx += 1;
            }

            // Advance real Nexus GPU/CPU multibody dynamics + constraints by 1 step (dt = 0.01s).
            pipeline
                .simulate(&backend, &mut state, None)
                .await
                .map_err(|e| io::Error::other(format!("Nexus simulate step {step} failed: {e:?}")))?;
            let _ = backend.synchronize();

            // Read back the solver's exact post-step generalized velocities (`dof_state[0..ndofs]`)
            // and integrate identically to `nexus_rbd_shaders/dynamics/multibody/integrate.rs` (`q += v * dt`).
            if let Some(rbd) = state.rbd.as_ref() {
                if let Ok(dof_state) = backend
                    .slow_read_vec::<f32>(rbd.multibodies().dof_state().buffer())
                    .await
                {
                    for i in 0..ndofs_total.min(dof_state.len()) {
                        let v = dof_state[i];
                        v_dofs[i] = v;
                        q_dofs[i] += v * dt;
                    }
                }
            }
        }
        Ok::<_, io::Error>((traj, samples, last_measured as f64, within_limits))
    })?;

    let tolerance = 0.015f64;
    let task_success = within_limits && (measured_final - ctrl.delta_rad).abs() <= tolerance;
    let frames = samples.len();

    atomic_write_json(&req.out_dir.join("trajectory.json"), &Value::Array(trajectory))?;
    atomic_write_json(
        &req.out_dir.join("recording.json"),
        &json!({
            "joints": scene_joint_names,
            "samples": samples,
        }),
    )?;
    atomic_write_json(
        &req.out_dir.join("source.json"),
        &json!({
            "adapter": "dorobot-nexus-native",
            "controller_sha256": controller_hash,
            "backend": backend_name,
            "fixture_profile": req.fixture,
            "nexus": "0.4.0-native-rust",
            "fixture": "fixed-base, zero-gravity inspection (in-process Rust Nexus3D)"
        }),
    )?;

    let result_json = json!({
        "robot": req.robot,
        "recording": true,
        "task_success": task_success,
        "tolerance_rad": tolerance,
        "frames": frames,
        "steps": total_steps,
        "joint": ctrl.joint,
        "measured_delta": measured_final,
        "requested_delta": ctrl.delta_rad,
        "within_limits": within_limits,
        "fixture": req.fixture,
        "backend": backend_name,
        "engine": "nexus3d-native",
        "model_hash": scene.model_hash,
        "controller_hash": controller_hash,
    });
    atomic_write_json(&req.out_dir.join("result.json"), &result_json)?;

    Ok(NativeSimOutcome {
        backend: backend_name.to_owned(),
        task_success,
        joint: ctrl.joint,
        requested_delta: ctrl.delta_rad,
        measured_delta: measured_final,
        within_limits,
        steps: total_steps,
        frames,
        result_json,
    })
}

/// Renders a crisp 640x400 operator camera preview directly from live Nexus 3D body poses (pure Rust),
/// drawing the articulated parent-child URDF kinematic skeleton, chassis silhouette, active actuator
/// sweep arc, and bottom telemetry strip.
#[allow(clippy::too_many_arguments)]
fn render_operator_frame(
    poses: &[nexus3d::rbd::math::Pose],
    edges: &[(usize, usize, bool)],
    q_rel: f32,
    target_rel: f32,
    robot: &str,
    backend_name: &str,
    frame_idx: usize,
    cam_png: &Path,
    latest_png: &Path,
    preview_rgb: &Path,
) {
    let w: u32 = 640;
    let h: u32 = 400;
    let mut rgb = vec![0u8; (w * h * 3) as usize];

    // Deep studio gradient backdrop matching AISLE Studio viewport
    for y in 0..h {
        let t = y as f32 / h as f32;
        let r = (24.0 + t * 14.0) as u8;
        let g = (29.0 + t * 16.0) as u8;
        let b = (40.0 + t * 22.0) as u8;
        for x in 0..w {
            let idx = ((y * w + x) * 3) as usize;
            rgb[idx] = r;
            rgb[idx + 1] = g;
            rgb[idx + 2] = b;
        }
    }

    let is_g1 = robot.eq_ignore_ascii_case("G1");
    let floor_z = if is_g1 { -0.78f32 } else { 0.0f32 };
    let z_center = if is_g1 { -0.05f32 } else { 0.38f32 };
    let cam_dist = if is_g1 { 2.55f32 } else { 2.05f32 };

    let project = |px: f32, py: f32, pz: f32| -> (i32, i32, f32) {
        // 3/4 isometric studio view facing the robot front (+X/+Y)
        let yaw = if is_g1 { -2.35f32 } else { 0.68f32 };
        let pitch = 0.34f32;
        let rx = px * yaw.cos() - py * yaw.sin();
        let ry = px * yaw.sin() + py * yaw.cos();
        let rz = pz - z_center;
        let cx = rx;
        let cy = ry * pitch.sin() + rz * pitch.cos();
        let depth = ry * pitch.cos() - rz * pitch.sin() + cam_dist;
        let scale = 390.0 / depth.max(0.4);
        let sx = (w as f32 * 0.50 + cx * scale) as i32;
        let sy = (h as f32 * 0.52 - cy * scale) as i32;
        (sx, sy, depth)
    };

    // Draw subtle ground plane grid & RGB world origin triad
    for g in -5..=5 {
        let f = g as f32 * 0.25;
        let col = if g == 0 { [66, 78, 102] } else { [42, 49, 66] };
        draw_line(&mut rgb, w, h, project(f, -1.25, floor_z), project(f, 1.25, floor_z), col);
        draw_line(&mut rgb, w, h, project(-1.25, f, floor_z), project(1.25, f, floor_z), col);
    }
    let o0 = project(0.0, 0.0, floor_z);
    draw_thick_line(&mut rgb, w, h, o0, project(0.32, 0.0, floor_z), 1, [220, 82, 82]);
    draw_thick_line(&mut rgb, w, h, o0, project(0.0, 0.32, floor_z), 1, [82, 200, 120]);

    // Ground shadow ellipse beneath robot
    let shadow_c = project(0.0, 0.0, floor_z);
    for dy in -18..=18 {
        for dx in -56..=56 {
            let nx = dx as f32 / 56.0;
            let ny = dy as f32 / 18.0;
            if nx * nx + ny * ny <= 1.0 {
                let x = shadow_c.0 + dx;
                let y = shadow_c.1 + dy;
                if x >= 0 && x < w as i32 && y >= 0 && y < h as i32 {
                    let k = 0.55 + 0.45 * (nx * nx + ny * ny);
                    let idx = ((y as u32 * w + x as u32) * 3) as usize;
                    rgb[idx] = (rgb[idx] as f32 * k) as u8;
                    rgb[idx + 1] = (rgb[idx + 1] as f32 * k) as u8;
                    rgb[idx + 2] = (rgb[idx + 2] as f32 * k) as u8;
                }
            }
        }
    }

    // Draw mobile base chassis silhouette for Adora Nano so its body reads immediately
    if !is_g1 {
        let base_pts = [
            project(-0.18, -0.26, 0.04),
            project(0.18, -0.26, 0.04),
            project(0.18, 0.26, 0.04),
            project(-0.18, 0.26, 0.04),
            project(-0.18, -0.26, 0.28),
            project(0.18, -0.26, 0.28),
            project(0.18, 0.26, 0.28),
            project(-0.18, 0.26, 0.28),
        ];
        // Chassis wireframe + shaded vertical pillars
        for &(a, b) in &[
            (0, 1), (1, 2), (2, 3), (3, 0),
            (4, 5), (5, 6), (6, 7), (7, 4),
            (0, 4), (1, 5), (2, 6), (3, 7),
        ] {
            draw_thick_line(&mut rgb, w, h, base_pts[a], base_pts[b], 2, [198, 206, 220]);
        }
    }

    // Painter-sort real parent-child URDF kinematic edges back-to-front!
    let mut segs: Vec<(f32, usize, usize, bool)> = edges
        .iter()
        .filter_map(|&(p, c, is_target)| {
            // Skip floor body (idx 0)
            if p == 0 || c == 0 {
                return None;
            }
            let pa = poses.get(p)?.translation;
            let pb = poses.get(c)?.translation;
            if !pa.x.is_finite() || !pb.x.is_finite() {
                return None;
            }
            let (_, _, da) = project(pa.x, pa.y, pa.z);
            let (_, _, db) = project(pb.x, pb.y, pb.z);
            Some(((da + db) * 0.5, p, c, is_target))
        })
        .collect();
    segs.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut active_anchor: Option<(f32, f32, f32)> = None;
    for (depth, p, c, is_target) in &segs {
        let pa = poses[*p].translation;
        let pb = poses[*c].translation;
        let a = project(pa.x, pa.y, pa.z);
        let b = project(pb.x, pb.y, pb.z);
        if *is_target {
            active_anchor = Some((pb.x, pb.y, pb.z));
        }
        let thickness = ((11.0 / depth.max(0.9)) as i32).clamp(3, 8);
        let col = if *is_target {
            [56, 214, 232] // Cyan highlight for actively controlled joint link
        } else if is_g1 {
            [176, 188, 206] // Unitree G1 silver-slate skeleton
        } else if pa.z > 0.30 || pb.z > 0.30 {
            [244, 146, 36] // Adora Nano signature articulated orange arms
        } else {
            [196, 204, 218] // Adora Nano white/silver chassis & mast
        };
        draw_thick_line(&mut rgb, w, h, a, b, thickness, col);
        let hub_r = (thickness + 2).clamp(4, 10);
        let hub_col = if *is_target {
            [92, 238, 255]
        } else if is_g1 {
            [68, 162, 245]
        } else {
            [46, 54, 68]
        };
        draw_disc(&mut rgb, w, h, b.0, b.1, hub_r, hub_col);
    }

    // Draw live controlled-joint target (dashed ghost) & measured (bright cyan/amber) articulation indicator
    let (ax, ay, az) = active_anchor.unwrap_or(if is_g1 {
        (0.0, 0.22, 0.28)
    } else {
        (0.16, 0.16, 0.56)
    });
    let joint_pt = project(ax, ay, az);
    let tgt_end = project(ax + 0.28 * target_rel.cos(), ay, az + 0.28 * target_rel.sin());
    let cur_end = project(ax + 0.28 * q_rel.cos(), ay, az + 0.28 * q_rel.sin());
    draw_line(&mut rgb, w, h, joint_pt, tgt_end, [110, 180, 255]);
    draw_thick_line(&mut rgb, w, h, joint_pt, cur_end, 4, [255, 198, 48]);
    draw_disc(&mut rgb, w, h, joint_pt.0, joint_pt.1, 7, [255, 255, 255]);
    draw_disc(&mut rgb, w, h, cur_end.0, cur_end.1, 8, [56, 224, 236]);

    // Clean translucent bottom telemetry HUD strip (rendered in dark slate)
    let hud_y0 = h.saturating_sub(30);
    for y in hud_y0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 3) as usize;
            rgb[idx] = ((rgb[idx] as u16 * 35) / 100) as u8;
            rgb[idx + 1] = ((rgb[idx + 1] as u16 * 35) / 100) as u8;
            rgb[idx + 2] = ((rgb[idx + 2] as u16 * 38) / 100) as u8;
        }
    }
    // Thin top accent line on HUD strip
    for x in 0..w {
        let idx = ((hud_y0 * w + x) * 3) as usize;
        rgb[idx] = 56;
        rgb[idx + 1] = 68;
        rgb[idx + 2] = 88;
    }
    // Live green GPU status dot + crisp bitmap telemetry readout on HUD strip
    draw_disc(&mut rgb, w, h, 16, (hud_y0 + 15) as i32, 4, [48, 209, 88]);
    let hud_text = format!(
        "NEXUS3D {}  {}  Q {:+.4} RAD  F{:02}",
        backend_name.to_uppercase(),
        robot.to_uppercase(),
        q_rel,
        frame_idx + 1
    );
    draw_hud_text(&mut rgb, w, h, 28, hud_y0 + 11, &hud_text, [218, 226, 238]);

    // Encode PNGs + raw RGB preview (4-byte big-endian frame tick + RGB24 matching show_camera format)
    if let Some(img) = image::RgbImage::from_raw(w, h, rgb.clone()) {
        let _ = img.save(cam_png);
        let _ = img.save(latest_png);
    }
    let mut raw = Vec::with_capacity(4 + rgb.len());
    raw.extend_from_slice(&((frame_idx + 1) as u32).to_be_bytes());
    raw.extend_from_slice(&rgb);
    let tmp = preview_rgb.with_extension("rgb.tmp");
    if fs::write(&tmp, &raw).is_ok() {
        let _ = fs::rename(&tmp, preview_rgb);
    }
}

fn draw_hud_text(rgb: &mut [u8], w: u32, h: u32, mut x0: u32, y0: u32, text: &str, col: [u8; 3]) {
    for ch in text.chars() {
        let g = hud_glyph(ch);
        for (ry, row) in g.iter().enumerate() {
            let py = y0 + ry as u32;
            if py >= h {
                continue;
            }
            for rx in 0..5u32 {
                if (row >> (4 - rx)) & 1 != 0 {
                    let px = x0 + rx;
                    if px < w {
                        let idx = ((py * w + px) * 3) as usize;
                        rgb[idx] = col[0];
                        rgb[idx + 1] = col[1];
                        rgb[idx + 2] = col[2];
                    }
                }
            }
        }
        x0 += 7;
    }
}

fn hud_glyph(c: char) -> [u8; 7] {
    match c {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x0E, 0x11, 0x01, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x11, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        _ => [0; 7],
    }
}

fn draw_disc(rgb: &mut [u8], w: u32, h: u32, cx: i32, cy: i32, r: i32, col: [u8; 3]) {
    for dy in -r..=r {
        let y = cy + dy;
        if y < 0 || y >= h as i32 {
            continue;
        }
        for dx in -r..=r {
            let x = cx + dx;
            if x < 0 || x >= w as i32 {
                continue;
            }
            let d2 = dx * dx + dy * dy;
            if d2 <= r * r {
                // Simple Lambertian-style highlight from upper-left
                let k = 0.72 + 0.28 * (1.0 - ((dx + r / 3) as f32 / (r.max(1) as f32)).clamp(-1.0, 1.0));
                let idx = ((y as u32 * w + x as u32) * 3) as usize;
                rgb[idx] = (col[0] as f32 * k).min(255.0) as u8;
                rgb[idx + 1] = (col[1] as f32 * k).min(255.0) as u8;
                rgb[idx + 2] = (col[2] as f32 * k).min(255.0) as u8;
            }
        }
    }
}

fn draw_line(rgb: &mut [u8], w: u32, h: u32, a: (i32, i32, f32), b: (i32, i32, f32), col: [u8; 3]) {
    let steps = (a.0 - b.0).abs().max((a.1 - b.1).abs()).max(1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let x = (a.0 as f32 + (b.0 - a.0) as f32 * t) as i32;
        let y = (a.1 as f32 + (b.1 - a.1) as f32 * t) as i32;
        if x >= 0 && x < w as i32 && y >= 0 && y < h as i32 {
            let idx = ((y as u32 * w + x as u32) * 3) as usize;
            rgb[idx] = col[0];
            rgb[idx + 1] = col[1];
            rgb[idx + 2] = col[2];
        }
    }
}

fn draw_thick_line(
    rgb: &mut [u8],
    w: u32,
    h: u32,
    a: (i32, i32, f32),
    b: (i32, i32, f32),
    radius: i32,
    col: [u8; 3],
) {
    let steps = (a.0 - b.0).abs().max((a.1 - b.1).abs()).max(1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let x = (a.0 as f32 + (b.0 - a.0) as f32 * t) as i32;
        let y = (a.1 as f32 + (b.1 - a.1) as f32 * t) as i32;
        draw_disc(rgb, w, h, x, y, radius, col);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_nexus3d_adora_nano_closed_loop_sim_converges_without_python() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let urdf = root.join("data/adora_nano/adora_nano.urdf");
        assert!(urdf.is_file(), "missing {}", urdf.display());

        let out_dir = std::env::temp_dir().join(format!(
            "dorobot-nexus-native-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&out_dir);
        let prep_dir = out_dir.join("prepare");
        let run_dir = out_dir.join("run");

        let ctrl = prepare_controller(
            "Nano",
            &urdf,
            "Inspect the left shoulder with a small positive joint movement.",
            "reference",
            &prep_dir,
            None,
            Some(0.1),
            None,
            None,
            None,
        )
        .expect("prepare_controller succeeded");
        assert_eq!(ctrl.joint, "left_j2_pitch");

        let outcome = run_native_simulation(&NativeSimRequest {
            robot: "Nano".into(),
            urdf_path: urdf,
            controller_path: prep_dir.join("controller.json"),
            fixture: "standard".into(),
            out_dir: run_dir.clone(),
            bound_scene_path: None,
        })
        .expect("run_native_simulation succeeded");

        eprintln!(
            "[native nexus3d] backend={} joint={} requested={:+.4} measured={:+.5} passed={} steps={} frames={}",
            outcome.backend,
            outcome.joint,
            outcome.requested_delta,
            outcome.measured_delta,
            outcome.task_success,
            outcome.steps,
            outcome.frames
        );
        assert!(outcome.within_limits);
        assert!(outcome.task_success, "expected Passed: {outcome:?}");
        assert_eq!(outcome.frames, 25);
        assert!(run_dir.join("result.json").is_file());
        assert!(run_dir.join("recording.json").is_file());
        assert!(run_dir.join("trajectory.json").is_file());
        assert!(run_dir.join("frame.png").is_file());
        assert!(run_dir.join("preview.rgb").is_file());
        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn native_nexus3d_unitree_g1_closed_loop_sim_converges_without_python() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let urdf = root.join("data/g1/g1.urdf");
        assert!(urdf.is_file(), "missing {}", urdf.display());

        let out_dir = std::env::temp_dir().join(format!(
            "dorobot-nexus-native-g1-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&out_dir);
        let prep_dir = out_dir.join("prepare");
        let run_dir = out_dir.join("run");

        let ctrl = prepare_controller(
            "G1",
            &urdf,
            "Inspect the left shoulder with a small positive joint movement.",
            "reference",
            &prep_dir,
            None,
            Some(0.1),
            None,
            None,
            None,
        )
        .expect("prepare_controller G1 succeeded");
        assert_eq!(ctrl.joint, "left_shoulder_pitch_joint");

        let outcome = run_native_simulation(&NativeSimRequest {
            robot: "G1".into(),
            urdf_path: urdf,
            controller_path: prep_dir.join("controller.json"),
            fixture: "standard".into(),
            out_dir: run_dir.clone(),
            bound_scene_path: None,
        })
        .expect("run_native_simulation G1 succeeded");

        eprintln!(
            "[native nexus3d G1] backend={} joint={} requested={:+.4} measured={:+.5} passed={} steps={} frames={}",
            outcome.backend,
            outcome.joint,
            outcome.requested_delta,
            outcome.measured_delta,
            outcome.task_success,
            outcome.steps,
            outcome.frames
        );
        assert!(outcome.within_limits);
        assert!(outcome.task_success, "expected G1 Passed: {outcome:?}");
        assert_eq!(outcome.frames, 25);
        assert!(run_dir.join("result.json").is_file());
        assert!(run_dir.join("frame.png").is_file());
        let _ = fs::remove_dir_all(&out_dir);
    }
}
