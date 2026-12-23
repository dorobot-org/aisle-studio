//! TidyBot Rigid & Soft Object Library for Nexus 3D (`dorobot-nexus-native`).
//!
//! Provides:
//! 1. First-class multi-shape physics primitives (`Box`, `Cylinder`, `Sphere`, `Capsule`,
//!    `HollowBin`, `Mesh`, and `SoftCloth` articulated deformable garments).
//! 2. Built-in procedural TidyBot household object library (soda cans, water bottles, snack tins,
//!    mugs, bowls, apples/balls, hardcover books, rolled socks, sneakers, hollow laundry baskets,
//!    recycling bins, storage crates, and articulated soft garments: T-shirt, towel, jeans).
//! 3. External `.glb` / `.gltf` / `.obj` rigid-body mesh loader (YCB / GSO / Objaverse compatible)
//!    with automatic bounding-box scaling and vertex color preservation.
//! 4. Real-time smooth cloth mesh skinning from articulated Nexus `SoftCloth` node grids.

use crate::{NexusBoxCollider, NexusEnvMesh, NexusEnvironment};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::f32::consts::TAU;
use std::fs;
use std::path::Path;

/// Physical & geometric collider kind supported natively by Nexus 3D (`nexus_rbd3d 0.4.0`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NexusObjectShape {
    #[default]
    Box,
    /// Upright cylinder along +Z (soda cans, snack tins, bottles, mugs).
    Cylinder,
    /// Analytic sphere (apples, pet balls, plush balls).
    Sphere,
    /// Horizontal rounded capsule along +X (rolled socks, bananas, handles).
    Capsule,
    /// Open-top 5-wall hollow container (bottom + 4 thin side walls) so dropped/tossed
    /// objects fall INSIDE the basket and are retained by its walls.
    HollowBin,
    /// Arbitrary `.glb`/`.obj` or procedural mesh (`convex_hull` when dynamic, `trimesh` when static).
    Mesh,
    /// Articulated deformable cloth (`cols x rows` light patches linked by compliant
    /// spherical joints in `nexus_rbd3d`, skinned smoothly into a continuous draping surface).
    SoftCloth,
}

impl NexusObjectShape {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Box => "box",
            Self::Cylinder => "cylinder",
            Self::Sphere => "sphere",
            Self::Capsule => "capsule",
            Self::HollowBin => "hollow_bin",
            Self::Mesh => "mesh",
            Self::SoftCloth => "soft_cloth",
        }
    }

    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "box" | "cube" | "cuboid" => Some(Self::Box),
            "cylinder" | "can" | "bottle" | "tin" | "mug" => Some(Self::Cylinder),
            "sphere" | "ball" => Some(Self::Sphere),
            "capsule" | "sock" | "roll" => Some(Self::Capsule),
            "hollow_bin" | "hollow-bin" | "bin" | "basket" | "crate_hollow" => {
                Some(Self::HollowBin)
            }
            "mesh" | "glb" | "obj" | "custom" => Some(Self::Mesh),
            "soft_cloth" | "soft-cloth" | "cloth" | "garment" | "towel" | "fabric" => {
                Some(Self::SoftCloth)
            }
            _ => None,
        }
    }
}

/// Live articulated cloth node grid snapshot (`cols x rows` world-space centers in Z-up meters).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiveClothState {
    pub name: String,
    pub grid: [u8; 2],
    pub thickness_m: f32,
    pub nodes: Vec<[f32; 3]>,
}

/// Metadata entry for a built-in TidyBot rigid or soft household object.
#[derive(Clone, Debug)]
pub struct ObjectLibraryPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub label_zh: &'static str,
    pub category: &'static str,
    pub shape: NexusObjectShape,
    pub default_dims_m: [f64; 3],
    pub default_color: &'static str,
    pub mass_kg: f32,
    pub friction: f32,
    pub movable: bool,
    pub grasp_width_m: f64,
    pub cloth_grid: Option<[u8; 2]>,
}

/// Built-in TidyBot Household Object Library (zero external binary files required).
pub const BUILTIN_OBJECT_LIBRARY: &[ObjectLibraryPreset] = &[
    ObjectLibraryPreset {
        id: "soda_can",
        label: "Soda Can",
        label_zh: "易拉罐",
        category: "drinkware",
        shape: NexusObjectShape::Cylinder,
        default_dims_m: [0.052, 0.052, 0.095],
        default_color: "#24B852",
        mass_kg: 0.12,
        friction: 0.90,
        movable: true,
        grasp_width_m: 0.052,
        cloth_grid: None,
    },
    ObjectLibraryPreset {
        id: "water_bottle",
        label: "Water Bottle",
        label_zh: "矿泉水瓶",
        category: "drinkware",
        shape: NexusObjectShape::Cylinder,
        default_dims_m: [0.054, 0.054, 0.135],
        default_color: "#38BDF8",
        mass_kg: 0.15,
        friction: 0.85,
        movable: true,
        grasp_width_m: 0.054,
        cloth_grid: None,
    },
    ObjectLibraryPreset {
        id: "snack_tin",
        label: "Snack Tin",
        label_zh: "零食罐",
        category: "food",
        shape: NexusObjectShape::Cylinder,
        default_dims_m: [0.048, 0.048, 0.078],
        default_color: "#1CC844",
        mass_kg: 0.11,
        friction: 0.92,
        movable: true,
        grasp_width_m: 0.048,
        cloth_grid: None,
    },
    ObjectLibraryPreset {
        id: "ceramic_mug",
        label: "Ceramic Mug",
        label_zh: "马克杯",
        category: "drinkware",
        shape: NexusObjectShape::Cylinder,
        default_dims_m: [0.058, 0.058, 0.075],
        default_color: "#E2E8F0",
        mass_kg: 0.18,
        friction: 0.88,
        movable: true,
        grasp_width_m: 0.058,
        cloth_grid: None,
    },
    ObjectLibraryPreset {
        id: "bowl",
        label: "Dining Bowl",
        label_zh: "餐碗",
        category: "drinkware",
        shape: NexusObjectShape::Mesh,
        default_dims_m: [0.078, 0.078, 0.046],
        default_color: "#F8FAFC",
        mass_kg: 0.14,
        friction: 0.85,
        movable: true,
        grasp_width_m: 0.068,
        cloth_grid: None,
    },
    ObjectLibraryPreset {
        id: "apple",
        label: "Apple / Fruit",
        label_zh: "苹果",
        category: "food",
        shape: NexusObjectShape::Sphere,
        default_dims_m: [0.054, 0.054, 0.054],
        default_color: "#E12D39",
        mass_kg: 0.11,
        friction: 0.95,
        movable: true,
        grasp_width_m: 0.054,
        cloth_grid: None,
    },
    ObjectLibraryPreset {
        id: "pet_ball",
        label: "Pet Toy Ball",
        label_zh: "宠物玩具球",
        category: "toys",
        shape: NexusObjectShape::Sphere,
        default_dims_m: [0.052, 0.052, 0.052],
        default_color: "#9B28E0",
        mass_kg: 0.08,
        friction: 0.95,
        movable: true,
        grasp_width_m: 0.052,
        cloth_grid: None,
    },
    ObjectLibraryPreset {
        id: "hardcover_book",
        label: "Hardcover Book",
        label_zh: "精装书",
        category: "household",
        shape: NexusObjectShape::Box,
        default_dims_m: [0.068, 0.050, 0.026],
        default_color: "#2563EB",
        mass_kg: 0.14,
        friction: 0.90,
        movable: true,
        grasp_width_m: 0.050,
        cloth_grid: None,
    },
    ObjectLibraryPreset {
        id: "rolled_sock",
        label: "Rolled Sock",
        label_zh: "袜子卷",
        category: "clothing",
        shape: NexusObjectShape::Capsule,
        default_dims_m: [0.080, 0.042, 0.042],
        default_color: "#C822C8",
        mass_kg: 0.06,
        friction: 1.05,
        movable: true,
        grasp_width_m: 0.042,
        cloth_grid: None,
    },
    ObjectLibraryPreset {
        id: "sneaker",
        label: "Slipper / Sneaker",
        label_zh: "运动鞋/拖鞋",
        category: "clothing",
        shape: NexusObjectShape::Mesh,
        default_dims_m: [0.115, 0.056, 0.048],
        default_color: "#F97316",
        mass_kg: 0.16,
        friction: 0.95,
        movable: true,
        grasp_width_m: 0.056,
        cloth_grid: None,
    },
    ObjectLibraryPreset {
        id: "toy_block",
        label: "Toy Block",
        label_zh: "玩具积木",
        category: "toys",
        shape: NexusObjectShape::Box,
        default_dims_m: [0.042, 0.042, 0.042],
        default_color: "#EE221C",
        mass_kg: 0.08,
        friction: 0.92,
        movable: true,
        grasp_width_m: 0.042,
        cloth_grid: None,
    },
    ObjectLibraryPreset {
        id: "tshirt_cloth",
        label: "Soft T-Shirt (Cloth)",
        label_zh: "柔软 T 恤（布料）",
        category: "clothing",
        shape: NexusObjectShape::SoftCloth,
        default_dims_m: [0.14, 0.12, 0.016],
        default_color: "#38BDF8",
        mass_kg: 0.09,
        friction: 1.25,
        movable: true,
        grasp_width_m: 0.044,
        cloth_grid: Some([3, 3]),
    },
    ObjectLibraryPreset {
        id: "towel_cloth",
        label: "Soft Towel (Cloth)",
        label_zh: "柔软毛巾（布料）",
        category: "clothing",
        shape: NexusObjectShape::SoftCloth,
        default_dims_m: [0.15, 0.12, 0.014],
        default_color: "#F5D818",
        mass_kg: 0.08,
        friction: 1.25,
        movable: true,
        grasp_width_m: 0.046,
        cloth_grid: Some([3, 3]),
    },
    ObjectLibraryPreset {
        id: "jeans_cloth",
        label: "Soft Jeans (Cloth)",
        label_zh: "柔软牛仔裤（布料）",
        category: "clothing",
        shape: NexusObjectShape::SoftCloth,
        default_dims_m: [0.15, 0.11, 0.018],
        default_color: "#2563EB",
        mass_kg: 0.12,
        friction: 1.25,
        movable: true,
        grasp_width_m: 0.044,
        cloth_grid: Some([3, 3]),
    },
    ObjectLibraryPreset {
        id: "laundry_basket",
        label: "Hollow Laundry Basket",
        label_zh: "空心洗衣篮",
        category: "receptacle",
        shape: NexusObjectShape::HollowBin,
        default_dims_m: [0.56, 0.44, 0.28],
        default_color: "#CCA370",
        mass_kg: 2.0,
        friction: 0.90,
        movable: false,
        grasp_width_m: 0.0,
        cloth_grid: None,
    },
    ObjectLibraryPreset {
        id: "recycling_bin",
        label: "Hollow Recycling Bin",
        label_zh: "空心回收箱",
        category: "receptacle",
        shape: NexusObjectShape::HollowBin,
        default_dims_m: [0.46, 0.42, 0.26],
        default_color: "#6E8EA8",
        mass_kg: 2.0,
        friction: 0.90,
        movable: false,
        grasp_width_m: 0.0,
        cloth_grid: None,
    },
    ObjectLibraryPreset {
        id: "storage_crate",
        label: "Hollow Storage Crate",
        label_zh: "空心收纳箱",
        category: "receptacle",
        shape: NexusObjectShape::HollowBin,
        default_dims_m: [0.38, 0.34, 0.22],
        default_color: "#E4E6EC",
        mass_kg: 1.5,
        friction: 0.90,
        movable: false,
        grasp_width_m: 0.0,
        cloth_grid: None,
    },
];

pub fn lookup_preset(asset_id: &str) -> Option<&'static ObjectLibraryPreset> {
    let key = asset_id.trim();
    if key.is_empty() {
        return None;
    }
    BUILTIN_OBJECT_LIBRARY
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(key))
}

/// Builds the 5 thin-wall sub-colliders (bottom floor + 4 perimeter walls) for an open-top
/// `HollowBin`, in local object coordinates where `z=0` is the bottom of the bin.
pub fn hollow_bin_colliders(dims_m: [f64; 3], wall_t: f64) -> Vec<NexusBoxCollider> {
    let dx = dims_m[0].max(0.08);
    let dy = dims_m[1].max(0.08);
    let dz = dims_m[2].max(0.06);
    let wt = wall_t.clamp(0.012, (dx.min(dy) * 0.18).max(0.014));
    let ft = wt.min(dz * 0.28);
    let inner_dy = (dy - 2.0 * wt).max(0.02);
    vec![
        NexusBoxCollider {
            name: "bin_floor".into(),
            center_m: [0.0, 0.0, ft * 0.5],
            size_m: [dx, dy, ft],
        },
        NexusBoxCollider {
            name: "wall_north".into(),
            center_m: [0.0, (dy - wt) * 0.5, dz * 0.5],
            size_m: [dx, wt, dz],
        },
        NexusBoxCollider {
            name: "wall_south".into(),
            center_m: [0.0, -(dy - wt) * 0.5, dz * 0.5],
            size_m: [dx, wt, dz],
        },
        NexusBoxCollider {
            name: "wall_east".into(),
            center_m: [(dx - wt) * 0.5, 0.0, dz * 0.5],
            size_m: [wt, inner_dy, dz],
        },
        NexusBoxCollider {
            name: "wall_west".into(),
            center_m: [-(dx - wt) * 0.5, 0.0, dz * 0.5],
            size_m: [wt, inner_dy, dz],
        },
    ]
}

fn parse_rgb_hex(raw: Option<&str>) -> [u8; 3] {
    let Some(s) = raw.map(str::trim) else {
        return [160, 170, 185];
    };
    let h = s.strip_prefix('#').unwrap_or(s);
    if h.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&h[0..2], 16),
            u8::from_str_radix(&h[2..4], 16),
            u8::from_str_radix(&h[4..6], 16),
        ) {
            return [r, g, b];
        }
    }
    match s.to_ascii_lowercase().as_str() {
        "red" => [228, 56, 48],
        "blue" => [44, 108, 232],
        "green" => [44, 188, 88],
        "yellow" => [238, 200, 36],
        "purple" => [162, 62, 224],
        "cyan" => [34, 198, 218],
        "orange" => [240, 128, 40],
        "white" => [232, 236, 242],
        _ => [160, 170, 185],
    }
}

fn shade(c: [u8; 3], factor: f32) -> [u8; 3] {
    [
        ((c[0] as f32) * factor).clamp(0.0, 255.0) as u8,
        ((c[1] as f32) * factor).clamp(0.0, 255.0) as u8,
        ((c[2] as f32) * factor).clamp(0.0, 255.0) as u8,
    ]
}

fn push_box_to_mesh(
    out: &mut NexusEnvMesh,
    center: [f32; 3],
    size: [f32; 3],
    color: [u8; 3],
) {
    let hx = size[0] * 0.5;
    let hy = size[1] * 0.5;
    let hz = size[2] * 0.5;
    let [cx, cy, cz] = center;
    let corners = [
        [cx - hx, cy - hy, cz - hz],
        [cx + hx, cy - hy, cz - hz],
        [cx + hx, cy + hy, cz - hz],
        [cx - hx, cy + hy, cz - hz],
        [cx - hx, cy - hy, cz + hz],
        [cx + hx, cy - hy, cz + hz],
        [cx + hx, cy + hy, cz + hz],
        [cx - hx, cy + hy, cz + hz],
    ];
    let base = out.vertices.len() as u32;
    out.vertices.extend_from_slice(&corners);
    let faces = [
        [4, 5, 6, 7], // +Z
        [0, 3, 2, 1], // -Z
        [1, 2, 6, 5], // +X
        [0, 4, 7, 3], // -X
        [3, 7, 6, 2], // +Y
        [0, 1, 5, 4], // -Y
    ];
    for [a, b, c, d] in faces {
        out.triangles.push([base + a, base + b, base + c]);
        out.colors.push(color);
        out.triangles.push([base + a, base + c, base + d]);
        out.colors.push(color);
    }
}

fn push_cylinder_to_mesh(
    out: &mut NexusEnvMesh,
    center: [f32; 3],
    r_bot: f32,
    r_top: f32,
    height: f32,
    segs: usize,
    side_col: [u8; 3],
    cap_col: [u8; 3],
) {
    let segs = segs.max(8);
    let [cx, cy, cz] = center;
    let z0 = cz - height * 0.5;
    let z1 = cz + height * 0.5;
    let base = out.vertices.len() as u32;
    for i in 0..segs {
        let ang = TAU * (i as f32) / (segs as f32);
        let (s, c) = ang.sin_cos();
        out.vertices.push([cx + r_bot * c, cy + r_bot * s, z0]);
        out.vertices.push([cx + r_top * c, cy + r_top * s, z1]);
    }
    let bot_c = out.vertices.len() as u32;
    out.vertices.push([cx, cy, z0]);
    let top_c = out.vertices.len() as u32;
    out.vertices.push([cx, cy, z1]);

    for i in 0..segs {
        let j = (i + 1) % segs;
        let b0 = base + (2 * i) as u32;
        let t0 = b0 + 1;
        let b1 = base + (2 * j) as u32;
        let t1 = b1 + 1;
        out.triangles.push([b0, b1, t1]);
        out.colors.push(side_col);
        out.triangles.push([b0, t1, t0]);
        out.colors.push(side_col);

        out.triangles.push([top_c, t0, t1]);
        out.colors.push(cap_col);
        out.triangles.push([bot_c, b1, b0]);
        out.colors.push(shade(cap_col, 0.85));
    }
}

fn push_sphere_to_mesh(
    out: &mut NexusEnvMesh,
    center: [f32; 3],
    rx: f32,
    ry: f32,
    rz: f32,
    rings: usize,
    sectors: usize,
    col: [u8; 3],
) {
    let rings = rings.max(6);
    let sectors = sectors.max(10);
    let [cx, cy, cz] = center;
    let base = out.vertices.len() as u32;
    for r in 0..=rings {
        let phi = std::f32::consts::PI * (r as f32) / (rings as f32);
        let (sp, cp) = phi.sin_cos();
        for s in 0..sectors {
            let th = TAU * (s as f32) / (sectors as f32);
            let (st, ct) = th.sin_cos();
            out.vertices
                .push([cx + rx * sp * ct, cy + ry * sp * st, cz + rz * cp]);
        }
    }
    for r in 0..rings {
        for s in 0..sectors {
            let s1 = (s + 1) % sectors;
            let a = base + (r * sectors + s) as u32;
            let b = base + (r * sectors + s1) as u32;
            let c = base + ((r + 1) * sectors + s) as u32;
            let d = base + ((r + 1) * sectors + s1) as u32;
            if r > 0 {
                out.triangles.push([a, c, b]);
                out.colors.push(col);
            }
            if r + 1 < rings {
                out.triangles.push([b, c, d]);
                out.colors.push(col);
            }
        }
    }
}

fn push_capsule_x_to_mesh(
    out: &mut NexusEnvMesh,
    dims: [f32; 3],
    col: [u8; 3],
    band_col: [u8; 3],
) {
    let r = (dims[1].min(dims[2]) * 0.5).max(0.006);
    let half_seg = ((dims[0] * 0.5) - r).max(0.002);
    let segs = 16usize;
    let base = out.vertices.len() as u32;
    for i in 0..segs {
        let ang = TAU * (i as f32) / (segs as f32);
        let (s, c) = ang.sin_cos();
        out.vertices.push([-half_seg, r * c, r * s]);
        out.vertices.push([half_seg, r * c, r * s]);
    }
    for i in 0..segs {
        let j = (i + 1) % segs;
        let a0 = base + (2 * i) as u32;
        let b0 = a0 + 1;
        let a1 = base + (2 * j) as u32;
        let b1 = a1 + 1;
        out.triangles.push([a0, b0, b1]);
        out.colors.push(col);
        out.triangles.push([a0, b1, a1]);
        out.colors.push(col);
    }
    push_sphere_to_mesh(out, [-half_seg, 0.0, 0.0], r, r, r, 6, 14, col);
    push_sphere_to_mesh(out, [half_seg, 0.0, 0.0], r, r, r, 6, 14, band_col);
}

/// Generates a crisp, centered Z-up procedural 3D visual mesh for a TidyBot preset or shape.
pub fn generate_procedural_mesh(
    shape: NexusObjectShape,
    asset_id: Option<&str>,
    dims_m: [f64; 3],
    color_hex: Option<&str>,
) -> Option<NexusEnvMesh> {
    let dx = dims_m[0].max(0.01) as f32;
    let dy = dims_m[1].max(0.01) as f32;
    let dz = dims_m[2].max(0.01) as f32;
    let col = parse_rgb_hex(color_hex);
    let mut mesh = NexusEnvMesh::default();
    let aid = asset_id.unwrap_or("").to_ascii_lowercase();

    match aid.as_str() {
        "water_bottle" => {
            let r = dx.min(dy) * 0.5;
            let body_h = dz * 0.66;
            let shoulder_h = dz * 0.16;
            let neck_h = dz * 0.10;
            let cap_h = dz * 0.08;
            let z_bot = -dz * 0.5;
            push_cylinder_to_mesh(
                &mut mesh,
                [0.0, 0.0, z_bot + body_h * 0.5],
                r,
                r,
                body_h,
                20,
                col,
                shade(col, 0.85),
            );
            push_cylinder_to_mesh(
                &mut mesh,
                [0.0, 0.0, z_bot + body_h + shoulder_h * 0.5],
                r,
                r * 0.42,
                shoulder_h,
                20,
                shade(col, 1.08),
                shade(col, 1.08),
            );
            push_cylinder_to_mesh(
                &mut mesh,
                [0.0, 0.0, z_bot + body_h + shoulder_h + neck_h * 0.5],
                r * 0.40,
                r * 0.40,
                neck_h,
                16,
                [215, 226, 236],
                [215, 226, 236],
            );
            push_cylinder_to_mesh(
                &mut mesh,
                [0.0, 0.0, z_bot + dz - cap_h * 0.5],
                r * 0.44,
                r * 0.44,
                cap_h,
                16,
                shade(col, 0.72),
                shade(col, 0.80),
            );
            return Some(mesh);
        }
        "soda_can" | "snack_tin" => {
            let r = dx.min(dy) * 0.5;
            let rim_h = (dz * 0.08).clamp(0.004, 0.010);
            let body_h = (dz - 2.0 * rim_h).max(0.01);
            push_cylinder_to_mesh(
                &mut mesh,
                [0.0, 0.0, 0.0],
                r,
                r,
                body_h,
                22,
                col,
                [208, 214, 222],
            );
            push_cylinder_to_mesh(
                &mut mesh,
                [0.0, 0.0, dz * 0.5 - rim_h * 0.5],
                r * 0.94,
                r * 0.88,
                rim_h,
                22,
                [212, 218, 226],
                [192, 198, 208],
            );
            push_cylinder_to_mesh(
                &mut mesh,
                [0.0, 0.0, -dz * 0.5 + rim_h * 0.5],
                r * 0.88,
                r * 0.94,
                rim_h,
                22,
                [198, 204, 212],
                [175, 182, 192],
            );
            return Some(mesh);
        }
        "ceramic_mug" => {
            let r = dx.min(dy) * 0.44;
            push_cylinder_to_mesh(&mut mesh, [0.0, 0.0, 0.0], r, r * 1.04, dz, 20, col, shade(col, 0.78));
            // Compact D-handle along +X
            let hx = r * 1.15;
            let t = (r * 0.24).max(0.005);
            push_box_to_mesh(&mut mesh, [hx, 0.0, dz * 0.22], [r * 0.45, t, t], shade(col, 0.92));
            push_box_to_mesh(&mut mesh, [hx, 0.0, -dz * 0.22], [r * 0.45, t, t], shade(col, 0.92));
            push_box_to_mesh(&mut mesh, [hx + r * 0.20, 0.0, 0.0], [t, t, dz * 0.52], shade(col, 0.92));
            return Some(mesh);
        }
        "bowl" => {
            let r = dx.min(dy) * 0.5;
            push_cylinder_to_mesh(&mut mesh, [0.0, 0.0, 0.0], r * 0.62, r, dz, 22, col, shade(col, 0.82));
            return Some(mesh);
        }
        "hardcover_book" => {
            let cov = (dz * 0.16).max(0.003);
            let page_h = (dz - 2.0 * cov).max(0.004);
            // Bottom & top hardcover
            push_box_to_mesh(&mut mesh, [0.0, 0.0, -dz * 0.5 + cov * 0.5], [dx, dy, cov], col);
            push_box_to_mesh(&mut mesh, [0.0, 0.0, dz * 0.5 - cov * 0.5], [dx, dy, cov], col);
            // Spine along -X
            push_box_to_mesh(&mut mesh, [-dx * 0.5 + cov * 0.5, 0.0, 0.0], [cov, dy, dz], shade(col, 0.82));
            // Cream pages inside
            push_box_to_mesh(&mut mesh, [cov * 0.3, 0.0, 0.0], [dx - cov * 1.2, dy * 0.92, page_h], [242, 236, 220]);
            return Some(mesh);
        }
        "sneaker" => {
            let sole_h = dz * 0.26;
            push_box_to_mesh(&mut mesh, [0.0, 0.0, -dz * 0.5 + sole_h * 0.5], [dx, dy, sole_h], [238, 240, 244]);
            push_box_to_mesh(&mut mesh, [-dx * 0.16, 0.0, sole_h * 0.35], [dx * 0.64, dy * 0.92, dz * 0.72], col);
            push_box_to_mesh(&mut mesh, [dx * 0.26, 0.0, -dz * 0.12], [dx * 0.44, dy * 0.86, dz * 0.42], shade(col, 1.06));
            return Some(mesh);
        }
        "apple" => {
            let r = dx.min(dy).min(dz) * 0.48;
            push_sphere_to_mesh(&mut mesh, [0.0, 0.0, -dz * 0.04], r, r, r * 0.92, 10, 18, col);
            push_cylinder_to_mesh(&mut mesh, [0.0, 0.0, r * 0.96], r * 0.09, r * 0.07, r * 0.35, 8, [110, 74, 42], [110, 74, 42]);
            return Some(mesh);
        }
        _ => {}
    }

    match shape {
        NexusObjectShape::Cylinder => {
            let r = dx.min(dy) * 0.5;
            push_cylinder_to_mesh(&mut mesh, [0.0, 0.0, 0.0], r, r, dz, 22, col, shade(col, 1.08));
            Some(mesh)
        }
        NexusObjectShape::Sphere => {
            push_sphere_to_mesh(&mut mesh, [0.0, 0.0, 0.0], dx * 0.5, dy * 0.5, dz * 0.5, 10, 18, col);
            Some(mesh)
        }
        NexusObjectShape::Capsule => {
            push_capsule_x_to_mesh(&mut mesh, [dx, dy, dz], col, shade(col, 0.82));
            Some(mesh)
        }
        NexusObjectShape::HollowBin => {
            // Centered Z-up hollow 5-wall basket with shaded interior and rim highlight.
            let cols = hollow_bin_colliders(dims_m, 0.022);
            let outer_col = col;
            let floor_col = shade(col, 0.76);
            for sub in &cols {
                let c = [
                    sub.center_m[0] as f32,
                    sub.center_m[1] as f32,
                    sub.center_m[2] as f32 - dz * 0.5,
                ];
                let s = [sub.size_m[0] as f32, sub.size_m[1] as f32, sub.size_m[2] as f32];
                let sc = if sub.name == "bin_floor" { floor_col } else { outer_col };
                push_box_to_mesh(&mut mesh, c, s, sc);
            }
            Some(mesh)
        }
        NexusObjectShape::Box | NexusObjectShape::Mesh | NexusObjectShape::SoftCloth => None,
    }
}

/// Loads an external `.glb`, `.gltf`, or `.obj` rigid-body mesh from disk, normalizes and scales
/// it to `target_dims_m` (centered at origin in Z-up meters), and returns a `NexusEnvMesh`.
pub fn load_external_mesh(
    path: &Path,
    target_dims_m: [f64; 3],
    fallback_color: Option<&str>,
) -> Result<NexusEnvMesh, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let fallback = parse_rgb_hex(fallback_color);
    let mut raw = NexusEnvMesh::default();
    match ext.as_str() {
        "glb" | "gltf" => {
            let (doc, buffers, _) =
                gltf::import(path).map_err(|e| format!("glTF import {}: {e}", path.display()))?;
            for mesh in doc.meshes() {
                for prim in mesh.primitives() {
                    let reader = prim.reader(|b| buffers.get(b.index()).map(|d| d.0.as_slice()));
                    let Some(pos_iter) = reader.read_positions() else {
                        continue;
                    };
                    let base = raw.vertices.len() as u32;
                    for p in pos_iter {
                        // glTF is Y-up -> convert to AISLE Z-up (x, -z, y)
                        raw.vertices.push([p[0], -p[2], p[1]]);
                    }
                    let rgba = prim.material().pbr_metallic_roughness().base_color_factor();
                    let col = if rgba[0] > 0.01 || rgba[1] > 0.01 || rgba[2] > 0.01 {
                        [
                            (rgba[0].clamp(0.0, 1.0) * 255.0) as u8,
                            (rgba[1].clamp(0.0, 1.0) * 255.0) as u8,
                            (rgba[2].clamp(0.0, 1.0) * 255.0) as u8,
                        ]
                    } else {
                        fallback
                    };
                    if let Some(indices) = reader.read_indices() {
                        let idx: Vec<u32> = indices.into_u32().collect();
                        for tri in idx.chunks_exact(3) {
                            raw.triangles.push([base + tri[0], base + tri[1], base + tri[2]]);
                            raw.colors.push(col);
                        }
                    } else {
                        let n = (raw.vertices.len() as u32).saturating_sub(base);
                        for k in (0..n / 3).map(|i| i * 3) {
                            raw.triangles.push([base + k, base + k + 1, base + k + 2]);
                            raw.colors.push(col);
                        }
                    }
                }
            }
        }
        "obj" => {
            let txt = fs::read_to_string(path)
                .map_err(|e| format!("OBJ read {}: {e}", path.display()))?;
            for line in txt.lines() {
                let line = line.trim();
                if let Some(rest) = line.strip_prefix("v ") {
                    let mut nums = rest.split_whitespace().filter_map(|s| s.parse::<f32>().ok());
                    if let (Some(x), Some(y), Some(z)) = (nums.next(), nums.next(), nums.next()) {
                        raw.vertices.push([x, y, z]);
                    }
                } else if let Some(rest) = line.strip_prefix("f ") {
                    let v_idx: Vec<u32> = rest
                        .split_whitespace()
                        .filter_map(|tok| tok.split('/').next()?.parse::<i32>().ok())
                        .filter_map(|i| {
                            if i > 0 {
                                Some((i - 1) as u32)
                            } else if i < 0 {
                                (raw.vertices.len() as i32 + i).try_into().ok()
                            } else {
                                None
                            }
                        })
                        .collect();
                    for k in 1..v_idx.len().saturating_sub(1) {
                        raw.triangles.push([v_idx[0], v_idx[k], v_idx[k + 1]]);
                        raw.colors.push(fallback);
                    }
                }
            }
        }
        _ => return Err(format!("Unsupported mesh extension '.{ext}' (use .glb, .gltf, or .obj)")),
    }
    if raw.vertices.is_empty() || raw.triangles.is_empty() {
        return Err(format!("Mesh {} has no geometry", path.display()));
    }
    // Center and uniformly/anisotropically fit to `target_dims_m`
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for v in &raw.vertices {
        for k in 0..3 {
            lo[k] = lo[k].min(v[k]);
            hi[k] = hi[k].max(v[k]);
        }
    }
    let center = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5, (lo[2] + hi[2]) * 0.5];
    let span = [
        (hi[0] - lo[0]).max(1e-5),
        (hi[1] - lo[1]).max(1e-5),
        (hi[2] - lo[2]).max(1e-5),
    ];
    let sx = (target_dims_m[0].max(0.01) as f32) / span[0];
    let sy = (target_dims_m[1].max(0.01) as f32) / span[1];
    let sz = (target_dims_m[2].max(0.01) as f32) / span[2];
    for v in &mut raw.vertices {
        v[0] = (v[0] - center[0]) * sx;
        v[1] = (v[1] - center[1]) * sy;
        v[2] = (v[2] - center[2]) * sz;
    }
    Ok(raw)
}

/// Hydrates every object in `env` using `BUILTIN_OBJECT_LIBRARY` presets, `shape`, and external
/// `mesh_path` so physics colliders (`HollowBin` 5-wall sub-colliders) and visual meshes
/// (`env.meshes`) are populated identically across live sim, GPU replay, and software RGB vision.
pub fn hydrate_environment(env: &mut NexusEnvironment, base_dir: Option<&Path>) {
    let mut new_meshes: BTreeMap<String, NexusEnvMesh> = BTreeMap::new();
    for obj in &mut env.objects {
        if let Some(aid) = obj.asset_id.clone() {
            if let Some(preset) = lookup_preset(&aid) {
                if obj.shape == NexusObjectShape::Box && preset.shape != NexusObjectShape::Box {
                    obj.shape = preset.shape;
                }
                if obj.mass_kg.is_none() {
                    obj.mass_kg = Some(preset.mass_kg);
                }
                if obj.cloth_grid.is_none() {
                    obj.cloth_grid = preset.cloth_grid;
                }
                if obj.color.is_none() {
                    obj.color = Some(preset.default_color.to_owned());
                }
            }
        }
        if obj.shape == NexusObjectShape::SoftCloth && obj.cloth_grid.is_none() {
            obj.cloth_grid = Some([3, 3]);
        }
        if obj.shape == NexusObjectShape::HollowBin && obj.colliders.is_empty() {
            obj.colliders = hollow_bin_colliders(obj.dimensions_m, 0.022);
        }

        let mesh_key = if !obj.id.is_empty() {
            obj.id.clone()
        } else {
            obj.name.clone()
        };
        if env.meshes.contains_key(&mesh_key) || env.meshes.contains_key(&obj.name) {
            continue;
        }
        if let Some(mp) = obj.mesh_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let p = Path::new(mp);
            let resolved = if p.is_absolute() {
                p.to_path_buf()
            } else if let Some(b) = base_dir {
                b.join(p)
            } else {
                p.to_path_buf()
            };
            if let Ok(m) = load_external_mesh(&resolved, obj.dimensions_m, obj.color.as_deref()) {
                new_meshes.insert(mesh_key, m);
                continue;
            }
        }
        if let Some(m) = generate_procedural_mesh(
            obj.shape,
            obj.asset_id.as_deref(),
            obj.dimensions_m,
            obj.color.as_deref(),
        ) {
            new_meshes.insert(mesh_key, m);
        }
    }
    for (k, v) in new_meshes {
        env.meshes.entry(k).or_insert(v);
    }
}

/// Synthesizes gently rumpled initial world-space `LiveClothState` sheets for every `SoftCloth`
/// object in `env`. Used for static scenario previews (before physics starts) and fallback replays.
pub fn synthesize_initial_cloth_states(env: &NexusEnvironment) -> Vec<LiveClothState> {
    let mut out = Vec::new();
    for obj in &env.objects {
        if obj.shape != NexusObjectShape::SoftCloth {
            continue;
        }
        let grid = obj.cloth_grid.unwrap_or([3, 3]);
        let cols = grid[0].clamp(2, 5) as usize;
        let rows = grid[1].clamp(2, 5) as usize;
        let dx = obj.dimensions_m[0].max(0.08) as f32;
        let dy = obj.dimensions_m[1].max(0.08) as f32;
        let thickness = (obj.dimensions_m[2] as f32).clamp(0.008, 0.025);
        let cx = obj.position_m[0] as f32;
        let cy = obj.position_m[1] as f32;
        let z_base = obj.position_m[2] as f32 + thickness * 0.5;
        let yaw = (obj.yaw_deg as f32).to_radians();
        let (sy, cy_rot) = yaw.sin_cos();

        let mut nodes = Vec::with_capacity(cols * rows);
        for r in 0..rows {
            let v = if rows > 1 {
                (r as f32) / ((rows - 1) as f32) - 0.5
            } else {
                0.0
            };
            for c in 0..cols {
                let u = if cols > 1 {
                    (c as f32) / ((cols - 1) as f32) - 0.5
                } else {
                    0.0
                };
                let lx = u * dx;
                let ly = v * dy;
                // Gentle organic fabric fold ripple so garments immediately read as soft cloth.
                let fold = ((u * 5.2 + v * 3.1).cos() * 0.5 + 0.5) * 0.011
                    + if r == rows / 2 && c == cols / 2 {
                        0.008
                    } else {
                        0.0
                    };
                let wx = cx + lx * cy_rot - ly * sy;
                let wy = cy + lx * sy + ly * cy_rot;
                nodes.push([wx, wy, z_base + fold]);
            }
        }
        out.push(LiveClothState {
            name: obj.name.clone(),
            grid: [cols as u8, rows as u8],
            thickness_m: thickness,
            nodes,
        });
    }
    out
}

/// Evaluates bilinear interpolation of a `cols x rows` world-space cloth node grid at `(u, v) in [0,1]^2`.
fn sample_cloth_grid(cols: usize, rows: usize, nodes: &[[f32; 3]], u: f32, v: f32) -> [f32; 3] {
    let gx = (u.clamp(0.0, 1.0) * (cols.saturating_sub(1) as f32)).min((cols - 1) as f32);
    let gy = (v.clamp(0.0, 1.0) * (rows.saturating_sub(1) as f32)).min((rows - 1) as f32);
    let c0 = (gx.floor() as usize).min(cols - 1);
    let r0 = (gy.floor() as usize).min(rows - 1);
    let c1 = (c0 + 1).min(cols - 1);
    let r1 = (r0 + 1).min(rows - 1);
    let tx = gx - c0 as f32;
    let ty = gy - r0 as f32;
    // Smoothstep blend softens creases at interior grid nodes for organic fabric drape.
    let sx = tx * tx * (3.0 - 2.0 * tx);
    let sy = ty * ty * (3.0 - 2.0 * ty);
    let p00 = nodes[r0 * cols + c0];
    let p10 = nodes[r0 * cols + c1];
    let p01 = nodes[r1 * cols + c0];
    let p11 = nodes[r1 * cols + c1];
    let mut out = [0.0f32; 3];
    for k in 0..3 {
        let a = p00[k] * (1.0 - sx) + p10[k] * sx;
        let b = p01[k] * (1.0 - sx) + p11[k] * sx;
        out[k] = a * (1.0 - sy) + b * sy;
    }
    out
}

/// Skins a live `LiveClothState` (`3×3` Nexus articulated cloth or dense `11×11` MuJoCo FEM
/// `flexcomp` cloth vertices) into a smooth double-sided world-space triangle mesh
/// `(positions_xyz, normals_xyz, indices)` ready for Metal GPU upload or software camera rendering.
pub fn skin_draped_cloth_mesh(
    cloth: &LiveClothState,
    subdiv: usize,
) -> Option<(Vec<f32>, Vec<f32>, Vec<u32>)> {
    let cols = cloth.grid[0].max(2) as usize;
    let rows = cloth.grid[1].max(2) as usize;
    if cloth.nodes.len() < cols * rows {
        return None;
    }
    // Dense FEM cloth grids (e.g. MuJoCo 11x11 flexcomp) render exact simulated vertices directly
    // to preserve crisp real fabric creases; coarse grids (3x3/4x4) use smoothstep subdivision.
    let (nx, ny, grid_pts) = if cols >= 8 || rows >= 8 {
        (cols, rows, cloth.nodes[..cols * rows].to_vec())
    } else {
        let sub = subdiv.max(2);
        let nx = ((cols - 1) * sub) + 1;
        let ny = ((rows - 1) * sub) + 1;
        let mut pts = vec![[0.0f32; 3]; nx * ny];
        for j in 0..ny {
            let v = j as f32 / (ny - 1) as f32;
            for i in 0..nx {
                let u = i as f32 / (nx - 1) as f32;
                pts[j * nx + i] = sample_cloth_grid(cols, rows, &cloth.nodes, u, v);
            }
        }
        (nx, ny, pts)
    };
    // Compute smooth per-vertex normals on the subdivided sheet
    let mut grid_nrm = vec![[0.0f32, 0.0, 1.0]; nx * ny];
    for j in 0..ny {
        for i in 0..nx {
            let i0 = i.saturating_sub(1);
            let i1 = (i + 1).min(nx - 1);
            let j0 = j.saturating_sub(1);
            let j1 = (j + 1).min(ny - 1);
            let a = grid_pts[j * nx + i0];
            let b = grid_pts[j * nx + i1];
            let c = grid_pts[j0 * nx + i];
            let d = grid_pts[j1 * nx + i];
            let du = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let dv = [d[0] - c[0], d[1] - c[1], d[2] - c[2]];
            let cr = [
                du[1] * dv[2] - du[2] * dv[1],
                du[2] * dv[0] - du[0] * dv[2],
                du[0] * dv[1] - du[1] * dv[0],
            ];
            let len = (cr[0] * cr[0] + cr[1] * cr[1] + cr[2] * cr[2]).sqrt();
            if len > 1e-6 {
                grid_nrm[j * nx + i] = [cr[0] / len, cr[1] / len, cr[2] / len];
            }
        }
    }

    let half_t = (cloth.thickness_m * 0.5).clamp(0.002, 0.010);
    let n_verts = nx * ny;
    let mut pos = Vec::with_capacity(n_verts * 2 * 3);
    let mut nrm = Vec::with_capacity(n_verts * 2 * 3);
    // Top sheet
    for k in 0..n_verts {
        let p = grid_pts[k];
        let n = grid_nrm[k];
        pos.extend_from_slice(&[p[0] + n[0] * half_t, p[1] + n[1] * half_t, p[2] + n[2] * half_t]);
        nrm.extend_from_slice(&n);
    }
    // Bottom sheet (reversed normal so cloth is solid double-sided from any camera angle)
    for k in 0..n_verts {
        let p = grid_pts[k];
        let n = grid_nrm[k];
        pos.extend_from_slice(&[p[0] - n[0] * half_t, p[1] - n[1] * half_t, p[2] - n[2] * half_t]);
        nrm.extend_from_slice(&[-n[0], -n[1], -n[2]]);
    }
    let mut idx = Vec::with_capacity((nx - 1) * (ny - 1) * 12);
    for j in 0..(ny - 1) {
        for i in 0..(nx - 1) {
            let a = (j * nx + i) as u32;
            let b = (j * nx + i + 1) as u32;
            let c = ((j + 1) * nx + i) as u32;
            let d = ((j + 1) * nx + i + 1) as u32;
            // Top
            idx.extend_from_slice(&[a, b, d, a, d, c]);
            // Bottom (flipped winding)
            let off = n_verts as u32;
            idx.extend_from_slice(&[off + a, off + d, off + b, off + a, off + c, off + d]);
        }
    }
    Some((pos, nrm, idx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_library_generates_valid_meshes_for_every_preset() {
        for preset in BUILTIN_OBJECT_LIBRARY {
            let m = generate_procedural_mesh(
                preset.shape,
                Some(preset.id),
                preset.default_dims_m,
                Some(preset.default_color),
            );
            if matches!(
                preset.shape,
                NexusObjectShape::Cylinder
                    | NexusObjectShape::Sphere
                    | NexusObjectShape::Capsule
                    | NexusObjectShape::HollowBin
            ) || matches!(preset.id, "hardcover_book" | "bowl" | "sneaker")
            {
                let mesh = m.unwrap_or_else(|| panic!("preset {} should generate mesh", preset.id));
                assert!(!mesh.vertices.is_empty(), "{}", preset.id);
                assert_eq!(mesh.triangles.len(), mesh.colors.len(), "{}", preset.id);
            }
        }
    }

    #[test]
    fn hollow_bin_has_five_walls_with_open_interior() {
        let cols = hollow_bin_colliders([0.50, 0.40, 0.28], 0.022);
        assert_eq!(cols.len(), 5);
        assert_eq!(cols[0].name, "bin_floor");
        assert!(cols[0].size_m[2] < 0.04);
    }

    #[test]
    fn skin_draped_cloth_produces_double_sided_mesh() {
        let mut nodes = Vec::new();
        for r in 0..3 {
            for c in 0..3 {
                let x = (c as f32 - 1.0) * 0.05;
                let y = (r as f32 - 1.0) * 0.05;
                // Center lifted 0.12m, edges drape down!
                let z = if r == 1 && c == 1 { 0.14 } else { 0.04 };
                nodes.push([x, y, z]);
            }
        }
        let cloth = LiveClothState {
            name: "T-Shirt".into(),
            grid: [3, 3],
            thickness_m: 0.012,
            nodes,
        };
        let (pos, nrm, idx) = skin_draped_cloth_mesh(&cloth, 3).expect("skinned cloth");
        assert_eq!(pos.len(), nrm.len());
        assert!(idx.len() >= 36 * 12);
    }
}
