use crate::sdk::{NanoSkill, Obstacle};
use crate::skills::{
    tidybot_execute_plan, ManipPrimitive, ReceptacleSpec, SortRule,
};

const OBSTACLES: &[Obstacle<'static>] = &[
    Obstacle {
        name: "Left Shelf",
        center: [-0.840, 1.180],
        half: [0.260, 0.210],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Middle Shelf",
        center: [0.000, 1.180],
        half: [0.260, 0.210],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Right Shelf",
        center: [0.840, 1.180],
        half: [0.260, 0.210],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Living Sofa",
        center: [0.000, -1.550],
        half: [0.800, 0.280],
        yaw_deg: 0.0,
    },
];

const OBJECT_NAMES: [&str; 4] = [
    "Red Apple",
    "Yellow Wooden Block",
    "Blue Wrench",
    "Green Hammer",
];

const fn shelf(name: &'static str, x: f64) -> ReceptacleSpec<'static> {
    ReceptacleSpec {
        name,
        center_xy: [x, 1.180],
        size_xy: [0.520, 0.420],
        height_m: 0.440,
        approach_yaw_deg: 90.0,
        front_half_depth_m: 0.210,
        dock_standoff_m: 0.365,
        reach_x_m: 0.455,
    }
}

const fn place_rule(
    color: &'static str,
    hint: [f64; 2],
    destination: ReceptacleSpec<'static>,
    offset: f64,
) -> SortRule<'static> {
    SortRule {
        color,
        primitive: ManipPrimitive::Place,
        search_hint_xy: hint,
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(destination),
        slot_offset_m: offset,
        push_params: None,
    }
}

const RULES: [SortRule<'static>; 4] = [
    place_rule(
        "red",
        [-0.600, 0.160],
        shelf("Left Shelf", -0.840),
        0.0,
    ),
    place_rule(
        "yellow",
        [0.000, -0.450],
        shelf("Middle Shelf", 0.000),
        0.0,
    ),
    place_rule(
        "blue",
        [0.560, 0.180],
        shelf("Right Shelf", 0.840),
        0.090,
    ),
    place_rule(
        "green",
        [0.520, -0.380],
        shelf("Right Shelf", 0.840),
        -0.090,
    ),
];

fn check_guard(skill: &NanoSkill) -> Result<(), String> {
    let state = skill.sense()?;

    if !state.wheel_guard_ok
        || !state.tilt_deg.is_finite()
        || !state.peak_tilt_deg.is_finite()
        || state.tilt_deg.abs() >= 5.0
        || state.peak_tilt_deg.abs() >= 5.0
    {
        skill.stop()?;
        return Err(format!(
            "Wheel guard unsafe: ok={}, tilt={:.2}, peak={:.2}",
            state.wheel_guard_ok, state.tilt_deg, state.peak_tilt_deg
        ));
    }

    Ok(())
}

fn settle(skill: &NanoSkill, steps: usize) -> Result<(), String> {
    skill.stop()?;
    skill.step(steps)?;
    check_guard(skill)
}

fn floor_obstacles(first: usize) -> Vec<Obstacle<'static>> {
    let mut obstacles = Vec::with_capacity(OBSTACLES.len() + RULES.len());

    for obstacle in OBSTACLES {
        obstacles.push(Obstacle {
            name: obstacle.name,
            center: obstacle.center,
            half: obstacle.half,
            yaw_deg: obstacle.yaw_deg,
        });
    }

    for j in first..RULES.len() {
        obstacles.push(Obstacle {
            name: OBJECT_NAMES[j],
            center: RULES[j].search_hint_xy,
            half: [0.070, 0.070],
            yaw_deg: 0.0,
        });
    }

    obstacles
}

fn navigate_slowly(
    skill: &NanoSkill,
    goal: [f64; 2],
    obstacles: &[Obstacle<'_>],
) -> Result<(), String> {
    check_guard(skill)?;

    let state = skill.sense()?;
    let start = [state.odometry.x_m, state.odometry.y_m];
    let dx = goal[0] - start[0];
    let dy = goal[1] - start[1];

    if dx * dx + dy * dy < 0.015 * 0.015 {
        return settle(skill, 15);
    }

    let path = skill.nav_plan(start, goal, obstacles, 0.280, None)?;

    if path.is_empty() {
        return Err(format!(
            "No safe staging path to [{:.3}, {:.3}]",
            goal[0], goal[1]
        ));
    }

    skill.follow_waypoints(&path, 0.145, 0.015)?;
    settle(skill, 25)
}

fn stage_rear_pick(
    skill: &NanoSkill,
    index: usize,
) -> Result<(), String> {
    // Approach the rear row from the south with the empty arm stowed.
    // This keeps the grasp heading aligned with the shelf approach and
    // avoids a large heading reversal immediately after lifting.
    let (outside_x, staging_xy) = match index {
        1 => (-0.540, [0.170, -0.910]),
        3 => (1.060, [0.690, -0.840]),
        _ => return Ok(()),
    };

    // Protect the active object as well during the staging maneuver.
    let obstacles = floor_obstacles(index);

    settle(skill, 25)?;
    skill.nav_posture()?;
    settle(skill, 35)?;

    // Leave the shelf front before moving around the floor objects.
    navigate_slowly(skill, [outside_x, 0.450], &obstacles)?;
    navigate_slowly(skill, [outside_x, staging_xy[1]], &obstacles)?;

    // Complete the heading change before the final lateral approach.
    skill.turn_to_yaw(90.0, 0.35)?;
    settle(skill, 35)?;

    navigate_slowly(skill, staging_xy, &obstacles)?;
    skill.turn_to_yaw(90.0, 0.30)?;
    settle(skill, 40)?;

    Ok(())
}

fn recover_floor_hint(
    skill: &NanoSkill,
    color: &str,
    previous_hint: [f64; 2],
) -> Result<Option<[f64; 2]>, String> {
    settle(skill, 35)?;

    let initial = skill.perceive(&[color], 0.040, &[], false, false)?;

    if initial.held_in_left_wrist(color) {
        return Ok(None);
    }

    skill.open_gripper(0.8)?;
    skill.observe_posture()?;
    settle(skill, 30)?;

    let mut refreshed = None;

    for pan in [0.0, 0.28, -0.28, 0.55, -0.55] {
        skill.head_look(pan, -0.85)?;
        skill.step(18)?;

        let det = skill.perceive(&[color], 0.040, &[], false, false)?;

        if !det.wheel_guard_ok
            || det.tilt_deg.abs() >= 5.0
            || det.peak_tilt_deg.abs() >= 5.0
        {
            skill.stop()?;
            return Err("Unsafe wheel guard during RGB recovery".to_string());
        }

        if det.held_in_left_wrist(color) {
            return Ok(None);
        }

        if let Some(cube) = det.cube(color) {
            let [cx, cy] = cube.base_xy;

            if !cx.is_finite() || !cy.is_finite() {
                continue;
            }

            let (sin_yaw, cos_yaw) = det.odometry.yaw_rad.sin_cos();
            let world = [
                det.odometry.x_m + cos_yaw * cx - sin_yaw * cy,
                det.odometry.y_m + sin_yaw * cx + cos_yaw * cy,
            ];

            let dx = world[0] - previous_hint[0];
            let dy = world[1] - previous_hint[1];

            if dx * dx + dy * dy <= 0.60 * 0.60
                && world[1] > -1.20
                && world[1] < 0.90
            {
                refreshed = Some(world);
                break;
            }
        }
    }

    skill.observe_posture()?;
    settle(skill, 25)?;

    Ok(refreshed)
}

fn execute_item(skill: &NanoSkill, index: usize) -> Result<(), String> {
    let mut rule = RULES
        .into_iter()
        .nth(index)
        .ok_or_else(|| "Invalid sorting rule index".to_string())?;

    let obstacles = floor_obstacles(index + 1);

    check_guard(skill)?;
    stage_rear_pick(skill, index)?;

    for attempt in 0..3 {
        settle(skill, 30)?;

        // The nominal hint guides search only. The reusable controller
        // localizes the grasp and shelf edge through live RGB perception.
        match tidybot_execute_plan(
            skill,
            &obstacles,
            std::slice::from_ref(&rule),
        ) {
            Ok(()) => {
                return settle(skill, 45);
            }
            Err(err) => {
                settle(skill, 35)?;

                let grasp_failure = err.contains("visual_servo_grasp")
                    || err.contains("did not hold object")
                    || err.contains("lost object")
                    || err.contains("dropped object");

                if !grasp_failure || attempt == 2 {
                    return Err(err);
                }

                let refreshed = recover_floor_hint(
                    skill,
                    rule.color,
                    rule.search_hint_xy,
                )?;

                if let Some(xy) = refreshed {
                    rule.search_hint_xy = xy;
                } else {
                    let det = skill.perceive(
                        &[rule.color],
                        rule.obj_height_m,
                        &[],
                        false,
                        false,
                    )?;

                    if det.held_in_left_wrist(rule.color) {
                        return Err(err);
                    }
                }

                skill.nav_posture()?;
                settle(skill, 40)?;
            }
        }
    }

    Err(format!("Sorting failed for {}", rule.color))
}

pub fn run(skill: &NanoSkill) -> Result<(), String> {
    check_guard(skill)?;

    for index in 0..RULES.len() {
        execute_item(skill, index)?;
    }

    settle(skill, 60)?;
    Ok(())
}