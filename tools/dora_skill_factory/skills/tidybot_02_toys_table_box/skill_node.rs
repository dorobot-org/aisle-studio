use crate::sdk::{NanoSkill, Obstacle};
use crate::skills::{tidybot_execute_plan, ManipPrimitive, ReceptacleSpec, SortRule};

const OBSTACLES: &[Obstacle<'static>] = &[
    Obstacle {
        name: "Coffee Table",
        center: [0.550, 1.180],
        half: [0.420, 0.260],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Plastic Storage Box",
        center: [-0.680, 1.120],
        half: [0.230, 0.200],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Living Sofa",
        center: [0.000, -1.550],
        half: [0.800, 0.280],
        yaw_deg: 0.0,
    },
];

const COFFEE_TABLE: ReceptacleSpec<'static> = ReceptacleSpec {
    name: "Coffee Table",
    center_xy: [0.550, 1.180],
    size_xy: [0.840, 0.520],
    height_m: 0.440,
    approach_yaw_deg: 90.0,
    front_half_depth_m: 0.260,
    dock_standoff_m: 0.365,
    reach_x_m: 0.455,
};

const STORAGE_BOX: ReceptacleSpec<'static> = ReceptacleSpec {
    name: "Plastic Storage Box",
    center_xy: [-0.680, 1.120],
    size_xy: [0.460, 0.400],
    height_m: 0.220,
    approach_yaw_deg: 90.0,
    front_half_depth_m: 0.200,
    dock_standoff_m: 0.365,
    reach_x_m: 0.460,
};

const RULES: [SortRule<'static>; 4] = [
    SortRule {
        color: "red",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [0.480, 0.220],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(COFFEE_TABLE),
        slot_offset_m: 0.150,
        push_params: None,
    },
    SortRule {
        color: "blue",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [0.440, -0.340],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(COFFEE_TABLE),
        slot_offset_m: -0.150,
        push_params: None,
    },
    SortRule {
        color: "green",
        primitive: ManipPrimitive::Toss,
        search_hint_xy: [-0.500, 0.200],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(STORAGE_BOX),
        slot_offset_m: 0.080,
        push_params: None,
    },
    SortRule {
        color: "yellow",
        primitive: ManipPrimitive::Toss,
        search_hint_xy: [-0.460, -0.360],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(STORAGE_BOX),
        slot_offset_m: -0.080,
        push_params: None,
    },
];

fn settle(skill: &NanoSkill) -> Result<(), String> {
    skill.stop()?;
    skill.step(40)?;

    let state = skill.sense()?;
    if !state.wheel_guard_ok || state.peak_tilt_deg >= 5.0 {
        return Err(format!(
            "Wheel guard unsafe: tilt={:.2}deg, peak={:.2}deg",
            state.tilt_deg, state.peak_tilt_deg
        ));
    }

    if state.tilt_deg.abs() > 0.5 {
        skill.step(60)?;
    }

    Ok(())
}

fn stage_for_yellow(skill: &NanoSkill) -> Result<(), String> {
    skill.nav_posture()?;
    settle(skill)?;

    // Retreat along the box approach axis before turning.
    skill.turn_to_yaw(90.0, 0.35)?;
    skill.drive_distance(-0.200, 0.100)?;
    settle(skill)?;

    // Route through the clear central aisle, keeping the wheels
    // away from the remaining floor object.
    let obstacles = [
        Obstacle {
            name: "Coffee Table",
            center: [0.550, 1.180],
            half: [0.420, 0.260],
            yaw_deg: 0.0,
        },
        Obstacle {
            name: "Plastic Storage Box",
            center: [-0.680, 1.120],
            half: [0.230, 0.200],
            yaw_deg: 0.0,
        },
        Obstacle {
            name: "Living Sofa",
            center: [0.000, -1.550],
            half: [0.800, 0.280],
            yaw_deg: 0.0,
        },
        Obstacle {
            name: "Yellow Toy Block",
            center: RULES[3].search_hint_xy,
            half: [0.070, 0.070],
            yaw_deg: 0.0,
        },
    ];

    for goal in [[0.000, 0.120], [0.000, -0.120]] {
        let state = skill.sense()?;
        let start = [state.odometry.x_m, state.odometry.y_m];
        let path = skill.nav_plan(start, goal, &obstacles, 0.300, None)?;

        if !path.is_empty() {
            skill.follow_waypoints(&path, 0.120, 0.015)?;
        }

        settle(skill)?;
    }

    // Approach from the east with the target on the left-wrist side.
    // The reusable grasp skill performs the final live RGB alignment.
    skill.turn_to_yaw(180.0, 0.300)?;
    settle(skill)?;

    Ok(())
}

pub fn run(skill: &NanoSkill) -> Result<(), String> {
    // Preserve the successful first three manipulation sequences.
    tidybot_execute_plan(skill, OBSTACLES, &RULES[..3])?;

    // Avoid a direct approach from the storage box across the
    // yellow block's floor position.
    stage_for_yellow(skill)?;

    tidybot_execute_plan(skill, OBSTACLES, &RULES[3..])?;

    settle(skill)?;
    Ok(())
}