use crate::sdk::{NanoSkill, Obstacle};
use crate::skills::{tidybot_execute_plan, ManipPrimitive, ReceptacleSpec, SortRule};

const OBSTACLES: &[Obstacle<'static>] = &[
    Obstacle {
        name: "Coffee Table",
        center: [0.150, 1.180],
        half: [0.430, 0.260],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Kitchen Sideboard",
        center: [1.480, -0.050],
        half: [0.250, 0.430],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Living Sofa",
        center: [-1.450, 0.200],
        half: [0.260, 0.650],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Center Ottoman",
        center: [1.120, 0.860],
        half: [0.160, 0.160],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "TV Console",
        center: [-0.950, -1.250],
        half: [0.460, 0.180],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Laundry Zone Backstop",
        center: [1.680, -0.860],
        half: [0.060, 0.360],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Blue Toy Block",
        center: [-0.450, 0.260],
        half: [0.070, 0.070],
        yaw_deg: 0.0,
    },
];

const COFFEE_TABLE: ReceptacleSpec<'static> = ReceptacleSpec {
    name: "Coffee Table",
    center_xy: [0.150, 1.180],
    size_xy: [0.860, 0.520],
    height_m: 0.440,
    approach_yaw_deg: 90.0,
    front_half_depth_m: 0.260,
    dock_standoff_m: 0.365,
    reach_x_m: 0.455,
};

const SIDEBOARD: ReceptacleSpec<'static> = ReceptacleSpec {
    name: "Kitchen Sideboard",
    center_xy: [1.480, -0.050],
    size_xy: [0.500, 0.860],
    height_m: 0.440,
    approach_yaw_deg: 0.0,
    front_half_depth_m: 0.250,
    dock_standoff_m: 0.365,
    reach_x_m: 0.455,
};

const RED_RULE: SortRule<'static> = SortRule {
    color: "red",
    primitive: ManipPrimitive::Place,
    search_hint_xy: [0.420, 0.240],
    obj_width_m: 0.040,
    obj_height_m: 0.040,
    receptacle: Some(SIDEBOARD),
    slot_offset_m: 0.290,
    push_params: None,
};

const GREEN_RULE: SortRule<'static> = SortRule {
    color: "green",
    primitive: ManipPrimitive::Place,
    search_hint_xy: [0.540, -0.220],
    obj_width_m: 0.040,
    obj_height_m: 0.040,
    receptacle: Some(COFFEE_TABLE),
    slot_offset_m: -0.120,
    push_params: None,
};

const PURPLE_RULE: SortRule<'static> = SortRule {
    color: "purple",
    primitive: ManipPrimitive::Place,
    search_hint_xy: [-0.580, -0.420],
    obj_width_m: 0.040,
    obj_height_m: 0.040,
    receptacle: Some(COFFEE_TABLE),
    slot_offset_m: 0.120,
    push_params: None,
};

const YELLOW_RULE: SortRule<'static> = SortRule {
    color: "yellow",
    primitive: ManipPrimitive::Push,
    search_hint_xy: [0.380, -0.780],
    obj_width_m: 0.110,
    obj_height_m: 0.100,
    receptacle: None,
    slot_offset_m: 0.0,
    push_params: Some((0.0, 0.500, 0.800)),
};

fn check_support(skill: &NanoSkill) -> Result<(), String> {
    let state = skill.sense()?;
    if !state.wheel_guard_ok
        || state.tilt_deg.abs() >= 5.0
        || state.peak_tilt_deg >= 5.0
    {
        return Err(format!(
            "Unsafe wheel support: tilt={:.2}, peak={:.2}",
            state.tilt_deg, state.peak_tilt_deg
        ));
    }
    Ok(())
}

fn stage(
    skill: &NanoSkill,
    target: [f64; 2],
    yaw_deg: f64,
) -> Result<(), String> {
    skill.nav_posture()?;
    let state = skill.sense()?;
    let start = [state.odometry.x_m, state.odometry.y_m];
    let dx = target[0] - start[0];
    let dy = target[1] - start[1];

    if dx * dx + dy * dy > 0.020 * 0.020 {
        let path = skill.nav_plan(start, target, OBSTACLES, 0.230, None)?;
        if path.is_empty() {
            return Err(format!(
                "No staging path from [{:.3}, {:.3}] to [{:.3}, {:.3}]",
                start[0], start[1], target[0], target[1]
            ));
        }
        skill.follow_waypoints(&path, 0.150, 0.015)?;
        skill.stop()?;
    }

    skill.turn_to_yaw(yaw_deg, 0.500)?;
    skill.stop()?;
    skill.step(20)?;
    check_support(skill)
}

pub fn run(skill: &NanoSkill) -> Result<(), String> {
    skill.stop()?;
    check_support(skill)?;

    // Remove the red block first, freeing the northbound delivery corridor.
    // The northern sideboard slot keeps the carry path clear of the tin.
    stage(skill, [0.000, 0.040], 25.0)?;
    tidybot_execute_plan(skill, OBSTACLES, &[RED_RULE])?;
    check_support(skill)?;

    // Return west above the tin before beginning its RGB-guided pickup.
    // The eastern coffee-table slot leaves the central approach open.
    stage(skill, [0.080, 0.120], -36.0)?;
    tidybot_execute_plan(skill, OBSTACLES, &[GREEN_RULE])?;
    check_support(skill)?;

    // Approach the pet toy from the southeast of the protected play mat.
    // Both deliveries use separate slots on the same physical table.
    stage(skill, [0.000, -0.180], -157.5)?;
    tidybot_execute_plan(skill, OBSTACLES, &[PURPLE_RULE])?;
    check_support(skill)?;

    // Traverse the cleared center before aligning west of the heavy crate.
    stage(skill, [0.000, -0.350], -90.0)?;
    stage(skill, [-0.100, -0.780], 0.0)?;
    tidybot_execute_plan(skill, OBSTACLES, &[YELLOW_RULE])?;

    skill.stop()?;
    skill.step(30)?;
    check_support(skill)
}