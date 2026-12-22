use crate::sdk::{NanoSkill, Obstacle};
use crate::skills::{
    tidybot_execute_plan, ManipPrimitive, ReceptacleSpec, SortRule,
};

const OBSTACLES: &[Obstacle<'static>] = &[
    Obstacle {
        name: "Wooden Drawer",
        center: [1.340, 0.050],
        half: [0.230, 0.310],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Black Storage Box",
        center: [-0.650, 1.240],
        half: [0.230, 0.220],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "White Laundry Basket",
        center: [0.550, 1.240],
        half: [0.240, 0.230],
        yaw_deg: 0.0,
    },
    Obstacle {
        name: "Seagrass Laundry Basket",
        center: [-1.320, -0.150],
        half: [0.240, 0.280],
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
    // Red Baseball Cap -> Wooden Drawer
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
    // Cyan Dress Sock -> White Laundry Basket
    SortRule {
        color: "cyan",
        primitive: ManipPrimitive::Toss,
        search_hint_xy: [0.380, 0.420],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "White Laundry Basket",
            center_xy: [0.550, 1.240],
            size_xy: [0.480, 0.460],
            height_m: 0.300,
            approach_yaw_deg: 90.0,
            front_half_depth_m: 0.230,
            dock_standoff_m: 0.365,
            reach_x_m: 0.460,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
    // Blue Running Shoe -> Black Storage Box
    SortRule {
        color: "blue",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [-0.440, 0.420],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Black Storage Box",
            center_xy: [-0.650, 1.240],
            size_xy: [0.460, 0.440],
            height_m: 0.240,
            approach_yaw_deg: 90.0,
            front_half_depth_m: 0.220,
            dock_standoff_m: 0.365,
            reach_x_m: 0.455,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
    // Green Cotton Shirt -> Seagrass Laundry Basket
    SortRule {
        color: "green",
        primitive: ManipPrimitive::Place,
        search_hint_xy: [-0.500, -0.180],
        obj_width_m: 0.040,
        obj_height_m: 0.040,
        receptacle: Some(ReceptacleSpec {
            name: "Seagrass Laundry Basket",
            center_xy: [-1.320, -0.150],
            size_xy: [0.480, 0.560],
            height_m: 0.300,
            approach_yaw_deg: 180.0,
            front_half_depth_m: 0.240,
            dock_standoff_m: 0.365,
            reach_x_m: 0.455,
        }),
        slot_offset_m: 0.0,
        push_params: None,
    },
    // Purple Plush Dog -> Living Sofa
    SortRule {
        color: "purple",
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