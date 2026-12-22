use crate::sdk::{NanoSkill, Obstacle};
use crate::skills::{
    tidybot_execute_plan, ManipPrimitive, ReceptacleSpec, SortRule,
};

const OBSTACLES: &[Obstacle<'static>] = &[
    Obstacle {
        name: "Recycling Bin",
        center: [-0.660, 1.240],
        half: [0.220, 0.210],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Plastic Storage Box",
        center: [0.560, 1.240],
        half: [0.230, 0.210],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Black Storage Box",
        center: [-1.320, -0.100],
        half: [0.230, 0.240],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Wooden Drawer",
        center: [1.340, 0.050],
        half: [0.230, 0.310],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Living Sofa",
        center: [0.050, -1.400],
        half: [0.700, 0.280],
        yaw_deg: 0.0,
    },
];

const RULES: [SortRule<'static>; 5] = [
    SortRule {
        color: "cyan",
        primitive: ManipPrimitive::Toss,
        search_hint_xy: [-0.440, 0.420],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Recycling Bin",
            center_xy: [-0.660, 1.240],
            size_xy: [0.440, 0.420],
            height_m: 0.260,
            approach_yaw_deg: 90.0,
            front_half_depth_m: 0.210,
            dock_standoff_m: 0.365,
            reach_x_m: 0.460,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
    SortRule {
        color: "yellow",
        primitive: ManipPrimitive::Toss,
        search_hint_xy: [0.380, 0.420],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Plastic Storage Box",
            center_xy: [0.560, 1.240],
            size_xy: [0.460, 0.420],
            height_m: 0.220,
            approach_yaw_deg: 90.0,
            front_half_depth_m: 0.210,
            dock_standoff_m: 0.365,
            reach_x_m: 0.460,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
    SortRule {
        color: "green",
        primitive: ManipPrimitive::Toss,
        search_hint_xy: [-0.500, -0.180],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Black Storage Box",
            center_xy: [-1.320, -0.100],
            size_xy: [0.460, 0.480],
            height_m: 0.240,
            approach_yaw_deg: 180.0,
            front_half_depth_m: 0.230,
            dock_standoff_m: 0.365,
            reach_x_m: 0.460,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
    SortRule {
        color: "red",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [0.580, -0.080],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Wooden Drawer",
            center_xy: [1.340, 0.050],
            size_xy: [0.460, 0.620],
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
        color: "blue",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [0.060, -0.540],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Living Sofa",
            center_xy: [0.050, -1.400],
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
    tidybot_execute_plan(skill, OBSTACLES, &RULES)
}