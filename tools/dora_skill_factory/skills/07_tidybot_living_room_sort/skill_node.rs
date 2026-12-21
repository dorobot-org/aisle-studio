use crate::sdk::{NanoSkill, Obstacle, Perception, TableEdge};

const OBSTACLES: &[Obstacle<'static>] = &[
    Obstacle { name: "Coffee Table", center: [0.150, 1.180], half: [0.430, 0.260], yaw_deg: 0.0 },
    Obstacle { name: "Kitchen Sideboard", center: [1.480, -0.050], half: [0.250, 0.430], yaw_deg: 0.0 },
    Obstacle { name: "Living Sofa", center: [-1.450, 0.200], half: [0.260, 0.650], yaw_deg: 0.0 },
    Obstacle { name: "Center Ottoman", center: [1.120, 0.860], half: [0.160, 0.160], yaw_deg: 0.0 },
    Obstacle { name: "TV Console", center: [-0.950, -1.250], half: [0.460, 0.180], yaw_deg: 0.0 },
    Obstacle { name: "Laundry Zone Backstop", center: [1.680, -0.860], half: [0.060, 0.360], yaw_deg: 0.0 },
];

type XY = [f64; 2];

fn wrap(deg: f64) -> f64 {
    (deg + 180.0).rem_euclid(360.0) - 180.0
}

fn distance(a: XY, b: XY) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn world(det: &Perception, b: XY) -> XY {
    let o = &det.odometry;
    let (s, c) = o.yaw_rad.sin_cos();
    [
        o.x_m + c * b[0] - s * b[1],
        o.y_m + s * b[0] + c * b[1],
    ]
}

fn check(det: &Perception) -> Result<(), String> {
    if !det.wheel_guard_ok
        || !det.tilt_deg.is_finite()
        || !det.peak_tilt_deg.is_finite()
        || det.tilt_deg.abs() >= 5.0
        || det.peak_tilt_deg.abs() >= 5.0
    {
        return Err(format!(
            "Wheel support lost, tilt {:.3}, peak {:.3}",
            det.tilt_deg, det.peak_tilt_deg
        ));
    }
    Ok(())
}

fn pose(skill: &NanoSkill) -> Result<(XY, f64), String> {
    let state = skill.sense()?;

    if !state.wheel_guard_ok
        || !state.tilt_deg.is_finite()
        || !state.peak_tilt_deg.is_finite()
        || state.tilt_deg.abs() >= 5.0
        || state.peak_tilt_deg.abs() >= 5.0
    {
        return Err(format!(
            "Unsafe wheel support, tilt {:.3}, peak {:.3}",
            state.tilt_deg, state.peak_tilt_deg
        ));
    }

    let o = state.odometry;
    if !o.x_m.is_finite() || !o.y_m.is_finite() || !o.yaw_deg.is_finite() {
        return Err("Invalid odometry".into());
    }

    Ok(([o.x_m, o.y_m], o.yaw_deg))
}

fn settle(skill: &NanoSkill, steps: usize) -> Result<(), String> {
    skill.step(steps)?;
    pose(skill)?;
    Ok(())
}

fn drive(skill: &NanoSkill, amount: f64, speed: f64) -> Result<(), String> {
    if !amount.is_finite() {
        return Err("Invalid drive distance".into());
    }

    if amount.abs() >= 0.004 {
        skill.drive_distance(amount, speed)?;
        pose(skill)?;
    }

    Ok(())
}

fn face(skill: &NanoSkill, target: f64) -> Result<(), String> {
    for i in 0..5 {
        let (_, yaw) = pose(skill)?;
        let error = wrap(target - yaw);

        if error.abs() <= 1.15 {
            return Ok(());
        }

        let (lead, rate) = if error.abs() < 4.0 {
            (if i >= 2 { 2.15 } else { 1.75 }, 0.16)
        } else if error.abs() < 12.0 {
            (1.90, 0.26)
        } else {
            (1.95, 0.40)
        };

        skill.turn_to_yaw(wrap(target + lead * error.signum()), rate)?;
    }

    let (_, yaw) = pose(skill)?;

    if wrap(target - yaw).abs() > 3.0 {
        return Err(format!("Unable to reach heading {:.2}", target));
    }

    Ok(())
}

fn planned_line(
    skill: &NanoSkill,
    start: XY,
    goal: XY,
) -> Result<Vec<XY>, String> {
    let path = skill.nav_plan(start, goal, OBSTACLES, 0.315, None)?;

    if path.is_empty() && distance(start, goal) > 0.025 {
        return Err("No collision-free route".into());
    }

    Ok(path)
}

fn corridor(
    skill: &NanoSkill,
    goal: XY,
    heading: f64,
    tolerance: f64,
) -> Result<(), String> {
    let (start, _) = pose(skill)?;

    if distance(start, goal) <= tolerance {
        return Ok(());
    }

    let path = planned_line(skill, start, goal)?;
    let (s, c) = heading.to_radians().sin_cos();

    let indirect = path.iter().any(|p| {
        let dx = p[0] - start[0];
        let dy = p[1] - start[1];
        (-s * dx + c * dy).abs() > 0.065
    });

    if indirect {
        skill.follow_waypoints(&path, 0.105, 0.018)?;
        pose(skill)?;
        return Ok(());
    }

    face(skill, heading)?;

    for _ in 0..7 {
        let (p, yaw) = pose(skill)?;
        let remaining = (goal[0] - p[0]) * c + (goal[1] - p[1]) * s;

        if remaining.abs() <= tolerance {
            return Ok(());
        }

        if wrap(heading - yaw).abs() > 2.2 {
            face(skill, heading)?;
        }

        let amount = remaining.clamp(-0.350, 0.350);
        let speed = if amount.abs() < 0.085 { 0.080 } else { 0.110 };

        drive(skill, amount, speed)?;
    }

    let (p, _) = pose(skill)?;
    let residual = (goal[0] - p[0]) * c + (goal[1] - p[1]) * s;

    if residual.abs() > tolerance + 0.012 {
        return Err("Navigation corridor did not converge".into());
    }

    Ok(())
}

fn move_x(skill: &NanoSkill, x: f64) -> Result<(), String> {
    let (p, _) = pose(skill)?;

    if (x - p[0]).abs() <= 0.012 {
        return Ok(());
    }

    let heading = if x > p[0] { 0.0 } else { 180.0 };
    corridor(skill, [x, p[1]], heading, 0.012)
}

fn move_y(skill: &NanoSkill, y: f64) -> Result<(), String> {
    let (p, _) = pose(skill)?;

    if (y - p[1]).abs() <= 0.012 {
        return Ok(());
    }

    let heading = if y > p[1] { 90.0 } else { -90.0 };
    corridor(skill, [p[0], y], heading, 0.012)
}

fn floor_view(skill: &NanoSkill, color: &str) -> Result<Perception, String> {
    let det = match color {
        "yellow" => {
            skill.perceive(&["yellow"], 0.04, &[("yellow", 0.10)], false, false)?
        }
        "blue" => {
            skill.perceive(&["blue", "purple"], 0.04, &[], false, false)?
        }
        _ => skill.perceive(&[color], 0.04, &[], false, false)?,
    };

    check(&det)?;
    Ok(det)
}

fn detection(
    det: &Perception,
    color: &str,
    reference: Option<XY>,
) -> Option<(XY, XY, f64)> {
    let cube = det.cube(color)?;
    let b = cube.base_xy;

    if !b[0].is_finite() || !b[1].is_finite() || b[0] < 0.065 {
        return None;
    }

    let w = world(det, b);

    if !w[0].is_finite() || !w[1].is_finite() {
        return None;
    }

    if let Some(r) = reference {
        if distance(w, r) > 0.285 {
            return None;
        }
    }

    if color == "blue" {
        if w[1] < -0.080 {
            return None;
        }

        if let Some(pet) = det.cube("purple") {
            if distance(b, pet.base_xy) < 0.140 {
                return None;
            }
        }
    }

    Some((b, w, det.odometry.yaw_deg))
}

fn floor_target(
    skill: &NanoSkill,
    color: &str,
    reference: Option<XY>,
) -> Result<(XY, XY, f64), String> {
    let det = floor_view(skill, color)?;

    if let Some(found) = detection(&det, color, reference) {
        return Ok(found);
    }

    for (pan, tilt) in [
        (0.0, 0.60),
        (0.0, 0.72),
        (0.0, 0.48),
        (0.22, 0.60),
        (-0.22, 0.60),
        (0.0, 0.60),
    ] {
        skill.head_look(pan, tilt)?;
        let det = floor_view(skill, color)?;

        if let Some(found) = detection(&det, color, reference) {
            return Ok(found);
        }
    }

    Err(format!("Cannot visually localize {}", color))
}

fn held(skill: &NanoSkill, color: &str) -> Result<bool, String> {
    let det = skill.perceive(&[color], 0.04, &[], false, false)?;
    check(&det)?;
    Ok(det.held_in_left_wrist(color))
}

fn confirm_carry(skill: &NanoSkill, color: &str) -> Result<bool, String> {
    if held(skill, color)? {
        return Ok(true);
    }

    settle(skill, 8)?;
    held(skill, color)
}

fn in_grasp_zone(b: XY) -> bool {
    (0.292..=0.328).contains(&b[0])
        && (0.152..=0.188).contains(&b[1])
}

fn grasp_goal(color: &str, retry: bool) -> XY {
    match (color, retry) {
        ("red", false) => [0.31694, 0.17938],
        ("red", true) => [0.3158, 0.1820],
        ("blue", false) => [0.31483, 0.1855],
        ("blue", true) => [0.3152, 0.1835],
        ("green", false) => [0.31453, 0.18567],
        ("green", true) => [0.3152, 0.1840],
        _ => [0.3160, 0.1810],
    }
}

fn bearing_correction(
    skill: &NanoSkill,
    yaw: f64,
    error: f64,
    stagnant: usize,
) -> Result<(), String> {
    if !error.is_finite() {
        return Err("Invalid visual bearing".into());
    }

    if error.abs() < 0.08 {
        return Ok(());
    }

    let delta = error.clamp(-65.0, 65.0);
    let magnitude = delta.abs();

    let (lead, rate) = if magnitude < 2.0 {
        (1.95 + 0.25 * stagnant.min(3) as f64, 0.105)
    } else if magnitude < 5.0 {
        (1.95, 0.21)
    } else {
        (2.05, 0.40)
    };

    let command = delta.signum() * (magnitude + lead).max(2.65);

    skill.turn_to_yaw(wrap(yaw + command), rate)?;
    pose(skill)?;
    Ok(())
}

fn close_to_goal(b: XY, goal: XY, color: &str) -> bool {
    if !in_grasp_zone(b) {
        return false;
    }

    let dr = b[0].hypot(b[1]) - goal[0].hypot(goal[1]);

    let (xt, yt, rt) = match color {
        "green" => (0.0028, 0.0028, 0.0025),
        "blue" => (0.0038, 0.0045, 0.0038),
        _ => (0.0045, 0.0050, 0.0045),
    };

    (b[0] - goal[0]).abs() <= xt
        && (b[1] - goal[1]).abs() <= yt
        && dr.abs() <= rt
}

fn align_grasp(
    skill: &NanoSkill,
    color: &str,
    mut reference: XY,
    retry: bool,
) -> Result<(XY, XY), String> {
    let goal = grasp_goal(color, retry);
    let radius = goal[0].hypot(goal[1]);
    let bearing = goal[1].atan2(goal[0]).to_degrees();

    let mut previous: Option<XY> = None;
    let mut stagnant = 0usize;
    let mut radial_moves = 0usize;
    let mut angular_moves = 0usize;

    for iteration in 0..20 {
        let (b, w, yaw) = floor_target(skill, color, Some(reference))?;
        reference = w;

        if let Some(old) = previous {
            if distance(old, b) < 0.00075 {
                stagnant += 1;
            } else {
                stagnant = 0;
            }
        }

        previous = Some(b);

        if close_to_goal(b, goal, color) {
            return Ok((b, w));
        }

        let r = b[0].hypot(b[1]);
        let angle = b[1].atan2(b[0]).to_degrees();
        let dr = r - radius;
        let da = wrap(angle - bearing);

        // A valid grasp must not be rejected merely because a small
        // correction lies inside the navigation service's deadband.
        if in_grasp_zone(b) {
            if color == "red" {
                if (iteration >= 3 || stagnant >= 1)
                    && (0.308..=0.3275).contains(&b[0])
                    && (0.169..=0.1878).contains(&b[1])
                    && dr.abs() <= 0.008
                {
                    return Ok((b, w));
                }
            } else if (0.3110..=0.3205).contains(&b[0])
                && (0.1790..=0.1879).contains(&b[1])
                && dr.abs() <= 0.0050
                && (iteration >= 4 || stagnant >= 1)
            {
                return Ok((b, w));
            }

            if iteration >= 12 || stagnant >= 3 {
                if color != "green"
                    || ((0.308..=0.323).contains(&b[0])
                        && (0.175..=0.188).contains(&b[1]))
                {
                    return Ok((b, w));
                }
            }
        }

        if r > 0.405 {
            let desired = (goal[1] / r).clamp(-0.95, 0.95).asin().to_degrees();
            let error = wrap(angle - desired);

            if error.abs() > 3.0 {
                bearing_correction(skill, yaw, error, stagnant)?;
            } else {
                let dx = (b[0] - goal[0]).clamp(0.018, 0.190);
                drive(skill, dx * 0.965, 0.105)?;
            }

            continue;
        }

        // Correct radius independently of bearing. At short ranges a
        // very small drive command can produce no measurable movement.
        let radial_tolerance = if color == "green" { 0.0027 } else { 0.0036 };

        if dr.abs() > radial_tolerance
            && (dr.abs() > 0.006 || da.abs() < 3.5 || radial_moves == 0)
        {
            let projection = angle.to_radians().cos().abs().max(0.72);
            let correction = (dr / projection).clamp(-0.065, 0.065);

            let lead = if stagnant > 0 {
                0.0075
            } else if correction.abs() < 0.012 {
                0.0060
            } else {
                0.0045
            };

            let command = correction.signum()
                * (correction.abs() + lead).max(if stagnant > 0 {
                    0.014
                } else {
                    0.0105
                });

            if radial_moves >= 4
                && in_grasp_zone(b)
                && dr.abs() < 0.007
                && da.abs() < 1.2
            {
                return Ok((b, w));
            }

            drive(skill, command, 0.076)?;
            radial_moves += 1;
            continue;
        }

        if da.abs() > 0.35 {
            bearing_correction(skill, yaw, da, stagnant)?;
            angular_moves += 1;
            continue;
        }

        if in_grasp_zone(b) {
            if color != "green"
                || ((0.310..=0.3215).contains(&b[0])
                    && (0.178..=0.188).contains(&b[1]))
            {
                return Ok((b, w));
            }
        }

        let dx = b[0] - goal[0];
        let dy = b[1] - goal[1];

        if dx.abs() > 0.003 {
            let command = dx.signum() * (dx.abs() + 0.006).max(0.011);
            drive(skill, command, 0.076)?;
            radial_moves += 1;
        } else if dy.abs() > 0.001 {
            let error = dy.atan2(b[0]).to_degrees();
            bearing_correction(skill, yaw, error, stagnant)?;
            angular_moves += 1;
        } else if in_grasp_zone(b) {
            return Ok((b, w));
        } else {
            break;
        }

        if angular_moves > 10 && in_grasp_zone(b) {
            let (fresh, fresh_w, _) = floor_target(skill, color, Some(reference))?;
            if in_grasp_zone(fresh) {
                return Ok((fresh, fresh_w));
            }
        }
    }

    let (b, w, _) = floor_target(skill, color, Some(reference))?;

    if in_grasp_zone(b) {
        return Ok((b, w));
    }

    Err(format!("{} grasp alignment failed at {:?}", color, b))
}

fn reset_after_miss(skill: &NanoSkill) -> Result<(), String> {
    skill.home_posture()?;
    skill.open_gripper(-0.295)?;
    skill.nav_posture()?;
    skill.head_look(0.0, 0.60)?;
    settle(skill, 12)
}

fn pick(skill: &NanoSkill, color: &str, mut reference: XY) -> Result<(), String> {
    let mut last_error = String::new();

    for attempt in 0..2 {
        if attempt > 0 {
            reset_after_miss(skill)?;

            let (_, w, _) = floor_target(skill, color, Some(reference))?;
            reference = w;

            if color != "red" {
                skill.observe_posture()?;
            }
        }

        skill.head_look(0.0, 0.60)?;
        settle(skill, 8)?;

        let retry = attempt != 0;
        let (aligned, w) = align_grasp(skill, color, reference, retry)?;
        reference = w;

        settle(skill, 12)?;

        let (mut target, fresh_world, _) =
            floor_target(skill, color, Some(reference))?;
        reference = fresh_world;

        if !in_grasp_zone(target) || distance(target, aligned) > 0.004 {
            let (b, w) = align_grasp(skill, color, reference, retry)?;
            target = b;
            reference = w;
        }

        if !in_grasp_zone(target) {
            return Err(format!("Unsafe {} grasp at {:?}", color, target));
        }

        // Keep the observation posture established before approaching
        // the green tin. Reconfiguring the arms at floor range can
        // disturb the object and invalidate the measured grasp.
        let result = skill.grasp_floor_object(target, 0.04, 0.04);

        if let Err(error) = result {
            last_error = error;
        }

        if confirm_carry(skill, color)? {
            settle(skill, 10)?;

            if confirm_carry(skill, color)? {
                return Ok(());
            }
        }

        if attempt == 0 {
            skill.head_look(0.0, 0.60)?;

            let det = floor_view(skill, color)?;
            if let Some((_, w, _)) = detection(&det, color, Some(reference)) {
                reference = w;
            }
        }
    }

    Err(format!(
        "Left wrist did not retain {} after retry. {}",
        color, last_error
    ))
}

fn map_gap(color: &str, p: XY) -> f64 {
    if color == "green" {
        1.230 - p[0]
    } else {
        0.920 - p[1]
    }
}

fn carry_line(
    skill: &NanoSkill,
    color: &str,
    goal: XY,
    heading: f64,
    axis: usize,
    speed: f64,
) -> Result<bool, String> {
    let (start, _) = pose(skill)?;
    let path = planned_line(skill, start, goal)?;
    let other = 1 - axis;

    if path.iter().any(|p| (p[other] - start[other]).abs() > 0.075) {
        skill.follow_waypoints(&path, 0.095, 0.025)?;
        pose(skill)?;
        return confirm_carry(skill, color);
    }

    if (goal[axis] - start[axis]).abs() < 0.018 {
        return confirm_carry(skill, color);
    }

    face(skill, heading)?;

    if !confirm_carry(skill, color)? {
        return Ok(false);
    }

    for _ in 0..4 {
        let (p, _) = pose(skill)?;
        let remaining = goal[axis] - p[axis];

        if remaining.abs() <= 0.020 {
            break;
        }

        let direction = if axis == 0 {
            heading.to_radians().cos()
        } else {
            heading.to_radians().sin()
        };

        let mut amount = remaining * direction.signum();

        if axis == 0 && heading.abs() > 8.0 && heading.abs() < 35.0 {
            amount *= 0.91;
        }

        amount = amount.clamp(-0.355, 0.355);

        if axis == 1 && color != "green" && amount > 0.0 {
            amount = amount.min((map_gap(color, p) - 0.475).max(0.0));
        }

        if amount.abs() < 0.008 {
            break;
        }

        drive(skill, amount, speed)?;

        if !confirm_carry(skill, color)? {
            return Ok(false);
        }

        let (after, _) = pose(skill)?;

        if map_gap(color, after) < 0.420 {
            return Err("Loaded transit approached furniture too closely".into());
        }
    }

    Ok(true)
}

fn rim(
    skill: &NanoSkill,
    color: &str,
    heading: f64,
) -> Result<Option<(TableEdge, XY, f64)>, String> {
    for tilt in [0.14, 0.22, 0.09, 0.26, 0.04] {
        skill.head_look(0.0, tilt)?;

        let det = skill.perceive(&[color], 0.04, &[], true, true)?;
        check(&det)?;

        let p = [det.odometry.x_m, det.odometry.y_m];
        let yaw = det.odometry.yaw_deg;
        let expected = map_gap(color, p);

        if let Some(edge) = det.table_edge {
            let normal_yaw = wrap(
                yaw + edge.normal[1].atan2(edge.normal[0]).to_degrees()
            );

            if (0.410..=0.470).contains(&edge.height_m)
                && edge.distance_m.is_finite()
                && (edge.distance_m - expected).abs() < 0.055
                && wrap(normal_yaw - heading).abs() < 8.0
                && edge.normal[0] > 0.80
            {
                return Ok(Some((edge, p, yaw)));
            }
        }
    }

    Ok(None)
}

fn retreat(skill: &NanoSkill, heading: f64) -> Result<(), String> {
    let (before, _) = pose(skill)?;
    let (s, c) = heading.to_radians().sin_cos();

    drive(skill, -0.250, 0.110)?;

    let (after, _) = pose(skill)?;
    let moved = (before[0] - after[0]) * c + (before[1] - after[1]) * s;

    if moved < 0.220 {
        drive(skill, -(0.250 - moved), 0.085)?;
    }

    settle(skill, 8)
}

fn dock_place(skill: &NanoSkill, color: &str) -> Result<bool, String> {
    let heading: f64 = if color == "green" { 0.0 } else { 90.0 };

    face(skill, heading)?;
    skill.head_look(0.0, 0.14)?;

    if !confirm_carry(skill, color)? {
        return Ok(false);
    }

    // Keep the most recent RGB plane when the near rim disappears
    // below the head camera's field of view.
    let mut plane: Option<(f64, f64, XY, XY)> = None;

    for _ in 0..14 {
        let (p, yaw) = pose(skill)?;
        let expected = map_gap(color, p);

        if expected < 0.335 {
            return Err("Furniture clearance below safety margin".into());
        }

        if expected > 0.405 || plane.is_none() {
            if let Some((edge, origin, observed_yaw)) = rim(skill, color, heading)? {
                let angle = edge.normal[1].atan2(edge.normal[0]).to_degrees();
                let normal_yaw = wrap(observed_yaw + angle);
                let (ns, nc) = normal_yaw.to_radians().sin_cos();

                plane = Some((edge.distance_m, edge.height_m, origin, [nc, ns]));

                if angle.abs() > 2.6 {
                    face(skill, normal_yaw)?;
                    continue;
                }
            }
        }

        let (d0, height, origin, normal) = plane
            .ok_or_else(|| format!("No matching RGB surface rim for {}", color))?;

        let gap = d0
            - (p[0] - origin[0]) * normal[0]
            - (p[1] - origin[1]) * normal[1];

        if !gap.is_finite() || gap < 0.335 || (gap - expected).abs() > 0.055 {
            return Err("Inconsistent docking clearance".into());
        }

        let normal_heading = normal[1].atan2(normal[0]).to_degrees();

        if wrap(normal_heading - yaw).abs() > 2.8 {
            face(skill, normal_heading)?;
            continue;
        }

        if !confirm_carry(skill, color)? {
            return Ok(false);
        }

        if (0.354..=0.378).contains(&gap)
            && (0.348..=0.385).contains(&expected)
        {
            skill.head_look(0.0, 0.26)?;

            let det = skill.perceive(&[color], 0.04, &[], true, false)?;
            check(&det)?;

            if !det.held_in_left_wrist(color) && !confirm_carry(skill, color)? {
                return Ok(false);
            }

            settle(skill, 10)?;

            let (final_p, final_yaw) = pose(skill)?;

            let final_gap = d0
                - (final_p[0] - origin[0]) * normal[0]
                - (final_p[1] - origin[1]) * normal[1];

            if !(0.345..=0.385).contains(&final_gap)
                || map_gap(color, final_p) < 0.345
                || wrap(normal_heading - final_yaw).abs() > 3.2
            {
                return Err("Unsafe final placement geometry".into());
            }

            let (s, c) = final_yaw.to_radians().sin_cos();
            let placement_x = final_p[0] + 0.455 * c - 0.160 * s;
            let placement_y = final_p[1] + 0.455 * s + 0.160 * c;

            if color == "red" && !(0.155..=0.480).contains(&placement_x) {
                return Err("Red placement outside right table half".into());
            }

            if color == "blue" && !(-0.245..=0.125).contains(&placement_x) {
                return Err("Blue placement outside left table half".into());
            }

            if color == "green" && !(-0.390..=0.290).contains(&placement_y) {
                return Err("Green placement outside sideboard".into());
            }

            skill.cradle_place_on_surface(height, 0.455, 0.16, 0.04)?;
            pose(skill)?;

            skill.head_look(0.0, 0.14)?;

            if held(skill, color)? {
                settle(skill, 12)?;

                if held(skill, color)? {
                    return Err(format!("{} did not release", color));
                }
            }

            retreat(skill, heading)?;
            return Ok(true);
        }

        if gap < 0.354 || expected < 0.348 {
            let amount = (0.367 - gap.min(expected) + 0.004).max(0.012);
            drive(skill, -amount, 0.075)?;
            continue;
        }

        let safe_advance = (gap.min(expected) - 0.348).max(0.0);

        let desired = if gap > 0.485 {
            (gap - 0.443).min(0.186)
        } else {
            gap - 0.365
        };

        let amount = desired.min(safe_advance);

        if amount < 0.005 {
            return Err("Insufficient clearance for docking correction".into());
        }

        drive(skill, amount, if amount < 0.115 { 0.090 } else { 0.110 })?;
    }

    Err(format!("Docking did not converge for {}", color))
}

fn recover_dropped(skill: &NanoSkill, color: &str) -> Result<(), String> {
    let heading: f64 = if color == "green" { 0.0 } else { 90.0 };
    let (p, yaw) = pose(skill)?;
    let gap = map_gap(color, p);

    if gap < 0.515 && wrap(yaw - heading).abs() < 30.0 {
        drive(skill, -(0.605 - gap), 0.085)?;
    }

    reset_after_miss(skill)?;

    let (_, current_yaw) = pose(skill)?;
    let mut found = None;

    for scan in [
        current_yaw,
        heading,
        wrap(heading - 28.0),
        wrap(heading + 28.0),
        wrap(current_yaw - 45.0),
        wrap(current_yaw + 45.0),
    ] {
        face(skill, scan)?;

        for tilt in [0.60, 0.74, 0.46] {
            skill.head_look(0.0, tilt)?;

            let det = floor_view(skill, color)?;

            if let Some((b, w, _)) = detection(&det, color, None) {
                let floor_gap = map_gap(color, w);

                if floor_gap > 0.045
                    && floor_gap < 1.10
                    && b[0].hypot(b[1]) < 0.95
                {
                    found = Some(w);
                    break;
                }
            }
        }

        if found.is_some() {
            break;
        }
    }

    let target = found.ok_or_else(|| format!("Cannot reacquire dropped {}", color))?;

    let staging = if color == "green" {
        [target[0] - 0.360, target[1]]
    } else {
        [target[0], target[1] - 0.360]
    };

    if map_gap(color, staging) < 0.370 {
        return Err("Dropped object lacks a safe floor approach".into());
    }

    if color == "green" {
        move_x(skill, staging[0])?;
        move_y(skill, staging[1])?;
    } else {
        move_y(skill, staging[1])?;
        move_x(skill, staging[0])?;
    }

    face(skill, heading)?;

    if color != "red" {
        skill.observe_posture()?;
    }

    skill.head_look(0.0, 0.60)?;

    let (_, w, _) = floor_target(skill, color, Some(target))?;
    pick(skill, color, w)
}

fn deliver(skill: &NanoSkill, color: &str) -> Result<(), String> {
    for recovery in 0..2 {
        let (p, _) = pose(skill)?;
        let mut carrying = true;

        match color {
            "red" => {
                if p[1] < 0.285 {
                    carrying = carry_line(
                        skill,
                        color,
                        [p[0], 0.350],
                        79.0,
                        1,
                        0.140,
                    )?;
                }

                if carrying {
                    let (q, _) = pose(skill)?;

                    if q[0] < 0.365 {
                        carrying = carry_line(
                            skill,
                            color,
                            [0.400, q[1]],
                            17.0,
                            0,
                            0.135,
                        )?;
                    } else if q[0] > 0.450 {
                        carrying = carry_line(
                            skill,
                            color,
                            [0.405, q[1]],
                            180.0,
                            0,
                            0.100,
                        )?;
                    }
                }
            }

            "blue" => {
                if p[0] < 0.005 {
                    carrying = carry_line(
                        skill,
                        color,
                        [0.045, p[1]],
                        22.0,
                        0,
                        0.110,
                    )?;
                } else if p[0] > 0.125 {
                    carrying = carry_line(
                        skill,
                        color,
                        [0.065, p[1]],
                        180.0,
                        0,
                        0.100,
                    )?;
                }
            }

            "green" => {
                if (p[1] + 0.100).abs() > 0.025 {
                    let heading = if p[1] > -0.100 { -90.0 } else { 90.0 };

                    carrying = carry_line(
                        skill,
                        color,
                        [p[0], -0.100],
                        heading,
                        1,
                        0.110,
                    )?;
                }
            }

            _ => return Err("Unknown delivery destination".into()),
        }

        if carrying && dock_place(skill, color)? {
            return Ok(());
        }

        if recovery == 0 {
            recover_dropped(skill, color)?;
        }
    }

    Err(format!("Unable to retain {} through delivery", color))
}

fn sort_red(skill: &NanoSkill) -> Result<(), String> {
    skill.head_look(0.0, 0.60)?;

    let (b, mut reference, _) = floor_target(skill, "red", None)?;
    let (start, _) = pose(skill)?;
    let approach = [reference[0] - 0.270, reference[1] - 0.240];

    let path = planned_line(skill, start, approach)?;

    if path.iter().any(|p| distance(*p, start) > 0.350) {
        return Err("Unexpected obstacle in red pickup corridor".into());
    }

    let dy = b[1] - 0.1715;

    if dy.abs() > 0.018 {
        skill.strafe_distance(dy.clamp(-0.095, 0.095), 0.080)?;
        pose(skill)?;
    }

    let (b, w, _) = floor_target(skill, "red", Some(reference))?;
    reference = w;

    if b[0] > 0.365 {
        let dx = (b[0] - 0.320).clamp(0.025, 0.210);
        drive(skill, dx, 0.140)?;
    }

    let (b, w, yaw) = floor_target(skill, "red", Some(reference))?;
    reference = w;

    if b[1] > 0.190 || b[1] < 0.168 {
        let r = b[0].hypot(b[1]);
        let desired = (0.1795 / r).clamp(-0.95, 0.95).asin();
        let error = (b[1].atan2(b[0]) - desired).to_degrees();

        if error.abs() > 0.65 {
            bearing_correction(skill, yaw, error, 0)?;
        }
    }

    let (b, w, _) = floor_target(skill, "red", Some(reference))?;
    reference = w;

    let radial_error = b[0].hypot(b[1]) - 0.3642;

    if radial_error > 0.008 {
        let amount = (radial_error / 0.86 + 0.005).clamp(0.012, 0.060);
        drive(skill, amount, 0.105)?;
    }

    let (_, w, _) = floor_target(skill, "red", Some(reference))?;

    pick(skill, "red", w)?;
    deliver(skill, "red")
}

fn sort_blue(skill: &NanoSkill) -> Result<(), String> {
    face(skill, -168.0)?;
    skill.head_look(0.0, 0.60)?;

    let (_, mut target, _) = floor_target(skill, "blue", None)?;

    let (p, _) = pose(skill)?;
    let staging_x = target[0] + 0.490;

    if p[0] > staging_x + 0.025 {
        move_x(skill, staging_x)?;
    }

    face(skill, 180.0)?;
    skill.head_look(0.0, 0.60)?;

    let (_, w, _) = floor_target(skill, "blue", Some(target))?;
    target = w;

    let (p, _) = pose(skill)?;
    let staging_y = target[1] + 0.005;

    if (p[1] - staging_y).abs() > 0.020 {
        move_y(skill, staging_y)?;
    }

    move_x(skill, target[0] + 0.365)?;
    face(skill, 180.0)?;
    skill.head_look(0.0, 0.60)?;

    let (_, w, _) = floor_target(skill, "blue", Some(target))?;
    target = w;

    let (p, _) = pose(skill)?;
    let bearing = (target[1] - p[1]).atan2(target[0] - p[0]).to_degrees();

    face(skill, wrap(bearing - 30.4))?;

    skill.observe_posture()?;
    skill.head_look(0.0, 0.60)?;

    let (_, w, _) = floor_target(skill, "blue", Some(target))?;

    pick(skill, "blue", w)?;
    deliver(skill, "blue")
}

fn sort_green(skill: &NanoSkill) -> Result<(), String> {
    // Establish observation posture while the tin is still distant.
    // Preserve that configuration throughout the visual approach.
    face(skill, -45.0)?;
    skill.observe_posture()?;
    skill.head_look(0.0, 0.60)?;

    let (_, mut target, _) = floor_target(skill, "green", None)?;
    let (start, _) = pose(skill)?;

    // Approach from the north with the same lateral offset as the
    // successful green pickup. Stay outside the tin's wheel path.
    let staging_x = (target[0] - 0.120).clamp(0.330, 0.500);
    let staging_y = target[1] + 0.475;

    let path = planned_line(skill, start, [staging_x, staging_y])?;

    if path.iter().any(|p| p[1] < target[1] + 0.320) {
        return Err("Unsafe green approach corridor".into());
    }

    // The diagonal drive exhibits lateral slip. Close the loop on
    // measured world coordinates after the long approach.
    let dx = staging_x - start[0];

    if dx > 0.100 {
        let amount = (dx * 0.815).clamp(0.080, 0.355);
        drive(skill, amount, 0.110)?;
    }

    skill.head_look(0.0, 0.60)?;

    let det = floor_view(skill, "green")?;
    if let Some((_, w, _)) = detection(&det, "green", Some(target)) {
        target = w;
    }

    let (p, _) = pose(skill)?;
    let desired_x = (target[0] - 0.120).clamp(0.330, 0.500);

    if (p[0] - desired_x).abs() > 0.035 {
        move_x(skill, desired_x)?;
    }

    let (p, _) = pose(skill)?;
    let desired_y = target[1] + 0.475;

    if (p[1] - desired_y).abs() > 0.045 {
        move_y(skill, desired_y)?;
    }

    let (p, _) = pose(skill)?;
    let world_bearing = (target[1] - p[1]).atan2(target[0] - p[0]).to_degrees();

    // Set the lateral coordinate at the longer observation range
    // before translating toward the grasp radius.
    let range = distance(p, target).max(0.250);
    let offset = (0.1845 / range).clamp(-0.90, 0.90).asin().to_degrees();

    face(skill, wrap(world_bearing - offset))?;
    skill.head_look(0.0, 0.60)?;

    let (mut b, w, yaw) = floor_target(skill, "green", Some(target))?;
    target = w;

    let r = b[0].hypot(b[1]);

    if r > 0.410 && (b[1] - 0.1845).abs() > 0.012 {
        let desired = (0.1845 / r).clamp(-0.95, 0.95).asin();
        let correction = (b[1].atan2(b[0]) - desired).to_degrees();

        bearing_correction(skill, yaw, correction, 0)?;

        let (fresh, w, _) = floor_target(skill, "green", Some(target))?;
        b = fresh;
        target = w;
    }

    if b[0] > 0.355 {
        let dx = (b[0] - 0.3130).clamp(0.025, 0.185);
        drive(skill, dx, 0.110)?;
    }

    let (b, w, yaw) = floor_target(skill, "green", Some(target))?;
    target = w;

    let r = b[0].hypot(b[1]);
    let desired = (0.1803 / r).clamp(-0.95, 0.95).asin();
    let correction = (b[1].atan2(b[0]) - desired).to_degrees();

    if correction.abs() > 0.50 {
        bearing_correction(skill, yaw, correction, 0)?;
    }

    let (b, w, _) = floor_target(skill, "green", Some(target))?;
    target = w;

    // A short reverse translation restores clearance before the
    // floor IK sequence, matching the successful 0.365 m radius.
    let radial_error = b[0].hypot(b[1]) - 0.36525;

    if radial_error < -0.0030 {
        let amount = (radial_error.abs() / 0.86 + 0.0058).clamp(0.011, 0.050);
        drive(skill, -amount, 0.076)?;
    } else if radial_error > 0.0060 {
        let amount = (radial_error / 0.86 + 0.0045).clamp(0.011, 0.050);
        drive(skill, amount, 0.076)?;
    }

    let (_, w, _) = floor_target(skill, "green", Some(target))?;

    pick(skill, "green", w)?;
    deliver(skill, "green")
}

fn push_zone(b: XY) -> bool {
    (0.460..=0.540).contains(&b[0])
        && (0.140..=0.220).contains(&b[1])
}

fn align_crate(skill: &NanoSkill, mut reference: XY) -> Result<XY, String> {
    for _ in 0..12 {
        face(skill, 0.0)?;
        skill.head_look(0.0, 0.60)?;

        let (b, w, yaw) = floor_target(skill, "yellow", Some(reference))?;
        reference = w;

        if push_zone(b)
            && (0.480..=0.535).contains(&b[0])
            && (0.155..=0.210).contains(&b[1])
            && wrap(yaw).abs() <= 2.5
        {
            return Ok(w);
        }

        if (b[1] - 0.185).abs() > 0.025 {
            let (p, _) = pose(skill)?;
            let y = p[1] + (b[1] - 0.185).clamp(-0.100, 0.100);

            if !(-1.125..=-0.680).contains(&y) {
                return Err("Crate alignment would leave the safe aisle".into());
            }

            move_y(skill, y)?;
            continue;
        }

        let dx = (b[0] - 0.515).clamp(-0.220, 0.180);

        if dx.abs() > 0.008 {
            let (p, _) = pose(skill)?;
            let goal = [p[0] + dx, p[1]];
            let path = planned_line(skill, p, goal)?;

            if path.iter().any(|q| (q[1] - p[1]).abs() > 0.060) {
                return Err("Crate approach corridor obstructed".into());
            }

            drive(skill, dx, 0.085)?;
        } else if push_zone(b) && wrap(yaw).abs() <= 2.5 {
            return Ok(w);
        }
    }

    Err("Unable to align laundry crate".into())
}

fn laundry(skill: &NanoSkill) -> Result<(), String> {
    face(skill, 180.0)?;
    skill.head_look(0.0, 0.60)?;

    let det = skill.perceive(
        &["purple", "yellow"],
        0.04,
        &[("yellow", 0.10)],
        false,
        true,
    )?;

    check(&det)?;

    let pet = det.cube("purple").map(|cube| world(&det, cube.base_xy));

    let aisle_x = match pet {
        Some(p) => (-0.100_f64).max(p[0] + 0.445),
        None => -0.100,
    };

    move_x(skill, 0.220)?;
    move_x(skill, aisle_x)?;

    face(skill, -90.0)?;
    skill.head_look(0.0, 0.60)?;

    let det = skill.perceive(
        &["yellow", "purple"],
        0.04,
        &[("yellow", 0.10)],
        false,
        true,
    )?;

    check(&det)?;

    let distant = det.cube("yellow").map(|cube| world(&det, cube.base_xy));

    let (p, _) = pose(skill)?;

    if let Some(pet_xy) = pet {
        if (p[0] - pet_xy[0]).abs() < 0.365 {
            return Err("Insufficient clearance from purple pet toy".into());
        }
    }

    move_y(skill, -0.440)?;
    move_y(skill, -0.750)?;
    move_y(skill, -0.955)?;

    face(skill, 0.0)?;
    skill.head_look(0.0, 0.60)?;

    let det = floor_view(skill, "yellow")?;

    let seed = if let Some((_, w, _)) = detection(&det, "yellow", distant) {
        w
    } else {
        let (_, w, _) = floor_target(skill, "yellow", None)?;
        w
    };

    let initial = align_crate(skill, seed)?;

    for attempt in 0..2 {
        settle(skill, 12)?;
        skill.head_look(0.0, 0.60)?;

        let det = floor_view(skill, "yellow")?;
        let cube = det.cube("yellow")
            .ok_or_else(|| "Laundry crate lost before push".to_string())?;

        if !push_zone(cube.base_xy) || wrap(det.odometry.yaw_deg).abs() > 3.0 {
            let current = world(&det, cube.base_xy);
            align_crate(skill, current)?;
        }

        let det = floor_view(skill, "yellow")?;
        let cube = det.cube("yellow")
            .ok_or_else(|| "Cannot confirm laundry crate alignment".to_string())?;

        if !push_zone(cube.base_xy) || wrap(det.odometry.yaw_deg).abs() > 3.0 {
            return Err("Crate outside push envelope".into());
        }

        let start = [det.odometry.x_m, det.odometry.y_m];
        let (s, c) = det.odometry.yaw_rad.sin_cos();
        let end = [start[0] + 0.580 * c, start[1] + 0.580 * s];
        let path = planned_line(skill, start, end)?;

        if end[0] > 1.235
            || path.iter().any(|p| (p[1] - start[1]).abs() > 0.065)
        {
            return Err("Push corridor obstructed".into());
        }

        // The crate exceeds the gripper aperture. Use the low sweep
        // and its built-in retreat without attempting a grasp.
        skill.push_sweep([0.42, 0.18, 0.05], 0.58, 0.09, 0.14)?;
        pose(skill)?;
        settle(skill, 12)?;
        skill.head_look(0.0, 0.60)?;

        let (_, after, _) = floor_target(skill, "yellow", None)?;
        let dx = after[0] - initial[0];

        if dx >= 0.30
            && (0.72..=1.58).contains(&after[0])
            && (-1.25..=-0.48).contains(&after[1])
        {
            return Ok(());
        }

        if attempt == 0
            && after[0] < 0.850
            && (-1.180..=-0.550).contains(&after[1])
        {
            align_crate(skill, after)?;
        } else {
            break;
        }
    }

    Err("Laundry crate did not reach its destination".into())
}

fn cleanup(skill: &NanoSkill) -> Result<(), String> {
    pose(skill)?;

    let initial = skill.perceive(
        &["red", "blue", "green", "yellow", "purple"],
        0.04,
        &[("yellow", 0.10)],
        false,
        true,
    )?;

    check(&initial)?;

    sort_red(skill)?;
    sort_blue(skill)?;
    sort_green(skill)?;
    laundry(skill)?;

    pose(skill)?;
    Ok(())
}

pub fn run(skill: &NanoSkill) -> Result<(), String> {
    let result = cleanup(skill);
    let stopped = skill.stop();

    result?;
    stopped?;
    pose(skill)?;

    Ok(())
}