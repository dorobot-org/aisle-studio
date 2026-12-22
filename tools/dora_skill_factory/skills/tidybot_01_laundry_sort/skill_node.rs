use crate::sdk::{NanoSkill, Obstacle};
use crate::skills::{
    tidybot_execute_plan, ManipPrimitive, ReceptacleSpec, SortRule,
};

const OBSTACLES: &[Obstacle<'static>] = &[
    Obstacle {
        name: "Seagrass Laundry Basket",
        center: [-0.550, 1.180],
        half: [0.310, 0.230],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "White Laundry Basket",
        center: [0.650, 1.180],
        half: [0.270, 0.230],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Living Sofa",
        center: [0.000, -1.550],
        half: [0.800, 0.280],
        yaw_deg: 0.0,
    },
];

const SEAGRASS_BASKET: ReceptacleSpec<'static> = ReceptacleSpec {
    name: "Seagrass Laundry Basket",
    center_xy: [-0.550, 1.180],
    size_xy: [0.620, 0.460],
    height_m: 0.300,
    approach_yaw_deg: 90.0,
    front_half_depth_m: 0.230,
    dock_standoff_m: 0.365,
    reach_x_m: 0.455,
};

const WHITE_BASKET: ReceptacleSpec<'static> = ReceptacleSpec {
    name: "White Laundry Basket",
    center_xy: [0.650, 1.180],
    size_xy: [0.540, 0.460],
    height_m: 0.300,
    approach_yaw_deg: 90.0,
    front_half_depth_m: 0.230,
    dock_standoff_m: 0.365,
    reach_x_m: 0.455,
};

const RULES: [SortRule<'static>; 4] = [
    SortRule {
        color: "yellow",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [-0.520, 0.200],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(SEAGRASS_BASKET),
        slot_offset_m: 0.120,
        push_params: None,
    },
    SortRule {
        color: "cyan",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [-0.380, -0.350],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(SEAGRASS_BASKET),
        slot_offset_m: -0.120,
        push_params: None,
    },
    SortRule {
        color: "blue",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [0.480, 0.220],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(WHITE_BASKET),
        slot_offset_m: 0.100,
        push_params: None,
    },
    SortRule {
        color: "purple",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [0.450, -0.350],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(WHITE_BASKET),
        slot_offset_m: -0.100,
        push_params: None,
    },
];

fn settle(skill: &NanoSkill) -> Result<(), String> {
    skill.stop()?;
    skill.step(45)?;
    let state = skill.sense()?;
    if !state.wheel_guard_ok || state.peak_tilt_deg >= 5.0 {
        return Err(format!(
            "Wheel guard unsafe: ok={}, tilt={:.2}, peak={:.2}",
            state.wheel_guard_ok, state.tilt_deg, state.peak_tilt_deg
        ));
    }
    Ok(())
}

fn stage_pickup(
    skill: &NanoSkill,
    waypoints: &[[f64; 2]],
) -> Result<(), String> {
    settle(skill)?;
    skill.nav_posture()?;
    skill.step(40)?;

    for &target in waypoints {
        skill.drive_to_xy(target, 0.120, 0.010)?;
        skill.stop()?;
        skill.step(25)?;
    }

    skill.turn_to_yaw(90.0, 0.320)?;
    settle(skill)
}

fn approach_from_south(
    skill: &NanoSkill,
    target_xy: [f64; 2],
) -> Result<(), String> {
    let state = skill.sense()?;
    let dx = target_xy[0] - state.odometry.x_m;

    if dx.abs() > 0.006 {
        skill.strafe_distance(-dx, 0.065)?;
        settle(skill)?;
    }

    let state = skill.sense()?;
    let dy = target_xy[1] - state.odometry.y_m;

    if dy.abs() > 0.006 {
        skill.drive_distance(dy, 0.065)?;
        settle(skill)?;
    }

    skill.turn_to_yaw(90.0, 0.280)?;
    settle(skill)
}

pub fn run(skill: &NanoSkill) -> Result<(), String> {
    // Clear the northwest floor area first.
    tidybot_execute_plan(skill, OBSTACLES, &RULES[0..1])?;

    // Complete the lateral transit south of the shirt before advancing.
    // Keep the base facing north during the final approach.
    stage_pickup(
        skill,
        &[
            [-0.500, 0.480],
            [0.025, 0.480],
            [0.025, -0.800],
            [-0.210, -0.800],
        ],
    )?;
    approach_from_south(skill, [-0.210, -0.700])?;
    tidybot_execute_plan(skill, OBSTACLES, &RULES[1..2])?;

    // Reach the jeans from the outside of the eastern pair.
    // Avoid driving across the narrow gap between the jeans and hat.
    stage_pickup(
        skill,
        &[
            [-0.260, 0.510],
            [0.025, 0.540],
            [0.960, 0.540],
            [0.960, -0.065],
        ],
    )?;

    // Translate laterally with a fixed heading so the wheels remain
    // east of the hat throughout the approach.
    skill.strafe_distance(0.200, 0.075)?;
    settle(skill)?;
    approach_from_south(skill, [0.650, -0.065])?;
    tidybot_execute_plan(skill, OBSTACLES, &RULES[2..3])?;

    // Return along the unobstructed eastern side and approach the
    // remaining garment from the south.
    stage_pickup(
        skill,
        &[
            [0.720, 0.480],
            [0.960, 0.480],
            [0.960, -0.800],
            [0.620, -0.800],
        ],
    )?;
    approach_from_south(skill, [0.620, -0.700])?;
    tidybot_execute_plan(skill, OBSTACLES, &RULES[3..4])?;

    settle(skill)?;
    Ok(())
}