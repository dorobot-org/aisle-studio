use crate::sdk::{NanoSkill, Obstacle};
use crate::skills::{
    tidybot_execute_plan, ManipPrimitive, ReceptacleSpec, SortRule,
};

const OBSTACLES: &[Obstacle<'static>] = &[
    Obstacle {
        name: "Coffee Table",
        center: [0.420, 1.220],
        half: [0.410, 0.250],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Trash Can",
        center: [-1.280, 0.520],
        half: [0.200, 0.220],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Recycling Bin",
        center: [-1.280, -0.480],
        half: [0.200, 0.220],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Black Storage Box",
        center: [1.320, -0.100],
        half: [0.220, 0.230],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Living Sofa",
        center: [0.000, -1.550],
        half: [0.750, 0.260],
        yaw_deg: 0.0,
    },
];

const RULES: [SortRule<'static>; 4] = [
    SortRule {
        color: "red",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [0.460, 0.280],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Coffee Table",
            center_xy: [0.420, 1.220],
            size_xy: [0.820, 0.500],
            height_m: 0.440,
            approach_yaw_deg: 90.0,
            front_half_depth_m: 0.250,
            dock_standoff_m: 0.365,
            reach_x_m: 0.455,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
    SortRule {
        color: "yellow",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [-0.450, 0.340],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Trash Can",
            center_xy: [-1.280, 0.520],
            size_xy: [0.400, 0.440],
            height_m: 0.260,
            approach_yaw_deg: 180.0,
            front_half_depth_m: 0.200,
            dock_standoff_m: 0.365,
            reach_x_m: 0.455,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
    SortRule {
        color: "cyan",
        primitive: ManipPrimitive::Toss,
        search_hint_xy: [-0.460, -0.340],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Recycling Bin",
            center_xy: [-1.280, -0.480],
            size_xy: [0.400, 0.440],
            height_m: 0.260,
            approach_yaw_deg: 180.0,
            front_half_depth_m: 0.200,
            dock_standoff_m: 0.365,
            reach_x_m: 0.460,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
    SortRule {
        color: "purple",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [0.480, -0.300],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Black Storage Box",
            center_xy: [1.320, -0.100],
            size_xy: [0.440, 0.460],
            height_m: 0.240,
            approach_yaw_deg: 0.0,
            front_half_depth_m: 0.220,
            dock_standoff_m: 0.365,
            reach_x_m: 0.455,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
];

pub fn run(skill: &NanoSkill) -> Result<(), String> {
    tidybot_execute_plan(skill, OBSTACLES, &RULES)
}