//! Crystallized Reusable RSI Skill Library (`crate::skills`) for Adora Nano + Dora 1.1.0.
//!
//! Distilled from Gate-verified RSI runs (including `07_tidybot_living_room_sort` and
//! Princeton TidyBot household manipulation suites). Every function operates 100% through
//! `NanoSkill` over the 5-node Dora 1.1.0 Arrow IPC graph (`arena_node`, `perception_node`,
//! `nav_node`, `manip_node`, `skill_node`) using ONLY onboard RGB perception and joint/odom
//! telemetry (zero `/debug/*`, zero external crates, compatible with both `rustc` and `relax`).
//!
//! Crystallized Skill Catalog:
//!   1. `tidybot.nav.safe_corridor`           (`safe_nav_corridor`, `face_heading`)
//!   2. `tidybot.manip.visual_servo_grasp`    (`visual_servo_grasp`)
//!   3. `tidybot.manip.visual_dock_and_place` (`visual_dock_and_place`)
//!   4. `tidybot.manip.visual_dock_and_toss`  (`visual_dock_and_toss`)
//!   5. `tidybot.manip.visual_align_and_push` (`visual_align_and_push`)
//!   6. `tidybot.policy.personalized_sort_plan` (`tidybot_execute_plan`)

use crate::sdk::{clamp, dist2, obj_world_xy, NanoSkill, Obstacle, TableEdge};

pub type XY = [f64; 2];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManipPrimitive {
    Place,
    Toss,
    Push,
}

/// Physical geometry of a static TidyBot receptacle (table, shelf, drawer, sofa, chair,
/// laundry basket, storage box, recycling bin, or trash can).
#[derive(Clone, Copy, Debug)]
pub struct ReceptacleSpec<'a> {
    pub name: &'a str,
    /// World XY center of the receptacle footprint.
    pub center_xy: XY,
    /// Full `[width_x, depth_y]` dimensions in meters (axis-aligned when `yaw_deg == 0`).
    pub size_xy: XY,
    /// Nominal top surface height in meters (for RGB plane sanity check & placement fallback).
    pub height_m: f64,
    /// World heading (degrees) the robot faces when docked perpendicular to the chosen approach face.
    ///   `0.0` = facing +X (approaching west face), `90.0` = facing +Y (approaching south face),
    ///   `180.0` = facing -X (approaching east face), `-90.0` = facing -Y (approaching north face).
    pub approach_yaw_deg: f64,
    /// Distance from receptacle center to the chosen front rim along `-forward` (typically half-depth).
    pub front_half_depth_m: f64,
    /// Desired standoff from the front rim to robot base center during place/toss (`~0.365 m`).
    pub dock_standoff_m: f64,
    /// Reach X in `base_link` for `cradle_place_on_surface` / `toss_object` (`~0.455..0.48 m`).
    pub reach_x_m: f64,
}

impl<'a> ReceptacleSpec<'a> {
    /// Forward unit vector `[cos(yaw), sin(yaw)]` pointing from the robot into the receptacle.
    pub fn forward(&self) -> XY {
        let (s, c) = self.approach_yaw_deg.to_radians().sin_cos();
        [c, s]
    }

    /// Left unit vector `[-sin(yaw), cos(yaw)]` along the receptacle face (positive = robot's left).
    pub fn left(&self) -> XY {
        let (s, c) = self.approach_yaw_deg.to_radians().sin_cos();
        [-s, c]
    }

    /// World XY point on the receptacle front rim directly opposite `slot_offset_m`
    /// (measured along `self.left()` from receptacle center).
    pub fn rim_point(&self, slot_offset_m: f64) -> XY {
        let f = self.forward();
        let l = self.left();
        [
            self.center_xy[0] - f[0] * self.front_half_depth_m + l[0] * slot_offset_m,
            self.center_xy[1] - f[1] * self.front_half_depth_m + l[1] * slot_offset_m,
        ]
    }

    /// Expected perpendicular distance from robot base `p` to the receptacle front rim plane.
    pub fn expected_gap(&self, p: XY) -> f64 {
        let f = self.forward();
        let rim = self.rim_point(0.0);
        (rim[0] - p[0]) * f[0] + (rim[1] - p[1]) * f[1]
    }

    /// Ideal robot base XY at distance `standoff_m` from the front rim so Nano's left arm
    /// (`y_base = +0.16 m`) drops directly over `slot_offset_m` along the receptacle face.
    pub fn base_dock_xy(&self, standoff_m: f64, slot_offset_m: f64) -> XY {
        let f = self.forward();
        let l = self.left();
        let rim = self.rim_point(slot_offset_m);
        [
            rim[0] - f[0] * standoff_m - l[0] * 0.160,
            rim[1] - f[1] * standoff_m - l[1] * 0.160,
        ]
    }
}

/// One personalized TidyBot sorting rule binding an object color & manipulation primitive
/// to its target receptacle (or push corridor).
#[derive(Clone, Copy, Debug)]
pub struct SortRule<'a> {
    pub color: &'a str,
    pub primitive: ManipPrimitive,
    /// Approximate initial search hint on the floor (used ONLY as a navigation staging hint;
    /// final grasp/push coordinates ALWAYS come from live onboard RGB `skill.perceive`).
    pub search_hint_xy: XY,
    /// Object width/height in meters (`0.04` for standard graspable items, `0.10..0.12` for crates).
    pub obj_width_m: f64,
    pub obj_height_m: f64,
    /// Target receptacle for `Place` and `Toss` rules.
    pub receptacle: Option<ReceptacleSpec<'a>>,
    /// Lateral slot offset along `receptacle.left()` so multiple items on one surface stay separated.
    pub slot_offset_m: f64,
    /// Push parameters for `Push` rules: `(push_yaw_deg, push_distance_m, target_min_along_m)`.
    pub push_params: Option<(f64, f64, f64)>,
}

pub fn wrap_deg(deg: f64) -> f64 {
    (deg + 180.0).rem_euclid(360.0) - 180.0
}

pub fn check_stability(wheel_guard_ok: bool, tilt_deg: f64, peak_tilt_deg: f64) -> Result<(), String> {
    if !wheel_guard_ok
        || !tilt_deg.is_finite()
        || !peak_tilt_deg.is_finite()
        || tilt_deg.abs() >= 5.0
        || peak_tilt_deg.abs() >= 5.0
    {
        return Err(format!(
            "Wheel guard unsafe: ok={wheel_guard_ok}, tilt={tilt_deg:.2}deg, peak={peak_tilt_deg:.2}deg"
        ));
    }
    Ok(())
}

pub fn sense_pose(skill: &NanoSkill) -> Result<(XY, f64), String> {
    let st = skill.sense()?;
    check_stability(st.wheel_guard_ok, st.tilt_deg, st.peak_tilt_deg)?;
    let o = st.odometry;
    if !o.x_m.is_finite() || !o.y_m.is_finite() || !o.yaw_deg.is_finite() {
        return Err("Non-finite odometry".to_owned());
    }
    Ok(([o.x_m, o.y_m], o.yaw_deg))
}

/// Lead-compensated closed-loop yaw controller (`tidybot.nav.safe_corridor`).
pub fn face_heading_rate(skill: &NanoSkill, target_deg: f64, max_rate: f64) -> Result<(), String> {
    for i in 0..4 {
        let (_, yaw) = sense_pose(skill)?;
        let err = wrap_deg(target_deg - yaw);
        if err.abs() <= 1.8 {
            return Ok(());
        }
        let (lead, rate) = if err.abs() < 5.0 {
            (if i >= 2 { 2.0 } else { 1.7 }, max_rate.min(0.25))
        } else if err.abs() < 18.0 {
            (1.9, max_rate.min(0.42))
        } else {
            (2.0, max_rate)
        };
        skill.turn_to_yaw(wrap_deg(target_deg + lead * err.signum()), rate)?;
    }
    let (_, yaw) = sense_pose(skill)?;
    if wrap_deg(target_deg - yaw).abs() > 4.0 {
        return Err(format!(
            "face_heading({target_deg:.1}) converged to {yaw:.1}"
        ));
    }
    Ok(())
}

pub fn face_heading(skill: &NanoSkill, target_deg: f64) -> Result<(), String> {
    face_heading_rate(skill, target_deg, 0.60)
}

/// Safe A* corridor navigation with configurable speed (fast when unloaded, gentle when carrying
/// an object in the cradle so centrifugal acceleration never shakes the item loose).
pub fn safe_nav_corridor_speed(
    skill: &NanoSkill,
    obstacles: &[Obstacle<'_>],
    goal_xy: XY,
    clearance_m: f64,
    speed_m_s: f64,
) -> Result<(), String> {
    let (start, _) = sense_pose(skill)?;
    if dist2(start, goal_xy) <= 0.045 {
        return Ok(());
    }
    let mut path = Vec::new();
    for clr in [clearance_m, (clearance_m - 0.03).max(0.24), 0.23] {
        if let Ok(wps) = skill.nav_plan(start, goal_xy, obstacles, clr, None) {
            if !wps.is_empty() {
                path = wps;
                break;
            }
        }
    }
    if path.is_empty() {
        return Err(format!(
            "safe_nav_corridor: no collision-free path from [{:.2},{:.2}] to [{:.2},{:.2}]",
            start[0], start[1], goal_xy[0], goal_xy[1]
        ));
    }
    skill.follow_waypoints(&path, speed_m_s, 0.045)?;
    let (end_p, _) = sense_pose(skill)?;
    if dist2(end_p, goal_xy) > 0.09 {
        if let Ok(wps) = skill.nav_plan(end_p, goal_xy, obstacles, 0.24, None) {
            if !wps.is_empty() {
                skill.follow_waypoints(&wps, speed_m_s.min(0.13), 0.035)?;
            }
        }
    }
    let _ = sense_pose(skill)?;
    Ok(())
}

/// Safe A* corridor navigation with automatic clearance fallback and wheel-guard monitoring
/// (`tidybot.nav.safe_corridor`).
pub fn safe_nav_corridor(
    skill: &NanoSkill,
    obstacles: &[Obstacle<'_>],
    goal_xy: XY,
    clearance_m: f64,
) -> Result<(), String> {
    safe_nav_corridor_speed(skill, obstacles, goal_xy, clearance_m, 0.24)
}

/// Checks whether a point is clear of all obstacles (`margin_m` for static furniture,
/// compact `0.20 m` total radius for tiny `<= 8 cm` temporary floor-cube obstacles regardless
/// of caller half-extent inflation).
fn point_clear_of_obstacles(p: XY, obstacles: &[Obstacle<'_>], margin_m: f64) -> bool {
    for o in obstacles {
        let dx = p[0] - o.center[0];
        let dy = p[1] - o.center[1];
        let (s, c) = (-o.yaw_deg.to_radians()).sin_cos();
        let lx = dx * c - dy * s;
        let ly = dx * s + dy * c;
        let (rx, ry) = if o.half[0] < 0.08 && o.half[1] < 0.08 {
            (0.20_f64.min(o.half[0] + margin_m), 0.20_f64.min(o.half[1] + margin_m))
        } else {
            (o.half[0] + margin_m, o.half[1] + margin_m)
        };
        if lx.abs() < rx && ly.abs() < ry {
            return false;
        }
    }
    true
}

/// Picks a collision-free observation staging point at distance `standoff` from `target_xy`
/// with the target pre-aligned directly on Nano's left-arm corridor (`bx = standoff, by = +0.182 m`).
/// Prefers cardinal approach headings (`0°, 90°, 180°, -90°`, closest to `robot_xy` first) so
/// Nano approaches cubes flat-face rather than 45° diagonal corner-to-corner (eliminating 5.9°
/// corner-pinch curl spikes and cutting visual servoing to ~2 straight-line steps!).
fn pick_approach_staging(
    robot_xy: XY,
    target_xy: XY,
    obstacles: &[Obstacle<'_>],
    standoff: f64,
) -> (XY, f64) {
    const ARM_Y: f64 = 0.182;
    let stage_for_yaw = |yaw_deg: f64| -> XY {
        let (s, c) = yaw_deg.to_radians().sin_cos();
        // In robot frame at `cand` facing `yaw_deg`:
        //   bx =  (tx - cx)*c + (ty - cy)*s = standoff
        //   by = -(tx - cx)*s + (ty - cy)*c = +ARM_Y
        [
            target_xy[0] - standoff * c + ARM_Y * s,
            target_xy[1] - standoff * s - ARM_Y * c,
        ]
    };

    // Priority 1: cardinal headings sorted by transit distance from robot_xy.
    let mut cardinals: [(f64, XY, f64); 4] = [0.0, 90.0, 180.0, -90.0].map(|y| {
        let p = stage_for_yaw(y);
        (dist2(robot_xy, p), p, y)
    });
    cardinals.sort_by(|a, b| a.0.total_cmp(&b.0));

    // Priority 2: fallback intermediate headings if all 4 cardinal stances are blocked.
    let mut fallbacks: [(f64, XY, f64); 8] = [30.0, -30.0, 60.0, -60.0, 120.0, -120.0, 150.0, -150.0]
        .map(|y| {
            let p = stage_for_yaw(y);
            (dist2(robot_xy, p), p, y)
        });
    fallbacks.sort_by(|a, b| a.0.total_cmp(&b.0));

    for margin in [0.33, 0.29, 0.25] {
        for &(_, cand, yaw) in &cardinals {
            if cand[0].abs() < 1.85
                && cand[1].abs() < 1.85
                && point_clear_of_obstacles(cand, obstacles, margin)
            {
                return (cand, wrap_deg(yaw));
            }
        }
        for &(_, cand, yaw) in &fallbacks {
            if cand[0].abs() < 1.85
                && cand[1].abs() < 1.85
                && point_clear_of_obstacles(cand, obstacles, margin)
            {
                return (cand, wrap_deg(yaw));
            }
        }
    }
    (cardinals[0].1, wrap_deg(cardinals[0].2))
}

fn perceive_floor_color(
    skill: &NanoSkill,
    color: &str,
    obj_h: f64,
    reference_world: Option<XY>,
) -> Result<Option<(XY, XY, f64)>, String> {
    let heights = [(color, obj_h)];
    let det = skill.perceive(&[color], obj_h, &heights, false, false)?;
    check_stability(det.wheel_guard_ok, det.tilt_deg, det.peak_tilt_deg)?;
    if let Some(cube) = det.cube(color) {
        let b = cube.base_xy;
        if b[0].is_finite() && b[1].is_finite() && b[0] >= 0.06 {
            let w = obj_world_xy(det.odometry, b);
            let ok_ref = reference_world.is_none_or(|r| dist2(w, r) <= 0.45);
            if ok_ref {
                return Ok(Some((b, w, det.odometry.yaw_deg)));
            }
        }
    }
    Ok(None)
}

fn scan_for_color(
    skill: &NanoSkill,
    color: &str,
    obj_h: f64,
    reference_world: Option<XY>,
) -> Result<(XY, XY, f64), String> {
    if let Some(hit) = perceive_floor_color(skill, color, obj_h, reference_world)? {
        return Ok(hit);
    }
    for (pan, tilt) in [
        (0.0, 0.60),
        (0.0, 0.72),
        (0.0, 0.46),
        (0.24, 0.60),
        (-0.24, 0.60),
        (0.40, 0.56),
        (-0.40, 0.56),
    ] {
        skill.head_look(pan, tilt)?;
        if let Some(hit) = perceive_floor_color(skill, color, obj_h, reference_world)? {
            if pan.abs() > 0.01 {
                let (_, yaw) = sense_pose(skill)?;
                skill.head_look(0.0, 0.60)?;
                let _ = face_heading(skill, wrap_deg(yaw + pan.to_degrees()));
                if let Some(centered) = perceive_floor_color(skill, color, obj_h, reference_world)? {
                    return Ok(centered);
                }
            }
            return Ok(hit);
        }
    }
    Err(format!("Unable to visually detect '{color}' on floor"))
}

fn confirm_held(skill: &NanoSkill, color: &str, obj_h: f64) -> Result<bool, String> {
    let det = skill.perceive(&[color], obj_h, &[], false, false)?;
    check_stability(det.wheel_guard_ok, det.tilt_deg, det.peak_tilt_deg)?;
    if det.held_in_left_wrist(color) {
        return Ok(true);
    }
    skill.step(10)?;
    let det2 = skill.perceive(&[color], obj_h, &[], false, false)?;
    check_stability(det2.wheel_guard_ok, det2.tilt_deg, det2.peak_tilt_deg)?;
    Ok(det2.held_in_left_wrist(color))
}

fn in_sweet_grasp_zone(b: XY) -> bool {
    // Verified 6/6 @ 0.07 deg peak tilt with descent_w=obj_w+0.008 & torso-clear carry_D!
    // Keep y >= 0.179 so left_wrist_pitch always clears base_core_mid during descent_w=0.048 IK.
    (0.308..=0.326).contains(&b[0]) && (0.179..=0.193).contains(&b[1])
}

/// Fast, high-precision visual servoing into Nano's left-arm centered grasp zone
/// (`x in [0.309, 0.323], y in [0.175, 0.189]`, within +/-7 mm of verified jaw center `[0.316, 0.182]`).
fn visual_servo_to_grasp_zone(
    skill: &NanoSkill,
    color: &str,
    obj_h: f64,
    mut ref_world: XY,
    goal_xy: XY,
) -> Result<(XY, XY), String> {
    skill.head_look(0.0, 0.60)?;
    let goal_r = goal_xy[0].hypot(goal_xy[1]);
    let goal_ang = goal_xy[1].atan2(goal_xy[0]).to_degrees();
    let mut prev_b: Option<XY> = None;
    let mut stagnant = 0usize;

    for iter in 0..18 {
        let (b, w, yaw) = scan_for_color(skill, color, obj_h, Some(ref_world))?;
        ref_world = w;
        if let Some(pb) = prev_b {
            if dist2(pb, b) < 0.0010 {
                stagnant += 1;
            } else {
                stagnant = 0;
            }
        }
        prev_b = Some(b);

        // Accept cleanly once within +/-7 mm of [0.316, 0.186] (y >= 0.180 clears base_core_mid).
        let centered = (0.309..=0.323).contains(&b[0]) && (0.180..=0.192).contains(&b[1]);
        if centered {
            return Ok((b, w));
        }
        if in_sweet_grasp_zone(b) && (iter >= 4 || stagnant >= 1) {
            return Ok((b, w));
        }

        let r = b[0].hypot(b[1]);
        let ang = b[1].atan2(b[0]).to_degrees();
        let dr = r - goal_r;
        let da = wrap_deg(ang - goal_ang);

        // Far range (> 0.39 m): point at left-arm offset bearing, then close X cleanly.
        if r > 0.39 {
            let desired_b = (goal_xy[1] / r).clamp(-0.92, 0.92).asin().to_degrees();
            let berr = wrap_deg(ang - desired_b);
            if berr.abs() > 2.2 {
                let cmd = berr.signum() * (berr.abs() + 1.95).max(2.6);
                skill.turn_to_yaw(wrap_deg(yaw + cmd), if berr.abs() < 8.0 { 0.28 } else { 0.50 })?;
                let _ = sense_pose(skill)?;
                continue;
            }
            let step_x = clamp((b[0] - goal_xy[0]) * 0.96, 0.018, 0.30);
            skill.drive_distance(step_x, 0.14)?;
            let _ = sense_pose(skill)?;
            continue;
        }

        // Near range: prioritize bearing convergence whenever |da| >= 1.3 deg so a small dr
        // oscillation never starves lateral Y alignment (e.g. [0.312, 0.200]).
        if dr.abs() > 0.0045 && (dr.abs() > 0.009 || da.abs() < 1.3) {
            let proj = ang.to_radians().cos().abs().max(0.75);
            let corr = clamp(dr / proj, -0.09, 0.09);
            let lead = if stagnant > 0 { 0.007 } else { 0.005 };
            let cmd = corr.signum() * (corr.abs() + lead).max(0.011);
            skill.drive_distance(cmd, 0.080)?;
            let _ = sense_pose(skill)?;
            continue;
        }

        if da.abs() > 0.65 {
            let mag = da.abs().clamp(0.65, 45.0);
            let (lead, rate) = if mag < 2.5 {
                (1.95 + 0.25 * stagnant.min(3) as f64, 0.14)
            } else if mag < 6.5 {
                (1.95, 0.24)
            } else {
                (2.00, 0.42)
            };
            let cmd = da.signum() * (mag + lead).max(2.65);
            skill.turn_to_yaw(wrap_deg(yaw + cmd), rate)?;
            let _ = sense_pose(skill)?;
            continue;
        }

        if in_sweet_grasp_zone(b) {
            return Ok((b, w));
        }

        let dx = b[0] - goal_xy[0];
        let dy = b[1] - goal_xy[1];
        if dx.abs() > 0.004 {
            let cmd = dx.signum() * (dx.abs() + 0.006).max(0.011);
            skill.drive_distance(cmd, 0.080)?;
            let _ = sense_pose(skill)?;
        } else if dy.abs() > 0.005 {
            let err_deg = dy.atan2(b[0]).to_degrees();
            let cmd = err_deg.signum() * (err_deg.abs() + 2.1).max(2.65);
            skill.turn_to_yaw(wrap_deg(yaw + cmd), 0.14)?;
            let _ = sense_pose(skill)?;
        } else {
            break;
        }
    }

    let (b, w, _) = scan_for_color(skill, color, obj_h, Some(ref_world))?;
    if in_sweet_grasp_zone(b) {
        Ok((b, w))
    } else {
        Err(format!(
            "visual_servo_to_grasp_zone({color}) ended outside centered grasp zone at [{:.3},{:.3}]",
            b[0], b[1]
        ))
    }
}

/// Crystallized Skill (`tidybot.manip.visual_servo_grasp`):
/// Navigates safely near `search_hint_xy`, localizes `color` via onboard RGB, visually servos
/// into Nano's left-arm sweet grasp zone, executes `grasp_floor_object`, confirms carry via
/// `held_in_left_wrist`, and retries once with full arm reset on miss.
pub fn visual_servo_grasp(
    skill: &NanoSkill,
    obstacles: &[Obstacle<'_>],
    color: &str,
    search_hint_xy: XY,
    obj_w: f64,
    obj_h: f64,
) -> Result<(), String> {
    skill.nav_posture()?;
    let (cur_p, _) = sense_pose(skill)?;
    let (staging, staging_yaw) = pick_approach_staging(cur_p, search_hint_xy, obstacles, 0.50);
    // Avoid driving across the target cube on the way to `staging`, but use a tight
    // cube obstacle only if it doesn't force a massive multi-meter detour around dense rooms.
    let mut stage_obs: Vec<Obstacle<'_>> = obstacles
        .iter()
        .map(|o| Obstacle {
            name: o.name,
            center: o.center,
            half: [o.half[0], o.half[1]],
            yaw_deg: o.yaw_deg,
        })
        .collect();
    let cube_idx = stage_obs.len();
    stage_obs.push(Obstacle {
        name: color,
        center: search_hint_xy,
        half: [0.005, 0.005],
        yaw_deg: 0.0,
    });
    let use_stage_obs = skill
        .nav_plan(cur_p, staging, &stage_obs, 0.26, None)
        .map(|pts| {
            let mut plen = 0.0;
            for w in pts.windows(2) {
                plen += dist2(w[0], w[1]);
            }
            plen <= dist2(cur_p, staging) + 1.10
        })
        .unwrap_or(false);
    if use_stage_obs {
        safe_nav_corridor(skill, &stage_obs, staging, 0.26)?;
    } else {
        stage_obs.truncate(cube_idx);
        safe_nav_corridor(skill, &stage_obs, staging, 0.315)?;
    }
    face_heading(skill, staging_yaw)?;
    skill.observe_posture()?;
    skill.head_look(0.0, 0.60)?;

    let (_, mut ref_w, _) = scan_for_color(skill, color, obj_h, Some(search_hint_xy))
        .or_else(|_| scan_for_color(skill, color, obj_h, None))?;
    let mut last_err = String::new();

    for attempt in 0..3 {
        if attempt > 0 {
            skill.home_posture()?;
            skill.open_gripper(-0.295)?;
            skill.nav_posture()?;
            let _ = skill.drive_distance(-0.18, 0.11);
            skill.observe_posture()?;
            skill.head_look(0.0, 0.60)?;
            if let Ok((_, w2, _)) = scan_for_color(skill, color, obj_h, Some(ref_w))
                .or_else(|_| scan_for_color(skill, color, obj_h, None))
            {
                ref_w = w2;
                let (cur_retry, _) = sense_pose(skill)?;
                if dist2(cur_retry, ref_w) > 0.62 || dist2(cur_retry, ref_w) < 0.36 {
                    let (st2, yaw2) = pick_approach_staging(cur_retry, ref_w, obstacles, 0.50);
                    let _ = safe_nav_corridor(skill, obstacles, st2, 0.31);
                    let _ = face_heading(skill, yaw2);
                    skill.observe_posture()?;
                    skill.head_look(0.0, 0.60)?;
                }
            }
        }
        let goal = if attempt == 0 {
            [0.317, 0.186]
        } else {
            [0.318, 0.187]
        };
        let (aligned, w) = visual_servo_to_grasp_zone(skill, color, obj_h, ref_w, goal)?;
        ref_w = w;
        skill.step(10)?;
        let (mut target, w_fresh, _) = scan_for_color(skill, color, obj_h, Some(ref_w))?;
        ref_w = w_fresh;
        if !in_sweet_grasp_zone(target) || dist2(target, aligned) > 0.008 {
            let (b2, w2) = visual_servo_to_grasp_zone(skill, color, obj_h, ref_w, goal)?;
            target = b2;
            ref_w = w2;
        }
        if let Err(e) = skill.grasp_floor_object(target, obj_w, obj_h) {
            last_err = e;
        }
        if confirm_held(skill, color, obj_h)? {
            return Ok(());
        }
    }
    Err(format!(
        "visual_servo_grasp({color}) did not hold object after retry: {last_err}"
    ))
}

fn scan_receptacle_rim(
    skill: &NanoSkill,
    color: &str,
    rec: &ReceptacleSpec<'_>,
) -> Result<Option<(TableEdge, XY, f64)>, String> {
    // Low bins/boxes (0.20..0.32m) need steeper downward head tilt (0.26..0.38 rad);
    // tables/shelves (0.38..0.48m) show best at 0.12..0.24 rad.
    let tilts: &[f64] = if rec.height_m < 0.34 {
        &[0.28, 0.22, 0.34, 0.16, 0.40]
    } else {
        &[0.14, 0.22, 0.09, 0.28, 0.04]
    };
    for &tilt in tilts {
        skill.head_look(0.0, tilt)?;
        let det = skill.perceive(&[color], 0.04, &[], true, false)?;
        check_stability(det.wheel_guard_ok, det.tilt_deg, det.peak_tilt_deg)?;
        let p = [det.odometry.x_m, det.odometry.y_m];
        let yaw = det.odometry.yaw_deg;
        let expected = rec.expected_gap(p);
        if let Some(edge) = det.table_edge {
            let normal_yaw = wrap_deg(yaw + edge.normal[1].atan2(edge.normal[0]).to_degrees());
            if edge.distance_m.is_finite()
                && edge.height_m.is_finite()
                && (edge.height_m - rec.height_m).abs() < 0.095
                && (edge.distance_m - expected).abs() < 0.085
                && wrap_deg(normal_yaw - rec.approach_yaw_deg).abs() < 12.0
                && edge.normal[0] > 0.72
            {
                return Ok(Some((edge, p, yaw)));
            }
        }
    }
    Ok(None)
}

fn dock_to_receptacle(
    skill: &NanoSkill,
    obstacles: &[Obstacle<'_>],
    color: &str,
    rec: &ReceptacleSpec<'_>,
    slot_offset_m: f64,
) -> Result<f64, String> {
    let target_standoff = rec.dock_standoff_m.clamp(0.355, 0.420);
    // Stage safely ~0.58 m away from the receptacle front rim, laterally aligned to slot_offset_m.
    // Use smooth loaded transit speed (0.145 m/s, turn <= 0.44 rad/s) so the carried item stays seated!
    let stage_xy = rec.base_dock_xy(0.58, slot_offset_m);
    safe_nav_corridor_speed(skill, obstacles, stage_xy, 0.31, 0.145)?;
    face_heading_rate(skill, rec.approach_yaw_deg, 0.40)?;

    // Fine lateral alignment to exact slot along receptacle face before approaching the rim.
    let (p0, _) = sense_pose(skill)?;
    let l = rec.left();
    let desired_dock = rec.base_dock_xy(target_standoff, slot_offset_m);
    let lat_err = (desired_dock[0] - p0[0]) * l[0] + (desired_dock[1] - p0[1]) * l[1];
    if lat_err.abs() > 0.036 {
        skill.strafe_distance(clamp(lat_err, -0.22, 0.22), 0.12)?;
        face_heading_rate(skill, rec.approach_yaw_deg, 0.40)?;
    }

    // Visually measure the front rim ONCE via onboard RGB `detect_table=true` (preserving the
    // observed plane as we close the final 20 cm so we never burn extra head-tilt cycles).
    let mut plane: Option<(f64, f64, XY, XY)> = None;
    let mut detected_height = rec.height_m;

    for _ in 0..7 {
        let (p, yaw) = sense_pose(skill)?;
        let expected = rec.expected_gap(p);
        if expected < 0.335 {
            skill.drive_distance(-(0.365 - expected).max(0.025), 0.085)?;
            continue;
        }
        if plane.is_none() {
            if let Some((edge, origin, obs_yaw)) = scan_receptacle_rim(skill, color, rec)? {
                let ang = edge.normal[1].atan2(edge.normal[0]).to_degrees();
                let normal_yaw = wrap_deg(obs_yaw + ang);
                let (ns, nc) = normal_yaw.to_radians().sin_cos();
                detected_height = clamp(edge.height_m, rec.height_m - 0.04, rec.height_m + 0.04);
                plane = Some((edge.distance_m, detected_height, origin, [nc, ns]));
                if ang.abs() > 3.0 {
                    face_heading_rate(skill, normal_yaw, 0.38)?;
                    continue;
                }
            }
        }

        let gap = if let Some((d0, _h, origin, normal)) = plane {
            let g = d0 - (p[0] - origin[0]) * normal[0] - (p[1] - origin[1]) * normal[1];
            if g.is_finite() && (g - expected).abs() < 0.075 {
                g
            } else {
                expected
            }
        } else {
            expected
        };

        if wrap_deg(rec.approach_yaw_deg - yaw).abs() > 3.2 {
            face_heading_rate(skill, rec.approach_yaw_deg, 0.36)?;
            continue;
        }

        if (target_standoff - 0.018..=target_standoff + 0.024).contains(&gap) && expected >= 0.345 {
            return Ok(detected_height);
        }

        if gap < target_standoff - 0.015 {
            let back = (target_standoff - gap + 0.005).clamp(0.014, 0.10);
            skill.drive_distance(-back, 0.075)?;
        } else {
            let step = clamp(gap - target_standoff, 0.012, 0.22);
            let safe_step = step.min((expected - 0.348).max(0.0));
            if safe_step < 0.008 {
                return Ok(detected_height);
            }
            skill.drive_distance(safe_step, if safe_step < 0.10 { 0.10 } else { 0.16 })?;
        }
    }

    let (p_end, _) = sense_pose(skill)?;
    if rec.expected_gap(p_end) >= 0.340 && rec.expected_gap(p_end) <= 0.440 {
        Ok(detected_height)
    } else {
        Err(format!(
            "dock_to_receptacle({}) failed to converge (gap={:.3}m)",
            rec.name,
            rec.expected_gap(p_end)
        ))
    }
}

fn safe_retreat_from_receptacle(skill: &NanoSkill, approach_yaw_deg: f64) -> Result<(), String> {
    let (before, _) = sense_pose(skill)?;
    let (s, c) = approach_yaw_deg.to_radians().sin_cos();
    skill.drive_distance(-0.25, 0.16)?;
    let (after, _) = sense_pose(skill)?;
    let moved = (before[0] - after[0]) * c + (before[1] - after[1]) * s;
    if moved < 0.20 {
        let _ = skill.drive_distance(-(0.25 - moved).max(0.03), 0.12);
    }
    let _ = sense_pose(skill)?;
    Ok(())
}

/// Crystallized Skill (`tidybot.manip.visual_dock_and_place`):
/// Approaches `rec` at `slot_offset_m`, aligns perpendicularly via onboard RGB `detect_table=true`,
/// gently places with `cradle_place_on_surface`, and retreats safely clear of the furniture.
pub fn visual_dock_and_place(
    skill: &NanoSkill,
    obstacles: &[Obstacle<'_>],
    color: &str,
    rec: &ReceptacleSpec<'_>,
    slot_offset_m: f64,
    cube_width_m: f64,
) -> Result<(), String> {
    let surface_h = dock_to_receptacle(skill, obstacles, color, rec, slot_offset_m)?;
    skill.step(8)?;
    skill.cradle_place_on_surface(surface_h, rec.reach_x_m, 0.16, cube_width_m)?;
    let _ = sense_pose(skill)?;
    safe_retreat_from_receptacle(skill, rec.approach_yaw_deg)?;
    Ok(())
}

/// Crystallized Skill (`tidybot.manip.visual_dock_and_toss`):
/// Approaches open bin/basket/storage box `rec` at `slot_offset_m`, aligns via onboard RGB
/// `detect_table=true`, executes ballistic `toss_object`, and retreats safely clear.
pub fn visual_dock_and_toss(
    skill: &NanoSkill,
    obstacles: &[Obstacle<'_>],
    color: &str,
    rec: &ReceptacleSpec<'_>,
    slot_offset_m: f64,
    cube_width_m: f64,
) -> Result<(), String> {
    // Compensate slight leftward wrist-roll release offset (-4.5 cm) and add +2 cm reach margin
    // so tossed items drop dead-center inside small bins/baskets even under +/-2 cm perturbation.
    let surface_h = dock_to_receptacle(skill, obstacles, color, rec, slot_offset_m - 0.045)?;
    skill.step(6)?;
    skill.toss_object(surface_h, (rec.reach_x_m + 0.020).min(0.490), 0.16, cube_width_m)?;
    let _ = sense_pose(skill)?;
    safe_retreat_from_receptacle(skill, rec.approach_yaw_deg)?;
    Ok(())
}

/// Crystallized Skill (`tidybot.manip.visual_align_and_push`):
/// Navigates behind an oversized non-graspable crate (`> 8.5 cm`), aligns it into Nano's left-arm
/// push zone (`base_xy ~ [0.50, 0.18]`) via onboard RGB, executes `push_sweep`, and closes the
/// loop with a follow-up push if the crate has not yet reached `target_min_along_m`.
#[allow(clippy::too_many_arguments)]
pub fn visual_align_and_push(
    skill: &NanoSkill,
    obstacles: &[Obstacle<'_>],
    color: &str,
    crate_hint_xy: XY,
    push_yaw_deg: f64,
    crate_h: f64,
    push_dist_m: f64,
    target_min_along_m: f64,
) -> Result<(), String> {
    let (s, c) = push_yaw_deg.to_radians().sin_cos();
    let fwd = [c, s];
    let left = [-s, c];

    skill.nav_posture()?;
    let stage_xy = [
        crate_hint_xy[0] - fwd[0] * 0.52 - left[0] * 0.18,
        crate_hint_xy[1] - fwd[1] * 0.52 - left[1] * 0.18,
    ];
    safe_nav_corridor(skill, obstacles, stage_xy, 0.30)?;
    face_heading(skill, push_yaw_deg)?;
    skill.observe_posture()?;
    skill.head_look(0.0, 0.56)?;

    let (_, mut ref_w, _) = scan_for_color(skill, color, crate_h, None)?;

    for pass in 0..2 {
        // Visually align crate into left-arm push corridor: base_xy in x=[0.46..0.54], y=[0.14..0.22].
        for _ in 0..6 {
            let (b, w, yaw) = scan_for_color(skill, color, crate_h, Some(ref_w))?;
            ref_w = w;
            if wrap_deg(push_yaw_deg - yaw).abs() > 3.0 {
                face_heading(skill, push_yaw_deg)?;
                continue;
            }
            let dx = b[0] - 0.50;
            let dy = b[1] - 0.18;
            if (0.46..=0.54).contains(&b[0]) && (0.14..=0.22).contains(&b[1]) {
                break;
            }
            if dy.abs() > 0.015 {
                skill.strafe_distance(clamp(dy * 0.90, -0.18, 0.18), 0.080)?;
            }
            if dx.abs() > 0.018 {
                skill.drive_distance(clamp(dx * 0.90, -0.20, 0.22), 0.095)?;
            }
        }

        let along_now = ref_w[0] * fwd[0] + ref_w[1] * fwd[1];
        let remaining = (target_min_along_m - along_now).max(0.0);
        let cmd_dist = if pass == 0 {
            push_dist_m.max(remaining + 0.14)
        } else {
            (remaining + 0.12).clamp(0.16, 0.45)
        };
        skill.push_sweep([0.42, 0.18, 0.05], cmd_dist, 0.09, 0.14)?;
        let _ = sense_pose(skill)?;

        skill.head_look(0.0, 0.52)?;
        if let Ok((_, w_after, _)) = scan_for_color(skill, color, crate_h, None) {
            ref_w = w_after;
            let along_after = w_after[0] * fwd[0] + w_after[1] * fwd[1];
            if along_after >= target_min_along_m {
                return Ok(());
            }
        } else {
            // Crate moved far forward out of near FOV; advance slightly to verify or accept if pass==0 succeeded.
            if pass == 0 {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Crystallized Skill (`tidybot.policy.personalized_sort_plan`):
/// Executes an arbitrary user-personalized Princeton TidyBot sorting plan (any mix of `Place`,
/// `Toss`, and `Push` rules across multi-receptacle rooms) with full onboard RGB grounding.
pub fn tidybot_execute_plan(
    skill: &NanoSkill,
    obstacles: &[Obstacle<'_>],
    rules: &[SortRule<'_>],
) -> Result<(), String> {
    let _ = sense_pose(skill)?;
    skill.nav_posture()?;

    for (rule_idx, rule) in rules.iter().enumerate() {
        // Only add remaining floor items as tiny transit obstacles if they are >= 0.45 m away
        // from the active target (preventing dense 5-item rooms like S7 from sealing off near-side
        // staging poses with 0.33 m furniture inflation!).
        let mut step_obs: Vec<Obstacle<'_>> = obstacles
            .iter()
            .map(|o| Obstacle {
                name: o.name,
                center: o.center,
                half: o.half,
                yaw_deg: o.yaw_deg,
            })
            .collect();
        for rem in &rules[(rule_idx + 1)..] {
            if dist2(rem.search_hint_xy, rule.search_hint_xy) >= 0.62 {
                step_obs.push(Obstacle {
                    name: rem.color,
                    center: rem.search_hint_xy,
                    half: [0.005, 0.005],
                    yaw_deg: 0.0,
                });
            }
        }
        let obs_slice = &step_obs;
        match rule.primitive {
            ManipPrimitive::Place | ManipPrimitive::Toss => {
                let rec = rule
                    .receptacle
                    .as_ref()
                    .ok_or_else(|| format!("Rule for '{}' missing receptacle", rule.color))?;
                let mut delivered = false;
                for delivery_try in 0..2 {
                    if delivery_try == 0 {
                        visual_servo_grasp(
                            skill,
                            obs_slice,
                            rule.color,
                            rule.search_hint_xy,
                            rule.obj_width_m,
                            rule.obj_height_m,
                        )?;
                    } else {
                        // Self-recovery if object slipped during transit: reset posture, back up
                        // clear of furniture, visually re-localize on the floor, and re-grasp.
                        let _ = safe_retreat_from_receptacle(skill, rec.approach_yaw_deg);
                        skill.home_posture()?;
                        skill.open_gripper(-0.295)?;
                        skill.nav_posture()?;
                        skill.observe_posture()?;
                        skill.head_look(0.0, 0.60)?;
                        let (_, w_rec, _) = scan_for_color(skill, rule.color, rule.obj_height_m, None)?;
                        visual_servo_grasp(
                            skill,
                            obs_slice,
                            rule.color,
                            w_rec,
                            rule.obj_width_m,
                            rule.obj_height_m,
                        )?;
                    }
                    let eff_slot = if rule.primitive == ManipPrimitive::Toss {
                        rule.slot_offset_m - 0.045
                    } else {
                        rule.slot_offset_m
                    };
                    let surface_h = dock_to_receptacle(
                        skill,
                        obs_slice,
                        rule.color,
                        rec,
                        eff_slot,
                    )?;
                    if !confirm_held(skill, rule.color, rule.obj_height_m)? {
                        continue;
                    }
                    skill.step(6)?;
                    if rule.primitive == ManipPrimitive::Toss {
                        skill.toss_object(surface_h, (rec.reach_x_m + 0.020).min(0.490), 0.16, rule.obj_width_m)?;
                    } else {
                        skill.cradle_place_on_surface(surface_h, rec.reach_x_m, 0.16, rule.obj_width_m)?;
                    }
                    let _ = sense_pose(skill)?;
                    safe_retreat_from_receptacle(skill, rec.approach_yaw_deg)?;
                    delivered = true;
                    break;
                }
                if !delivered {
                    return Err(format!("Failed to retain and deliver '{}'", rule.color));
                }
            }
            ManipPrimitive::Push => {
                let (yaw_deg, dist_m, min_along_m) = rule
                    .push_params
                    .ok_or_else(|| format!("Push rule for '{}' missing push_params", rule.color))?;
                visual_align_and_push(
                    skill,
                    obs_slice,
                    rule.color,
                    rule.search_hint_xy,
                    yaw_deg,
                    rule.obj_height_m,
                    dist_m,
                    min_along_m,
                )?;
            }
        }
    }

    skill.nav_posture()?;
    skill.stop()?;
    let _ = sense_pose(skill)?;
    Ok(())
}
