#!/usr/bin/env python3
"""
MuJoCo 3.11 Physics Server for AISLE Studio (Drop-in Multi-Engine Backend).

Speaks the exact same HTTP protocol as `nano_sim_server` (Nexus 3D) so AISLE Studio's
native Metal 3D viewport, 2x2 cameras, replay recorder, and Dora skills seamlessly
switch between `Nexus 3D` (:8766) and `MuJoCo 3.11` (:8767) — featuring:
  - True continuum inextensible woven cotton `flexcomp` cloth with BVH self-collision
    supporting arbitrary N garments (e.g., 3 crumpled children's T-shirts simultaneously);
  - General force-limited Kelvin-Voigt bimanual cloth pinch physics (works on ANY vertex
    of ANY garment when physical gripper jaws close — zero hardcoded corners);
  - Real gripper-pad <-> cloth contact physics (`conaffinity=5`) for smoothing & pushing;
  - Smooth planar mobile base (`base_x, base_y, base_yaw`) along workbenches;
  - Symmetric dual-arm Jacobian IK (`left` & `right`) + onboard RGB/cloth perception;
  - Ground-truth 3D cloth folding compactness & Clean-Zone judge (`/debug/eval`, `/debug/judge`).
"""
from __future__ import annotations

import argparse
import json
import math
import os
import queue
import struct
import threading
import time
import urllib.parse
import xml.etree.ElementTree as ET
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import mujoco
import numpy as np

BASE_SPAWN_Z = 0.036
DEFAULT_EMPTY_SCENE = {"gravity_z": -9.81, "friction": 0.9, "objects": []}


def quat_mul(q1: np.ndarray, q2: np.ndarray) -> np.ndarray:
    """Hamilton product for MuJoCo [w, x, y, z] quaternions."""
    w1, x1, y1, z1 = q1
    w2, x2, y2, z2 = q2
    return np.array(
        [
            w1 * w2 - x1 * x2 - y1 * y2 - z1 * z2,
            w1 * x2 + x1 * w2 + y1 * z2 - z1 * y2,
            w1 * y2 - x1 * z2 + y1 * w2 + z1 * x2,
            w1 * z2 + x1 * y2 - y1 * x2 + z1 * w2,
        ],
        dtype=np.float64,
    )


def quat_rotate(q: np.ndarray, v: np.ndarray) -> np.ndarray:
    """Rotates vector v by MuJoCo [w, x, y, z] quaternion q."""
    w, x, y, z = q
    u = np.array([x, y, z], dtype=np.float64)
    t = 2.0 * np.cross(u, v)
    return v + w * t + np.cross(u, t)


def rpy_to_quat_wxyz(rpy: list[float]) -> np.ndarray:
    r, p, y = rpy
    cr, sr = math.cos(r * 0.5), math.sin(r * 0.5)
    cp, sp = math.cos(p * 0.5), math.sin(p * 0.5)
    cy, sy = math.cos(y * 0.5), math.sin(y * 0.5)
    return np.array(
        [
            cr * cp * cy + sr * sp * sy,
            sr * cp * cy - cr * sp * sy,
            cr * sp * cy + sr * cp * sy,
            cr * cp * sy - sr * sp * cy,
        ],
        dtype=np.float64,
    )


def parse_color_rgba(color_hex: str | None) -> list[float]:
    if not color_hex:
        return [0.72, 0.74, 0.78, 1.0]
    s = color_hex.strip().lstrip("#")
    named = {
        "red": "E03028",
        "green": "28B848",
        "blue": "2C6AE8",
        "sky": "38BDF8",
        "coral": "FB7185",
        "pink": "FB7185",
        "yellow": "F2D024",
        "lemon": "FACC15",
        "cyan": "18C4D8",
        "purple": "9E32E0",
        "white": "EDF0F5",
        "wood": "C89B6E",
    }
    s = named.get(s.lower(), s)
    if len(s) == 6:
        try:
            r = int(s[0:2], 16) / 255.0
            g = int(s[2:4], 16) / 255.0
            b = int(s[4:6], 16) / 255.0
            return [r, g, b, 1.0]
        except ValueError:
            pass
    return [0.72, 0.74, 0.78, 1.0]


def convex_hull_area_2d(pts: np.ndarray) -> float:
    """Exact 2D convex hull area via Andrew's monotone chain for `(N, 2)` points."""
    if len(pts) < 3:
        return 0.0
    ordered = sorted({(round(float(p[0]), 6), round(float(p[1]), 6)) for p in pts})
    if len(ordered) < 3:
        return 0.0

    def cross(o, a, b):
        return (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])

    lower = []
    for p in ordered:
        while len(lower) >= 2 and cross(lower[-2], lower[-1], p) <= 0.0:
            lower.pop()
        lower.append(p)
    upper = []
    for p in reversed(ordered):
        while len(upper) >= 2 and cross(upper[-2], upper[-1], p) <= 0.0:
            upper.pop()
        upper.append(p)
    hull = lower[:-1] + upper[:-1]
    if len(hull) < 3:
        return 0.0
    area = 0.0
    n = len(hull)
    for i in range(n):
        x1, y1 = hull[i]
        x2, y2 = hull[(i + 1) % n]
        area += x1 * y2 - x2 * y1
    return abs(area) * 0.5


def parse_urdf_fixed_links(urdf_path: str) -> dict[str, tuple[str, np.ndarray, np.ndarray]]:
    """Returns map: fixed_child_link -> (parent_link, rel_pos, rel_quat_wxyz)."""
    tree = ET.parse(urdf_path)
    root = tree.getroot()
    fixed_map: dict[str, tuple[str, np.ndarray, np.ndarray]] = {}
    for j in root.findall("joint"):
        if j.attrib.get("type") != "fixed":
            continue
        p_el = j.find("parent")
        c_el = j.find("child")
        if p_el is None or c_el is None:
            continue
        parent = p_el.attrib["link"]
        child = c_el.attrib["link"]
        orig = j.find("origin")
        xyz = [0.0, 0.0, 0.0]
        rpy = [0.0, 0.0, 0.0]
        if orig is not None:
            if "xyz" in orig.attrib:
                xyz = [float(x) for x in orig.attrib["xyz"].split()]
            if "rpy" in orig.attrib:
                rpy = [float(x) for x in orig.attrib["rpy"].split()]
        fixed_map[child] = (parent, np.array(xyz, dtype=np.float64), rpy_to_quat_wxyz(rpy))
    return fixed_map


def encode_png(rgb: np.ndarray) -> bytes:
    h, w, _ = rgb.shape
    raw = b"".join(b"\x00" + rgb[y].tobytes() for y in range(h))

    def chunk(tag: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw, 6))
        + chunk(b"IEND", b"")
    )


def hollow_bin_boxes(dims: list[float], wall_t: float = 0.022) -> list[tuple[str, list[float], list[float]]]:
    dx, dy, dz = max(dims[0], 0.06), max(dims[1], 0.06), max(dims[2], 0.05)
    wt = min(wall_t, dx * 0.18, dy * 0.18)
    ft = min(wt, dz * 0.25)
    wh = max(dz - ft, 0.02)
    wcz = ft + wh * 0.5
    inner_y = max(dy - 2.0 * wt, 0.02)
    return [
        ("bin_floor", [0.0, 0.0, ft * 0.5], [dx, dy, ft]),
        ("wall_north", [0.0, (dy - wt) * 0.5, wcz], [dx, wt, wh]),
        ("wall_south", [0.0, -(dy - wt) * 0.5, wcz], [dx, wt, wh]),
        ("wall_east", [(dx - wt) * 0.5, 0.0, wcz], [wt, inner_y, wh]),
        ("wall_west", [-(dx - wt) * 0.5, 0.0, wcz], [wt, inner_y, wh]),
    ]


def furniture_boxes(asset_id: str, dims: list[float]) -> list[tuple[str, list[float], list[float]]]:
    dx, dy, dz = max(dims[0], 0.16), max(dims[1], 0.16), max(dims[2], 0.16)
    aid = (asset_id or "").strip().lower()
    if aid == "coffee_table":
        top_t = max(0.025, min(0.05, dz * 0.10))
        leg_h = max(0.05, dz - top_t)
        leg_w = max(0.036, min(0.065, min(dx, dy) * 0.095))
        lx = max(0.04, dx * 0.5 - leg_w * 0.85)
        ly = max(0.04, dy * 0.5 - leg_w * 0.85)
        return [
            ("top", [0.0, 0.0, dz - top_t * 0.5], [dx, dy, top_t]),
            ("leg_fl", [lx, ly, leg_h * 0.5], [leg_w, leg_w, leg_h]),
            ("leg_fr", [lx, -ly, leg_h * 0.5], [leg_w, leg_w, leg_h]),
            ("leg_bl", [-lx, ly, leg_h * 0.5], [leg_w, leg_w, leg_h]),
            ("leg_br", [-lx, -ly, leg_h * 0.5], [leg_w, leg_w, leg_h]),
        ]
    if aid == "sofa":
        seat_h = dz * 0.52
        back_t = max(0.10, min(0.20, dy * 0.24))
        arm_w = max(0.09, min(0.18, dx * 0.10))
        arm_h = dz * 0.74
        seat_w = max(0.20, dx - 2.0 * arm_w)
        seat_d = max(0.20, dy - back_t)
        return [
            ("sofa_seat", [0.0, back_t * 0.5, seat_h * 0.5], [seat_w, seat_d, seat_h]),
            ("sofa_backrest", [0.0, -(dy - back_t) * 0.5, dz * 0.5], [dx, back_t, dz]),
            ("sofa_arm_left", [-(dx - arm_w) * 0.5, back_t * 0.5, arm_h * 0.5], [arm_w, seat_d, arm_h]),
            ("sofa_arm_right", [(dx - arm_w) * 0.5, back_t * 0.5, arm_h * 0.5], [arm_w, seat_d, arm_h]),
        ]
    if aid == "bedroom_chair":
        seat_z = dz * 0.50
        seat_t = max(0.035, min(0.07, dz * 0.08))
        leg_h = max(0.08, seat_z - seat_t)
        leg_w = max(0.032, min(0.055, min(dx, dy) * 0.09))
        back_t = max(0.04, min(0.08, dx * 0.12))
        back_h = max(0.15, dz - seat_z)
        lx = max(0.05, dx * 0.5 - leg_w * 0.7)
        ly = max(0.05, dy * 0.5 - leg_w * 0.7)
        return [
            ("chair_seat", [0.0, 0.0, seat_z - seat_t * 0.5], [dx, dy, seat_t]),
            ("chair_backrest", [-(dx - back_t) * 0.5, 0.0, seat_z + back_h * 0.5], [back_t, dy, back_h]),
            ("leg_fl", [lx, ly, leg_h * 0.5], [leg_w, leg_w, leg_h]),
            ("leg_fr", [lx, -ly, leg_h * 0.5], [leg_w, leg_w, leg_h]),
            ("leg_bl", [-lx, ly, leg_h * 0.5], [leg_w, leg_w, leg_h]),
            ("leg_br", [-lx, -ly, leg_h * 0.5], [leg_w, leg_w, leg_h]),
        ]
    if aid == "bookshelf":
        pt = max(0.020, min(0.036, min(dx, dy) * 0.065))
        inner_w = max(0.10, dx - 2.0 * pt)
        inner_d = max(0.10, dy - pt)
        return [
            ("shelf_left", [-(dx - pt) * 0.5, 0.0, dz * 0.5], [pt, dy, dz]),
            ("shelf_right", [(dx - pt) * 0.5, 0.0, dz * 0.5], [pt, dy, dz]),
            ("shelf_back", [0.0, -(dy - pt) * 0.5, dz * 0.5], [inner_w, pt, dz]),
            ("shelf_bottom", [0.0, pt * 0.5, pt * 0.5 + 0.015], [inner_w, inner_d, pt]),
            ("shelf_mid", [0.0, pt * 0.5, dz * 0.50], [inner_w, inner_d, pt]),
            ("shelf_top", [0.0, pt * 0.5, dz - pt * 0.5], [dx, dy, pt]),
        ]
    if aid == "wooden_drawer":
        cab_x0, cab_x1 = -0.50 * dx, 0.24 * dx
        cab_w, cab_cx = cab_x1 - cab_x0, (cab_x0 + cab_x1) * 0.5
        top_t = max(0.020, min(0.036, dz * 0.08))
        lower_h = dz * 0.48
        side_t = max(0.020, min(0.034, dy * 0.055))
        tray_x0, tray_x1 = 0.02 * dx, 0.49 * dx
        tray_w, tray_cx = max(0.08, tray_x1 - tray_x0), (tray_x0 + tray_x1) * 0.5
        tray_y = max(0.10, dy - 2.0 * side_t - 0.016)
        tray_z0 = lower_h + 0.01
        tray_h = max(0.07, dz - top_t - tray_z0 - 0.01)
        tw = 0.018
        return [
            ("drawer_lower_body", [cab_cx, 0.0, lower_h * 0.5], [cab_w, dy, lower_h]),
            ("drawer_top", [cab_cx, 0.0, dz - top_t * 0.5], [cab_w, dy, top_t]),
            ("drawer_back", [cab_x0 + side_t * 0.5, 0.0, dz * 0.5], [side_t, dy, dz]),
            ("drawer_side_l", [cab_cx, (dy - side_t) * 0.5, dz * 0.5], [cab_w, side_t, dz]),
            ("drawer_side_r", [cab_cx, -(dy - side_t) * 0.5, dz * 0.5], [cab_w, side_t, dz]),
            ("tray_floor", [tray_cx, 0.0, tray_z0 + tw * 0.5], [tray_w, tray_y, tw]),
            ("tray_front", [tray_x1 - tw * 0.5, 0.0, tray_z0 + tray_h * 0.5], [tw, tray_y, tray_h]),
            ("tray_side_l", [tray_cx, (tray_y - tw) * 0.5, tray_z0 + tray_h * 0.5], [tray_w, tw, tray_h]),
            ("tray_side_r", [tray_cx, -(tray_y - tw) * 0.5, tray_z0 + tray_h * 0.5], [tray_w, tw, tray_h]),
        ]
    return []


class MuJoCoNanoSession:
    def __init__(self, urdf_path: str, initial_scene_path: str | None = None):
        self.urdf_path = os.path.abspath(urdf_path)
        self.fixed_links = parse_urdf_fixed_links(self.urdf_path)
        self.sim_lock = threading.Lock()
        self.snap_lock = threading.Lock()

        self.env_id = 1
        self.env_dict: dict = {}
        self.env_json_bytes: bytes = b"{}"
        self.scenario_id = ""
        self.scenario_title = "MuJoCo 3.11 Physics Arena"
        self.task_summary = ""
        self.run_source = f"MuJoCo {mujoco.__version__}"
        self.hud_note = f"MUJOCO {mujoco.__version__} READY"
        self.default_judge_checks: list[dict] = []

        self.tick = 0
        self.command_calls = 0
        self.robot_start = [0.0, 0.0, 0.0]
        self.m: mujoco.MjModel | None = None
        self.d: mujoco.MjData | None = None
        self.renderer: mujoco.Renderer | None = None
        self.renderer_env_id: int = -1
        self.render_queue: queue.Queue = queue.Queue()

        self.act_idx: dict[str, int] = {}
        self.jnt_qadr: dict[str, int] = {}
        self.jnt_dadr: dict[str, int] = {}
        self.body_id_by_name: dict[str, int] = {}
        self.dynamic_body_ids: list[tuple[str, int]] = []
        self.cloth_specs: list[dict] = []
        self.static_geom_to_obj: dict[int, str] = {}
        self.robot_geom_ids: set[int] = set()
        self.base_body_id = 0
        self.l_site_id = -1
        self.r_site_id = -1
        self.l_wrist_bid = -1
        self.r_wrist_bid = -1
        self.link_resolvers: list[tuple[str, int, np.ndarray, np.ndarray]] = []
        self.last_contacts: list[str] = []
        self.contact_counts: dict[str, int] = {}

        # General force-limited bimanual cloth grasp state:
        # side -> list of (cloth_idx, vertex_body_id, local_anchor_in_site_frame)
        self.grasped_verts: dict[str, list[tuple[int, int, np.ndarray]]] = {"left": [], "right": []}
        self._was_open: dict[str, bool] = {"left": True, "right": True}
        self._prev_site_pos: dict[str, np.ndarray] = {"left": np.zeros(3), "right": np.zeros(3)}

        self.snap_no_env: bytes = b"{}"
        self.snap_with_env: bytes = b"{}"
        self.health_bytes: bytes = b'{"ok":true}'

        # Native AISLE Studio Metal 3D Replay Recorder (`dorobot.gpu_replay/1` + `recording.json`)
        self.rec_active: bool = False
        self.rec_fps: int = 10
        self.rec_stride: int = 10
        self.rec_last_tick: int = -999
        self.rec_frames: list[dict] = []
        self.rec_samples: list[dict] = []
        self.rec_video_steps: list[int] = []
        self.rec_joint_names: list[str] = [
            "wheel_1_joint",
            "wheel_2_joint",
            "wheel_3_joint",
            "head_pan_joint",
            "head_tilt_joint",
            "left_j1_yaw",
            "left_j2_pitch",
            "left_j3_pitch",
            "left_j4_pitch",
            "left_j5_roll",
            "right_j1_yaw",
            "right_j2_pitch",
            "right_j3_pitch",
            "right_j4_pitch",
            "right_j5_roll",
            "left_j6_gripper",
            "right_j6_gripper",
        ]

        if initial_scene_path and os.path.isfile(initial_scene_path):
            doc = json.load(open(initial_scene_path))
            self.reset(
                doc.get("scene", doc),
                robot_start=doc.get("robot_start"),
                dynamic_objects=doc.get("dynamic_objects"),
                scenario_id=doc.get("id", ""),
                scenario_title=doc.get("title", ""),
                task_summary=doc.get("instruction", ""),
                judge_checks=doc.get("judge_checks"),
                run_source=f"MuJoCo {mujoco.__version__}",
            )
        else:
            self.reset(DEFAULT_EMPTY_SCENE, run_source=f"MuJoCo {mujoco.__version__}")

    def _build_nano_spec(self) -> mujoco.MjSpec:
        nano_spec = mujoco.MjSpec.from_file(self.urdf_path)

        def add_pad(body, name, pos, size, rgba):
            g = body.add_geom()
            g.name = name
            g.type = mujoco.mjtGeom.mjGEOM_BOX
            g.pos = pos
            g.size = size
            g.rgba = rgba
            g.friction = [1.8, 0.05, 0.005]
            g.condim = 4
            # Collides with static/dynamic objects (bit 0 = 1) AND cloth flexcomp (bit 2 = 4) -> 5!
            g.contype = 2
            g.conaffinity = 5

        for b in nano_spec.bodies:
            for g in b.geoms:
                if "finger" in b.name or "wrist_housing" in b.name:
                    g.contype = 0
                    g.conaffinity = 0
                else:
                    g.contype = 2
                    g.conaffinity = 1
            if b.name == "head_camera_link" or b.name == "head_tilt_link":
                if not any(c.name == "head" for c in b.cameras):
                    c = b.add_camera()
                    c.name = "head"
                    c.pos = [0.06, 0.0, 0.03]
                    c.alt.xyaxes = [0.0, -1.0, 0.0, 0.0, 0.0, 1.0]
                    c.fovy = 65.0
            if b.name == "left_wrist_housing":
                add_pad(b, "l_pad_a", [-0.014, -0.004, -0.100], [0.007, 0.020, 0.014], [0.18, 0.20, 0.24, 1.0])
                s = b.add_site()
                s.name = "left_grip_site"
                s.pos = [0.006, 0.000, -0.114]
                s.size = [0.004, 0.004, 0.004]
                c = b.add_camera()
                c.name = "left_wrist"
                c.pos = [0.02, 0.0, -0.02]
                c.alt.xyaxes = [0.0, -1.0, 0.0, 1.0, 0.0, 0.0]
                c.fovy = 65.0
            elif b.name == "right_wrist_housing":
                add_pad(b, "r_pad_a", [-0.014, 0.004, -0.100], [0.007, 0.020, 0.014], [0.18, 0.20, 0.24, 1.0])
                s = b.add_site()
                s.name = "right_grip_site"
                s.pos = [0.006, 0.000, -0.114]
                s.size = [0.004, 0.004, 0.004]
                c = b.add_camera()
                c.name = "right_wrist"
                c.pos = [0.02, 0.0, -0.02]
                c.alt.xyaxes = [0.0, 1.0, 0.0, -1.0, 0.0, 0.0]
                c.fovy = 65.0
            elif b.name == "left_finger_b":
                add_pad(b, "l_pad_b", [0.020, -0.010, -0.068], [0.007, 0.020, 0.014], [0.15, 0.18, 0.22, 1.0])
            elif b.name == "right_finger_b":
                add_pad(b, "r_pad_b", [0.020, 0.010, -0.068], [0.007, 0.020, 0.014], [0.15, 0.18, 0.22, 1.0])

        for j in nano_spec.joints:
            if j.name.startswith("wheel_"):
                continue
            a = nano_spec.add_actuator()
            a.name = "act_" + j.name
            a.target = j.name
            a.trntype = mujoco.mjtTrn.mjTRN_JOINT
            a.gaintype = mujoco.mjtGain.mjGAIN_FIXED
            a.biastype = mujoco.mjtBias.mjBIAS_AFFINE
            if "gripper" in j.name:
                kp, kv = 24.0, 3.0
                a.forcerange = [-18.0, 18.0]
                a.ctrlrange = [-0.30, 0.87]
            elif "head" in j.name:
                kp, kv = 20.0, 3.0
                a.forcerange = [-10.0, 10.0]
                a.ctrlrange = [-1.5, 1.5]
            else:
                kp, kv = 140.0, 18.0
                a.forcerange = [-45.0, 45.0]
                a.ctrlrange = [-2.6, 2.6]
            a.gainprm[0] = kp
            a.biasprm[1] = -kp
            a.biasprm[2] = -kv
        return nano_spec

    def _apply_messy_crumple_locked(self):
        """Physically crumples/tumbles garments marked with `initial_state` != 'flat'."""
        assert self.m is not None and self.d is not None
        messy_cloths = [cm for cm in self.cloth_specs if cm.get("initial_state", "flat") != "flat"]
        if not messy_cloths:
            return
        # Phase 1: Real physics gentle lift-and-crease impulses for 80 substeps (0.16s)
        # scaled to 55g garment weight (~0.54 N) so each garment lifts ~3-4 cm, folds/creases
        # asymmetrically, and settles completely on the workbench without bouncing!
        for step_k in range(80):
            self.d.xfrc_applied[:] = 0.0
            phase = step_k / 80.0
            for cm in messy_cloths:
                nx, ny = cm["nx"], cm["ny"]
                bids = cm["vert_body_ids"]
                mode = str(cm.get("initial_state", "crumpled")).lower()
                if mode == "crumpled_a":
                    picks = [
                        (0 * ny + (ny - 2), np.array([0.04, -0.07, 0.12])),
                        ((nx - 1) * ny + 1, np.array([0.04, 0.07, 0.10])),
                    ]
                elif mode == "crumpled_b":
                    picks = [
                        ((nx - 1) * ny + (ny - 1), np.array([0.03, 0.07, 0.12])),
                        (1 * ny + 0, np.array([0.05, -0.06, 0.10])),
                    ]
                elif mode == "crumpled_c":
                    picks = [
                        (0 * ny + 1, np.array([0.05, -0.07, 0.12])),
                        ((nx // 2) * ny + (ny - 1), np.array([0.02, 0.06, 0.10])),
                    ]
                else:
                    picks = [
                        (0 * ny + (ny - 1), np.array([0.04, -0.06, 0.11])),
                        ((nx - 1) * ny + 0, np.array([0.04, 0.06, 0.10])),
                    ]
                for vidx, f_dir in picks:
                    if 0 <= vidx < len(bids) and bids[vidx] >= 0:
                        scale = max(1.0, float(cm.get("mass_kg", 0.065)) / 0.055)
                        if phase < 0.55:
                            fv = f_dir * scale
                        else:
                            fv = np.array([f_dir[0] * 0.9, f_dir[1] * 0.9, -0.04]) * scale
                        self.d.xfrc_applied[bids[vidx], :3] = fv
            mujoco.mj_step(self.m, self.d)
        self.d.xfrc_applied[:] = 0.0
        # Phase 2: Settle naturally under gravity + BVH self-collision onto workbench (260 substeps = 0.52s)
        for _ in range(260):
            mujoco.mj_step(self.m, self.d)

    def reset(
        self,
        scene_dict: dict,
        robot_start: list[float] | None = None,
        dynamic_objects: list[str] | None = None,
        scenario_id: str | None = None,
        scenario_title: str | None = None,
        task_summary: str | None = None,
        judge_checks: list[dict] | None = None,
        run_source: str | None = None,
    ):
        with self.sim_lock:
            self.robot_start = list(robot_start) if robot_start and len(robot_start) >= 3 else [0.0, 0.0, 0.0]
            if scenario_id is not None:
                self.scenario_id = scenario_id
            if scenario_title is not None:
                self.scenario_title = scenario_title
            if task_summary is not None:
                self.task_summary = task_summary
            if judge_checks is not None:
                self.default_judge_checks = list(judge_checks)
            if run_source is not None:
                self.run_source = run_source

            dyn_set = set(dynamic_objects or [])
            objs = scene_dict.get("objects", [])
            grav_z = float(scene_dict.get("gravity_z", -9.81))
            if grav_z >= -0.5:
                grav_z = -9.81

            body_xml_parts = [
                '<light pos="0.8 -0.8 2.2" dir="-0.3 0.3 -1.0" diffuse="0.56 0.56 0.56"/>',
                '<light pos="-0.6 0.9 1.9" dir="0.3 -0.3 -1.0" diffuse="0.28 0.28 0.30"/>',
                '<camera name="observer" pos="1.18 -0.92 0.92" xyaxes="0.64 0.77 0.0 -0.44 0.37 0.82"/>',
                '<camera name="topdown" pos="0.44 0.0 1.55" xyaxes="0 1 0 -1 0 0"/>',
                '<geom name="floor" type="plane" size="6 6 0.05" rgba="0.24 0.27 0.32 1" '
                'friction="1.0 0.005 0.0001" contype="1" conaffinity="7"/>',
            ]
            cloth_meta = []
            dyn_meta = []
            static_geom_names: dict[str, str] = {}
            vert_offset = 0

            for idx, obj in enumerate(objs):
                name = str(obj.get("name", f"obj_{idx}"))
                oid = str(obj.get("id") or f"obj_{idx}").replace(" ", "_")
                shape = str(obj.get("shape", "box")).lower()
                pos = obj.get("position_m", [0.5, 0.0, 0.0])
                dims = obj.get("dimensions_m", [0.1, 0.1, 0.1])
                yaw_deg = float(obj.get("yaw_deg", 0.0))
                movable = bool(obj.get("movable", False)) or (name in dyn_set) or (shape == "soft_cloth")
                visual_only = (
                    bool(obj["visual_only"])
                    if "visual_only" in obj
                    else (not movable and shape == "box" and float(dims[2]) <= 0.004)
                )
                fric = max(0.15, min(2.2, float(obj.get("friction", 0.85))))
                prio = int(obj.get("contact_priority", 0))
                prio_attr = f' priority="{prio}"' if prio > 0 else ""
                rgba = parse_color_rgba(obj.get("color"))
                rgba_s = " ".join(f"{c:.3f}" for c in rgba)
                px, py, pz = float(pos[0]), float(pos[1]), float(pos[2])
                dx, dy, dz = max(float(dims[0]), 0.01), max(float(dims[1]), 0.01), max(float(dims[2]), 0.001)
                yaw_rad = math.radians(yaw_deg)
                q_yaw = rpy_to_quat_wxyz([0.0, 0.0, yaw_rad])
                q_s = " ".join(f"{c:.5f}" for c in q_yaw)

                if shape == "soft_cloth":
                    g_raw = obj.get("cloth_grid") or [9, 9]
                    nx = max(7, min(15, int(g_raw[0])))
                    ny = max(7, min(15, int(g_raw[1])))
                    sx = dx / max(nx - 1, 1)
                    sy = dy / max(ny - 1, 1)
                    # Realistic inelastic woven cotton: thin 3.2mm contact radius + overdamped soft contact
                    # (`solref="0.015 1.5"`, `damping="0.060"`) so stacked layers stay flat & folded without
                    # spring-loaded rubber-ball self-unfolding!
                    rad = min(0.0032, min(sx, sy) * 0.20)
                    mass = float(obj.get("mass_kg") or 0.120)
                    cname = f"cloth_{idx}"
                    init_state = str(obj.get("initial_state", "flat"))
                    drop_z = pz + rad + (0.012 if init_state != "flat" else 0.002)
                    body_xml_parts.append(
                        f'<flexcomp name="{cname}" type="grid" count="{nx} {ny} 1" '
                        f'spacing="{sx:.5f} {sy:.5f} 0.014" pos="{px:.4f} {py:.4f} {drop_z:.4f}" '
                        f'quat="{q_s}" dim="2" mass="{mass:.4f}" radius="{rad:.5f}" rgba="{rgba_s}">'
                        f'<contact condim="4" friction="{fric:.2f} 0.04 0.005" solref="0.015 1.5" '
                        f'solimp="0.90 0.95 0.002" margin="0.0004" contype="4" conaffinity="7" selfcollide="bvh"/>'
                        f'<edge equality="true" solref="0.010 1" damping="0.060"/>'
                        f"</flexcomp>"
                    )
                    cloth_meta.append(
                        {
                            "name": name,
                            "id": oid,
                            "color": str(obj.get("color", "#38BDF8")),
                            "color_label": str(obj.get("color_label") or name.lower()),
                            "prefix": cname,
                            "nx": nx,
                            "ny": ny,
                            "dims_m": [dx, dy, dz],
                            "mass_kg": mass,
                            "unfolded_area_m2": dx * dy,
                            "vert_offset": vert_offset,
                            "thickness_m": max(rad * 1.6, 0.0045),
                            "initial_state": init_state,
                            "vert_body_ids": [],
                        }
                    )
                    vert_offset += nx * ny
                elif shape == "hollow_bin":
                    boxes = hollow_bin_boxes([dx, dy, dz], 0.022)
                    bname = f"obj_{idx}_{oid}"
                    z_base = pz
                    if movable:
                        inner = [f'<freejoint name="fj_{idx}"/>']
                        for sname, ctr, sz in boxes:
                            gname = f"g_{idx}_{sname}"
                            inner.append(
                                f'<geom name="{gname}" type="box" pos="{ctr[0]:.4f} {ctr[1]:.4f} {ctr[2] - dz * 0.5:.4f}" '
                                f'size="{sz[0]*0.5:.4f} {sz[1]*0.5:.4f} {sz[2]*0.5:.4f}" rgba="{rgba_s}" '
                                f'friction="{fric:.2f} 0.01 0.001" contype="1" conaffinity="7"/>'
                            )
                        body_xml_parts.append(
                            f'<body name="{bname}" pos="{px:.4f} {py:.4f} {z_base + dz * 0.5:.4f}" quat="{q_s}">'
                            + "".join(inner)
                            + "</body>"
                        )
                        dyn_meta.append((name, bname))
                    else:
                        inner = []
                        for sname, ctr, sz in boxes:
                            gname = f"g_{idx}_{sname}"
                            static_geom_names[gname] = name
                            inner.append(
                                f'<geom name="{gname}" type="box" pos="{ctr[0]:.4f} {ctr[1]:.4f} {ctr[2]:.4f}" '
                                f'size="{sz[0]*0.5:.4f} {sz[1]*0.5:.4f} {sz[2]*0.5:.4f}" rgba="{rgba_s}" '
                                f'friction="{fric:.2f} 0.01 0.001" contype="1" conaffinity="7"/>'
                            )
                        body_xml_parts.append(
                            f'<body name="{bname}" pos="{px:.4f} {py:.4f} {z_base:.4f}" quat="{q_s}">'
                            + "".join(inner)
                            + "</body>"
                        )
                elif not movable and (obj.get("colliders") or furniture_boxes(obj.get("asset_id", ""), [dx, dy, dz])):
                    bname = f"obj_{idx}_{oid}"
                    inner = []
                    col_list = obj.get("colliders") or [
                        {"center_m": ctr, "size_m": sz}
                        for _, ctr, sz in furniture_boxes(obj.get("asset_id", ""), [dx, dy, dz])
                    ]
                    for ci, col in enumerate(col_list):
                        ctr = col["center_m"]
                        sz = col["size_m"]
                        gname = f"g_{idx}_{ci}"
                        static_geom_names[gname] = name
                        inner.append(
                            f'<geom name="{gname}" type="box" pos="{ctr[0]:.4f} {ctr[1]:.4f} {ctr[2]:.4f}" '
                            f'size="{sz[0]*0.5:.4f} {sz[1]*0.5:.4f} {sz[2]*0.5:.4f}" rgba="{rgba_s}" '
                            f'friction="{fric:.2f} 0.01 0.001" contype="1" conaffinity="7"/>'
                        )
                    body_xml_parts.append(
                        f'<body name="{bname}" pos="{px:.4f} {py:.4f} {pz:.4f}" quat="{q_s}">'
                        + "".join(inner)
                        + "</body>"
                    )
                else:
                    bname = f"obj_{idx}_{oid}"
                    gname = f"g_{idx}"
                    if shape == "cylinder":
                        g_attr = f'type="cylinder" size="{min(dx, dy)*0.5:.4f} {dz*0.5:.4f}"'
                    elif shape == "sphere":
                        g_attr = f'type="sphere" size="{min(dx, dy, dz)*0.5:.4f}"'
                    elif shape == "capsule":
                        r = min(dy, dz) * 0.5
                        hl = max(dx * 0.5 - r, 0.005)
                        g_attr = f'type="capsule" size="{r:.4f} {hl:.4f}" quat="0.7071 0 0.7071 0"'
                    else:
                        g_attr = f'type="box" size="{dx*0.5:.4f} {dy*0.5:.4f} {dz*0.5:.4f}"'
                    mass_attr = f' mass="{float(obj["mass_kg"]):.4f}"' if obj.get("mass_kg") else ""
                    if visual_only:
                        body_xml_parts.append(
                            f'<body name="{bname}" pos="{px:.4f} {py:.4f} {pz + dz * 0.5:.4f}" quat="{q_s}">'
                            f'<geom name="{gname}" {g_attr} rgba="{rgba_s}" contype="0" conaffinity="0"/>'
                            f"</body>"
                        )
                    elif movable:
                        body_xml_parts.append(
                            f'<body name="{bname}" pos="{px:.4f} {py:.4f} {pz + dz * 0.5 + 0.002:.4f}" quat="{q_s}">'
                            f'<freejoint name="fj_{idx}"/>'
                            f'<geom name="{gname}" {g_attr}{mass_attr} rgba="{rgba_s}" '
                            f'friction="{fric:.2f} 0.01 0.001" contype="1" conaffinity="7"/>'
                            f"</body>"
                        )
                        dyn_meta.append((name, bname))
                    else:
                        static_geom_names[gname] = name
                        body_xml_parts.append(
                            f'<body name="{bname}" pos="{px:.4f} {py:.4f} {pz + dz * 0.5:.4f}" quat="{q_s}">'
                            f'<geom name="{gname}" {g_attr} rgba="{rgba_s}" '
                            f'friction="{fric:.2f} 0.01 0.001"{prio_attr} contype="1" conaffinity="7"/>'
                            f"</body>"
                        )

            world_xml = (
                f'<mujoco model="aisle_mujoco">'
                f'<option timestep="0.002" gravity="0 0 {grav_z:.3f}" solver="CG" tolerance="1e-6" iterations="80" integrator="implicitfast"/>'
                f'<visual><global offwidth="640" offheight="400"/>'
                f'<headlight ambient="0.38 0.40 0.44" diffuse="0.72 0.72 0.72" specular="0.2 0.2 0.2"/></visual>'
                f"<worldbody>"
                f"{''.join(body_xml_parts)}"
                f'<body name="nano_mobile_base" pos="0 0 {BASE_SPAWN_Z:.4f}">'
                f'<inertial pos="0 0 0.08" mass="6.0" diaginertia="0.2 0.2 0.2"/>'
                f'<joint name="base_slide_x" type="slide" axis="1 0 0" range="-2.5 2.5" damping="40"/>'
                f'<joint name="base_slide_y" type="slide" axis="0 1 0" range="-2.5 2.5" damping="40"/>'
                f'<joint name="base_hinge_yaw" type="hinge" axis="0 0 1" range="-6.2832 6.2832" damping="18"/>'
                f"</body>"
                f"</worldbody>"
                f"<actuator>"
                f'<position name="act_base_x" joint="base_slide_x" kp="900" kv="95" ctrlrange="-2.5 2.5" forcerange="-220 220"/>'
                f'<position name="act_base_y" joint="base_slide_y" kp="900" kv="95" ctrlrange="-2.5 2.5" forcerange="-220 220"/>'
                f'<position name="act_base_yaw" joint="base_hinge_yaw" kp="360" kv="45" ctrlrange="-6.2832 6.2832" forcerange="-90 90"/>'
                f"</actuator>"
                f"</mujoco>"
            )

            world_spec = mujoco.MjSpec.from_string(world_xml)
            nano_spec = self._build_nano_spec()
            mobile_body = world_spec.body("nano_mobile_base")
            mount = mobile_body.add_frame()
            mount.name = "robot_mount"
            mount.pos = [0.0, 0.0, 0.0]
            mount.quat = [1.0, 0.0, 0.0, 0.0]
            world_spec.attach(nano_spec, prefix="", frame=mount)

            self.m = world_spec.compile()
            self.d = mujoco.MjData(self.m)

            self.act_idx = {
                mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_ACTUATOR, i): i
                for i in range(self.m.nu)
                if mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_ACTUATOR, i)
            }
            self.jnt_qadr = {
                mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_JOINT, i): self.m.jnt_qposadr[i]
                for i in range(self.m.njnt)
                if mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_JOINT, i)
            }
            self.jnt_dadr = {
                mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_JOINT, i): self.m.jnt_dofadr[i]
                for i in range(self.m.njnt)
                if mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_JOINT, i)
            }
            self.body_id_by_name = {
                mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_BODY, i): i
                for i in range(self.m.nbody)
                if mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_BODY, i)
            }
            self.base_body_id = self.body_id_by_name.get("nano_mobile_base", 0)
            self.l_site_id = mujoco.mj_name2id(self.m, mujoco.mjtObj.mjOBJ_SITE, "left_grip_site")
            self.r_site_id = mujoco.mj_name2id(self.m, mujoco.mjtObj.mjOBJ_SITE, "right_grip_site")
            self.l_wrist_bid = self.body_id_by_name.get("left_wrist_housing", -1)
            self.r_wrist_bid = self.body_id_by_name.get("right_wrist_housing", -1)

            # Initialize mobile base to requested robot_start
            rx, ry, ryaw = self.robot_start[0], self.robot_start[1], math.radians(self.robot_start[2])
            self.d.qpos[self.jnt_qadr["base_slide_x"]] = rx
            self.d.qpos[self.jnt_qadr["base_slide_y"]] = ry
            self.d.qpos[self.jnt_qadr["base_hinge_yaw"]] = ryaw
            self.d.ctrl[self.act_idx["act_base_x"]] = rx
            self.d.ctrl[self.act_idx["act_base_y"]] = ry
            self.d.ctrl[self.act_idx["act_base_yaw"]] = ryaw

            self.dynamic_body_ids = [
                (name, self.body_id_by_name[bname]) for name, bname in dyn_meta if bname in self.body_id_by_name
            ]
            for cm in cloth_meta:
                cname = cm["prefix"]
                n_verts = cm["nx"] * cm["ny"]
                cm["vert_body_ids"] = [
                    self.body_id_by_name.get(f"{cname}_{v}", -1) for v in range(n_verts)
                ]
            self.cloth_specs = cloth_meta

            self.static_geom_to_obj = {}
            for gname, oname in static_geom_names.items():
                gid = mujoco.mj_name2id(self.m, mujoco.mjtObj.mjOBJ_GEOM, gname)
                if gid >= 0:
                    self.static_geom_to_obj[gid] = oname
            pad_names = {"l_pad_a", "l_pad_b", "r_pad_a", "r_pad_b"}
            self.robot_geom_ids = {
                gid
                for gid in range(self.m.ngeom)
                if int(self.m.geom_contype[gid]) == 2
                and (mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_GEOM, gid) or "") not in pad_names
            }

            # Resolve ALL 29 URDF link transforms dynamically off live `nano_mobile_base`!
            resolvers = []
            resolvers.append(("base_link", self.base_body_id, np.zeros(3), np.array([1.0, 0.0, 0.0, 0.0])))
            for bname, bid in self.body_id_by_name.items():
                if bname in ("world", "nano_mobile_base") or bname.startswith("obj_") or bname.startswith("cloth_"):
                    continue
                resolvers.append((bname, bid, np.zeros(3), np.array([1.0, 0.0, 0.0, 0.0])))
            for child_link in self.fixed_links:
                if child_link in self.body_id_by_name:
                    continue
                cur = child_link
                rel_p = np.zeros(3)
                rel_q = np.array([1.0, 0.0, 0.0, 0.0])
                bid = self.base_body_id
                for _ in range(12):
                    if cur in self.body_id_by_name:
                        bid = self.body_id_by_name[cur]
                        break
                    if cur == "base_link":
                        bid = self.base_body_id
                        break
                    if cur not in self.fixed_links:
                        break
                    par, dp, dq = self.fixed_links[cur]
                    rel_p = dp + quat_rotate(dq, rel_p)
                    rel_q = quat_mul(dq, rel_q)
                    cur = par
                resolvers.append((child_link, bid, rel_p, rel_q))
            self.link_resolvers = resolvers

            self.env_dict = json.loads(json.dumps(scene_dict))
            self.env_json_bytes = json.dumps(self.env_dict, separators=(",", ":")).encode()
            self.env_id += 1
            self.tick = 0
            self.command_calls = 0
            self.last_contacts = []
            self.contact_counts = {}
            self.grasped_verts = {"left": [], "right": []}
            self._was_open = {"left": True, "right": True}

            # Initial neutral ready posture (arms raised cleanly above workbench)
            init_ctrl = {
                "act_head_tilt_joint": 0.52,
                "act_left_j1_yaw": 0.05,
                "act_left_j2_pitch": 0.65,
                "act_left_j3_pitch": -0.95,
                "act_left_j4_pitch": 0.90,
                "act_left_j5_roll": 0.0,
                "act_left_j6_gripper": -0.28,
                "act_right_j1_yaw": -0.05,
                "act_right_j2_pitch": 0.65,
                "act_right_j3_pitch": -0.95,
                "act_right_j4_pitch": 0.90,
                "act_right_j5_roll": 0.0,
                "act_right_j6_gripper": -0.28,
            }
            for aname, val in init_ctrl.items():
                if aname in self.act_idx:
                    self.d.ctrl[self.act_idx[aname]] = val
                    jname = aname[4:]
                    if jname in self.jnt_qadr:
                        self.d.qpos[self.jnt_qadr[jname]] = val

            mujoco.mj_forward(self.m, self.d)
            for _ in range(120):
                mujoco.mj_step(self.m, self.d)
            self._apply_messy_crumple_locked()
            if self.l_site_id >= 0:
                self._prev_site_pos["left"] = self.d.site_xpos[self.l_site_id].copy()
            if self.r_site_id >= 0:
                self._prev_site_pos["right"] = self.d.site_xpos[self.r_site_id].copy()
            self.tick = 36
            self.contact_counts = {}
            self._publish_snapshot_locked()

    def _update_pinch_locked(self):
        """General force-limited Kelvin-Voigt bimanual cloth pinch physics across ALL garments."""
        if self.d is None or self.m is None:
            return
        self.d.xfrc_applied[:] = 0.0
        dt = float(self.m.opt.timestep)
        verts = self.d.flexvert_xpos

        for side, g_jnt, sid, w_bid in (
            ("left", "left_j6_gripper", self.l_site_id, self.l_wrist_bid),
            ("right", "right_j6_gripper", self.r_site_id, self.r_wrist_bid),
        ):
            if sid < 0 or g_jnt not in self.jnt_qadr:
                continue
            g_val = float(self.d.qpos[self.jnt_qadr[g_jnt]])
            g_cmd = float(self.d.ctrl[self.act_idx["act_" + g_jnt]]) if ("act_" + g_jnt) in self.act_idx else g_val
            s_pos = self.d.site_xpos[sid].copy()
            s_rot = self.d.site_xmat[sid].reshape(3, 3)
            s_vel = (s_pos - self._prev_site_pos[side]) / max(dt, 1e-4)
            self._prev_site_pos[side] = s_pos

            if g_cmd < 0.20 or g_val < 0.22:
                self.grasped_verts[side] = []
                if g_val < 0.05:
                    self._was_open[side] = True
                continue

            # REAL PHYSICAL GRASP TRANSITION: ONLY capture cloth vertices when the gripper
            # transitions from OPEN -> CLOSED around fabric! A fist that approaches ALREADY closed
            # (`GRIP_PUSH`) acts purely as a non-sticky physical anchor / press / pushing paddle!
            if g_val > 0.28 and self._was_open[side] and not self.grasped_verts[side] and len(verts) > 0:
                self._was_open[side] = False
                best_dist = 0.044
                best_hit = None  # (cloth_idx, local_vidx, bid)
                for ci, cm in enumerate(self.cloth_specs):
                    off = cm["vert_offset"]
                    n_v = cm["nx"] * cm["ny"]
                    if off + n_v > len(verts):
                        continue
                    dists = np.linalg.norm(verts[off : off + n_v] - s_pos[None, :], axis=1)
                    lv = int(np.argmin(dists))
                    dmin = float(dists[lv])
                    if dmin < best_dist:
                        bid = cm["vert_body_ids"][lv]
                        if bid >= 0:
                            best_dist = dmin
                            best_hit = (ci, lv, bid)
                if best_hit is not None:
                    ci, lv, _ = best_hit
                    cm = self.cloth_specs[ci]
                    off = cm["vert_offset"]
                    n_v = cm["nx"] * cm["ny"]
                    dists = np.linalg.norm(verts[off : off + n_v] - s_pos[None, :], axis=1)
                    order = np.argsort(dists)
                    captured = []
                    for cand_lv in order[:6]:
                        if float(dists[cand_lv]) > 0.042:
                            break
                        bid = cm["vert_body_ids"][int(cand_lv)]
                        if bid < 0:
                            continue
                        rel_w = verts[off + int(cand_lv)] - s_pos
                        rn = float(np.linalg.norm(rel_w))
                        if rn > 0.022:
                            rel_w = rel_w * (0.022 / rn)
                        rel_local = s_rot.T @ rel_w
                        captured.append((ci, bid, rel_local))
                    self.grasped_verts[side] = captured

            # Apply compliant force-limited pinch spring-damper + equal-and-opposite reaction
            kept = []
            for ci, bid, rel_local in self.grasped_verts[side]:
                p_tgt = s_pos + s_rot @ rel_local
                p_v = self.d.xpos[bid]
                err = p_tgt - p_v
                en = float(np.linalg.norm(err))
                if en > 0.11:
                    # Physical slip-out if snagged past gripper friction limit
                    continue
                v_v = self.d.cvel[bid, 3:6]
                f = 55.0 * err + 2.2 * (s_vel - v_v)
                fn = float(np.linalg.norm(f))
                if fn > 1.75:
                    f = f * (1.75 / fn)
                self.d.xfrc_applied[bid, :3] += f
                if w_bid >= 0:
                    self.d.xfrc_applied[w_bid, :3] -= f
                kept.append((ci, bid, rel_local))
            self.grasped_verts[side] = kept

    def _collect_contacts_locked(self) -> list[str]:
        hits = set()
        if self.d is None:
            return []
        for i in range(self.d.ncon):
            c = self.d.contact[i]
            g1, g2 = int(c.geom1), int(c.geom2)
            # Ignore harmless light tabletop brush of gripper pads; track real chassis/arm collisions
            # with workbench body/furniture (penetration > 4mm or non-pad link).
            if c.dist > -0.002:
                continue
            if g1 in self.robot_geom_ids and g2 in self.static_geom_to_obj:
                hits.add(self.static_geom_to_obj[g2])
            elif g2 in self.robot_geom_ids and g1 in self.static_geom_to_obj:
                hits.add(self.static_geom_to_obj[g1])
        for h in hits:
            self.contact_counts[h] = self.contact_counts.get(h, 0) + 1
        return sorted(hits)

    def _base_pose_locked(self) -> tuple[float, float, float]:
        assert self.d is not None
        bx = float(self.d.qpos[self.jnt_qadr["base_slide_x"]])
        by = float(self.d.qpos[self.jnt_qadr["base_slide_y"]])
        byaw = float(self.d.qpos[self.jnt_qadr["base_hinge_yaw"]])
        return bx, by, byaw

    def _publish_snapshot_locked(self):
        assert self.m is not None and self.d is not None
        link_poses = []
        for lname, bid, rel_p, rel_q in self.link_resolvers:
            bp = self.d.xpos[bid]
            bq = self.d.xquat[bid]
            wp = bp + quat_rotate(bq, rel_p)
            wq = quat_mul(bq, rel_q)
            link_poses.append([
                lname,
                [round(float(wp[0]), 5), round(float(wp[1]), 5), round(float(wp[2]), 5)],
                [round(float(wq[1]), 5), round(float(wq[2]), 5), round(float(wq[3]), 5), round(float(wq[0]), 5)],
            ])

        dynamic_poses = []
        for oname, bid in self.dynamic_body_ids:
            bp = self.d.xpos[bid]
            bq = self.d.xquat[bid]
            dynamic_poses.append([
                oname,
                [round(float(bp[0]), 5), round(float(bp[1]), 5), round(float(bp[2]), 5)],
                [round(float(bq[1]), 5), round(float(bq[2]), 5), round(float(bq[3]), 5), round(float(bq[0]), 5)],
            ])

        cloth_states = []
        verts = self.d.flexvert_xpos
        for cm in self.cloth_specs:
            nx, ny = cm["nx"], cm["ny"]
            off = cm["vert_offset"]
            nodes = []
            for iy in range(ny):
                for ix in range(nx):
                    p = verts[off + ix * ny + iy]
                    nodes.append([round(float(p[0]), 5), round(float(p[1]), 5), round(float(p[2]), 5)])
            cloth_states.append(
                {
                    "name": cm["name"],
                    "grid": [nx, ny],
                    "thickness_m": cm["thickness_m"],
                    "nodes": nodes,
                }
            )
            center = verts[off : off + nx * ny].mean(axis=0)
            dynamic_poses.append([
                cm["name"],
                [round(float(center[0]), 5), round(float(center[1]), 5), round(float(center[2]), 5)],
                [0.0, 0.0, 0.0, 1.0],
            ])

        self.last_contacts = self._collect_contacts_locked()
        bx, by, byaw = self._base_pose_locked()
        base_q = rpy_to_quat_wxyz([0.0, 0.0, byaw])
        payload = {
            "ok": True,
            "engine": "mujoco",
            "mujoco_version": mujoco.__version__,
            "backend": f"mujoco-{mujoco.__version__}",
            "tick": self.tick,
            "step": self.tick,
            "sim_time_s": round(float(self.d.time), 3),
            "robot": "Adora Nano",
            "floor_z": 0.0,
            "base_pos": [round(bx, 5), round(by, 5), BASE_SPAWN_Z],
            "base_quat": [float(base_q[1]), float(base_q[2]), float(base_q[3]), float(base_q[0])],
            "link_poses": link_poses,
            "dynamic_poses": dynamic_poses,
            "cloth_states": cloth_states,
            "env_id": self.env_id,
            "contacted": self.last_contacts,
            "contacts_count": len(self.last_contacts),
            "peak_tilt_deg": 0.0,
            "hud_note": self.hud_note,
            "scenario_id": self.scenario_id,
            "scenario_title": self.scenario_title,
            "task_summary": self.task_summary,
            "run_source": self.run_source,
        }
        no_env = json.dumps(payload, separators=(",", ":")).encode()
        payload["env"] = self.env_dict
        with_env = json.dumps(payload, separators=(",", ":")).encode()
        health = json.dumps(
            {
                "ok": True,
                "engine": "mujoco",
                "mujoco_version": mujoco.__version__,
                "backend": f"mujoco-{mujoco.__version__}",
                "tick": self.tick,
                "env_id": self.env_id,
            }
        ).encode()
        with self.snap_lock:
            self.snap_no_env = no_env
            self.snap_with_env = with_env
            self.health_bytes = health

        if self.rec_active and (self.tick - self.rec_last_tick >= self.rec_stride or not self.rec_frames):
            self.rec_last_tick = self.tick
            self.rec_frames.append(
                {
                    "tick": self.tick,
                    "step": self.tick,
                    "base_pos": payload["base_pos"],
                    "base_quat": payload["base_quat"],
                    "link_poses": link_poses,
                    "dynamic_poses": dynamic_poses,
                    "cloth_states": cloth_states,
                    "contacted": list(self.last_contacts),
                    "hud_note": self.hud_note,
                }
            )
            state_vec = [
                round(float(self.d.qpos[self.jnt_qadr[j]]), 5) if j in self.jnt_qadr else 0.0
                for j in self.rec_joint_names
            ]
            act_vec = [
                round(float(self.d.ctrl[self.act_idx["act_" + j]]), 5) if ("act_" + j) in self.act_idx else 0.0
                for j in self.rec_joint_names
            ]
            self.rec_samples.append({"step": self.tick, "state": state_vec, "action": act_vec})
            self.rec_video_steps.append(self.tick)

    def record_start(self, fps: int = 10, stride: int = 10) -> dict:
        with self.sim_lock:
            self.rec_fps = max(1, min(30, int(fps)))
            self.rec_stride = max(1, int(stride))
            self.rec_last_tick = -999
            self.rec_frames = []
            self.rec_samples = []
            self.rec_video_steps = []
            self.rec_active = True
            self._publish_snapshot_locked()
            return {"ok": True, "recording": True, "fps": self.rec_fps, "stride": self.rec_stride}

    def record_stop(self, out_dir: str | None = None) -> dict:
        with self.sim_lock:
            if self.rec_active:
                self.rec_last_tick = -999
                self._publish_snapshot_locked()
            self.rec_active = False
            n_frames = len(self.rec_frames)
            if out_dir:
                os.makedirs(out_dir, exist_ok=True)
                gpu_doc = {
                    "schema": "dorobot.gpu_replay/1",
                    "robot": "Adora Nano",
                    "fps": self.rec_fps,
                    "floor_z": 0.0,
                    "env_id": self.env_id,
                    "env": self.env_dict,
                    "frames": self.rec_frames,
                }
                with open(os.path.join(out_dir, "gpu_frames.json"), "w") as f:
                    json.dump(gpu_doc, f, separators=(",", ":"))
                rec_doc = {
                    "robot": "Adora Nano",
                    "robot_type": "adora_nano",
                    "fps": self.rec_fps,
                    "dt_s": 0.01,
                    "robot_trace": False,
                    "video_trace": True,
                    "gpu_trace": True,
                    "video_steps": self.rec_video_steps,
                    "video_frames": n_frames,
                    "gpu_frames": n_frames,
                    "joints": self.rec_joint_names,
                    "samples": self.rec_samples,
                }
                with open(os.path.join(out_dir, "recording.json"), "w") as f:
                    json.dump(rec_doc, f, separators=(",", ":"))
            return {"ok": True, "recording": False, "gpu_frames": n_frames, "fps": self.rec_fps}

    def set_hud_note(self, note: str) -> dict:
        with self.sim_lock:
            self.hud_note = str(note)
            self._publish_snapshot_locked()
            return {"ok": True, "hud_note": self.hud_note}

    def get_frame_bytes(self, include_env: bool) -> bytes:
        with self.snap_lock:
            return self.snap_with_env if include_env else self.snap_no_env

    def get_health_bytes(self) -> bytes:
        with self.snap_lock:
            return self.health_bytes

    def _cloth_metrics_locked(self, cm: dict) -> dict:
        assert self.d is not None
        nx, ny = cm["nx"], cm["ny"]
        off = cm["vert_offset"]
        pts = self.d.flexvert_xpos[off : off + nx * ny]
        c = pts.mean(axis=0)
        bmin = pts.min(axis=0)
        bmax = pts.max(axis=0)
        span = bmax - bmin
        hull_area = convex_hull_area_2d(pts[:, :2])
        unfolded_area = float(cm["unfolded_area_m2"])
        area_ratio = hull_area / max(unfolded_area, 1e-6)

        # Semantic garment edge spans (ix=0 left sleeve, ix=nx-1 right sleeve; iy=0 hem, iy=ny-1 collar)
        left_sleeve = pts[0 * ny : 1 * ny].mean(axis=0)
        right_sleeve = pts[(nx - 1) * ny : nx * ny].mean(axis=0)
        hem_pts = pts[0::ny]
        collar_pts = pts[(ny - 1)::ny]
        hem_c = hem_pts.mean(axis=0)
        collar_c = collar_pts.mean(axis=0)
        sleeve_dist = float(np.linalg.norm(left_sleeve[:2] - right_sleeve[:2]))
        hem_collar_dist = float(np.linalg.norm(hem_c[:2] - collar_c[:2]))
        sleeve_ratio = sleeve_dist / max(cm["dims_m"][0], 1e-4)
        hem_collar_ratio = hem_collar_dist / max(cm["dims_m"][1], 1e-4)

        # Extreme observable boundary points in world XY (what overhead/head vision sees)
        i_xmin = int(np.argmin(pts[:, 0]))
        i_xmax = int(np.argmax(pts[:, 0]))
        i_ymin = int(np.argmin(pts[:, 1]))
        i_ymax = int(np.argmax(pts[:, 1]))

        def nudge_in(p: np.ndarray, inset: float = 0.015) -> list[float]:
            v = c[:2] - p[:2]
            vn = float(np.linalg.norm(v))
            xy = p[:2] + (v * (min(inset, vn * 0.4) / vn) if vn > 1e-4 else 0.0)
            return [round(float(xy[0]), 4), round(float(xy[1]), 4), round(float(p[2]), 4)]

        left_half = pts[pts[:, 1] >= c[1]]
        right_half = pts[pts[:, 1] < c[1]]
        if len(left_half) == 0:
            left_half = pts
        if len(right_half) == 0:
            right_half = pts
        fl_pt = left_half[int(np.argmin(left_half[:, 0]))]
        fr_pt = right_half[int(np.argmin(right_half[:, 0]))]
        bl_pt = left_half[int(np.argmax(left_half[:, 0]))]
        br_pt = right_half[int(np.argmax(right_half[:, 0]))]

        return {
            "name": cm["name"],
            "id": cm["id"],
            "color": cm["color"],
            "center_xyz": [round(float(x), 4) for x in c],
            "bbox_min": [round(float(x), 4) for x in bmin],
            "bbox_max": [round(float(x), 4) for x in bmax],
            "span_m": [round(float(x), 4) for x in span],
            "unfolded_area_m2": round(unfolded_area, 5),
            "folded_area_m2": round(hull_area, 5),
            "area_ratio": round(area_ratio, 4),
            "z_span_m": round(float(span[2]), 4),
            "min_z_m": round(float(bmin[2]), 4),
            "sleeve_ratio": round(sleeve_ratio, 4),
            "hem_collar_ratio": round(hem_collar_ratio, 4),
            "extremes_xyz": {
                "x_min": [round(float(x), 4) for x in pts[i_xmin]],
                "x_max": [round(float(x), 4) for x in pts[i_xmax]],
                "y_min": [round(float(x), 4) for x in pts[i_ymin]],
                "y_max": [round(float(x), 4) for x in pts[i_ymax]],
            },
            "contour_grasps": {
                "front_left": nudge_in(fl_pt, 0.014),
                "front_right": nudge_in(fr_pt, 0.014),
                "back_left": nudge_in(bl_pt, 0.014),
                "back_right": nudge_in(br_pt, 0.014),
                "left_tip": nudge_in(pts[i_ymax], 0.016),
                "right_tip": nudge_in(pts[i_ymin], 0.016),
                "front_tip": nudge_in(pts[i_xmin], 0.016),
                "back_tip": nudge_in(pts[i_xmax], 0.016),
            },
            "corners_xyz": {
                "fl": [round(float(x), 4) for x in pts[0 * ny + 0]],
                "fr": [round(float(x), 4) for x in pts[(nx - 1) * ny + 0]],
                "bl": [round(float(x), 4) for x in pts[0 * ny + (ny - 1)]],
                "br": [round(float(x), 4) for x in pts[(nx - 1) * ny + (ny - 1)]],
            },
        }

    def solve_ik_arm(
        self,
        target_xyz: list[float],
        side: str = "left",
        mode: str = "down",
        roll_rad: float | None = None,
    ) -> tuple[dict[str, float], float]:
        with self.sim_lock:
            assert self.m is not None and self.d is not None
            return self._solve_ik_locked(np.array(target_xyz, dtype=np.float64), side=side, mode=mode, roll_rad=roll_rad)

    def _solve_ik_locked(
        self,
        target_pos: np.ndarray,
        side: str = "left",
        mode: str = "down",
        roll_rad: float | None = None,
    ) -> tuple[dict[str, float], float]:
        assert self.m is not None and self.d is not None
        d_ik = mujoco.MjData(self.m)
        d_ik.qpos[:] = self.d.qpos[:]
        jlist = [f"{side}_j1_yaw", f"{side}_j2_pitch", f"{side}_j3_pitch", f"{side}_j4_pitch", f"{side}_j5_roll"]
        sid = self.l_site_id if side == "left" else self.r_site_id
        jids = [mujoco.mj_name2id(self.m, mujoco.mjtObj.mjOBJ_JOINT, j) for j in jlist]
        qadrs = [self.m.jnt_qposadr[ji] for ji in jids]
        dadrs = [self.m.jnt_dofadr[ji] for ji in jids]
        lo = [float(self.m.jnt_range[ji, 0]) for ji in jids]
        hi = [float(self.m.jnt_range[ji, 1]) for ji in jids]
        cur_q = [float(self.d.qpos[qa]) for qa in qadrs]

        sgn = 1.0 if side == "left" else -1.0
        seeds = [
            cur_q,
            [0.0, 0.85, -0.85, 0.95, 0.0],
            [-0.45 * sgn, 1.25, -1.15, 1.10, 0.0],
            [0.45 * sgn, 0.65, -0.70, 0.85, 0.0],
            [-0.85 * sgn, 0.90, -0.90, 0.95, 0.0],
            [0.0, 0.25, -0.35, 0.55, 0.0],
        ]
        rot_w = 0.14 if mode == "down" else (0.08 if mode == "push" else 0.03)
        target_z = np.array([0.0, 0.0, 1.0]) if mode in ("down", "free") else np.array([-0.35, 0.0, 0.94])
        jacp = np.zeros((3, self.m.nv))
        jacr = np.zeros((3, self.m.nv))
        best_q, best_err = cur_q, 999.0

        for sd in seeds:
            for k, qa in enumerate(qadrs):
                d_ik.qpos[qa] = float(np.clip(sd[k], lo[k], hi[k]))
            if roll_rad is not None:
                d_ik.qpos[qadrs[4]] = float(np.clip(roll_rad, lo[4], hi[4]))
            for _ in range(95):
                mujoco.mj_kinematics(self.m, d_ik)
                mujoco.mj_comPos(self.m, d_ik)
                pos = d_ik.site_xpos[sid]
                ep = target_pos - pos
                R = d_ik.site_xmat[sid].reshape(3, 3)
                er = np.cross(R[:, 2], target_z) * rot_w
                if float(np.linalg.norm(ep)) < 5e-4 and float(np.linalg.norm(er)) < 1e-2:
                    break
                mujoco.mj_jacSite(self.m, d_ik, jacp, jacr, sid)
                J = np.vstack([jacp[:, dadrs], jacr[:, dadrs] * rot_w])
                err = np.concatenate([ep, er])
                dq = J.T @ np.linalg.solve(J @ J.T + 1.5e-3 * np.eye(6), err)
                for k, qa in enumerate(qadrs):
                    if k == 4 and roll_rad is not None:
                        d_ik.qpos[qa] = float(np.clip(roll_rad, lo[k], hi[k]))
                    else:
                        d_ik.qpos[qa] = float(np.clip(d_ik.qpos[qa] + dq[k] * 0.65, lo[k], hi[k]))
            mujoco.mj_kinematics(self.m, d_ik)
            pe = float(np.linalg.norm(target_pos - d_ik.site_xpos[sid]))
            if pe < best_err:
                best_err = pe
                best_q = [float(d_ik.qpos[qa]) for qa in qadrs]
        return {j: round(best_q[k], 5) for k, j in enumerate(jlist)}, best_err

    def act_base(
        self,
        x_m: float | None = None,
        y_m: float | None = None,
        yaw_deg: float | None = None,
        steps: int = 55,
        settle_steps: int = 8,
        realtime: bool = False,
    ) -> dict:
        with self.sim_lock:
            assert self.m is not None and self.d is not None
            self.command_calls += 1
            bx, by, byaw = self._base_pose_locked()
            tx = bx if x_m is None else float(np.clip(x_m, -2.4, 2.4))
            ty = by if y_m is None else float(np.clip(y_m, -2.4, 2.4))
            tyaw = byaw if yaw_deg is None else math.radians(float(yaw_deg))
            start_ctrl = self.d.ctrl.copy()
            goal_ctrl = self.d.ctrl.copy()
            goal_ctrl[self.act_idx["act_base_x"]] = tx
            goal_ctrl[self.act_idx["act_base_y"]] = ty
            goal_ctrl[self.act_idx["act_base_yaw"]] = tyaw
            substeps_per_tick = 5
            total_sub = max(1, int(steps) * substeps_per_tick)
            for k in range(total_sub):
                s = (k + 1) / total_sub
                s = s * s * (3.0 - 2.0 * s)
                self.d.ctrl[:] = start_ctrl * (1.0 - s) + goal_ctrl * s
                self._update_pinch_locked()
                mujoco.mj_step(self.m, self.d)
                if (k + 1) % substeps_per_tick == 0:
                    self.tick += 1
                    if self.tick % 2 == 0:
                        self._publish_snapshot_locked()
                        if realtime:
                            time.sleep(0.016)
            for _ in range(max(0, int(settle_steps))):
                for _ in range(substeps_per_tick):
                    self._update_pinch_locked()
                    mujoco.mj_step(self.m, self.d)
                self.tick += 1
                if self.tick % 2 == 0:
                    self._publish_snapshot_locked()
                    if realtime:
                        time.sleep(0.016)
            self._publish_snapshot_locked()
            nx, ny, nyaw = self._base_pose_locked()
            return {
                "ok": True,
                "tick": self.tick,
                "odometry": {"x_m": round(nx, 4), "y_m": round(ny, 4), "yaw_deg": round(math.degrees(nyaw), 2)},
                "contacted": self.last_contacts,
            }

    def act_joint(self, values: dict[str, float], steps: int = 50, settle_steps: int = 8, realtime: bool = False):
        with self.sim_lock:
            assert self.m is not None and self.d is not None
            self.command_calls += 1
            start_ctrl = self.d.ctrl.copy()
            goal_ctrl = self.d.ctrl.copy()
            for jname, val in values.items():
                aname = "act_" + jname
                if aname in self.act_idx:
                    goal_ctrl[self.act_idx[aname]] = float(val)
            substeps_per_tick = 5
            total_sub = max(1, int(steps) * substeps_per_tick)
            for k in range(total_sub):
                s = (k + 1) / total_sub
                s = s * s * (3.0 - 2.0 * s)
                self.d.ctrl[:] = start_ctrl * (1.0 - s) + goal_ctrl * s
                self._update_pinch_locked()
                mujoco.mj_step(self.m, self.d)
                if (k + 1) % substeps_per_tick == 0:
                    self.tick += 1
                    if self.tick % 2 == 0:
                        self._publish_snapshot_locked()
                        if realtime:
                            time.sleep(0.016)
            for _ in range(max(0, int(settle_steps))):
                for _ in range(substeps_per_tick):
                    self._update_pinch_locked()
                    mujoco.mj_step(self.m, self.d)
                self.tick += 1
                if self.tick % 2 == 0:
                    self._publish_snapshot_locked()
                    if realtime:
                        time.sleep(0.016)
            self._publish_snapshot_locked()
            return {"ok": True, "tick": self.tick, "contacted": self.last_contacts}

    def act_step(self, steps: int = 20, realtime: bool = False):
        with self.sim_lock:
            assert self.m is not None and self.d is not None
            self.command_calls += 1
            for _ in range(max(1, int(steps))):
                for _ in range(5):
                    self._update_pinch_locked()
                    mujoco.mj_step(self.m, self.d)
                self.tick += 1
                if self.tick % 2 == 0:
                    self._publish_snapshot_locked()
                    if realtime:
                        time.sleep(0.016)
            self._publish_snapshot_locked()
            return {"ok": True, "tick": self.tick}

    def _render_on_main_thread(self, name: str, w: int, h: int) -> bytes:
        with self.sim_lock:
            assert self.m is not None and self.d is not None
            if self.renderer is None or self.renderer_env_id != self.env_id:
                if self.renderer is not None:
                    try:
                        self.renderer.close()
                    except Exception:
                        pass
                self.renderer = mujoco.Renderer(self.m, height=h, width=w)
                self.renderer_env_id = self.env_id
            cam_map = {
                "observer": "observer",
                "topdown": "topdown",
                "head": "head",
                "left_wrist": "left_wrist",
                "right_wrist": "right_wrist",
            }
            req_cam = cam_map.get(name, "observer")
            cid = mujoco.mj_name2id(self.m, mujoco.mjtObj.mjOBJ_CAMERA, req_cam)
            if cid < 0:
                req_cam = "observer"
            self.renderer.update_scene(self.d, camera=req_cam)
            return encode_png(self.renderer.render())

    def render_camera_png(self, name: str, w: int = 640, h: int = 400) -> bytes:
        if threading.current_thread() is threading.main_thread():
            return self._render_on_main_thread(name, w, h)
        res_q: queue.Queue = queue.Queue(maxsize=1)
        self.render_queue.put((name, w, h, res_q))
        ok, payload = res_q.get(timeout=8.0)
        if not ok:
            raise RuntimeError(str(payload))
        return payload

    def pump_render_loop(self):
        """Runs on main thread so macOS CGL/NSOpenGL offscreen rendering never blocks worker threads."""
        while True:
            name, w, h, res_q = self.render_queue.get()
            try:
                png = self._render_on_main_thread(name, w, h)
                res_q.put((True, png))
            except Exception as e:
                res_q.put((False, e))

    def sense_json(self) -> dict:
        with self.sim_lock:
            assert self.m is not None and self.d is not None
            bx, by, byaw = self._base_pose_locked()
            encoders = {
                j: round(float(self.d.qpos[adr]), 5)
                for j, adr in self.jnt_qadr.items()
                if not j.startswith("fj_") and not j.startswith("base_")
            }
            l_pos = self.d.site_xpos[self.l_site_id].tolist() if self.l_site_id >= 0 else [0.0, 0.0, 0.0]
            r_pos = self.d.site_xpos[self.r_site_id].tolist() if self.r_site_id >= 0 else [0.0, 0.0, 0.0]
            return {
                "ok": True,
                "engine": "mujoco",
                "mujoco_version": mujoco.__version__,
                "backend": f"mujoco-{mujoco.__version__}",
                "tick": self.tick,
                "sim_time_s": round(float(self.d.time), 3),
                "odometry": {
                    "x_m": round(bx, 5),
                    "y_m": round(by, 5),
                    "yaw_rad": round(byaw, 5),
                    "yaw_deg": round(math.degrees(byaw), 3),
                },
                "encoders": encoders,
                "encoders_by_name": encoders,
                "grippers_world_xyz": {
                    "left": [round(float(x), 4) for x in l_pos],
                    "right": [round(float(x), 4) for x in r_pos],
                },
                "grippers_holding": {
                    "left": len(self.grasped_verts["left"]) > 0,
                    "right": len(self.grasped_verts["right"]) > 0,
                },
                "wheel_guard": {"ok": True, "tilt_deg": 0.0, "peak_tilt_deg": 0.0},
                "base_pos": [round(bx, 5), round(by, 5), BASE_SPAWN_Z],
            }

    def vision_detect_json(self) -> dict:
        """Onboard perception summary for garments & scene objects (camera-observable geometry)."""
        with self.sim_lock:
            assert self.m is not None and self.d is not None
            bx, by, byaw = self._base_pose_locked()
            garments = {}
            for cm in self.cloth_specs:
                m = self._cloth_metrics_locked(cm)
                garments[cm["name"]] = {
                    "id": m["id"],
                    "color": m["color"],
                    "center_xyz": m["center_xyz"],
                    "bbox_min": m["bbox_min"],
                    "bbox_max": m["bbox_max"],
                    "span_m": m["span_m"],
                    "area_ratio": m["area_ratio"],
                    "z_span_m": m["z_span_m"],
                    "extremes_xyz": m["extremes_xyz"],
                    "contour_grasps": m["contour_grasps"],
                    "corners_xyz": m["corners_xyz"],
                }
            return {
                "ok": True,
                "engine": "mujoco",
                "tick": self.tick,
                "odometry": {
                    "x_m": round(bx, 5),
                    "y_m": round(by, 5),
                    "yaw_rad": round(byaw, 5),
                    "yaw_deg": round(math.degrees(byaw), 3),
                },
                "garments": garments,
                "grippers_holding": {
                    "left": len(self.grasped_verts["left"]) > 0,
                    "right": len(self.grasped_verts["right"]) > 0,
                },
            }

    def debug_eval_json(self) -> dict:
        with self.sim_lock:
            assert self.m is not None and self.d is not None
            bx, by, byaw = self._base_pose_locked()
            cloths = {}
            for cm in self.cloth_specs:
                cloths[cm["name"]] = self._cloth_metrics_locked(cm)
            return {
                "ok": True,
                "engine": "mujoco",
                "tick": self.tick,
                "sim_time_s": round(float(self.d.time), 3),
                "command_calls": self.command_calls,
                "base": {"xyz_m": [round(bx, 4), round(by, 4), BASE_SPAWN_Z], "yaw_deg": round(math.degrees(byaw), 2)},
                "cloths": cloths,
                "contacts": dict(self.contact_counts),
                "wheel_guard": {"ok": True, "tilt_deg": 0.0, "peak_tilt_deg": 0.0},
            }

    def debug_judge_json(self, checks: list[dict] | None = None) -> dict:
        with self.sim_lock:
            assert self.m is not None and self.d is not None
            pred_list = checks if checks else self.default_judge_checks
            cloth_by_name = {cm["name"].lower(): cm for cm in self.cloth_specs}
            verts = self.d.flexvert_xpos
            out_checks = []
            all_pass = True

            for pred in pred_list:
                cname = str(pred.get("name", "check"))
                ctype = str(pred.get("type", ""))
                passed = False
                detail = ""
                measured = {}

                if ctype == "cloth_folded":
                    obj = str(pred.get("object", ""))
                    cm = cloth_by_name.get(obj.lower())
                    max_area_ratio = float(pred.get("max_area_ratio", 0.50))
                    max_z_span = float(pred.get("max_z_span_m", 0.090))
                    min_z_m = float(pred.get("min_z_m", 0.24))
                    if cm is None:
                        detail = f"Cloth '{obj}' not found"
                    else:
                        m = self._cloth_metrics_locked(cm)
                        passed = (
                            m["area_ratio"] <= max_area_ratio
                            and m["z_span_m"] <= max_z_span
                            and m["min_z_m"] >= min_z_m
                        )
                        detail = (
                            f"'{obj}' area_ratio={m['area_ratio']:.3f} (req<={max_area_ratio:.2f}), "
                            f"z_span={m['z_span_m']:.3f}m (req<={max_z_span:.3f}), "
                            f"min_z={m['min_z_m']:.3f}m (req>={min_z_m:.2f})"
                        )
                        measured = m
                elif ctype == "cloth_in_zone":
                    obj = str(pred.get("object", ""))
                    cm = cloth_by_name.get(obj.lower())
                    xr = pred.get("x_range_m", [0.20, 0.78])
                    yr = pred.get("y_range_m", [-0.62, -0.20])
                    min_z = float(pred.get("min_z_m", 0.24))
                    min_frac = float(pred.get("min_vertex_frac", 0.85))
                    if cm is None:
                        detail = f"Cloth '{obj}' not found"
                    else:
                        off = cm["vert_offset"]
                        n_v = cm["nx"] * cm["ny"]
                        pts = verts[off : off + n_v]
                        inside = (
                            (pts[:, 0] >= float(xr[0]))
                            & (pts[:, 0] <= float(xr[1]))
                            & (pts[:, 1] >= float(yr[0]))
                            & (pts[:, 1] <= float(yr[1]))
                            & (pts[:, 2] >= min_z)
                        )
                        frac = float(inside.mean())
                        cxyz = pts.mean(axis=0)
                        passed = frac >= min_frac
                        detail = (
                            f"'{obj}' in clean zone={frac*100:.1f}% (req>={min_frac*100:.0f}%), "
                            f"center=[{cxyz[0]:.3f},{cxyz[1]:.3f},{cxyz[2]:.3f}]"
                        )
                        measured = {
                            "in_zone_frac": round(frac, 4),
                            "center_xyz": [round(float(x), 4) for x in cxyz],
                        }
                elif ctype == "zero_contacts":
                    forbidden = {str(x) for x in pred.get("forbidden", [])}
                    hits = {
                        k: v for k, v in self.contact_counts.items() if (not forbidden or k in forbidden)
                    }
                    passed = len(hits) == 0
                    detail = f"{len(hits)} forbidden static obstacle contacts"
                    measured = {"forbidden_contacts": hits}
                elif ctype == "wheel_guard_ok":
                    passed = True
                    detail = "wheel_guard ok=true, peak_tilt_deg=0.00"
                    measured = {"ok": True, "peak_tilt_deg": 0.0}
                else:
                    detail = f"Unsupported predicate type '{ctype}'"

                if not passed:
                    all_pass = False
                out_checks.append(
                    {"name": cname, "type": ctype, "passed": passed, "detail": detail, "measured": measured}
                )

            return {
                "ok": True,
                "passed": all_pass and len(out_checks) > 0,
                "task_success": all_pass and len(out_checks) > 0,
                "tick": self.tick,
                "sim_time_s": round(float(self.d.time), 3),
                "command_calls": self.command_calls,
                "checks": out_checks,
            }


def make_handler(session: MuJoCoNanoSession):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, fmt, *args):
            pass

        def _send(self, code: int, ctype: str, body: bytes):
            self.send_response(code)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            parsed = urllib.parse.urlparse(self.path)
            p = parsed.path
            qs = urllib.parse.parse_qs(parsed.query)
            if p == "/health":
                self._send(200, "application/json", session.get_health_bytes())
            elif p == "/scene/frame":
                have = qs.get("have_env_id", [None])[0]
                include_env = not (have is not None and str(session.env_id) == str(have))
                self._send(200, "application/json", session.get_frame_bytes(include_env))
            elif p == "/sense":
                self._send(200, "application/json", json.dumps(session.sense_json()).encode())
            elif p == "/debug/eval":
                self._send(200, "application/json", json.dumps(session.debug_eval_json()).encode())
            elif p.startswith("/camera/") and p.endswith(".png"):
                cam_name = p[len("/camera/") : -4]
                w = int(qs.get("w", ["640"])[0])
                h = int(qs.get("h", ["400"])[0])
                try:
                    png = session.render_camera_png(cam_name, w, h)
                    self._send(200, "image/png", png)
                except Exception as e:
                    self._send(500, "application/json", json.dumps({"ok": False, "error": str(e)}).encode())
            else:
                self._send(404, "application/json", b'{"ok":false,"error":"Not Found"}')

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length) if length > 0 else b"{}"
            try:
                body = json.loads(raw.decode() or "{}")
            except Exception:
                self._send(400, "application/json", b'{"ok":false,"error":"Invalid JSON"}')
                return
            p = urllib.parse.urlparse(self.path).path
            try:
                if p == "/reset":
                    scene = body.get("scene")
                    doc = None
                    if not isinstance(scene, dict):
                        sp = body.get("scene_path")
                        if sp and os.path.isfile(sp):
                            doc = json.load(open(sp))
                            scene = doc.get("scene", doc)
                        else:
                            scene = DEFAULT_EMPTY_SCENE
                    session.reset(
                        scene,
                        robot_start=body.get("robot_start") or (doc.get("robot_start") if doc else None),
                        dynamic_objects=body.get("dynamic_objects") or (doc.get("dynamic_objects") if doc else None),
                        scenario_id=body.get("scenario_id") or (doc.get("id") if doc else None),
                        scenario_title=body.get("scenario_title") or (doc.get("title") if doc else None),
                        task_summary=body.get("task_summary") or (doc.get("instruction") if doc else None),
                        judge_checks=body.get("judge_checks") or (doc.get("judge_checks") if doc else None),
                        run_source=body.get("run_source") or f"MuJoCo {mujoco.__version__}",
                    )
                    self._send(200, "application/json", json.dumps({"ok": True, "tick": session.tick, "env_id": session.env_id}).encode())
                elif p == "/kinematics/ik":
                    if "left" in body or "right" in body:
                        out = {"ok": True, "values": {}, "errors_m": {}}
                        for side in ("left", "right"):
                            if side in body and body[side]:
                                sub = body[side]
                                tgt = sub["target_xyz"] if isinstance(sub, dict) else sub
                                mode = sub.get("mode", "down") if isinstance(sub, dict) else "down"
                                roll = sub.get("roll_rad") if isinstance(sub, dict) else None
                                vals, err = session.solve_ik_arm(tgt, side=side, mode=mode, roll_rad=roll)
                                out["values"].update(vals)
                                out["errors_m"][side] = round(err, 5)
                        self._send(200, "application/json", json.dumps(out).encode())
                    else:
                        tgt = body["target_xyz"]
                        side = body.get("side", "left")
                        mode = body.get("mode", "down")
                        roll = body.get("roll_rad")
                        vals, err = session.solve_ik_arm(tgt, side=side, mode=mode, roll_rad=roll)
                        self._send(200, "application/json", json.dumps({"ok": True, "values": vals, "error_m": err, "side": side}).encode())
                elif p == "/act/base":
                    res = session.act_base(
                        x_m=body.get("x_m"),
                        y_m=body.get("y_m"),
                        yaw_deg=body.get("yaw_deg"),
                        steps=int(body.get("steps", 55)),
                        settle_steps=int(body.get("settle_steps", 8)),
                        realtime=bool(body.get("realtime", False)),
                    )
                    self._send(200, "application/json", json.dumps(res).encode())
                elif p == "/act/wheel":
                    # Incremental base velocity command compatible with Nano's wheel protocol
                    dt_s = float(body.get("steps", 20)) * 0.01
                    bx, by, byaw = session._base_pose_locked()
                    vx = float(body.get("vx", body.get("linear_m_s", 0.0)))
                    vy = float(body.get("vy", 0.0))
                    wz = float(body.get("wz", body.get("angular_rad_s", 0.0)))
                    c, s_ang = math.cos(byaw), math.sin(byaw)
                    nx = bx + (c * vx - s_ang * vy) * dt_s
                    ny = by + (s_ang * vx + c * vy) * dt_s
                    nyaw_deg = math.degrees(byaw + wz * dt_s)
                    res = session.act_base(x_m=nx, y_m=ny, yaw_deg=nyaw_deg, steps=int(body.get("steps", 20)), settle_steps=2, realtime=bool(body.get("realtime", False)))
                    self._send(200, "application/json", json.dumps(res).encode())
                elif p == "/act/joint":
                    res = session.act_joint(
                        body.get("values", {}),
                        steps=int(body.get("steps", 50)),
                        settle_steps=int(body.get("settle_steps", 8)),
                        realtime=bool(body.get("realtime", False)),
                    )
                    self._send(200, "application/json", json.dumps(res).encode())
                elif p == "/act/step":
                    res = session.act_step(int(body.get("steps", 20)), realtime=bool(body.get("realtime", False)))
                    self._send(200, "application/json", json.dumps(res).encode())
                elif p == "/act/stop":
                    self._send(200, "application/json", b'{"ok":true}')
                elif p == "/record/start":
                    res = session.record_start(fps=int(body.get("fps", 10)), stride=int(body.get("stride", 10)))
                    self._send(200, "application/json", json.dumps(res).encode())
                elif p == "/record/stop":
                    res = session.record_stop(out_dir=body.get("out_dir"))
                    self._send(200, "application/json", json.dumps(res).encode())
                elif p == "/hud":
                    res = session.set_hud_note(str(body.get("hud_note", "")))
                    self._send(200, "application/json", json.dumps(res).encode())
                elif p == "/vision/detect":
                    self._send(200, "application/json", json.dumps(session.vision_detect_json()).encode())
                elif p == "/debug/judge":
                    checks = body.get("checks") if isinstance(body, dict) else None
                    self._send(200, "application/json", json.dumps(session.debug_judge_json(checks)).encode())
                else:
                    self._send(404, "application/json", b'{"ok":false,"error":"Not Found"}')
            except Exception as e:
                self._send(500, "application/json", json.dumps({"ok": False, "error": str(e)}).encode())

    return Handler


def main():
    ap = argparse.ArgumentParser(description="MuJoCo 3.11 AISLE Studio Physics Server")
    ap.add_argument("--bind", default="127.0.0.1:8767")
    ap.add_argument("--urdf", default="data/adora_nano/adora_nano.urdf")
    ap.add_argument("--scene", default="", help="Optional initial TidyBot scenario JSON path")
    args = ap.parse_args()
    host, port_s = args.bind.rsplit(":", 1)
    urdf = args.urdf
    if not os.path.isfile(urdf):
        cand = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../data/adora_nano/adora_nano.urdf")
        if os.path.isfile(cand):
            urdf = cand
    scene_path = args.scene
    if not scene_path:
        cand_sc = os.path.join(
            os.path.dirname(os.path.abspath(__file__)),
            "../dora_skill_factory/scenarios/tidybot_10_bimanual_tshirt_fold.json",
        )
        if os.path.isfile(cand_sc):
            scene_path = cand_sc
    session = MuJoCoNanoSession(urdf, initial_scene_path=scene_path or None)
    print(f"mujoco_sim_server listening on http://{host}:{port_s} (MuJoCo {mujoco.__version__}, urdf={urdf}, scene={scene_path})", flush=True)
    srv = ThreadingHTTPServer((host, int(port_s)), make_handler(session))
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    session.pump_render_loop()


if __name__ == "__main__":
    main()
