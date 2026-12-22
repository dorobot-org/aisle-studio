use crate::sdk::{NanoSkill, Obstacle};
use crate::skills::{
    tidybot_execute_plan, ManipPrimitive, ReceptacleSpec, SortRule,
};

const OBSTACLES: &[Obstacle<'static>] = &[
    Obstacle {
        name: "White Laundry Basket",
        center: [-0.550, 1.180],
        half: [0.260, 0.220],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Black Storage Box",
        center: [0.650, 1.180],
        half: [0.240, 0.210],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Living Sofa",
        center: [0.000, -1.350],
        half: [0.700, 0.280],
        yaw_deg: 0.0,
    },
];

const WHITE_LAUNDRY_BASKET: ReceptacleSpec<'static> = ReceptacleSpec {
    name: "White Laundry Basket",
    center_xy: [-0.550, 1.180],
    size_xy: [0.520, 0.440],
    height_m: 0.300,
    approach_yaw_deg: 90.0,
    front_half_depth_m: 0.220,
    dock_standoff_m: 0.365,
    reach_x_m: 0.455,
};

const LIVING_SOFA: ReceptacleSpec<'static> = ReceptacleSpec {
    name: "Living Sofa",
    center_xy: [0.000, -1.350],
    size_xy: [1.400, 0.560],
    height_m: 0.380,
    approach_yaw_deg: -90.0,
    front_half_depth_m: 0.280,
    dock_standoff_m: 0.365,
    reach_x_m: 0.455,
};

const BLACK_STORAGE_BOX: ReceptacleSpec<'static> = ReceptacleSpec {
    name: "Black Storage Box",
    center_xy: [0.650, 1.180],
    size_xy: [0.480, 0.420],
    height_m: 0.240,
    approach_yaw_deg: 90.0,
    front_half_depth_m: 0.210,
    dock_standoff_m: 0.365,
    reach_x_m: 0.460,
};

const RULES: [SortRule<'static>; 4] = [
    SortRule {
        color: "blue",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [-0.520, 0.240],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(WHITE_LAUNDRY_BASKET),
        slot_offset_m: 0.000,
        push_params: None,
    },
    SortRule {
        color: "purple",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [-0.380, -0.340],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(LIVING_SOFA),
        slot_offset_m: 0.000,
        push_params: None,
    },
    SortRule {
        color: "green",
        primitive: ManipPrimitive::Toss,
        search_hint_xy: [0.520, 0.240],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(BLACK_STORAGE_BOX),
        slot_offset_m: 0.080,
        push_params: None,
    },
    SortRule {
        color: "yellow",
        primitive: ManipPrimitive::Toss,
        search_hint_xy: [0.460, -0.320],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(BLACK_STORAGE_BOX),
        slot_offset_m: -0.080,
        push_params: None,
    },
];

fn settle(skill: &NanoSkill) -> Result<(), String> {
    skill.stop()?;
    skill.step(35)?;

    let state = skill.sense()?;
    if !state.wheel_guard_ok || state.peak_tilt_deg >= 5.0 {
        return Err(format!(
            "Wheel guard limit exceeded: tilt={:.2}, peak={:.2}",
            state.tilt_deg, state.peak_tilt_deg
        ));
    }

    if state.tilt_deg.abs() > 0.5 {
        skill.step(45)?;
        let state = skill.sense()?;
        if !state.wheel_guard_ok || state.peak_tilt_deg >= 5.0 {
            return Err("Wheel guard limit exceeded while settling".to_string());
        }
    }

    Ok(())
}

fn normalize_start(skill: &NanoSkill) -> Result<(), String> {
    skill.nav_posture()?;
    settle(skill)?;

    let initial = skill.sense()?;
    if initial.odometry.yaw_deg.abs() > 0.35 {
        skill.turn_to_yaw(0.0, 0.25)?;
        settle(skill)?;
    }

    for _ in 0..3 {
        let state = skill.sense()?;
        let odom = &state.odometry;
        let c = odom.yaw_rad.cos();
        let s = odom.yaw_rad.sin();

        let forward = -odom.x_m * c - odom.y_m * s;
        let lateral = odom.x_m * s - odom.y_m * c;

        if forward.abs() < 0.003 && lateral.abs() < 0.003 {
            break;
        }

        if forward.abs() >= 0.003 {
            skill.drive_distance(0.85 * forward, 0.055)?;
            skill.stop()?;
            skill.step(15)?;
        }

        if lateral.abs() >= 0.003 {
            skill.strafe_distance(0.85 * lateral, 0.055)?;
            skill.stop()?;
            skill.step(15)?;
        }
    }

    settle(skill)
}

fn refresh_hint(
    skill: &NanoSkill,
    color: &str,
    height: f64,
    previous: [f64; 2],
) -> Result<Option<[f64; 2]>, String> {
    let det = skill.perceive(&[color], height, &[(color, height)], false, false)?;

    if !det.wheel_guard_ok || det.peak_tilt_deg >= 5.0 {
        return Err(format!("Wheel guard limit exceeded while locating {}", color));
    }

    if det.held_in_left_wrist(color) {
        return Err(format!("{} is already held during grasp recovery", color));
    }

    if let Some(cube) = det.cube(color) {
        let [x, y] = cube.base_xy;
        let odom = &det.odometry;
        let c = odom.yaw_rad.cos();
        let s = odom.yaw_rad.sin();

        let world = [
            odom.x_m + c * x - s * y,
            odom.y_m + s * x + c * y,
        ];

        let dx = world[0] - previous[0];
        let dy = world[1] - previous[1];

        if world[0].is_finite()
            && world[1].is_finite()
            && dx * dx + dy * dy <= 0.45 * 0.45
        {
            return Ok(Some(world));
        }
    }

    Ok(None)
}

fn recover_grasp(
    skill: &NanoSkill,
    rule: &mut SortRule<'static>,
) -> Result<(), String> {
    settle(skill)?;

    skill.observe_posture()?;
    skill.step(35)?;

    let mut hint = refresh_hint(
        skill,
        rule.color,
        rule.obj_height_m,
        rule.search_hint_xy,
    )?;

    skill.nav_posture()?;
    settle(skill)?;

    let state = skill.sense()?;
    let odom = &state.odometry;
    let retreat = 0.100;
    let back = [
        odom.x_m - retreat * odom.yaw_rad.cos(),
        odom.y_m - retreat * odom.yaw_rad.sin(),
    ];

    let clear = OBSTACLES.iter().all(|obstacle| {
        let dx = ((back[0] - obstacle.center[0]).abs() - obstacle.half[0]).max(0.0);
        let dy = ((back[1] - obstacle.center[1]).abs() - obstacle.half[1]).max(0.0);
        dx * dx + dy * dy >= 0.36 * 0.36
    });

    if clear {
        skill.drive_distance(-retreat, 0.075)?;
        settle(skill)?;
    }

    skill.observe_posture()?;
    skill.step(40)?;

    if let Some(observed) = refresh_hint(
        skill,
        rule.color,
        rule.obj_height_m,
        rule.search_hint_xy,
    )? {
        hint = Some(observed);
    }

    if hint.is_none() {
        for pan in [-0.30, 0.30, 0.0] {
            skill.head_look(pan, -0.85)?;
            skill.step(25)?;

            hint = refresh_hint(
                skill,
                rule.color,
                rule.obj_height_m,
                rule.search_hint_xy,
            )?;

            if hint.is_some() {
                break;
            }
        }
    }

    if let Some(observed) = hint {
        rule.search_hint_xy = observed;
    }

    skill.nav_posture()?;
    settle(skill)
}

fn execute_rule(
    skill: &NanoSkill,
    mut rule: SortRule<'static>,
) -> Result<(), String> {
    for attempt in 0..3 {
        settle(skill)?;

        match tidybot_execute_plan(skill, OBSTACLES, std::slice::from_ref(&rule)) {
            Ok(()) => {
                settle(skill)?;
                return Ok(());
            }
            Err(error) => {
                if attempt == 2
                    || !error.contains("visual_servo_grasp")
                    || !error.contains("did not hold object")
                {
                    return Err(error);
                }

                recover_grasp(skill, &mut rule)?;
            }
        }
    }

    Err(format!("Grasp recovery exhausted for {}", rule.color))
}

pub fn run(skill: &NanoSkill) -> Result<(), String> {
    normalize_start(skill)?;

    for rule in RULES {
        execute_rule(skill, rule)?;
    }

    skill.stop()?;
    skill.step(60)?;
    settle(skill)?;

    Ok(())
}