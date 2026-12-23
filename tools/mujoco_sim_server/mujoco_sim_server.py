#!/usr/bin/env python3
"""
MuJoCo 3.11 Physics Server for AISLE Studio (Drop-in Multi-Engine Backend).

Speaks the exact same HTTP protocol as `nano_sim_server` (Nexus 3D) so AISLE Studio's
native Metal 3D viewport, 2x2 cameras, replay recorder, and Dora skills seamlessly
switch between `Nexus 3D` (:8766) and `MuJoCo 3.11` (:8767) — featuring true continuum
`flexcomp` cloth with inextensible weave, BVH self-collision, and Jacobian dual-arm IK.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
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
DEFAULT_CLOTH_SCENE = {
    "gravity_z": -9.81,
    "friction": 1.6,
    "objects": [
        {
            "id": "folding_table",
            "name": "Folding Table",
            "position_m": [0.46, 0.0, 0.0],
            "dimensions_m": [0.38, 0.68, 0.22],
            "yaw_deg": 0.0,
            "movable": False,
            "friction": 1.8,
            "color": "#C89B6E",
            "colliders": [
                {"name": "top", "center_m": [0.0, 0.0, 0.20], "size_m": [0.38, 0.68, 0.04]},
                {"name": "leg-fl", "center_m": [0.15, 0.30, 0.09], "size_m": [0.04, 0.04, 0.18]},
                {"name": "leg-fr", "center_m": [0.15, -0.30, 0.09], "size_m": [0.04, 0.04, 0.18]},
                {"name": "leg-bl", "center_m": [-0.15, 0.30, 0.09], "size_m": [0.04, 0.04, 0.18]},
                {"name": "leg-br", "center_m": [-0.15, -0.30, 0.09], "size_m": [0.04, 0.04, 0.18]},
            ],
        },
        {
            "id": "seagrass_basket",
            "name": "Seagrass Laundry Basket",
            "shape": "hollow_bin",
            "asset_id": "laundry_basket",
            "position_m": [0.22, 0.72, 0.0],
            "dimensions_m": [0.46, 0.36, 0.26],
            "yaw_deg": -15.0,
            "movable": False,
            "friction": 0.9,
            "color": "#CCA370",
        },
        {
            "id": "cotton_towel",
            "name": "Sky Cotton Towel",
            "shape": "soft_cloth",
            "asset_id": "towel_cloth",
            "cloth_grid": [11, 11],
            "position_m": [0.41, 0.0, 0.230],
            "dimensions_m": [0.20, 0.24, 0.010],
            "yaw_deg": 0.0,
            "movable": True,
            "friction": 1.8,
            "mass_kg": 0.09,
            "color": "#38A0EA",
        },
    ],
}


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
        "yellow": "F2D024",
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


class MuJoCoNanoSession:
    def __init__(self, urdf_path: str):
        self.urdf_path = os.path.abspath(urdf_path)
        self.fixed_links = parse_urdf_fixed_links(self.urdf_path)
        self.sim_lock = threading.Lock()
        self.snap_lock = threading.Lock()
        self.demo_stop = threading.Event()
        self.demo_thread: threading.Thread | None = None

        self.env_id = 1
        self.env_dict: dict = {}
        self.env_json_bytes: bytes = b"{}"
        self.scenario_id = "tidybot_10_cloth_folding_demo"
        self.scenario_title = "Adora Nano MuJoCo 3.11 Bimanual SoftCloth Folding"
        self.task_summary = "MuJoCo 3.11 flexcomp 11x11 inextensible cotton cloth with BVH self-collision"
        self.run_source = f"MuJoCo {mujoco.__version__} · flexcomp"
        self.hud_note = f"MUJOCO {mujoco.__version__} READY"

        self.tick = 0
        self.robot_start = [0.0, 0.0, 0.0]
        self.m: mujoco.MjModel | None = None
        self.d: mujoco.MjData | None = None
        self.renderer: mujoco.Renderer | None = None

        self.act_idx: dict[str, int] = {}
        self.jnt_qadr: dict[str, int] = {}
        self.jnt_dadr: dict[str, int] = {}
        self.eq_idx: dict[str, int] = {}
        self.body_id_by_name: dict[str, int] = {}
        self.dynamic_body_ids: list[tuple[str, int]] = []
        self.cloth_specs: list[dict] = []  # {name, prefix, nx, ny, vert_offset, pinch_eqs}
        self.static_geom_to_obj: dict[int, str] = {}
        self.robot_geom_ids: set[int] = set()
        self.l_site_id = -1
        self.r_site_id = -1
        self.link_resolvers: list[tuple[str, int, np.ndarray, np.ndarray]] = []
        self.last_contacts: list[str] = []

        self.snap_no_env: bytes = b"{}"
        self.snap_with_env: bytes = b"{}"
        self.health_bytes: bytes = b'{"ok":true}'

        self.reset(
            DEFAULT_CLOTH_SCENE,
            robot_start=[0.0, 0.0, 0.0],
            dynamic_objects=["Sky Cotton Towel"],
            scenario_id="tidybot_10_cloth_folding_demo",
            scenario_title="Adora Nano MuJoCo 3.11 Bimanual SoftCloth Folding",
            run_source=f"MuJoCo {mujoco.__version__} · flexcomp",
        )

    def _build_nano_spec(self) -> mujoco.MjSpec:
        nano_spec = mujoco.MjSpec.from_file(self.urdf_path)

        def add_pad(body, name, pos, size, rgba):
            g = body.add_geom()
            g.name = name
            g.type = mujoco.mjtGeom.mjGEOM_BOX
            g.pos = pos
            g.size = size
            g.rgba = rgba
            g.friction = [2.4, 0.05, 0.005]
            g.condim = 4
            g.contype = 2
            g.conaffinity = 1

        for b in nano_spec.bodies:
            for g in b.geoms:
                if "finger" in b.name or "wrist_housing" in b.name:
                    g.contype = 0
                    g.conaffinity = 0
                else:
                    g.contype = 2
                    g.conaffinity = 1
            if b.name == "left_wrist_housing":
                add_pad(b, "l_pad_a", [-0.015, -0.004, -0.104], [0.007, 0.018, 0.018], [0.18, 0.20, 0.24, 1.0])
                s = b.add_site()
                s.name = "left_grip_site"
                s.pos = [0.008, 0.002, -0.114]
                s.size = [0.004, 0.004, 0.004]
            elif b.name == "right_wrist_housing":
                add_pad(b, "r_pad_a", [-0.015, 0.004, -0.104], [0.007, 0.018, 0.018], [0.18, 0.20, 0.24, 1.0])
                s = b.add_site()
                s.name = "right_grip_site"
                s.pos = [0.008, -0.002, -0.114]
                s.size = [0.004, 0.004, 0.004]
            elif b.name == "left_finger_b":
                add_pad(b, "l_pad_b", [0.020, -0.010, -0.070], [0.007, 0.018, 0.018], [0.15, 0.18, 0.22, 1.0])
            elif b.name == "right_finger_b":
                add_pad(b, "r_pad_b", [0.020, 0.010, -0.070], [0.007, 0.018, 0.018], [0.15, 0.18, 0.22, 1.0])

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

    def reset(
        self,
        scene_dict: dict,
        robot_start: list[float] | None = None,
        dynamic_objects: list[str] | None = None,
        scenario_id: str | None = None,
        scenario_title: str | None = None,
        task_summary: str | None = None,
        run_source: str | None = None,
    ):
        if threading.current_thread() is not self.demo_thread:
            self.stop_demo()
        with self.sim_lock:
            self.robot_start = list(robot_start) if robot_start and len(robot_start) >= 3 else [0.0, 0.0, 0.0]
            if scenario_id is not None:
                self.scenario_id = scenario_id
            if scenario_title is not None:
                self.scenario_title = scenario_title
            if task_summary is not None:
                self.task_summary = task_summary
            if run_source is not None:
                self.run_source = run_source

            dyn_set = set(dynamic_objects or [])
            objs = scene_dict.get("objects", [])
            grav_z = float(scene_dict.get("gravity_z", -9.81))
            if grav_z >= -0.5:
                grav_z = -9.81

            # Build MJCF world xml
            body_xml_parts = [
                '<light pos="0.8 -0.8 2.2" dir="-0.3 0.3 -1.0" diffuse="0.8 0.8 0.8"/>',
                '<camera name="observer" pos="1.05 -0.90 0.80" xyaxes="0.67 0.74 0.0 -0.38 0.34 0.86"/>',
                '<camera name="topdown" pos="0.35 0.0 1.85" xyaxes="0 1 0 -1 0 0"/>',
                '<geom name="floor" type="plane" size="6 6 0.05" rgba="0.24 0.27 0.32 1" '
                'friction="1.0 0.005 0.0001" contype="1" conaffinity="7"/>',
            ]
            cloth_meta = []
            dyn_meta = []
            static_geom_names: dict[str, str] = {}
            pinch_defs: list[tuple[str, str, str, list[float], bool, int]] = []
            vert_offset = 0

            for idx, obj in enumerate(objs):
                name = str(obj.get("name", f"obj_{idx}"))
                oid = str(obj.get("id") or f"obj_{idx}").replace(" ", "_")
                shape = str(obj.get("shape", "box")).lower()
                pos = obj.get("position_m", [0.5, 0.0, 0.0])
                dims = obj.get("dimensions_m", [0.1, 0.1, 0.1])
                yaw_deg = float(obj.get("yaw_deg", 0.0))
                movable = bool(obj.get("movable", False)) or (name in dyn_set) or (shape == "soft_cloth")
                fric = max(0.3, min(2.2, float(obj.get("friction", 1.2))))
                rgba = parse_color_rgba(obj.get("color"))
                rgba_s = " ".join(f"{c:.3f}" for c in rgba)
                px, py, pz = float(pos[0]), float(pos[1]), float(pos[2])
                dx, dy, dz = max(float(dims[0]), 0.01), max(float(dims[1]), 0.01), max(float(dims[2]), 0.005)
                yaw_rad = math.radians(yaw_deg)
                q_yaw = rpy_to_quat_wxyz([0.0, 0.0, yaw_rad])
                q_s = " ".join(f"{c:.5f}" for c in q_yaw)

                if shape == "soft_cloth":
                    # Real MuJoCo 3.11 inextensible woven cotton flexcomp cloth + BVH self-collision!
                    # Use crisp contact radius (6.5mm) + stiff solref (0.004) so NO cloth vertex
                    # ever sinks into the table top (zero Z-fighting or discontinuous patches!).
                    g_raw = obj.get("cloth_grid") or [11, 11]
                    nx = max(7, min(15, int(g_raw[0])))
                    ny = max(7, min(15, int(g_raw[1])))
                    sx = dx / max(nx - 1, 1)
                    sy = dy / max(ny - 1, 1)
                    rad = min(0.0065, min(sx, sy) * 0.34)
                    mass = float(obj.get("mass_kg") or 0.09)
                    cname = f"cloth_{idx}"
                    body_xml_parts.append(
                        f'<flexcomp name="{cname}" type="grid" count="{nx} {ny} 1" '
                        f'spacing="{sx:.5f} {sy:.5f} 0.016" pos="{px:.4f} {py:.4f} {pz + rad + 0.002:.4f}" '
                        f'quat="{q_s}" dim="2" mass="{mass:.4f}" radius="{rad:.5f}" rgba="{rgba_s}">'
                        f'<contact condim="4" friction="{fric:.2f} 0.01 0.001" solref="0.004 1" '
                        f'solimp="0.96 0.995 0.0005" margin="0.002" contype="4" conaffinity="5" selfcollide="bvh"/>'
                        f'<edge equality="true" solref="0.005 1" damping="0.004"/>'
                        f"</flexcomp>"
                    )
                    # Add compliant corner pinch hooks for first cloth (activated ONLY when physical gripper closes at corners!)
                    cloth_pinches = []
                    if len(cloth_meta) == 0:
                        # Front-left corner (ix=0, iy=ny-1 -> idx ny-1 & ny-2), Front-right (ix=0, iy=0 -> idx 0 & 1)
                        # Plus back-left / back-right for multi-fold support!
                        corners = [
                            (f"pl0_{idx}", "left_wrist_housing", f"{cname}_{ny - 1}", [0.008, 0.002, -0.114], True, vert_offset + (ny - 1)),
                            (f"pl1_{idx}", "left_wrist_housing", f"{cname}_{ny - 2}", [0.008, -sy, -0.114], True, vert_offset + (ny - 2)),
                            (f"pr0_{idx}", "right_wrist_housing", f"{cname}_0", [0.008, -0.002, -0.114], False, vert_offset + 0),
                            (f"pr1_{idx}", "right_wrist_housing", f"{cname}_1", [0.008, sy, -0.114], False, vert_offset + 1),
                        ]
                        pinch_defs.extend(corners)
                        cloth_pinches = corners
                    cloth_meta.append(
                        {
                            "name": name,
                            "prefix": cname,
                            "nx": nx,
                            "ny": ny,
                            "vert_offset": vert_offset,
                            "thickness_m": max(rad * 1.4, 0.005),
                            "pinches": cloth_pinches,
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
                elif not movable and obj.get("colliders"):
                    bname = f"obj_{idx}_{oid}"
                    inner = []
                    for ci, col in enumerate(obj["colliders"]):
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
                    if movable:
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
                            f'friction="{fric:.2f} 0.01 0.001" contype="1" conaffinity="7"/>'
                            f"</body>"
                        )

            world_xml = (
                f'<mujoco model="aisle_mujoco">'
                f'<option timestep="0.002" gravity="0 0 {grav_z:.3f}" solver="CG" tolerance="1e-6" iterations="80" integrator="implicitfast"/>'
                f'<visual><global offwidth="640" offheight="400"/>'
                f'<headlight ambient="0.38 0.40 0.44" diffuse="0.72 0.72 0.72" specular="0.2 0.2 0.2"/></visual>'
                f"<worldbody>{''.join(body_xml_parts)}</worldbody>"
                f"</mujoco>"
            )

            world_spec = mujoco.MjSpec.from_string(world_xml)
            nano_spec = self._build_nano_spec()
            mount = world_spec.worldbody.add_frame()
            mount.name = "robot_mount"
            mount.pos = [self.robot_start[0], self.robot_start[1], BASE_SPAWN_Z]
            mount.quat = rpy_to_quat_wxyz([0.0, 0.0, math.radians(self.robot_start[2])]).tolist()
            world_spec.attach(nano_spec, prefix="", frame=mount)

            for ename, b1, b2, anc, _, _ in pinch_defs:
                eq = world_spec.add_equality()
                eq.name = ename
                eq.type = mujoco.mjtEq.mjEQ_CONNECT
                eq.name1 = b1
                eq.name2 = b2
                eq.objtype = mujoco.mjtObj.mjOBJ_BODY
                eq.data[:3] = anc
                eq.active = False
                eq.solref = [0.012, 1.0]
                eq.solimp = [0.92, 0.96, 0.001, 0.5, 2.0]

            self.m = world_spec.compile()
            for ename, _, _, anc, _, _ in pinch_defs:
                ei = mujoco.mj_name2id(self.m, mujoco.mjtObj.mjOBJ_EQUALITY, ename)
                self.m.eq_data[ei, 0:3] = anc
                self.m.eq_data[ei, 3:6] = [0.0, 0.0, 0.0]

            self.d = mujoco.MjData(self.m)
            if self.renderer is not None:
                try:
                    self.renderer.close()
                except Exception:
                    pass
            self.renderer = None

            self.act_idx = {mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_ACTUATOR, i): i for i in range(self.m.nu)}
            self.jnt_qadr = {mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_JOINT, i): self.m.jnt_qposadr[i] for i in range(self.m.njnt)}
            self.jnt_dadr = {mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_JOINT, i): self.m.jnt_dofadr[i] for i in range(self.m.njnt)}
            self.eq_idx = {mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_EQUALITY, i): i for i in range(self.m.neq)}
            self.body_id_by_name = {
                mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_BODY, i): i
                for i in range(self.m.nbody)
                if mujoco.mj_id2name(self.m, mujoco.mjtObj.mjOBJ_BODY, i)
            }
            self.l_site_id = mujoco.mj_name2id(self.m, mujoco.mjtObj.mjOBJ_SITE, "left_grip_site")
            self.r_site_id = mujoco.mj_name2id(self.m, mujoco.mjtObj.mjOBJ_SITE, "right_grip_site")

            self.dynamic_body_ids = [
                (name, self.body_id_by_name[bname]) for name, bname in dyn_meta if bname in self.body_id_by_name
            ]
            self.cloth_specs = cloth_meta

            self.static_geom_to_obj = {}
            for gname, oname in static_geom_names.items():
                gid = mujoco.mj_name2id(self.m, mujoco.mjtObj.mjOBJ_GEOM, gname)
                if gid >= 0:
                    self.static_geom_to_obj[gid] = oname
            self.robot_geom_ids = {
                gid for gid in range(self.m.ngeom) if int(self.m.geom_contype[gid]) == 2
            }

            # Resolve ALL 29 URDF link transforms (both dynamic MuJoCo bodies AND fixed-joint child links!)
            base_pos0 = np.array([self.robot_start[0], self.robot_start[1], BASE_SPAWN_Z], dtype=np.float64)
            base_quat0 = rpy_to_quat_wxyz([0.0, 0.0, math.radians(self.robot_start[2])])
            resolvers = []
            # 1) Root base_link attached to world at mount pose
            resolvers.append(("base_link", 0, base_pos0, base_quat0))
            # 2) Every dynamic URDF body directly present in MuJoCo
            for bname, bid in self.body_id_by_name.items():
                if bname == "world" or bname.startswith("obj_") or bname.startswith("cloth_"):
                    continue
                resolvers.append((bname, bid, np.zeros(3), np.array([1.0, 0.0, 0.0, 0.0])))
            # 3) Every fixed-joint URDF child link composed up to its nearest MuJoCo body (or base_link)
            for child_link in self.fixed_links:
                if child_link in self.body_id_by_name:
                    continue
                cur = child_link
                rel_p = np.zeros(3)
                rel_q = np.array([1.0, 0.0, 0.0, 0.0])
                bid = 0
                for _ in range(12):
                    if cur in self.body_id_by_name:
                        bid = self.body_id_by_name[cur]
                        break
                    if cur == "base_link":
                        rel_p = base_pos0 + quat_rotate(base_quat0, rel_p)
                        rel_q = quat_mul(base_quat0, rel_q)
                        bid = 0
                        break
                    if cur not in self.fixed_links:
                        break
                    par, dp, dq = self.fixed_links[cur]
                    rel_p = dp + quat_rotate(dq, rel_p)
                    rel_q = quat_mul(dq, rel_q)
                    cur = par
                resolvers.append((child_link, bid, rel_p, rel_q))
            self.link_resolvers = resolvers

            # Keep clean scene JSON for AISLE Studio Metal 3D hydration
            self.env_dict = json.loads(json.dumps(scene_dict))
            self.env_json_bytes = json.dumps(self.env_dict, separators=(",", ":")).encode()
            self.env_id += 1
            self.tick = 0
            self.last_contacts = []

            # Initial settle
            if "act_head_tilt_joint" in self.act_idx:
                self.d.ctrl[self.act_idx["act_head_tilt_joint"]] = 0.48
            if "act_left_j6_gripper" in self.act_idx:
                self.d.ctrl[self.act_idx["act_left_j6_gripper"]] = -0.28
            if "act_right_j6_gripper" in self.act_idx:
                self.d.ctrl[self.act_idx["act_right_j6_gripper"]] = -0.28
            for _ in range(180):
                mujoco.mj_step(self.m, self.d)
            self.tick = 36
            self._publish_snapshot_locked()

    def _update_pinch_locked(self):
        if self.d is None or self.m is None:
            return
        lg = float(self.d.qpos[self.jnt_qadr.get("left_j6_gripper", 0)])
        rg = float(self.d.qpos[self.jnt_qadr.get("right_j6_gripper", 0)])
        l_pos = self.d.site_xpos[self.l_site_id] if self.l_site_id >= 0 else np.zeros(3)
        r_pos = self.d.site_xpos[self.r_site_id] if self.r_site_id >= 0 else np.zeros(3)
        verts = self.d.flexvert_xpos
        for cm in self.cloth_specs:
            for ename, _, _, _, is_left, vidx in cm["pinches"]:
                ei = self.eq_idx.get(ename)
                if ei is None or vidx >= len(verts):
                    continue
                g_val = lg if is_left else rg
                s_pos = l_pos if is_left else r_pos
                if g_val > 0.35:
                    if self.d.eq_active[ei] == 0 and float(np.linalg.norm(s_pos - verts[vidx])) < 0.045:
                        self.d.eq_active[ei] = 1
                else:
                    self.d.eq_active[ei] = 0

    def _collect_contacts_locked(self) -> list[str]:
        hits = set()
        if self.d is None:
            return []
        for i in range(self.d.ncon):
            c = self.d.contact[i]
            g1, g2 = int(c.geom1), int(c.geom2)
            if g1 in self.robot_geom_ids and g2 in self.static_geom_to_obj:
                hits.add(self.static_geom_to_obj[g2])
            elif g2 in self.robot_geom_ids and g1 in self.static_geom_to_obj:
                hits.add(self.static_geom_to_obj[g1])
        return sorted(hits)

    def _publish_snapshot_locked(self):
        assert self.m is not None and self.d is not None
        link_poses = []
        for lname, bid, rel_p, rel_q in self.link_resolvers:
            bp = self.d.xpos[bid]
            bq = self.d.xquat[bid]  # wxyz
            wp = bp + quat_rotate(bq, rel_p)
            wq = quat_mul(bq, rel_q)
            link_poses.append([lname, [round(float(wp[0]), 5), round(float(wp[1]), 5), round(float(wp[2]), 5)],
                               [round(float(wq[1]), 5), round(float(wq[2]), 5), round(float(wq[3]), 5), round(float(wq[0]), 5)]])

        dynamic_poses = []
        for oname, bid in self.dynamic_body_ids:
            bp = self.d.xpos[bid]
            bq = self.d.xquat[bid]
            dynamic_poses.append([oname, [round(float(bp[0]), 5), round(float(bp[1]), 5), round(float(bp[2]), 5)],
                                  [round(float(bq[1]), 5), round(float(bq[2]), 5), round(float(bq[3]), 5), round(float(bq[0]), 5)]])

        cloth_states = []
        verts = self.d.flexvert_xpos
        for cm in self.cloth_specs:
            nx, ny = cm["nx"], cm["ny"]
            off = cm["vert_offset"]
            # Transpose MuJoCo (nx outer, ny inner) -> AISLE (rows=ny outer, cols=nx inner)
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
            # Also expose cloth center in dynamic_poses for compatibility
            center = verts[off : off + nx * ny].mean(axis=0)
            dynamic_poses.append([cm["name"], [round(float(center[0]), 5), round(float(center[1]), 5), round(float(center[2]), 5)], [0.0, 0.0, 0.0, 1.0]])

        self.last_contacts = self._collect_contacts_locked()
        base_q = rpy_to_quat_wxyz([0.0, 0.0, math.radians(self.robot_start[2])])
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
            "base_pos": [self.robot_start[0], self.robot_start[1], BASE_SPAWN_Z],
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

    def get_frame_bytes(self, include_env: bool) -> bytes:
        with self.snap_lock:
            return self.snap_with_env if include_env else self.snap_no_env

    def get_health_bytes(self) -> bytes:
        with self.snap_lock:
            return self.health_bytes

    def solve_ik_arm(self, target_xyz: list[float], side: str = "left", mode: str = "down") -> tuple[dict[str, float], float]:
        with self.sim_lock:
            assert self.m is not None and self.d is not None
            return self._solve_ik_locked(np.array(target_xyz, dtype=np.float64), side=side, mode=mode)

    def _solve_ik_locked(self, target_pos: np.ndarray, side: str = "left", mode: str = "down") -> tuple[dict[str, float], float]:
        assert self.m is not None and self.d is not None
        d_ik = mujoco.MjData(self.m)
        d_ik.qpos[:] = self.d.qpos[:]
        jlist = [f"{side}_j1_yaw", f"{side}_j2_pitch", f"{side}_j3_pitch", f"{side}_j4_pitch", f"{side}_j5_roll"]
        sid = self.l_site_id if side == "left" else self.r_site_id
        qadrs = [self.jnt_qadr[j] for j in jlist]
        dadrs = [self.jnt_dadr[j] for j in jlist]
        cur_q = [float(self.d.qpos[qa]) for qa in qadrs]
        seeds = [
            cur_q,
            [-0.45, 1.55, -1.25, 1.15, 0.0],
            [0.0, 1.25, -1.10, 1.15, 0.0],
            [-0.25, 0.85, -0.80, 1.10, 0.0],
        ]
        target_z = np.array([0.0, 0.0, 1.0]) if mode == "down" else np.array([-1.0, 0.0, 0.0])
        jacp = np.zeros((3, self.m.nv))
        jacr = np.zeros((3, self.m.nv))
        eb_id = mujoco.mj_name2id(self.m, mujoco.mjtObj.mjOBJ_BODY, f"{side}_wrist_pitch")
        best_q, best_err = cur_q, 999.0
        for sd in seeds:
            for k, qa in enumerate(qadrs):
                d_ik.qpos[qa] = sd[k]
            for _ in range(90):
                mujoco.mj_kinematics(self.m, d_ik)
                mujoco.mj_comPos(self.m, d_ik)
                pos = d_ik.site_xpos[sid]
                R = d_ik.site_xmat[sid].reshape(3, 3)
                ep = target_pos - pos
                er = np.cross(R[:, 2], target_z) * 0.20
                err = np.concatenate([ep, er])
                if float(np.linalg.norm(ep)) < 4e-4 and float(np.linalg.norm(er)) < 8e-3:
                    break
                mujoco.mj_jacSite(self.m, d_ik, jacp, jacr, sid)
                J = np.vstack([jacp[:, dadrs], jacr[:, dadrs] * 0.20])
                dq = J.T @ np.linalg.solve(J @ J.T + 2e-3 * np.eye(6), err)
                for k, qa in enumerate(qadrs):
                    d_ik.qpos[qa] = float(np.clip(d_ik.qpos[qa] + dq[k] * 0.65, -2.55, 2.55))
            mujoco.mj_kinematics(self.m, d_ik)
            pe = float(np.linalg.norm(target_pos - d_ik.site_xpos[sid]))
            elbow_pen = 0.4 if eb_id >= 0 and d_ik.xpos[eb_id][0] < 0.08 else 0.0
            if pe + elbow_pen < best_err:
                best_err = pe + elbow_pen
                best_q = [float(d_ik.qpos[qa]) for qa in qadrs]
        return {j: best_q[k] for k, j in enumerate(jlist)}, best_err

    def act_joint(self, values: dict[str, float], steps: int = 50, settle_steps: int = 8, realtime: bool = False):
        # Each "step" matches Nano's 10ms logical step = 5 MuJoCo 2ms substeps!
        with self.sim_lock:
            assert self.m is not None and self.d is not None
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

    def render_camera_png(self, name: str, w: int = 640, h: int = 400) -> bytes:
        with self.sim_lock:
            assert self.m is not None and self.d is not None
            if self.renderer is None:
                self.renderer = mujoco.Renderer(self.m, height=h, width=w)
            cam = "topdown" if name == "topdown" else "observer"
            self.renderer.update_scene(self.d, camera=cam)
            return encode_png(self.renderer.render())

    def sense_json(self) -> dict:
        with self.sim_lock:
            assert self.m is not None and self.d is not None
            encoders = {j: round(float(self.d.qpos[adr]), 5) for j, adr in self.jnt_qadr.items() if not j.startswith("fj_")}
            return {
                "ok": True,
                "engine": "mujoco",
                "mujoco_version": mujoco.__version__,
                "backend": f"mujoco-{mujoco.__version__}",
                "tick": self.tick,
                "encoders": encoders,
                "base_pos": [self.robot_start[0], self.robot_start[1], BASE_SPAWN_Z],
            }

    def stop_demo(self):
        self.demo_stop.set()
        if (
            self.demo_thread is not None
            and self.demo_thread.is_alive()
            and threading.current_thread() is not self.demo_thread
        ):
            self.demo_thread.join(timeout=1.5)
        if threading.current_thread() is not self.demo_thread:
            self.demo_thread = None

    def start_cloth_fold_demo(self, loops: int = 1, realtime: bool = True):
        self.stop_demo()
        self.demo_stop.clear()

        def worker():
            for lp in range(max(1, loops)):
                if self.demo_stop.is_set():
                    break
                self.reset(
                    DEFAULT_CLOTH_SCENE,
                    robot_start=[0.0, 0.0, 0.0],
                    dynamic_objects=["Sky Cotton Towel"],
                    scenario_id="tidybot_10_cloth_folding_demo",
                    scenario_title="Adora Nano MuJoCo 3.11 Bimanual SoftCloth Folding",
                    run_source=f"MuJoCo {mujoco.__version__} · Bimanual Fold ({lp + 1}/{loops})",
                )
                if realtime:
                    time.sleep(0.5)
                with self.sim_lock:
                    assert self.d is not None
                    cm = self.cloth_specs[0]
                    nx, ny = cm["nx"], cm["ny"]
                    v = self.d.flexvert_xpos[cm["vert_offset"] : cm["vert_offset"] + nx * ny].reshape(nx, ny, 3)
                    fl, fr = v[0, ny - 1].copy(), v[0, 0].copy()
                    far_fl, far_fr = v[nx - 1, ny - 1].copy(), v[nx - 1, 0].copy()

                def step_bi(pl, pr, grip, steps, settle=4, note=""):
                    if self.demo_stop.is_set():
                        return
                    if note:
                        self.hud_note = note
                    ql, _ = self.solve_ik_arm(pl, "left")
                    qr, _ = self.solve_ik_arm(pr, "right")
                    cmd = {**ql, **qr, "left_j6_gripper": grip, "right_j6_gripper": grip, "head_tilt_joint": 0.50}
                    self.act_joint(cmd, steps=steps, settle_steps=settle, realtime=realtime)

                step_bi([fl[0], fl[1], 0.34], [fr[0], fr[1], 0.34], -0.28, 42, 4, "MUJOCO: HOVER CORNERS")
                step_bi([fl[0], fl[1], fl[2] + 0.008], [fr[0], fr[1], fr[2] + 0.008], -0.28, 42, 4, "MUJOCO: DESCEND")
                step_bi([fl[0], fl[1], fl[2] + 0.008], [fr[0], fr[1], fr[2] + 0.008], 0.65, 28, 8, "MUJOCO: BIMANUAL PINCH")
                step_bi([fl[0] + 0.03, fl[1], 0.355], [fr[0] + 0.03, fr[1], 0.355], 0.65, 62, 6, "MUJOCO: LIFT & CATENARY DRAPE")
                step_bi([0.415, fl[1], 0.365], [0.415, fr[1], 0.365], 0.65, 58, 5, "MUJOCO: FOLD ARC")
                step_bi([far_fl[0] - 0.015, fl[1], 0.252], [far_fr[0] - 0.015, fr[1], 0.252], 0.65, 62, 8, "MUJOCO: 2-LAYER LAYDOWN")
                step_bi([far_fl[0] - 0.015, fl[1], 0.258], [far_fr[0] - 0.015, fr[1], 0.258], -0.28, 28, 8, "MUJOCO: RELEASE")
                step_bi([0.36, 0.16, 0.39], [0.36, -0.16, 0.39], -0.28, 48, 25, "MUJOCO: HALF-FOLDED COMPLETE")
                if realtime and lp + 1 < loops:
                    time.sleep(1.5)

        self.demo_thread = threading.Thread(target=worker, name="mujoco-cloth-demo", daemon=True)
        self.demo_thread.start()
        return {"ok": True, "started": True, "engine": "mujoco", "loops": loops}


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
                    if not isinstance(scene, dict):
                        sp = body.get("scene_path")
                        if sp and os.path.isfile(sp):
                            doc = json.load(open(sp))
                            scene = doc.get("scene", doc)
                        else:
                            scene = DEFAULT_CLOTH_SCENE
                    session.reset(
                        scene,
                        robot_start=body.get("robot_start"),
                        dynamic_objects=body.get("dynamic_objects"),
                        scenario_id=body.get("scenario_id"),
                        scenario_title=body.get("scenario_title"),
                        task_summary=body.get("task_summary"),
                        run_source=body.get("run_source") or f"MuJoCo {mujoco.__version__} · flexcomp",
                    )
                    self._send(200, "application/json", json.dumps({"ok": True, "tick": session.tick, "env_id": session.env_id}).encode())
                elif p == "/kinematics/ik":
                    tgt = body["target_xyz"]
                    side = body.get("side", "left")
                    mode = body.get("mode", "down")
                    vals, err = session.solve_ik_arm(tgt, side=side, mode=mode)
                    self._send(200, "application/json", json.dumps({"ok": True, "values": vals, "error_m": err, "side": side}).encode())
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
                    session.stop_demo()
                    self._send(200, "application/json", b'{"ok":true}')
                elif p == "/demo/cloth_fold":
                    res = session.start_cloth_fold_demo(
                        loops=int(body.get("loops", 1)),
                        realtime=bool(body.get("realtime", True)),
                    )
                    self._send(200, "application/json", json.dumps(res).encode())
                else:
                    self._send(404, "application/json", b'{"ok":false,"error":"Not Found"}')
            except Exception as e:
                self._send(500, "application/json", json.dumps({"ok": False, "error": str(e)}).encode())

    return Handler


def main():
    ap = argparse.ArgumentParser(description="MuJoCo 3.11 AISLE Studio Physics Server")
    ap.add_argument("--bind", default="127.0.0.1:8767")
    ap.add_argument("--urdf", default="data/adora_nano/adora_nano.urdf")
    ap.add_argument("--auto-fold-demo", action="store_true")
    args = ap.parse_args()
    host, port_s = args.bind.rsplit(":", 1)
    urdf = args.urdf
    if not os.path.isfile(urdf):
        cand = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../data/adora_nano/adora_nano.urdf")
        if os.path.isfile(cand):
            urdf = cand
    session = MuJoCoNanoSession(urdf)
    print(f"mujoco_sim_server listening on http://{host}:{port_s} (MuJoCo {mujoco.__version__}, urdf={urdf})", flush=True)
    if args.auto_fold_demo:
        session.start_cloth_fold_demo(loops=1, realtime=True)
    srv = ThreadingHTTPServer((host, int(port_s)), make_handler(session))
    srv.serve_forever()


if __name__ == "__main__":
    main()
