use crate::sdk::{NanoSkill, Obstacle};
use crate::skills::{
    tidybot_execute_plan, ManipPrimitive, ReceptacleSpec, SortRule,
};

const OBSTACLES: &[Obstacle<'static>] = &[
    Obstacle {
        name: "Plastic Storage Box",
        center: [1.320, 0.420],
        half: [0.220, 0.220],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Wooden Drawer",
        center: [1.320, -0.520],
        half: [0.230, 0.280],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Bedroom Chair",
        center: [-1.280, 0.150],
        half: [0.270, 0.280],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Living Sofa",
        center: [0.000, -1.380],
        half: [0.700, 0.280],
        yaw_deg: 0.0,
    },
];

const RULES: [SortRule<'static>; 4] = [
    SortRule {
        color: "blue",
        primitive: ManipPrimitive::Toss,
        search_hint_xy: [0.460, 0.360],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Plastic Storage Box",
            center_xy: [1.320, 0.420],
            size_xy: [0.440, 0.440],
            height_m: 0.220,
            approach_yaw_deg: 0.0,
            front_half_depth_m: 0.220,
            dock_standoff_m: 0.365,
            reach_x_m: 0.460,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
    SortRule {
        color: "yellow",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [0.440, -0.360],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Wooden Drawer",
            center_xy: [1.320, -0.520],
            size_xy: [0.460, 0.560],
            height_m: 0.360,
            approach_yaw_deg: 0.0,
            front_half_depth_m: 0.230,
            dock_standoff_m: 0.365,
            reach_x_m: 0.455,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
    SortRule {
        color: "red",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [-0.460, 0.300],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Bedroom Chair",
            center_xy: [-1.280, 0.150],
            size_xy: [0.540, 0.560],
            height_m: 0.400,
            approach_yaw_deg: 180.0,
            front_half_depth_m: 0.270,
            dock_standoff_m: 0.365,
            reach_x_m: 0.455,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
    SortRule {
        color: "purple",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [-0.420, -0.360],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Living Sofa",
            center_xy: [0.000, -1.380],
            size_xy: [1.400, 0.560],
            height_m: 0.380,
            approach_yaw_deg: -90.0,
            front_half_depth_m: 0.280,
            dock_standoff_m: 0.365,
            reach_x_m: 0.455,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
];

pub fn run(skill: &NanoSkill) -> Result<(), String> {
    tidybot_execute_plan(skill, OBSTACLES, &RULES)?;
    skill.stop()?;
    Ok(())
}