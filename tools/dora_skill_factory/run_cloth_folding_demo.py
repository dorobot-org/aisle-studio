#!/usr/bin/env python3
"""
Adora Nano Real-Physics Bimanual SoftCloth Folding Demo (Nexus 3D).

Streams live to local `nano_sim_server` (http://127.0.0.1:8766) so AISLE Studio's
native Metal 3D viewport displays real-time bimanual cloth grasping, mid-air draping,
and crisp 2-layer half-folding with zero furniture contacts.
"""
import argparse
import json
import os
import time
import urllib.error
import urllib.request

TABLE_Z = 0.22

SCENE = {
    "gravity_z": -9.81,
    "friction": 1.4,
    "objects": [
        {
            "id": "folding_table",
            "name": "Folding Table",
            "position_m": [0.44, 0.0, 0.0],
            "dimensions_m": [0.34, 0.66, TABLE_Z],
            "yaw_deg": 0.0,
            "movable": False,
            "friction": 1.7,
            "color": "#C89B6E",
            "colliders": [
                {"name": "top", "center_m": [0.0, 0.0, TABLE_Z - 0.02], "size_m": [0.34, 0.66, 0.04]},
                {"name": "leg-fl", "center_m": [0.13, 0.29, (TABLE_Z - 0.04) * 0.5], "size_m": [0.04, 0.04, TABLE_Z - 0.04]},
                {"name": "leg-fr", "center_m": [0.13, -0.29, (TABLE_Z - 0.04) * 0.5], "size_m": [0.04, 0.04, TABLE_Z - 0.04]},
                {"name": "leg-bl", "center_m": [-0.13, 0.29, (TABLE_Z - 0.04) * 0.5], "size_m": [0.04, 0.04, TABLE_Z - 0.04]},
                {"name": "leg-br", "center_m": [-0.13, -0.29, (TABLE_Z - 0.04) * 0.5], "size_m": [0.04, 0.04, TABLE_Z - 0.04]},
            ],
        },
        {
            "id": "seagrass_basket",
            "name": "Seagrass Laundry Basket",
            "shape": "hollow_bin",
            "asset_id": "laundry_basket",
            "position_m": [0.18, 0.70, 0.0],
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
            "cloth_grid": [4, 4],
            "position_m": [0.395, 0.0, TABLE_Z + 0.001],
            "dimensions_m": [0.185, 0.220, 0.022],
            "yaw_deg": 0.0,
            "movable": True,
            "friction": 2.0,
            "mass_kg": 0.045,
            "color": "#389AE6",
        },
    ],
}


def post(base, path, data):
    req = urllib.request.Request(
        base + path,
        data=json.dumps(data).encode(),
        headers={"Content-Type": "application/json"},
    )
    return json.loads(urllib.request.urlopen(req, timeout=30).read())


def get(base, path):
    return json.loads(urllib.request.urlopen(base + path, timeout=30).read())


def snap(base, out_dir, name):
    if not out_dir:
        return
    os.makedirs(out_dir, exist_ok=True)
    data = urllib.request.urlopen(base + "/camera/observer.png", timeout=30).read()
    with open(os.path.join(out_dir, name), "wb") as f:
        f.write(data)


def solve_left_ik_safe(base, world_xyz, cube_w=0.040):
    f = get(base, "/scene/frame")
    bx, by, bz = f["base_pos"]
    tx, ty, tz = world_xyz[0] - bx, world_xyz[1] - by, world_xyz[2] - bz
    tx = max(0.24, min(0.415, tx))
    ty = max(0.055, min(0.22, ty))
    tz = max(0.16, min(0.325, tz))
    for scale in (1.0, 0.96, 0.92):
        try:
            return post(
                base,
                "/kinematics/ik",
                {"target_xyz": [tx * scale, ty, tz], "mode": "down", "cube_width_m": cube_w},
            )
        except urllib.error.HTTPError:
            continue
    return post(
        base,
        "/kinematics/ik",
        {"target_xyz": [0.34, 0.10, 0.28], "mode": "down", "cube_width_m": cube_w},
    )


def move_bimanual(base, world_left_xyz, grip_rad, steps=44, settle=5, cube_w=0.040, pause_s=0.0):
    ik = solve_left_ik_safe(base, world_left_xyz, cube_w=cube_w)
    vals = dict(ik["values"])
    vals["left_j6_gripper"] = grip_rad
    # Exact Y-plane mirror onto right arm (both arms now share precision rubber pad colliders!)
    for k, v in list(vals.items()):
        if k.startswith("left_"):
            vals["right_" + k[5:]] = v
    vals["head_pan_joint"] = 0.0
    vals["head_tilt_joint"] = 0.50
    post(base, "/act/joint", {"values": vals, "steps": steps, "settle_steps": settle})
    if pause_s > 0:
        time.sleep(pause_s)
    return ik.get("error_m", 0.0)


def cloth_stats(base, tag):
    f = get(base, "/scene/frame")
    nodes = f["cloth_states"][0]["nodes"]
    xs = [p[0] for p in nodes]
    ys = [p[1] for p in nodes]
    zs = [p[2] for p in nodes]
    c0x = sum(nodes[r * 4 + 0][0] for r in range(4)) / 4.0
    c0z = sum(nodes[r * 4 + 0][2] for r in range(4)) / 4.0
    c3x = sum(nodes[r * 4 + 3][0] for r in range(4)) / 4.0
    c3z = sum(nodes[r * 4 + 3][2] for r in range(4)) / 4.0
    dx = max(xs) - min(xs)
    dy = max(ys) - min(ys)
    area_cm2 = dx * dy * 1e4
    hits = f.get("contacted", [])
    print(
        f"[{tag:<18}] hit={hits} | front_hem=({c0x:.3f},z={c0z:.3f}) far_hem=({c3x:.3f},z={c3z:.3f}) | "
        f"dx={dx:.3f}m dy={dy:.3f}m area={area_cm2:.1f}cm2",
        flush=True,
    )
    return nodes, area_cm2, hits


def run_demo(base, out_dir=None, live_pacing=0.0):
    post(
        base,
        "/reset",
        {
            "scene": SCENE,
            "robot_start": [0.0, 0.0, 0.0],
            "dynamic_objects": ["Sky Cotton Towel"],
            "scenario_id": "tidybot_10_cloth_folding_demo",
            "scenario_title": "Adora Nano Bimanual SoftCloth Folding Demo",
            "run_source": "Live Bimanual Cloth Folding",
        },
    )
    post(base, "/act/step", {"steps": 28})
    nodes0, area0, _ = cloth_stats(base, "0_FLAT_INITIAL")
    snap(base, out_dir, "01_flat_initial.png")
    if live_pacing > 0:
        time.sleep(live_pacing * 2.5)

    # Front-left corner (row=3, col=0 -> idx 12); mirrored right arm grabs front-right (row=0, col=0 -> idx 0)!
    lf = nodes0[12]
    far_lf = nodes0[15]
    cx, cy, cz = lf[0], lf[1], lf[2]
    tx = min(0.415, far_lf[0] - 0.015)
    cy_taut = cy + 0.005

    # 1. Hover open symmetrically above BOTH front corners
    move_bimanual(base, [cx, cy, TABLE_Z + 0.115], -0.30, steps=45, settle=4, pause_s=live_pacing)
    # 2. Descend cleanly onto BOTH front corners (zero table collision!)
    move_bimanual(base, [cx, cy, cz + 0.014], -0.30, steps=42, settle=6, pause_s=live_pacing)
    cloth_stats(base, "1_DESCEND")
    snap(base, out_dir, "02_descend.png")

    # 3. Pinch BOTH corners simultaneously with symmetric rubber pads!
    move_bimanual(base, [cx, cy, cz + 0.014], 0.48, steps=32, settle=10, pause_s=live_pacing)
    cloth_stats(base, "2_BIMANUAL_PINCH")
    snap(base, out_dir, "03_bimanual_pinch.png")

    # 4. Lift BOTH front corners gently in 2 stages so the whole towel billows smoothly into a mid-air arch!
    move_bimanual(base, [cx + 0.008, cy_taut, TABLE_Z + 0.080], 0.48, steps=46, settle=4, pause_s=live_pacing)
    move_bimanual(base, [cx + 0.025, cy_taut, TABLE_Z + 0.138], 0.48, steps=48, settle=5, pause_s=live_pacing)
    cloth_stats(base, "3_MIDAIR_ARCH")
    snap(base, out_dir, "04_midair_arch.png")

    # 5. Sweep BOTH arms smoothly across the centerline (FOLD IN HALF!)
    move_bimanual(base, [(cx + tx) * 0.55, cy_taut, TABLE_Z + 0.138], 0.48, steps=46, settle=4, pause_s=live_pacing)
    cloth_stats(base, "4_FOLD_SWEEP")
    snap(base, out_dir, "05_fold_sweep.png")

    # 6. Lower the front hem cleanly onto the far hem (2-layer physical stacking!)
    move_bimanual(base, [tx, cy_taut, TABLE_Z + 0.078], 0.48, steps=46, settle=6, pause_s=live_pacing)
    move_bimanual(base, [tx, cy_taut, TABLE_Z + 0.056], 0.48, steps=32, settle=6, pause_s=live_pacing)
    cloth_stats(base, "5_LAYDOWN")

    # 7. Open BOTH grippers simultaneously & lift straight UP so the folded towel stays razor-crisp!
    move_bimanual(base, [tx, cy_taut, TABLE_Z + 0.060], -0.30, steps=28, settle=8, pause_s=live_pacing)
    move_bimanual(base, [tx - 0.015, cy_taut, TABLE_Z + 0.145], -0.30, steps=38, settle=8, pause_s=live_pacing)
    move_bimanual(base, [0.27, 0.175, TABLE_Z + 0.155], -0.30, steps=42, settle=20, pause_s=live_pacing)

    nodes_f, area_f, hits_f = cloth_stats(base, "6_HALF_FOLDED")
    snap(base, out_dir, "06_half_folded.png")
    ratio = (1.0 - area_f / max(area0, 1.0)) * 100.0
    print(f"SUMMARY: area {area0:.1f} cm2 -> {area_f:.1f} cm2 (footprint reduced {ratio:.1f}%), contacts={hits_f}")


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--arena", default="http://127.0.0.1:8766")
    ap.add_argument("--out-dir", default="")
    ap.add_argument("--live-pacing", type=float, default=0.0)
    ap.add_argument("--loops", type=int, default=1)
    args = ap.parse_args()
    for i in range(args.loops):
        if args.loops > 1:
            print(f"\n=== BIMANUAL CLOTH FOLDING LOOP {i+1}/{args.loops} ===", flush=True)
        run_demo(args.arena, out_dir=args.out_dir or None, live_pacing=args.live_pacing)
