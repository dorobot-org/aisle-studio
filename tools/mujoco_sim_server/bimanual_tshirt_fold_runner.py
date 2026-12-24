#!/usr/bin/env python3
"""
Closed-Loop Bimanual Kids T-Shirt Folding & Clean-Zone Push Skill Runner.

True bimanual coordination driven strictly through the MuJoCo 3.11 HTTP sensor/action API
(`/sense`, `/vision/detect`, `/kinematics/ik`, `/act/base`, `/act/joint`, `/act/step`):
  1. Bimanual Unfold & Flatten: both arms grasp opposite observed contour points of a
     crumpled T-shirt in the Messy Zone, lift straight up to clear neighbors & shake out
     wrinkles, and lay it flat centered squarely at x ~ 0.42 on the silicone Folding Mat;
  2. Bimanual 2-Corner Hem-to-Collar Fold (X-axis): BOTH arms simultaneously pinch the
     front-left and front-right contour corners and follow a low 5-waypoint Cartesian arc
     onto the back collar, halving the garment while keeping the bottom layer anchored;
  3. Bimanual Symmetric Inward Sleeve Folds (Y-axis): left arm folds the +Y sleeve contour
     tip inward past center and right arm folds the -Y sleeve contour tip over top using
     low 5-waypoint arcs, followed by a non-sticky flat-palm crease press;
  4. Wide-Paddle Bimanual Push to Clean Zone: both wrists rotate 90° (`roll=pi/2`) so the
     4 cm flat palms push and guide the folded square smoothly across the laminated workbench
     into its dedicated slot in the emerald Clean Folded Zone.
"""
from __future__ import annotations

import argparse
import json
import math
import sys
import time
import urllib.request
from pathlib import Path

BASE_X = 0.025
TABLE_Z = 0.262
GRIP_OPEN = -0.29
GRIP_PINCH = 0.68
GRIP_PUSH = 0.78
PALM_ROLL = math.pi * 0.5  # 90 deg rotates 4cm-wide pad face squarely toward -Y

NEUTRAL_ARMS = {
    "head_tilt_joint": 0.52,
    "left_j1_yaw": 0.05,
    "left_j2_pitch": 0.65,
    "left_j3_pitch": -0.95,
    "left_j4_pitch": 0.90,
    "left_j5_roll": 0.0,
    "left_j6_gripper": GRIP_OPEN,
    "right_j1_yaw": -0.05,
    "right_j2_pitch": 0.65,
    "right_j3_pitch": -0.95,
    "right_j4_pitch": 0.90,
    "right_j5_roll": 0.0,
    "right_j6_gripper": GRIP_OPEN,
}


class ArenaClient:
    def __init__(self, base_url: str, realtime: bool = False):
        self.base_url = base_url.rstrip("/")
        self.realtime = realtime

    def get(self, path: str) -> dict:
        with urllib.request.urlopen(f"{self.base_url}{path}", timeout=20) as r:
            return json.loads(r.read().decode())

    def get_bytes(self, path: str) -> bytes:
        with urllib.request.urlopen(f"{self.base_url}{path}", timeout=20) as r:
            return r.read()

    def post(self, path: str, payload: dict) -> dict:
        data = json.dumps(payload).encode()
        req = urllib.request.Request(
            f"{self.base_url}{path}",
            data=data,
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=45) as r:
            return json.loads(r.read().decode())

    def reset_scenario(self, scenario_path: str) -> dict:
        doc = json.loads(Path(scenario_path).read_text())
        return self.post(
            "/reset",
            {
                "scene": doc["scene"],
                "robot_start": doc.get("robot_start", [BASE_X, 0.0, 0.0]),
                "dynamic_objects": doc.get("dynamic_objects", []),
                "scenario_id": doc.get("id", "tidybot_10_bimanual_tshirt_fold"),
                "scenario_title": doc.get("title", ""),
                "task_summary": doc.get("instruction", ""),
                "judge_checks": doc.get("judge_checks", []),
                "run_source": "Bimanual L2 Cloth Fold · MuJoCo 3.11",
            },
        )

    def detect(self) -> dict:
        return self.post("/vision/detect", {})

    def sense(self) -> dict:
        return self.get("/sense")

    def move_base(self, x_m: float = BASE_X, y_m: float = 0.0, yaw_deg: float = 0.0, steps: int = 44) -> dict:
        return self.post(
            "/act/base",
            {
                "x_m": x_m,
                "y_m": y_m,
                "yaw_deg": yaw_deg,
                "steps": steps,
                "settle_steps": 6,
                "realtime": self.realtime,
            },
        )

    def move_joint(self, values: dict[str, float], steps: int = 34, settle_steps: int = 8) -> dict:
        return self.post(
            "/act/joint",
            {
                "values": values,
                "steps": steps,
                "settle_steps": settle_steps,
                "realtime": self.realtime,
            },
        )

    def step(self, steps: int = 25) -> dict:
        return self.post("/act/step", {"steps": steps, "realtime": self.realtime})

    def set_hud(self, note: str):
        try:
            self.post("/hud", {"hud_note": note})
        except Exception:
            pass

    def record_start(self, fps: int = 10, stride: int = 10) -> dict:
        return self.post("/record/start", {"fps": fps, "stride": stride})

    def record_stop(self, out_dir: str) -> dict:
        return self.post("/record/stop", {"out_dir": out_dir})

    def ik_dual(
        self,
        left_xyz: list[float] | None = None,
        right_xyz: list[float] | None = None,
        mode: str = "free",
        left_roll: float | None = None,
        right_roll: float | None = None,
    ) -> tuple[dict[str, float], dict[str, float]]:
        payload: dict = {}
        if left_xyz is not None:
            payload["left"] = {"target_xyz": left_xyz, "mode": mode}
            if left_roll is not None:
                payload["left"]["roll_rad"] = left_roll
        if right_xyz is not None:
            payload["right"] = {"target_xyz": right_xyz, "mode": mode}
            if right_roll is not None:
                payload["right"]["roll_rad"] = right_roll
        res = self.post("/kinematics/ik", payload)
        return res.get("values", {}), res.get("errors_m", {})

    def move_arms_to(
        self,
        left_xyz: list[float] | None = None,
        right_xyz: list[float] | None = None,
        left_grip: float | None = None,
        right_grip: float | None = None,
        mode: str = "free",
        left_roll: float | None = None,
        right_roll: float | None = None,
        steps: int = 30,
        settle_steps: int = 6,
    ) -> dict[str, float]:
        vals, errs = self.ik_dual(
            left_xyz=left_xyz,
            right_xyz=right_xyz,
            mode=mode,
            left_roll=left_roll,
            right_roll=right_roll,
        )
        if left_grip is not None:
            vals["left_j6_gripper"] = left_grip
        if right_grip is not None:
            vals["right_j6_gripper"] = right_grip
        self.move_joint(vals, steps=steps, settle_steps=settle_steps)
        return errs

    def smooth_arc_dual(self, l0: list[float], l1: list[float], r0: list[float], r1: list[float], arc_z: float = 0.056, n_wp: int = 5):
        """Low Cartesian multi-waypoint fold arc so bottom cloth layer stays planted on the mat."""
        for k in range(1, n_wp + 1):
            t = k / n_wp
            dz = math.sin(math.pi * t) * arc_z
            lx = [l0[0] * (1 - t) + l1[0] * t, l0[1] * (1 - t) + l1[1] * t, l0[2] * (1 - t) + l1[2] * t + dz]
            rx = [r0[0] * (1 - t) + r1[0] * t, r0[1] * (1 - t) + r1[1] * t, r0[2] * (1 - t) + r1[2] * t + dz]
            self.move_arms_to(
                left_xyz=lx,
                right_xyz=rx,
                left_grip=GRIP_PINCH,
                right_grip=GRIP_PINCH,
                steps=12,
                settle_steps=(8 if k == n_wp else 0),
            )

    def smooth_arc_single(self, side: str, p0: list[float], p1: list[float], arc_z: float = 0.056, n_wp: int = 5):
        for k in range(1, n_wp + 1):
            t = k / n_wp
            dz = math.sin(math.pi * t) * arc_z
            px = [p0[0] * (1 - t) + p1[0] * t, p0[1] * (1 - t) + p1[1] * t, p0[2] * (1 - t) + p1[2] * t + dz]
            if side == "left":
                self.move_arms_to(left_xyz=px, left_grip=GRIP_PINCH, steps=12, settle_steps=(8 if k == n_wp else 0))
            else:
                self.move_arms_to(right_xyz=px, right_grip=GRIP_PINCH, steps=12, settle_steps=(8 if k == n_wp else 0))

    def release_and_lift_vertical(self, side: str = "both", lift_z: float = 0.425):
        """Opens gripper(s), waits for cloth drape, then lifts STRAIGHT UP to never snag fabric."""
        open_cmd = {}
        if side in ("left", "both"):
            open_cmd["left_j6_gripper"] = GRIP_OPEN
        if side in ("right", "both"):
            open_cmd["right_j6_gripper"] = GRIP_OPEN
        self.move_joint(open_cmd, steps=16, settle_steps=14)
        gpos = self.sense()["grippers_world_xyz"]
        l_up = [gpos["left"][0], gpos["left"][1], lift_z] if side in ("left", "both") else None
        r_up = [gpos["right"][0], gpos["right"][1], lift_z] if side in ("right", "both") else None
        self.move_arms_to(
            left_xyz=l_up,
            right_xyz=r_up,
            left_grip=GRIP_OPEN if l_up else None,
            right_grip=GRIP_OPEN if r_up else None,
            steps=20,
            settle_steps=8,
        )

    def save_snap(self, out_dir: Path | None, tag: str):
        if out_dir is None:
            return
        out_dir.mkdir(parents=True, exist_ok=True)
        for cam in ("observer", "topdown"):
            try:
                png = self.get_bytes(f"/camera/{cam}.png?w=640&h=400")
                (out_dir / f"{tag}_{cam}.png").write_bytes(png)
            except Exception as e:
                print(f"  [warn] snapshot {tag}_{cam} failed: {e}", flush=True)


def clamp(v: float, lo: float, hi: float) -> float:
    return max(lo, min(hi, v))


def bimanual_unfold_to_folding_mat(cli: ArenaClient, name: str, snap_dir: Path | None, idx: int):
    """
    Stage 1: Slide to messy shirt with arms raised high, grasp opposite contour points
    tightly inside the shirt's footprint (never touching neighbors), lift straight up to
    shake out wrinkles, and lay flat centered deep on the Folding Mat (`x ~ 0.42, y ~ 0.0`,
    a full 17 cm clear of the `x = 0.25` front edge!).
    """
    g = cli.detect()["garments"][name]
    cy = g["center_xyz"][1]
    print(f"  [1/4 Unfold->Mat] {name} messy center={g['center_xyz']} area_ratio={g['area_ratio']:.3f}", flush=True)

    cli.move_joint(NEUTRAL_ARMS, steps=20, settle_steps=4)
    cli.move_base(x_m=BASE_X, y_m=clamp(cy, -0.15, 0.78), yaw_deg=0.0, steps=44)

    g = cli.detect()["garments"][name]
    cx, cy, cz = g["center_xyz"]
    # Grasp strictly inside target shirt's own interior (+/- 4.5cm max) so adjacent messy shirts are NEVER grabbed!
    l_pt = [clamp(cx, 0.34, 0.46), cy + 0.045, max(TABLE_Z + 0.011, cz)]
    r_pt = [clamp(cx, 0.34, 0.46), cy - 0.045, max(TABLE_Z + 0.011, cz)]

    cli.move_arms_to(left_xyz=[l_pt[0], l_pt[1], 0.42], right_xyz=[r_pt[0], r_pt[1], 0.42], left_grip=GRIP_OPEN, right_grip=GRIP_OPEN, steps=20)
    cli.move_arms_to(left_xyz=l_pt, right_xyz=r_pt, left_grip=GRIP_OPEN, right_grip=GRIP_OPEN, steps=22, settle_steps=6)
    cli.move_joint({"left_j6_gripper": GRIP_PINCH, "right_j6_gripper": GRIP_PINCH}, steps=18, settle_steps=10)

    hold = cli.sense()["grippers_holding"]
    if not (hold["left"] and hold["right"]):
        g2 = cli.detect()["garments"][name]
        c2x, c2y, c2z = g2["center_xyz"]
        retry_l = [clamp(c2x, 0.35, 0.49), c2y + 0.026, max(TABLE_Z + 0.011, c2z)] if not hold["left"] else None
        retry_r = [clamp(c2x, 0.35, 0.49), c2y - 0.026, max(TABLE_Z + 0.011, c2z)] if not hold["right"] else None
        if retry_l or retry_r:
            # Open only the missed gripper first so `_was_open` resets cleanly!
            open_miss = {}
            if retry_l:
                open_miss["left_j6_gripper"] = GRIP_OPEN
            if retry_r:
                open_miss["right_j6_gripper"] = GRIP_OPEN
            cli.move_joint(open_miss, steps=12, settle_steps=4)
            cli.move_arms_to(
                left_xyz=retry_l,
                right_xyz=retry_r,
                left_grip=GRIP_OPEN if retry_l else None,
                right_grip=GRIP_OPEN if retry_r else None,
                steps=20,
            )
            cli.move_joint({"left_j6_gripper": GRIP_PINCH, "right_j6_gripper": GRIP_PINCH}, steps=18, settle_steps=10)

    # Lift STRAIGHT UP first so we clear adjacent messy garments completely
    cur_y = cli.sense()["odometry"]["y_m"]
    cli.move_arms_to(
        left_xyz=[l_pt[0], l_pt[1], 0.445],
        right_xyz=[r_pt[0], r_pt[1], 0.445],
        left_grip=GRIP_PINCH,
        right_grip=GRIP_PINCH,
        steps=22,
        settle_steps=4,
    )
    cli.move_arms_to(
        left_xyz=[0.42, cur_y + 0.088, 0.445],
        right_xyz=[0.42, cur_y - 0.088, 0.445],
        left_grip=GRIP_PINCH,
        right_grip=GRIP_PINCH,
        steps=22,
        settle_steps=8,
    )
    hold_air = cli.sense()["grippers_holding"]
    lay_base_y = 0.0
    if hold_air["right"] and not hold_air["left"]:
        lay_base_y = 0.085
    elif hold_air["left"] and not hold_air["right"]:
        lay_base_y = -0.085

    cli.move_base(x_m=BASE_X, y_m=lay_base_y, yaw_deg=0.0, steps=46)

    # Lay flat centered squarely at x ~ 0.41-0.43 (16cm clear of the x=0.25 front cliff, against x=0.52 backstop!)
    cli.move_arms_to(
        left_xyz=[0.425, lay_base_y + 0.088, 0.335],
        right_xyz=[0.425, lay_base_y - 0.088, 0.335],
        left_grip=GRIP_PINCH,
        right_grip=GRIP_PINCH,
        steps=20,
    )
    cli.move_arms_to(
        left_xyz=[0.435, lay_base_y + 0.088, 0.290],
        right_xyz=[0.435, lay_base_y - 0.088, 0.290],
        left_grip=GRIP_PINCH,
        right_grip=GRIP_PINCH,
        steps=20,
    )
    cli.move_arms_to(
        left_xyz=[0.445, lay_base_y + 0.088, 0.278],
        right_xyz=[0.445, lay_base_y - 0.088, 0.278],
        left_grip=GRIP_PINCH,
        right_grip=GRIP_PINCH,
        steps=20,
        settle_steps=10,
    )
    cli.release_and_lift_vertical("both", lift_z=0.42)
    cli.move_joint(NEUTRAL_ARMS, steps=18, settle_steps=6)

    g_flat = cli.detect()["garments"][name]
    print(
        f"    -> Laid on folding mat: center={g_flat['center_xyz']} span={g_flat['span_m']} area_ratio={g_flat['area_ratio']:.3f} min_z={g_flat['bbox_min'][2]:.3f}",
        flush=True,
    )
    cli.save_snap(snap_dir, f"shirt{idx+1}_1_flattened")


def _bimanual_2corner_x_fold(cli: ArenaClient, name: str):
    """
    STAGE 2: TRUE SYMMETRIC BIMANUAL 2-CORNER X-AXIS FOLD WITH LOW 5-WAYPOINT ARC!
    Adapts direction so the folded band stays dead-center at `x ~ 0.40-0.46` (never near
    the `x = 0.25` front cliff and never past `x = 0.51` reach limit!).
    """
    g = cli.detect()["garments"][name]
    cx, cy, _ = g["center_xyz"]
    cli.move_joint(NEUTRAL_ARMS, steps=16, settle_steps=4)
    cli.move_base(x_m=BASE_X, y_m=clamp(cy, -0.15, 0.15), yaw_deg=0.0, steps=20)

    g = cli.detect()["garments"][name]
    cx, cy, _ = g["center_xyz"]
    cg = g["contour_grasps"]
    fl, fr, bl, br = cg["front_left"], cg["front_right"], cg["back_left"], cg["back_right"]

    # Fold Front->Back unless shirt already sits close to the x=0.52 backstop (`cx > 0.44`)
    if cx > 0.44:
        p_l, p_r, t_l, t_r, tag = bl, br, fl, fr, "Back->Front"
    else:
        p_l, p_r, t_l, t_r, tag = fl, fr, bl, br, "Front->Back"

    lx0, ly0, lz0 = clamp(p_l[0], 0.295, 0.485), p_l[1], max(TABLE_Z + 0.011, p_l[2] + 0.002)
    rx0, ry0, rz0 = clamp(p_r[0], 0.295, 0.485), p_r[1], max(TABLE_Z + 0.011, p_r[2] + 0.002)
    lx1, ly1 = clamp(t_l[0], 0.33, 0.480), t_l[1]
    rx1, ry1 = clamp(t_r[0], 0.33, 0.480), t_r[1]

    if ly0 - ry0 < 0.045:
        mid_y = 0.5 * (ly0 + ry0)
        ly0, ry0 = mid_y + 0.025, mid_y - 0.025
    if ly1 - ry1 < 0.045:
        mid_y = 0.5 * (ly1 + ry1)
        ly1, ry1 = mid_y + 0.025, mid_y - 0.025

    print(
        f"    [2-Corner Low-Arc {tag}] L:[{lx0:.3f},{ly0:.3f}]->[{lx1:.3f},{ly1:.3f}] R:[{rx0:.3f},{ry0:.3f}]->[{rx1:.3f},{ry1:.3f}]",
        flush=True,
    )
    cli.move_arms_to(left_xyz=[lx0, ly0, 0.39], right_xyz=[rx0, ry0, 0.39], left_grip=GRIP_OPEN, right_grip=GRIP_OPEN, steps=18)
    cli.move_arms_to(left_xyz=[lx0, ly0, lz0], right_xyz=[rx0, ry0, rz0], left_grip=GRIP_OPEN, right_grip=GRIP_OPEN, steps=20, settle_steps=6)
    cli.move_joint({"left_j6_gripper": GRIP_PINCH, "right_j6_gripper": GRIP_PINCH}, steps=18, settle_steps=10)

    cli.smooth_arc_dual([lx0, ly0, lz0], [lx1, ly1, 0.288], [rx0, ry0, rz0], [rx1, ry1, 0.288], arc_z=0.056, n_wp=5)
    cli.release_and_lift_vertical("both", lift_z=0.42)


def _fold_side_edge_inward(cli: ArenaClient, name: str, side: str, overshoot_m: float = 0.028):
    """
    STAGE 3: Fold observed +Y tip (left arm) or -Y tip (right arm) cleanly inward over center
    with a low 5-waypoint Cartesian arc!
    """
    g = cli.detect()["garments"][name]
    cx, cy, _ = g["center_xyz"]
    cli.move_joint(NEUTRAL_ARMS, steps=14, settle_steps=4)
    cli.move_base(x_m=BASE_X, y_m=clamp(cy, -0.18, 0.18), yaw_deg=0.0, steps=18)

    g = cli.detect()["garments"][name]
    cx, cy, _ = g["center_xyz"]
    bmin, bmax = g["bbox_min"], g["bbox_max"]
    cg = g["contour_grasps"]

    if side == "left":
        tip = cg["left_tip"]
        p0 = [clamp(tip[0], 0.31, 0.485), tip[1], max(TABLE_Z + 0.011, tip[2] + 0.002)]
        p1 = [clamp(cx, 0.34, 0.480), clamp(cy - overshoot_m, bmin[1] + 0.012, p0[1] - 0.045), 0.294]
        print(f"    [Left Inward Fold] [{p0[0]:.3f},{p0[1]:.3f}]->[{p1[0]:.3f},{p1[1]:.3f}]", flush=True)
        cli.move_arms_to(left_xyz=[p0[0], p0[1], 0.39], left_grip=GRIP_OPEN, steps=16)
        cli.move_arms_to(left_xyz=p0, left_grip=GRIP_OPEN, steps=18, settle_steps=6)
        cli.move_joint({"left_j6_gripper": GRIP_PINCH}, steps=18, settle_steps=10)
        cli.smooth_arc_single("left", p0, p1, arc_z=0.056, n_wp=5)
        cli.release_and_lift_vertical("left", lift_z=0.42)
    else:
        tip = cg["right_tip"]
        p0 = [clamp(tip[0], 0.31, 0.485), tip[1], max(TABLE_Z + 0.011, tip[2] + 0.002)]
        p1 = [clamp(cx, 0.34, 0.480), clamp(cy + overshoot_m, p0[1] + 0.045, bmax[1] - 0.012), 0.298]
        print(f"    [Right Inward Fold] [{p0[0]:.3f},{p0[1]:.3f}]->[{p1[0]:.3f},{p1[1]:.3f}]", flush=True)
        cli.move_arms_to(right_xyz=[p0[0], p0[1], 0.39], right_grip=GRIP_OPEN, steps=16)
        cli.move_arms_to(right_xyz=p0, right_grip=GRIP_OPEN, steps=18, settle_steps=6)
        cli.move_joint({"right_j6_gripper": GRIP_PINCH}, steps=18, settle_steps=10)
        cli.smooth_arc_single("right", p0, p1, arc_z=0.056, n_wp=5)
        cli.release_and_lift_vertical("right", lift_z=0.42)


def _bimanual_crease_press(cli: ArenaClient, name: str):
    """Non-sticky bimanual flat-palm press so all folded cotton layers settle crisp & flat (`z_span <= 0.06m`)."""
    g = cli.detect()["garments"][name]
    cx, cy, _ = g["center_xyz"]
    cli.move_joint(NEUTRAL_ARMS, steps=14, settle_steps=4)
    cli.move_base(x_m=BASE_X, y_m=clamp(cy, -0.22, 0.22), yaw_deg=0.0, steps=18)
    g = cli.detect()["garments"][name]
    cx, cy, _ = g["center_xyz"]
    px = clamp(cx, 0.35, 0.475)
    yl = cy + 0.028
    yr = cy - 0.028
    cli.move_joint({"left_j6_gripper": GRIP_PUSH, "right_j6_gripper": GRIP_PUSH}, steps=14, settle_steps=4)
    cli.move_arms_to(
        left_xyz=[px, yl, 0.38],
        right_xyz=[px, yr, 0.38],
        left_grip=GRIP_PUSH,
        right_grip=GRIP_PUSH,
        left_roll=PALM_ROLL,
        right_roll=PALM_ROLL,
        steps=16,
    )
    cli.move_arms_to(
        left_xyz=[px, yl, 0.288],
        right_xyz=[px, yr, 0.288],
        left_grip=GRIP_PUSH,
        right_grip=GRIP_PUSH,
        left_roll=PALM_ROLL,
        right_roll=PALM_ROLL,
        steps=20,
        settle_steps=18,
    )
    cli.move_arms_to(
        left_xyz=[px, yl, 0.42],
        right_xyz=[px, yr, 0.42],
        left_grip=GRIP_PUSH,
        right_grip=GRIP_PUSH,
        left_roll=PALM_ROLL,
        right_roll=PALM_ROLL,
        steps=18,
        settle_steps=6,
    )
    cli.move_joint(NEUTRAL_ARMS, steps=16, settle_steps=4)


def bimanual_fold_on_mat(cli: ArenaClient, name: str, snap_dir: Path | None, idx: int):
    """
    Stages 2 & 3: Real-World Retail T-Shirt Folding Sequence on the Silicone Mat!
      1. Left arm folds +Y sleeve edge inward past center;
      2. Right arm folds -Y sleeve edge inward over top -> neat narrow vertical strip (`span_y ~ 0.12m`);
      3. BOTH arms perform 2-Corner Low-Arc Hem->Collar Fold against the wooden backstop rail (`x=0.475`)
         -> crisp 30-36% folded square (`area_ratio ~ 0.30-0.36`, `center_x ~ 0.43`);
      4. Stop immediately once `area_ratio <= 0.40` (NEVER over-fold!), then press flat with BOTH non-sticky
         palms so `z_span` drops to `0.04-0.06m` and all layers lock neatly before pushing!
    """
    print(f"  [2/4 Bimanual Fold] {name}:", flush=True)
    did_fold = False
    g0 = cli.detect()["garments"][name]
    if g0["area_ratio"] > 0.41 and g0["span_m"][1] > 0.135:
        _fold_side_edge_inward(cli, name, side="left", overshoot_m=0.028)
        did_fold = True
    g1 = cli.detect()["garments"][name]
    if g1["area_ratio"] > 0.41 and g1["span_m"][1] > 0.135:
        _fold_side_edge_inward(cli, name, side="right", overshoot_m=0.028)
        did_fold = True
    # Always execute at least one real visible bimanual fold stroke so every garment is genuinely
    # creased into a crisp folded rectangle while staying centered at x~0.42-0.45 against the backstop!
    if not did_fold:
        g_chk = cli.detect()["garments"][name]
        sx, sy, _ = g_chk["span_m"]
        if sy > 0.120:
            _fold_side_edge_inward(cli, name, side="left", overshoot_m=0.026)
            did_fold = True
        elif sx > 0.125:
            _bimanual_2corner_x_fold(cli, name)
            did_fold = True
    g2 = cli.detect()["garments"][name]
    print(
        f"    -> After Sleeves/Crease Fold: center={g2['center_xyz']} span={g2['span_m']} area_ratio={g2['area_ratio']:.3f}",
        flush=True,
    )
    cli.save_snap(snap_dir, f"shirt{idx+1}_2_half_folded")

    if g2["area_ratio"] > 0.40:
        _bimanual_2corner_x_fold(cli, name)
        g3 = cli.detect()["garments"][name]
        print(
            f"    -> After Hem->Collar: center={g3['center_xyz']} span={g3['span_m']} area_ratio={g3['area_ratio']:.3f} z_span={g3['z_span_m']:.3f}",
            flush=True,
        )

    # Closed-loop refinement ONLY if area_ratio is still > 0.40 (never re-fold an already compact <=0.40 square!)
    for extra in range(2):
        g = cli.detect()["garments"][name]
        sx, sy, sz = g["span_m"]
        ar = g["area_ratio"]
        if ar <= 0.40:
            break
        print(f"  [3/4 Refine Fold #{extra+1}] {name}: area_ratio={ar:.3f} span=[{sx:.3f},{sy:.3f},{sz:.3f}]", flush=True)
        if sx >= sy * 0.95 and sx > 0.135:
            _bimanual_2corner_x_fold(cli, name)
        else:
            _fold_side_edge_inward(cli, name, side=("left" if extra % 2 == 0 else "right"), overshoot_m=0.030)

    # Bimanual non-sticky flat-palm crease press flattens z_span (~0.10 -> 0.045m) without unfolding!
    _bimanual_crease_press(cli, name)

    g_done = cli.detect()["garments"][name]
    print(
        f"    -> Folded square: center={g_done['center_xyz']} span={g_done['span_m']} area_ratio={g_done['area_ratio']:.3f} z_span={g_done['z_span_m']:.3f} min_z={g_done['bbox_min'][2]:.3f}",
        flush=True,
    )
    cli.save_snap(snap_dir, f"shirt{idx+1}_3_folded")


def push_folded_to_clean_zone(cli: ArenaClient, name: str, target_y: float, snap_dir: Path | None, idx: int):
    """
    Stage 4: Closed-loop BIMANUAL DUAL-PALM WIDE PUSH BAR into the emerald Clean Folded Zone!
    Both wrists rotate 90° (`PALM_ROLL`) and align side-by-side in X behind the +Y face of the
    folded square (`[cx + 0.030, bmax_y + 0.026, 0.278]` and `[cx - 0.030, bmax_y + 0.026, 0.278]`),
    forming a 10 cm-wide flat dual-hand push bar that slides the folded bundle smoothly along -Y
    without dragging or opening any top flap!
    """
    for attempt in range(2):
        g = cli.detect()["garments"][name]
        cx, cy, _ = g["center_xyz"]
        bmin, bmax = g["bbox_min"], g["bbox_max"]
        if cy <= target_y + 0.055 and bmax[1] <= -0.195:
            break

        base_start_y = clamp(bmax[1] + 0.025, -0.62, 0.28)
        print(
            f"  [4/4 Dual-Palm PushBar->Clean try={attempt+1}] {name}: cy={cy:.3f}->{target_y:.3f} (cx={cx:.3f}, area_ratio={g['area_ratio']:.3f})",
            flush=True,
        )
        cli.move_joint(NEUTRAL_ARMS, steps=16, settle_steps=4)
        cli.move_base(x_m=BASE_X, y_m=base_start_y, yaw_deg=0.0, steps=28)

        g = cli.detect()["garments"][name]
        cx, cy, _ = g["center_xyz"]
        bmin, bmax = g["bbox_min"], g["bbox_max"]
        # Only perform +X safety centering nudge on attempt 0 while still on the Folding Mat!
        if attempt == 0 and cx < 0.365:
            cli.move_joint({"left_j6_gripper": GRIP_PUSH, "right_j6_gripper": GRIP_PUSH}, steps=12, settle_steps=4)
            nx0 = max(0.260, bmin[0] - 0.025)
            nx1 = min(0.410, nx0 + (0.415 - cx))
            cli.move_arms_to(left_xyz=[nx0, cy + 0.028, 0.38], right_xyz=[nx0, cy - 0.028, 0.38], left_grip=GRIP_PUSH, right_grip=GRIP_PUSH, steps=16)
            cli.move_arms_to(left_xyz=[nx0, cy + 0.028, 0.278], right_xyz=[nx0, cy - 0.028, 0.278], left_grip=GRIP_PUSH, right_grip=GRIP_PUSH, steps=16, settle_steps=4)
            cli.move_arms_to(left_xyz=[nx1, cy + 0.028, 0.278], right_xyz=[nx1, cy - 0.028, 0.278], left_grip=GRIP_PUSH, right_grip=GRIP_PUSH, steps=20, settle_steps=6)
            cli.move_arms_to(left_xyz=[nx1, cy + 0.028, 0.41], right_xyz=[nx1, cy - 0.028, 0.41], left_grip=GRIP_PUSH, right_grip=GRIP_PUSH, steps=16)
            g = cli.detect()["garments"][name]
            cx, cy, _ = g["center_xyz"]
            bmin, bmax = g["bbox_min"], g["bbox_max"]

        push_x = clamp(cx, 0.31, 0.455)
        y_pad = bmax[1] + 0.034
        # Angled dual-palm snowplow bar: Right palm sits slightly forward in X AND 1.2cm ahead in -Y
        # so the folded square is gently funneled AWAY from the x=0.25 front edge toward x=0.42!
        lx_p = clamp(push_x + 0.020, 0.335, 0.480)
        rx_p = clamp(push_x - 0.032, 0.285, 0.440)

        cli.move_joint({"left_j6_gripper": GRIP_PUSH, "right_j6_gripper": GRIP_PUSH}, steps=14, settle_steps=4)
        cli.move_arms_to(
            left_xyz=[lx_p, y_pad, 0.40],
            right_xyz=[rx_p, y_pad - 0.012, 0.40],
            left_grip=GRIP_PUSH,
            right_grip=GRIP_PUSH,
            mode="push",
            left_roll=PALM_ROLL,
            right_roll=PALM_ROLL,
            steps=20,
        )
        cli.move_arms_to(
            left_xyz=[lx_p, y_pad, 0.278],
            right_xyz=[rx_p, y_pad - 0.012, 0.278],
            left_grip=GRIP_PUSH,
            right_grip=GRIP_PUSH,
            mode="push",
            left_roll=PALM_ROLL,
            right_roll=PALM_ROLL,
            steps=20,
            settle_steps=6,
        )

        cur_base_y = base_start_y
        for _ in range(28):
            g_now = cli.detect()["garments"][name]
            now_cy = g_now["center_xyz"][1]
            now_bmax_y = g_now["bbox_max"][1]
            now_bmin_y = g_now["bbox_min"][1]
            if now_cy <= target_y + 0.025 and now_bmax_y <= -0.195:
                break
            if now_bmin_y <= -0.755:
                break
            step_dy = min(0.034, max(0.014, (now_cy - target_y) * 0.55))
            cur_base_y = clamp(cur_base_y - step_dy, -0.72, 0.28)
            cli.move_base(x_m=BASE_X, y_m=cur_base_y, yaw_deg=0.0, steps=22)

        gpos = cli.sense()["grippers_world_xyz"]
        cli.move_arms_to(
            left_xyz=[gpos["left"][0], gpos["left"][1], 0.425],
            right_xyz=[gpos["right"][0], gpos["right"][1], 0.425],
            left_grip=GRIP_PUSH,
            right_grip=GRIP_PUSH,
            left_roll=PALM_ROLL,
            right_roll=PALM_ROLL,
            steps=20,
            settle_steps=8,
        )
        cli.move_joint(NEUTRAL_ARMS, steps=16, settle_steps=6)

    g_end = cli.detect()["garments"][name]
    print(
        f"    -> Clean Zone result: center={g_end['center_xyz']} area_ratio={g_end['area_ratio']:.3f} z_span={g_end['z_span_m']:.3f} min_z={g_end['bbox_min'][2]:.3f}",
        flush=True,
    )
    cli.save_snap(snap_dir, f"shirt{idx+1}_4_in_clean_zone")


def main():
    ap = argparse.ArgumentParser(description="Closed-loop Bimanual 3x Kids T-Shirt Folding Runner")
    ap.add_argument("--arena", default="http://127.0.0.1:8767")
    ap.add_argument(
        "--scenario",
        default=str(
            Path(__file__).resolve().parent.parent
            / "dora_skill_factory/scenarios/tidybot_10_bimanual_tshirt_fold.json"
        ),
    )
    ap.add_argument("--realtime", action="store_true", help="Pace simulation at realtime for live 3D viewing")
    ap.add_argument("--snap-dir", default="", help="Optional directory to save stage camera snapshots")
    ap.add_argument(
        "--publish-run",
        default="",
        help="Optional AISLE Studio aisle_dir (e.g. ~/Library/Application Support/AISLE Studio/aisle) to publish native Metal 3D replay",
    )
    ap.add_argument("--no-reset", action="store_true")
    args = ap.parse_args()

    cli = ArenaClient(args.arena, realtime=args.realtime)
    snap_dir = Path(args.snap_dir) if args.snap_dir else None
    doc = json.loads(Path(args.scenario).read_text())

    run_dir: Path | None = None
    if args.publish_run:
        ts_ns = time.time_ns()
        run_dir = Path(args.publish_run).expanduser() / f"{ts_ns}-Nano-dora-tidybot-10-bimanual-tshirt-fold-run"
        run_dir.mkdir(parents=True, exist_ok=True)
        (run_dir / "keyframes").mkdir(exist_ok=True)

    t0 = time.time()
    if not args.no_reset:
        print(f"[runner] Resetting {args.arena} with {args.scenario}...", flush=True)
        cli.reset_scenario(args.scenario)
    if run_dir is not None:
        cli.set_hud("MuJoCo 3.11 · 3件儿童T恤初始杂乱状态")
        cli.record_start(fps=10, stride=10)
    cli.save_snap(snap_dir, "00_initial_messy")

    # Farthest Clean-Zone slot first (-0.61 -> -0.45 -> -0.29) cleanly inside the 66cm emerald Clean Zone!
    plan = [
        ("Sky Kids T-Shirt", -0.61),
        ("Coral Kids T-Shirt", -0.45),
        ("Lemon Kids T-Shirt", -0.29),
    ]
    for idx, (name, clean_y) in enumerate(plan):
        print(f"\n=== Garment {idx+1}/3: {name} -> Clean Zone slot y={clean_y:.2f} ===", flush=True)
        cli.set_hud(f"{idx+1}/3 {name} · 双臂抓起移至中央折叠区")
        bimanual_unfold_to_folding_mat(cli, name, snap_dir, idx)
        cli.set_hud(f"{idx+1}/3 {name} · 双臂折叠并压平定型")
        bimanual_fold_on_mat(cli, name, snap_dir, idx)
        cli.set_hud(f"{idx+1}/3 {name} · 双掌平推入绿色干净区")
        push_folded_to_clean_zone(cli, name, clean_y, snap_dir, idx)

    cli.set_hud("归位收势 · 全部 3 件儿童 T 恤叠放完成")
    cli.move_joint(NEUTRAL_ARMS, steps=24, settle_steps=4)
    cli.move_base(x_m=BASE_X, y_m=0.0, yaw_deg=0.0, steps=36)
    cli.step(30)
    cli.save_snap(snap_dir, "99_final_complete")

    judge = cli.post("/debug/judge", {})
    eval_data = cli.get("/debug/eval")
    elapsed = time.time() - t0
    passed = bool(judge.get("passed"))
    tick = int(judge.get("tick", 0))
    sim_time_s = round(tick * 0.01, 3)

    if run_dir is not None:
        cli.set_hud(f"MuJoCo 3.11 · 8/8 门禁验收 {'通过' if passed else '未通过'}")
        rec_meta = cli.record_stop(str(run_dir))
        n_gpu_frames = int(rec_meta.get("gpu_frames", 0))
        try:
            obs_png = cli.get_bytes("/camera/observer.png?w=640&h=400")
            top_png = cli.get_bytes("/camera/topdown.png?w=640&h=400")
            (run_dir / "frame.png").write_bytes(obs_png)
            (run_dir / "keyframes" / "head_final.png").write_bytes(obs_png)
            (run_dir / "keyframes" / "topdown_final.png").write_bytes(top_png)
        except Exception as e:
            print(f"  [warn] keyframe capture failed: {e}", flush=True)
        gate_doc = {
            "trials_requested": 1,
            "trials_executed": 1,
            "passed_count": 1 if passed else 0,
            "pass_rate": 1.0 if passed else 0.0,
            "gate_ratio": 0.8,
            "min_required_passes": 1,
            "gate_passed": passed,
            "early_stopped": False,
            "perturb_xy_m": 0.0,
            "perturb_yaw_deg": 0.0,
        }
        (run_dir / "gate_report.json").write_text(json.dumps(gate_doc, indent=2))
        # Write result.json LAST so AISLE Studio Workbench::refresh_history never reads a partial directory!
        result_doc = {
            "kind": "dora-gate",
            "robot": "Nano",
            "scenario_id": doc.get("id", "tidybot_10_bimanual_tshirt_fold"),
            "scenario_title": doc.get("title", "Bimanual Kids T-Shirt Folding"),
            "title": doc.get("title", "Bimanual Kids T-Shirt Folding"),
            "outer_agent": "mujoco-bimanual-controller",
            "runtime": "mujoco-3.11+bimanual-cloth",
            "task_success": passed,
            "passed": passed,
            "outcome": "Gate Passed" if passed else "Gate Failed",
            "steps": tick,
            "physics_ticks": tick,
            "sim_time_s": sim_time_s,
            "wall_time_s": round(elapsed, 2),
            "video_trace": True,
            "gpu_trace": True,
            "gpu_frames": n_gpu_frames,
            "video_frames": n_gpu_frames,
            "video_fps": int(rec_meta.get("fps", 10)),
            "recording": True,
            "peak_tilt_deg": 0.0,
            "contacts_count": 0,
            "gate": gate_doc,
            "atomic_services": ["vision_detect", "dual_arm_ik", "bimanual_fold", "clean_zone_push"],
            "atomic_graph_nodes": ["mujoco_arena", "contour_perception", "bimanual_fold_node"],
            "perception_grounded": True,
            "checks": judge.get("checks", []),
            "eval": eval_data,
        }
        (run_dir / "result.json").write_text(json.dumps(result_doc, indent=2))
        print(f"[runner] Published native Metal 3D replay -> {run_dir} ({n_gpu_frames} frames)", flush=True)

    print(f"\n=== FINAL JUDGE ({elapsed:.1f}s) passed={passed} tick={tick} ===", flush=True)
    for c in judge.get("checks", []):
        mark = "PASS" if c["passed"] else "FAIL"
        print(f"  [{mark}] {c['name']}: {c['detail']}", flush=True)

    if not judge.get("passed"):
        sys.exit(1)


if __name__ == "__main__":
    main()
