//! REUSE #1: Pure-Rust SE(3) Transform Tree backed by `dorobot-org/dora-pose-tree`
//! (`dora-pose-tree` + zero-copy `DPT1` binary wire codec `dora-pose-tree-wire`).
//!
//! Replaces hand-coded 2D trigonometry across AISLE Studio's L2 Dora 1.1.0 skill graph
//! with a time-indexed SE(3) kinematic frame tree for Adora Nano:
//!   `world -> odom -> base_link -> torso_link -> head_pan -> head_camera -> head_camera_optical`
//!                               `-> left_ee`
//!                               `-> left_wrist_camera -> left_wrist_camera_optical`

use std::time::{SystemTime, UNIX_EPOCH};

use dora_pose_tree::{FrameId, FrameKey, Pose3, PoseTree, PoseTreeConfig, QueryMode, QueryOptions};
use dora_pose_tree_wire::{
    apply_wire_bytes, encode_dynamic_batch, encode_manifest, encode_static_batch, encoded_size,
    PacketKind, TfFrameEntry, TfWireSample,
};
use serde_json::{json, Value};

pub const FRAME_WORLD: &str = "world";
pub const FRAME_ODOM: &str = "odom";
pub const FRAME_BASE: &str = "base_link";
pub const FRAME_TORSO: &str = "torso_link";
pub const FRAME_HEAD_MOUNT: &str = "head_mount";
pub const FRAME_HEAD_CAM: &str = "head_camera";
pub const FRAME_HEAD_OPTICAL: &str = "head_camera_optical";
pub const FRAME_LEFT_EE: &str = "left_ee";
pub const FRAME_LEFT_WRIST_CAM: &str = "left_wrist_camera";
pub const FRAME_LEFT_WRIST_OPTICAL: &str = "left_wrist_camera_optical";

pub const BASE_Z_M: f64 = 0.036;

/// Calibrated Adora Nano kinematic transform tree powered by `dorobot-org/dora-pose-tree`.
pub struct NanoPoseTree {
    tree: PoseTree,
    f_odom: FrameId,
    f_base: FrameId,
    f_head_mount: FrameId,
    f_head_cam: FrameId,
    f_left_ee: FrameId,
    last_stamp_ns: i64,
    last_base_pose: Pose3,
    last_head_pose: Pose3,
    last_left_ee_pose: Pose3,
}

impl Default for NanoPoseTree {
    fn default() -> Self {
        Self::new()
    }
}

impl NanoPoseTree {
    /// Initializes an Adora Nano SE(3) `PoseTree` with calibrated static frames.
    pub fn new() -> Self {
        let cfg = PoseTreeConfig {
            max_frames: 64,
            max_static_edges: 64,
            max_static_history: 4,
            max_dynamic_edges: 16,
            max_samples_per_edge: 512,
            default_max_extrapolation_ns: 250_000_000, // 250 ms bounded extrapolation
        };
        let tree = PoseTree::new(cfg);

        let f_world = tree.find_or_create_frame(FRAME_WORLD).expect("frame world");
        let f_odom = tree.find_or_create_frame(FRAME_ODOM).expect("frame odom");
        let f_base = tree.find_or_create_frame(FRAME_BASE).expect("frame base_link");
        let f_torso = tree.find_or_create_frame(FRAME_TORSO).expect("frame torso_link");
        let f_head_mount = tree
            .find_or_create_frame(FRAME_HEAD_MOUNT)
            .expect("frame head_mount");
        let f_head_cam = tree
            .find_or_create_frame(FRAME_HEAD_CAM)
            .expect("frame head_camera");
        let f_head_optical = tree
            .find_or_create_frame(FRAME_HEAD_OPTICAL)
            .expect("frame head_camera_optical");
        let f_left_ee = tree
            .find_or_create_frame(FRAME_LEFT_EE)
            .expect("frame left_ee");
        let f_left_wrist_cam = tree
            .find_or_create_frame(FRAME_LEFT_WRIST_CAM)
            .expect("frame left_wrist_camera");
        let f_left_wrist_optical = tree
            .find_or_create_frame(FRAME_LEFT_WRIST_OPTICAL)
            .expect("frame left_wrist_camera_optical");

        // Static calibrated Adora Nano URDF mounts.
        let _ = tree.set_static(f_world, f_odom, Pose3::identity());
        let _ = tree.set_static(
            f_base,
            f_torso,
            Pose3::from_xyz_rpy([0.0, 0.0, 0.42], [0.0, 0.0, 0.0]).unwrap(),
        );
        let _ = tree.set_static(
            f_torso,
            f_head_mount,
            Pose3::from_xyz_rpy([0.055, 0.0, 0.34], [0.0, 0.0, 0.0]).unwrap(),
        );
        let _ = tree.set_static(f_head_cam, f_head_optical, Pose3::BODY_TO_OPTICAL);
        let _ = tree.set_static(
            f_left_ee,
            f_left_wrist_cam,
            Pose3::from_xyz_rpy([-0.035, 0.0, 0.045], [0.0, 0.25, 0.0]).unwrap(),
        );
        let _ = tree.set_static(
            f_left_wrist_cam,
            f_left_wrist_optical,
            Pose3::BODY_TO_OPTICAL,
        );

        let stamp0 = 1_i64;
        let base0 = Pose3::from_xyz_rpy([0.0, 0.0, BASE_Z_M], [0.0, 0.0, 0.0]).unwrap();
        let head0 = Pose3::from_xyz_rpy([0.04, 0.0, 0.03], [0.0, 0.55, 0.0]).unwrap();
        let ee0 = Pose3::from_xyz_rpy([0.20, 0.20, 0.50], [0.0, 0.0, 0.0]).unwrap();
        let _ = tree.set(f_odom, f_base, stamp0, base0);
        let _ = tree.set(f_head_mount, f_head_cam, stamp0, head0);
        let _ = tree.set(f_base, f_left_ee, stamp0, ee0);

        Self {
            tree,
            f_odom,
            f_base,
            f_head_mount,
            f_head_cam,
            f_left_ee,
            last_stamp_ns: stamp0,
            last_base_pose: base0,
            last_head_pose: head0,
            last_left_ee_pose: ee0,
        }
    }

    pub fn inner(&self) -> &PoseTree {
        &self.tree
    }

    fn next_stamp(&mut self, stamp_ns: Option<i64>) -> i64 {
        let candidate = stamp_ns.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as i64)
                .unwrap_or(self.last_stamp_ns + 1_000_000)
        });
        let s = if candidate <= self.last_stamp_ns {
            self.last_stamp_ns + 1
        } else {
            candidate
        };
        self.last_stamp_ns = s;
        s
    }

    /// Updates `odom -> base_link` from live odometry (`x_m, y_m, yaw_rad`) and optional head joints.
    pub fn update_from_odom(
        &mut self,
        x_m: f64,
        y_m: f64,
        yaw_rad: f64,
        head_pan_rad: Option<f64>,
        head_tilt_rad: Option<f64>,
        stamp_ns: Option<i64>,
    ) -> Result<i64, String> {
        let s = self.next_stamp(stamp_ns);
        let base_pose = Pose3::from_xyz_rpy([x_m, y_m, BASE_Z_M], [0.0, 0.0, yaw_rad])
            .map_err(|e| format!("Pose3 base invalid: {e:?}"))?;
        self.tree
            .set(self.f_odom, self.f_base, s, base_pose)
            .map_err(|e| format!("PoseTree::set(odom->base_link): {e:?}"))?;
        self.last_base_pose = base_pose;

        if head_pan_rad.is_some() || head_tilt_rad.is_some() {
            let pan = head_pan_rad.unwrap_or(0.0);
            let tilt = head_tilt_rad.unwrap_or(0.55);
            let head_pose = Pose3::from_xyz_rpy([0.04, 0.0, 0.03], [0.0, tilt, pan])
                .map_err(|e| format!("Pose3 head invalid: {e:?}"))?;
            self.tree
                .set(self.f_head_mount, self.f_head_cam, s, head_pose)
                .map_err(|e| format!("PoseTree::set(head_mount->head_camera): {e:?}"))?;
            self.last_head_pose = head_pose;
        }
        Ok(s)
    }

    /// Updates `base_link -> left_ee` from live `/kinematics/fk` or encoder feedback.
    pub fn update_left_ee(&mut self, xyz_base: [f64; 3], stamp_ns: Option<i64>) -> Result<i64, String> {
        let s = self.next_stamp(stamp_ns);
        let ee_pose = Pose3::from_xyz_rpy(xyz_base, [0.0, 0.0, 0.0])
            .map_err(|e| format!("Pose3 left_ee invalid: {e:?}"))?;
        self.tree
            .set(self.f_base, self.f_left_ee, s, ee_pose)
            .map_err(|e| format!("PoseTree::set(base_link->left_ee): {e:?}"))?;
        self.last_left_ee_pose = ee_pose;
        Ok(s)
    }

    /// Updates `odom -> base_link` and `head_camera` directly from a `/sense` JSON payload.
    pub fn update_from_sense_json(&mut self, sense: &Value) -> Result<i64, String> {
        let od = &sense["odometry"];
        let x = od["x_m"].as_f64().unwrap_or(0.0);
        let y = od["y_m"].as_f64().unwrap_or(0.0);
        let yaw = od["yaw_rad"].as_f64().unwrap_or(0.0);
        let enc = &sense["encoders_by_name"];
        let pan = enc["head_pan_joint"].as_f64();
        let tilt = enc["head_tilt_joint"].as_f64();
        let sim_ns = sense["sim_time_s"]
            .as_f64()
            .filter(|t| t.is_finite() && *t > 0.0)
            .map(|t| (t * 1e9) as i64);
        self.update_from_odom(x, y, yaw, pan, tilt, sim_ns)
    }

    /// Queries the latest SE(3) transform `target_from_source` (`T_target_source`).
    pub fn lookup_latest(&self, target_frame: &str, source_frame: &str) -> Result<Pose3, String> {
        let tgt = self
            .tree
            .find_frame(target_frame)
            .ok_or_else(|| format!("Unknown target frame '{target_frame}'"))?;
        let src = self
            .tree
            .find_frame(source_frame)
            .ok_or_else(|| format!("Unknown source frame '{source_frame}'"))?;
        self.tree
            .get_latest(tgt, src)
            .map_err(|e| format!("PoseTree::get_latest({target_frame}<-{source_frame}): {e:?}"))
    }

    /// Queries time-indexed SE(3) transform at `stamp_ns` with interpolation fallback.
    pub fn lookup_at(
        &self,
        target_frame: &str,
        source_frame: &str,
        stamp_ns: i64,
    ) -> Result<Pose3, String> {
        let tgt = self
            .tree
            .find_frame(target_frame)
            .ok_or_else(|| format!("Unknown target frame '{target_frame}'"))?;
        let src = self
            .tree
            .find_frame(source_frame)
            .ok_or_else(|| format!("Unknown source frame '{source_frame}'"))?;
        self.tree
            .get(
                tgt,
                src,
                stamp_ns,
                QueryOptions {
                    mode: QueryMode::Interpolate,
                    max_extrapolation_ns: Some(250_000_000),
                },
            )
            .or_else(|_| self.tree.get_latest(tgt, src))
            .map_err(|e| format!("PoseTree::get({target_frame}<-{source_frame}@{stamp_ns}): {e:?}"))
    }

    /// Transforms a 3D point from `source_frame` into `target_frame` using `dora-pose-tree`.
    pub fn transform_point(
        &self,
        target_frame: &str,
        source_frame: &str,
        point_xyz: [f64; 3],
    ) -> Result<[f64; 3], String> {
        let pose = self.lookup_latest(target_frame, source_frame)?;
        Ok(pose.transform_point(point_xyz))
    }

    /// Projects a floor/object point in `base_link` (`[bx, by]`) into `world` XY via `dora-pose-tree`.
    pub fn base_xy_to_world_xy(&self, base_xy: [f64; 2]) -> Result<[f64; 2], String> {
        let p = self.transform_point(FRAME_WORLD, FRAME_BASE, [base_xy[0], base_xy[1], 0.0])?;
        Ok([p[0], p[1]])
    }

    /// Projects a world point `[wx, wy]` into `base_link` XY via `dora-pose-tree`.
    pub fn world_xy_to_base_xy(&self, world_xy: [f64; 2]) -> Result<[f64; 2], String> {
        let p = self.transform_point(FRAME_BASE, FRAME_WORLD, [world_xy[0], world_xy[1], BASE_Z_M])?;
        Ok([p[0], p[1]])
    }

    /// Encodes a zero-copy `DPT1` wire manifest + dynamic batch snapshot for streaming over Dora Arrow IPC.
    pub fn encode_dpt1_snapshot(&self) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>), String> {
        let mut entries = Vec::new();
        self.tree.for_each_frame(|_id, _key, name| {
            if let Some(n) = name {
                if let Ok(entry) = TfFrameEntry::from_name(n) {
                    entries.push(entry);
                }
            }
        });
        let manifest_len = encoded_size(PacketKind::FrameManifest, entries.len());
        let mut manifest_buf = vec![0u8; manifest_len];
        encode_manifest(&entries, &mut manifest_buf)
            .map_err(|e| format!("encode_manifest: {e:?}"))?;

        let static_samples = [
            TfWireSample::new(
                FrameKey::from_name(FRAME_WORLD),
                FrameKey::from_name(FRAME_ODOM),
                0,
                Pose3::identity(),
            ),
            TfWireSample::new(
                FrameKey::from_name(FRAME_HEAD_CAM),
                FrameKey::from_name(FRAME_HEAD_OPTICAL),
                0,
                Pose3::BODY_TO_OPTICAL,
            ),
        ];
        let static_len = encoded_size(PacketKind::StaticBatch, static_samples.len());
        let mut static_buf = vec![0u8; static_len];
        encode_static_batch(&static_samples, &mut static_buf)
            .map_err(|e| format!("encode_static_batch: {e:?}"))?;

        let dyn_samples = [
            TfWireSample::new(
                FrameKey::from_name(FRAME_ODOM),
                FrameKey::from_name(FRAME_BASE),
                self.last_stamp_ns,
                self.last_base_pose,
            ),
            TfWireSample::new(
                FrameKey::from_name(FRAME_HEAD_MOUNT),
                FrameKey::from_name(FRAME_HEAD_CAM),
                self.last_stamp_ns,
                self.last_head_pose,
            ),
            TfWireSample::new(
                FrameKey::from_name(FRAME_BASE),
                FrameKey::from_name(FRAME_LEFT_EE),
                self.last_stamp_ns,
                self.last_left_ee_pose,
            ),
        ];
        let dyn_len = encoded_size(PacketKind::DynamicBatch, dyn_samples.len());
        let mut dyn_buf = vec![0u8; dyn_len];
        encode_dynamic_batch(&dyn_samples, &mut dyn_buf)
            .map_err(|e| format!("encode_dynamic_batch: {e:?}"))?;

        Ok((manifest_buf, static_buf, dyn_buf))
    }

    /// Applies an incoming `DPT1` binary wire packet directly onto this `PoseTree`.
    pub fn apply_dpt1_packet(&self, bytes: &[u8]) -> Result<usize, String> {
        let rep = apply_wire_bytes(&self.tree, bytes)
            .map_err(|e| format!("apply_wire_bytes(DPT1): {e:?}"))?;
        Ok(rep.applied)
    }

    /// Handles a Dora JSON RPC request on `pose_tree_node` (`update_odom`, `update_left_ee`,
    /// `lookup`, `transform_point`, `base_to_world_xy`, `world_to_base_xy`, `dpt1_snapshot`, `frames`).
    pub fn handle_rpc(&mut self, op: &str, args: &Value) -> Value {
        match op {
            "update_odom" => {
                let x = args["x_m"].as_f64().unwrap_or(0.0);
                let y = args["y_m"].as_f64().unwrap_or(0.0);
                let yaw = args["yaw_rad"].as_f64().unwrap_or(0.0);
                let pan = args["head_pan_rad"].as_f64();
                let tilt = args["head_tilt_rad"].as_f64();
                let stamp = args["stamp_ns"].as_i64();
                match self.update_from_odom(x, y, yaw, pan, tilt, stamp) {
                    Ok(s) => json!({
                        "ok": true,
                        "stamp_ns": s,
                        "tree_version": self.tree.current_version(),
                    }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            }
            "update_sense" => match self.update_from_sense_json(args) {
                Ok(s) => json!({
                    "ok": true,
                    "stamp_ns": s,
                    "tree_version": self.tree.current_version(),
                }),
                Err(e) => json!({ "ok": false, "error": e }),
            },
            "update_left_ee" => {
                let xyz = [
                    args["xyz"][0].as_f64().unwrap_or(0.20),
                    args["xyz"][1].as_f64().unwrap_or(0.20),
                    args["xyz"][2].as_f64().unwrap_or(0.50),
                ];
                match self.update_left_ee(xyz, args["stamp_ns"].as_i64()) {
                    Ok(s) => json!({ "ok": true, "stamp_ns": s }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            }
            "lookup" => {
                let target = args["target"].as_str().unwrap_or(FRAME_WORLD);
                let source = args["source"].as_str().unwrap_or(FRAME_BASE);
                let pose_res = if let Some(ts) = args["stamp_ns"].as_i64() {
                    self.lookup_at(target, source, ts)
                } else {
                    self.lookup_latest(target, source)
                };
                match pose_res {
                    Ok(p) => json!({
                        "ok": true,
                        "target": target,
                        "source": source,
                        "translation": p.translation,
                        "rotation_xyzw": p.rotation,
                        "matrix4": p.to_matrix4(),
                    }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            }
            "transform_point" => {
                let target = args["target"].as_str().unwrap_or(FRAME_WORLD);
                let source = args["source"].as_str().unwrap_or(FRAME_BASE);
                let pt = [
                    args["point"][0].as_f64().unwrap_or(0.0),
                    args["point"][1].as_f64().unwrap_or(0.0),
                    args["point"][2].as_f64().unwrap_or(0.0),
                ];
                match self.transform_point(target, source, pt) {
                    Ok(out) => json!({
                        "ok": true,
                        "target": target,
                        "source": source,
                        "point": out,
                    }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            }
            "base_to_world_xy" => {
                let xy = [
                    args["xy"][0].as_f64().unwrap_or(0.0),
                    args["xy"][1].as_f64().unwrap_or(0.0),
                ];
                match self.base_xy_to_world_xy(xy) {
                    Ok(w) => json!({ "ok": true, "world_xy": w }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            }
            "world_to_base_xy" => {
                let xy = [
                    args["xy"][0].as_f64().unwrap_or(0.0),
                    args["xy"][1].as_f64().unwrap_or(0.0),
                ];
                match self.world_xy_to_base_xy(xy) {
                    Ok(b) => json!({ "ok": true, "base_xy": b }),
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            }
            "dpt1_snapshot" => match self.encode_dpt1_snapshot() {
                Ok((m, s, d)) => json!({
                    "ok": true,
                    "protocol": "DPT1",
                    "manifest_bytes": m.len(),
                    "static_bytes": s.len(),
                    "dynamic_bytes": d.len(),
                    "stamp_ns": self.last_stamp_ns,
                }),
                Err(e) => json!({ "ok": false, "error": e }),
            },
            "frames" => {
                let mut names = Vec::new();
                self.tree.for_each_frame(|_id, _key, name| {
                    if let Some(n) = name {
                        names.push(n.to_owned());
                    }
                });
                names.sort();
                json!({
                    "ok": true,
                    "backend": "dorobot-org/dora-pose-tree",
                    "protocol": "DPT1",
                    "frames": names,
                    "last_stamp_ns": self.last_stamp_ns,
                })
            }
            other => json!({ "ok": false, "error": format!("Unknown pose_tree op: {other}") }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nano_pose_tree_transforms_match_se3_and_roundtrip_dpt1() {
        let mut pt = NanoPoseTree::new();
        let yaw = std::f64::consts::FRAC_PI_2; // +90 deg facing +Y
        pt.update_from_odom(1.2, -0.5, yaw, Some(0.0), Some(0.62), Some(1_000_000_000))
            .unwrap();

        // Point +0.32 m forward, +0.18 m left in base_link -> in world when facing +Y:
        // wx = 1.2 - 0.18 = 1.02, wy = -0.5 + 0.32 = -0.18
        let w = pt.base_xy_to_world_xy([0.32, 0.18]).unwrap();
        assert!((w[0] - 1.02).abs() < 1e-6, "wx={}", w[0]);
        assert!((w[1] - (-0.18)).abs() < 1e-6, "wy={}", w[1]);

        let back = pt.world_xy_to_base_xy(w).unwrap();
        assert!((back[0] - 0.32).abs() < 1e-6, "bx={}", back[0]);
        assert!((back[1] - 0.18).abs() < 1e-6, "by={}", back[1]);

        // Head optical chain resolves cleanly through BODY_TO_OPTICAL
        let head_opt = pt.lookup_latest(FRAME_WORLD, FRAME_HEAD_OPTICAL).unwrap();
        assert!(head_opt.translation[2] > 0.70 && head_opt.translation[2] < 0.90);

        // Zero-copy DPT1 binary snapshot encodes & applies cleanly to a fresh consumer PoseTree
        let (manifest_pkt, static_pkt, dyn_pkt) = pt.encode_dpt1_snapshot().unwrap();
        assert!(manifest_pkt.starts_with(b"DPT1"));
        assert!(dyn_pkt.starts_with(b"DPT1"));

        let consumer = NanoPoseTree::new();
        assert!(consumer.apply_dpt1_packet(&manifest_pkt).unwrap() >= 6);
        assert!(consumer.apply_dpt1_packet(&static_pkt).unwrap() >= 2);
        assert_eq!(consumer.apply_dpt1_packet(&dyn_pkt).unwrap(), 3);
        let w2 = consumer.base_xy_to_world_xy([0.32, 0.18]).unwrap();
        assert!((w2[0] - 1.02).abs() < 1e-6);
        assert!((w2[1] - (-0.18)).abs() < 1e-6);
    }
}
