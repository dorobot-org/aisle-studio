//! Pure-Rust depth-buffered (z-buffered) 3D software renderer for Nexus 3D simulation frames.
//!
//! Renders real articulated URDF robot link meshes (transformed by live Nexus 3D body poses and
//! quaternions) alongside solid shaded environment objects, architectural wall cutaways, studio
//! lighting, floor tiles/grid, and the AISLE Studio telemetry HUD at `640x400` RGB24.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::{is_floor_support_object, NexusEnvObject, NexusEnvironment, SimViewWindow};

/// Deterministic visual domain randomization settings for bridging Sim2Real gaps in onboard RGB
/// training trajectories (lighting direction/intensity/color temperature, floor & furniture tint,
/// mild object brightness shift, gamma, and camera sensor noise).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DomainRandVisual {
    pub enabled: bool,
    pub seed: u64,
    pub key_light_scale: f32,
    pub fill_light_scale: f32,
    pub ambient_scale: f32,
    pub key_yaw_offset_deg: f32,
    pub color_temp_rgb: [f32; 3],
    pub floor_tint_rgb: [f32; 3],
    pub furniture_tint_rgb: [f32; 3],
    pub backdrop_tint_rgb: [f32; 3],
    pub object_value_scale: f32,
    pub gamma: f32,
    pub noise_std: f32,
}

impl Default for DomainRandVisual {
    fn default() -> Self {
        Self {
            enabled: false,
            seed: 0,
            key_light_scale: 1.0,
            fill_light_scale: 1.0,
            ambient_scale: 1.0,
            key_yaw_offset_deg: 0.0,
            color_temp_rgb: [1.0, 1.0, 1.0],
            floor_tint_rgb: [1.0, 1.0, 1.0],
            furniture_tint_rgb: [1.0, 1.0, 1.0],
            backdrop_tint_rgb: [1.0, 1.0, 1.0],
            object_value_scale: 1.0,
            gamma: 1.0,
            noise_std: 0.0,
        }
    }
}

impl DomainRandVisual {
    pub fn from_seed(seed: u64) -> Self {
        let mut s = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut next_u01 = || -> f32 {
            s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = s;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            ((z >> 40) as f32) / ((1u64 << 24) as f32)
        };
        let mut range = |lo: f32, hi: f32| lo + (hi - lo) * next_u01();
        let warmth = range(-0.055, 0.055);
        // Keep floor/furniture/backdrop tints as realistic brightness + warm/cool white-balance
        // shifts rather than independent RGB channel swings so dark slate walls/floors never turn
        // into neon-saturated `TargetColor::Blue` inside wrist-camera carry checks.
        let floor_luma = range(0.80, 1.24);
        let floor_wb = range(-0.04, 0.04);
        let furn_luma = range(0.86, 1.15);
        let furn_wb = range(-0.04, 0.04);
        let bg_luma = range(0.76, 1.32);
        let bg_wb = range(-0.04, 0.04);
        Self {
            enabled: true,
            seed,
            key_light_scale: range(0.80, 1.24),
            fill_light_scale: range(0.75, 1.28),
            ambient_scale: range(0.78, 1.24),
            key_yaw_offset_deg: range(-28.0, 28.0),
            color_temp_rgb: [1.0 + warmth, 1.0 + warmth * 0.2, 1.0 - warmth],
            floor_tint_rgb: [floor_luma + floor_wb, floor_luma, floor_luma - floor_wb],
            furniture_tint_rgb: [furn_luma + furn_wb, furn_luma, furn_luma - furn_wb],
            backdrop_tint_rgb: [bg_luma + bg_wb, bg_luma, bg_luma - bg_wb],
            object_value_scale: range(0.90, 1.10),
            gamma: range(0.92, 1.08),
            noise_std: range(1.0, 4.5),
        }
    }
}

#[inline]
fn tint_rgb(base: [u8; 3], scale: [f32; 3]) -> [u8; 3] {
    [
        (base[0] as f32 * scale[0]).clamp(0.0, 255.0) as u8,
        (base[1] as f32 * scale[1]).clamp(0.0, 255.0) as u8,
        (base[2] as f32 * scale[2]).clamp(0.0, 255.0) as u8,
    ]
}

pub const FRAME_WIDTH: u32 = 640;
pub const FRAME_HEIGHT: u32 = 400;
const NEAR_PLANE: f32 = 0.08;

/// A pre-baked triangle in its URDF link's local coordinate frame.
#[derive(Clone, Copy, Debug)]
struct LocalTri {
    v0: [f32; 3],
    v1: [f32; 3],
    v2: [f32; 3],
    normal: [f32; 3],
    color: [u8; 3],
    double_sided: bool,
}

#[derive(Clone, Debug)]
struct LinkMesh {
    tris: Vec<LocalTri>,
    bound_center: [f32; 3],
    bound_radius: f32,
}

/// Cached per-URDF 3D render geometry indexed by URDF link name.
#[derive(Clone, Debug)]
pub struct RobotRenderModel {
    links_by_name: HashMap<String, LinkMesh>,
    total_mesh_tris: usize,
}

/// Maps a live Nexus 3D body index to its URDF link name and whether it is the controlled link.
#[derive(Clone, Debug)]
pub struct LinkBodyBinding {
    pub body_idx: usize,
    pub link_name: String,
    pub is_target_link: bool,
}

impl RobotRenderModel {
    pub fn has_any_meshes(&self) -> bool {
        self.total_mesh_tris > 0
    }
}

/// Loads (or retrieves from an in-process cache) the 3D solid mesh representation of a URDF robot.
pub fn load_robot_render_model(urdf_path: &Path, parsed_urdf: &urdf_rs::Robot) -> Arc<RobotRenderModel> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<RobotRenderModel>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = fs::canonicalize(urdf_path).unwrap_or_else(|_| urdf_path.to_path_buf());
    if let Ok(guard) = cache.lock() {
        if let Some(existing) = guard.get(&key) {
            return Arc::clone(existing);
        }
    }

    let model = Arc::new(build_robot_render_model(urdf_path, parsed_urdf));
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, Arc::clone(&model));
    }
    model
}

fn build_robot_render_model(urdf_path: &Path, parsed_urdf: &urdf_rs::Robot) -> RobotRenderModel {
    let base_dir = urdf_path.parent().unwrap_or_else(|| Path::new("."));

    // Collect named top-level URDF <material name="..."><color rgba="..."/>
    let mut materials: HashMap<String, [u8; 3]> = HashMap::new();
    for m in &parsed_urdf.materials {
        if let Some(col) = &m.color {
            materials.insert(m.name.clone(), rgba_to_studio_rgb(col.rgba.0));
        }
    }

    let resolve_material = |mat: Option<&urdf_rs::Material>| -> [u8; 3] {
        if let Some(m) = mat {
            if let Some(col) = &m.color {
                return rgba_to_studio_rgb(col.rgba.0);
            }
            if let Some(rgb) = materials.get(&m.name) {
                return *rgb;
            }
        }
        [182, 192, 206]
    };

    let mut links_by_name = HashMap::new();
    let mut total_mesh_tris = 0usize;

    for link in &parsed_urdf.links {
        let primary_color = link
            .visual
            .first()
            .map(|v| resolve_material(v.material.as_ref()))
            .unwrap_or([182, 192, 206]);

        let mut tris = Vec::new();
        for vis in &link.visual {
            let col = resolve_material(vis.material.as_ref());
            append_urdf_geometry(
                base_dir,
                &vis.geometry,
                &vis.origin,
                col,
                false,
                2_200,
                &mut tris,
            );
        }
        // Fallback to collision primitives (e.g. spheres/cylinders/boxes) if visual meshes
        // weren't downloaded locally.
        if tris.is_empty() {
            for col in &link.collision {
                append_urdf_geometry(
                    base_dir,
                    &col.geometry,
                    &col.origin,
                    primary_color,
                    true,
                    2_200,
                    &mut tris,
                );
            }
        }

        if !tris.is_empty() {
            let mut min_p = [f32::INFINITY; 3];
            let mut max_p = [f32::NEG_INFINITY; 3];
            for tri in &tris {
                for v in [tri.v0, tri.v1, tri.v2] {
                    for k in 0..3 {
                        if v[k] < min_p[k] {
                            min_p[k] = v[k];
                        }
                        if v[k] > max_p[k] {
                            max_p[k] = v[k];
                        }
                    }
                }
            }
            let bound_center = [
                0.5 * (min_p[0] + max_p[0]),
                0.5 * (min_p[1] + max_p[1]),
                0.5 * (min_p[2] + max_p[2]),
            ];
            let mut max_r2 = 0.0f32;
            for tri in &tris {
                for v in [tri.v0, tri.v1, tri.v2] {
                    let dx = v[0] - bound_center[0];
                    let dy = v[1] - bound_center[1];
                    let dz = v[2] - bound_center[2];
                    let r2 = dx * dx + dy * dy + dz * dz;
                    if r2 > max_r2 {
                        max_r2 = r2;
                    }
                }
            }
            total_mesh_tris += tris.len();
            links_by_name.insert(
                link.name.clone(),
                LinkMesh {
                    tris,
                    bound_center,
                    bound_radius: max_r2.sqrt(),
                },
            );
        }
    }

    RobotRenderModel {
        links_by_name,
        total_mesh_tris,
    }
}

fn rgba_to_studio_rgb(rgba: [f64; 4]) -> [u8; 3] {
    // Lift ultra-dark PBR blacks slightly so dark servos/covers still show crisp 3D shading.
    let lift = |v: f64| -> u8 {
        let clamped = v.clamp(0.0, 1.0);
        let mapped = 0.13 + clamped * 0.87;
        (mapped * 255.0).round().clamp(0.0, 255.0) as u8
    };
    let max_c = rgba[0].max(rgba[1]).max(rgba[2]);
    if max_c < 0.08 {
        [lift(rgba[0]), lift(rgba[1]), lift(rgba[2])]
    } else {
        [
            (rgba[0].clamp(0.0, 1.0) * 255.0).round() as u8,
            (rgba[1].clamp(0.0, 1.0) * 255.0).round() as u8,
            (rgba[2].clamp(0.0, 1.0) * 255.0).round() as u8,
        ]
    }
}

fn resolve_mesh_path(base_dir: &Path, filename: &str) -> Option<PathBuf> {
    let trimmed = filename
        .strip_prefix("package://")
        .map(|rest| rest.split_once('/').map_or(rest, |(_, tail)| tail))
        .unwrap_or(filename);
    let direct = base_dir.join(trimmed);
    if direct.is_file() {
        return Some(direct);
    }
    let raw = PathBuf::from(trimmed);
    if raw.is_file() {
        return Some(raw);
    }
    None
}

fn append_urdf_geometry(
    base_dir: &Path,
    geometry: &urdf_rs::Geometry,
    origin: &urdf_rs::Pose,
    color: [u8; 3],
    is_collision_hull: bool,
    max_tris: usize,
    out: &mut Vec<LocalTri>,
) {
    let mut raw: Vec<([f32; 3], [f32; 3], [f32; 3])> = Vec::new();
    let mut double_sided = !is_collision_hull;

    match geometry {
        urdf_rs::Geometry::Mesh { filename, scale } => {
            let Some(path) = resolve_mesh_path(base_dir, filename) else {
                return;
            };
            let sc = scale
                .map(|s| [s[0] as f32, s[1] as f32, s[2] as f32])
                .unwrap_or([1.0, 1.0, 1.0]);
            let Some(loaded) = load_stl_triangles(&path, sc) else {
                return;
            };
            // Check signed volume: negative/open shells render two-sided so no surface disappears.
            let signed_vol = mesh_signed_volume(&loaded);
            if !is_collision_hull || signed_vol <= 1e-9 {
                double_sided = true;
            }
            raw = if loaded.len() > max_tris {
                decimate_vertex_cluster(&loaded, max_tris)
            } else {
                loaded
            };
        }
        urdf_rs::Geometry::Box { size } => {
            let hx = (size[0] as f32 * 0.5).max(0.002);
            let hy = (size[1] as f32 * 0.5).max(0.002);
            let hz = (size[2] as f32 * 0.5).max(0.002);
            if size[0] == 0.0 && size[1] == 0.0 && size[2] == 0.0 {
                return;
            }
            double_sided = false;
            append_box_tris([-hx, -hy, -hz], [hx, hy, hz], &mut raw);
        }
        urdf_rs::Geometry::Cylinder { radius, length } => {
            double_sided = false;
            append_cylinder_tris(*radius as f32, *length as f32, 12, &mut raw);
        }
        urdf_rs::Geometry::Capsule { radius, length } => {
            double_sided = false;
            append_cylinder_tris(*radius as f32, *length as f32 + *radius as f32, 10, &mut raw);
        }
        urdf_rs::Geometry::Sphere { radius } => {
            double_sided = false;
            append_icosphere_tris([0.0, 0.0, 0.0], *radius as f32, &mut raw);
        }
    }

    let xyz = [
        origin.xyz[0] as f32,
        origin.xyz[1] as f32,
        origin.xyz[2] as f32,
    ];
    let rpy = [
        origin.rpy[0] as f32,
        origin.rpy[1] as f32,
        origin.rpy[2] as f32,
    ];

    for (a, b, c) in raw {
        let v0 = apply_urdf_origin(a, xyz, rpy);
        let v1 = apply_urdf_origin(b, xyz, rpy);
        let v2 = apply_urdf_origin(c, xyz, rpy);
        let n = normalize(cross(sub(v1, v0), sub(v2, v0)));
        if dot(n, n) < 1e-8 {
            continue;
        }
        out.push(LocalTri {
            v0,
            v1,
            v2,
            normal: n,
            color,
            double_sided,
        });
    }
}

fn load_stl_triangles(path: &Path, scale: [f32; 3]) -> Option<Vec<([f32; 3], [f32; 3], [f32; 3])>> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() >= 84 {
        let count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
        if count > 0 && bytes.len() == 84 + count * 50 {
            let mut tris = Vec::with_capacity(count);
            for i in 0..count {
                let off = 84 + i * 50 + 12; // skip stored normal
                let v0 = [
                    read_f32(&bytes, off) * scale[0],
                    read_f32(&bytes, off + 4) * scale[1],
                    read_f32(&bytes, off + 8) * scale[2],
                ];
                let v1 = [
                    read_f32(&bytes, off + 12) * scale[0],
                    read_f32(&bytes, off + 16) * scale[1],
                    read_f32(&bytes, off + 20) * scale[2],
                ];
                let v2 = [
                    read_f32(&bytes, off + 24) * scale[0],
                    read_f32(&bytes, off + 28) * scale[1],
                    read_f32(&bytes, off + 32) * scale[2],
                ];
                tris.push((v0, v1, v2));
            }
            return Some(tris);
        }
    }

    // ASCII STL fallback
    let text = std::str::from_utf8(&bytes).ok()?;
    let mut tris = Vec::new();
    let mut verts: Vec<[f32; 3]> = Vec::with_capacity(3);
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some("vertex") {
            let (Some(x), Some(y), Some(z)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            if let (Ok(x), Ok(y), Ok(z)) = (x.parse::<f32>(), y.parse::<f32>(), z.parse::<f32>()) {
                verts.push([x * scale[0], y * scale[1], z * scale[2]]);
                if verts.len() == 3 {
                    tris.push((verts[0], verts[1], verts[2]));
                    verts.clear();
                }
            }
        }
    }
    (!tris.is_empty()).then_some(tris)
}

#[inline]
fn read_f32(bytes: &[u8], off: usize) -> f32 {
    f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn mesh_signed_volume(tris: &[([f32; 3], [f32; 3], [f32; 3])]) -> f32 {
    let mut vol6 = 0.0f64;
    for &(a, b, c) in tris {
        let ax = a[0] as f64;
        let ay = a[1] as f64;
        let az = a[2] as f64;
        let bx = b[0] as f64;
        let by = b[1] as f64;
        let bz = b[2] as f64;
        let cx = c[0] as f64;
        let cy = c[1] as f64;
        let cz = c[2] as f64;
        vol6 += ax * (by * cz - bz * cy) - ay * (bx * cz - bz * cx) + az * (bx * cy - by * cx);
    }
    (vol6 / 6.0) as f32
}

/// Fast spatial vertex-clustering decimation for high-poly visual-only CAD STLs.
fn decimate_vertex_cluster(
    tris: &[([f32; 3], [f32; 3], [f32; 3])],
    target_max_tris: usize,
) -> Vec<([f32; 3], [f32; 3], [f32; 3])> {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for &(a, b, c) in tris {
        for v in [a, b, c] {
            for k in 0..3 {
                lo[k] = lo[k].min(v[k]);
                hi[k] = hi[k].max(v[k]);
            }
        }
    }
    let span = (hi[0] - lo[0])
        .max(hi[1] - lo[1])
        .max(hi[2] - lo[2])
        .max(1e-4);
    let mut grid_res = ((target_max_tris as f32 * 0.45).sqrt()).clamp(10.0, 44.0);

    loop {
        let inv_cell = grid_res / span;
        let key_of = |v: [f32; 3]| -> (i32, i32, i32) {
            (
                ((v[0] - lo[0]) * inv_cell).floor() as i32,
                ((v[1] - lo[1]) * inv_cell).floor() as i32,
                ((v[2] - lo[2]) * inv_cell).floor() as i32,
            )
        };
        let mut sums: HashMap<(i32, i32, i32), ([f32; 3], u32)> = HashMap::new();
        for &(a, b, c) in tris {
            for v in [a, b, c] {
                let e = sums.entry(key_of(v)).or_insert(([0.0; 3], 0));
                e.0[0] += v[0];
                e.0[1] += v[1];
                e.0[2] += v[2];
                e.1 += 1;
            }
        }
        let centroids: HashMap<(i32, i32, i32), [f32; 3]> = sums
            .into_iter()
            .map(|(k, (s, n))| {
                let inv = 1.0 / (n as f32);
                (k, [s[0] * inv, s[1] * inv, s[2] * inv])
            })
            .collect();

        let mut out = Vec::with_capacity(target_max_tris);
        for &(a, b, c) in tris {
            let ka = key_of(a);
            let kb = key_of(b);
            let kc = key_of(c);
            if ka == kb || kb == kc || kc == ka {
                continue;
            }
            let pa = centroids[&ka];
            let pb = centroids[&kb];
            let pc = centroids[&kc];
            let cr = cross(sub(pb, pa), sub(pc, pa));
            if dot(cr, cr) > 1e-12 {
                out.push((pa, pb, pc));
            }
        }
        if out.len() <= target_max_tris || grid_res <= 8.0 {
            return out;
        }
        grid_res *= 0.72;
    }
}

fn apply_urdf_origin(v: [f32; 3], xyz: [f32; 3], rpy: [f32; 3]) -> [f32; 3] {
    let (sr, cr) = rpy[0].sin_cos();
    let (sp, cp) = rpy[1].sin_cos();
    let (sy, cy) = rpy[2].sin_cos();
    // Roll (X)
    let x1 = v[0];
    let y1 = v[1] * cr - v[2] * sr;
    let z1 = v[1] * sr + v[2] * cr;
    // Pitch (Y)
    let x2 = x1 * cp + z1 * sp;
    let y2 = y1;
    let z2 = -x1 * sp + z1 * cp;
    // Yaw (Z)
    let x3 = x2 * cy - y2 * sy;
    let y3 = x2 * sy + y2 * cy;
    let z3 = z2;
    [x3 + xyz[0], y3 + xyz[1], z3 + xyz[2]]
}

#[derive(Clone, Copy)]
struct Camera3D {
    eye: [f32; 3],
    target: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    fwd: [f32; 3],
    focal: f32,
    cx: f32,
    cy: f32,
    near: f32,
}

impl Camera3D {
    fn look_at(eye: [f32; 3], target: [f32; 3], up_hint: [f32; 3], fov_y_deg: f32) -> Self {
        let fwd = normalize(sub(target, eye));
        let right = normalize(cross(fwd, up_hint));
        let up = cross(right, fwd);
        let focal = (FRAME_HEIGHT as f32 * 0.5) / (fov_y_deg.to_radians() * 0.5).tan();
        Self {
            eye,
            target,
            right,
            up,
            fwd,
            focal,
            cx: FRAME_WIDTH as f32 * 0.5,
            cy: FRAME_HEIGHT as f32 * 0.48,
            near: NEAR_PLANE,
        }
    }

    fn pinhole(
        w: u32,
        h: u32,
        eye: [f32; 3],
        fwd: [f32; 3],
        up_hint: [f32; 3],
        fov_y_deg: f32,
        near: f32,
    ) -> Self {
        let fwd = normalize(fwd);
        let right = normalize(cross(fwd, up_hint));
        let up = cross(right, fwd);
        let focal = (h as f32 * 0.5) / (fov_y_deg.to_radians() * 0.5).tan();
        Self {
            eye,
            target: add(eye, fwd),
            right,
            up,
            fwd,
            focal,
            cx: w as f32 * 0.5,
            cy: h as f32 * 0.5,
            near: near.max(0.005),
        }
    }

    #[inline]
    fn world_to_cam(&self, p: [f32; 3]) -> [f32; 3] {
        let d = sub(p, self.eye);
        [dot(d, self.right), dot(d, self.up), dot(d, self.fwd)]
    }

    #[inline]
    fn cam_to_screen(&self, c: [f32; 3]) -> (f32, f32, f32) {
        let inv_z = 1.0 / c[2];
        let sx = self.cx + c[0] * inv_z * self.focal;
        let sy = self.cy - c[1] * inv_z * self.focal;
        (sx, sy, inv_z)
    }
}

struct Framebuffer {
    w: usize,
    h: usize,
    rgb: Vec<u8>,
    inv_z: Vec<f32>,
    dr: Option<DomainRandVisual>,
}

impl Framebuffer {
    fn new(w: u32, h: u32, view: SimViewWindow) -> Self {
        Self::new_with_dr(w, h, view, None)
    }

    fn new_with_dr(w: u32, h: u32, view: SimViewWindow, dr: Option<&DomainRandVisual>) -> Self {
        let dr_active = dr.filter(|d| d.enabled).cloned();
        let bg_tint = dr_active
            .as_ref()
            .map(|d| d.backdrop_tint_rgb)
            .unwrap_or([1.0, 1.0, 1.0]);
        let wu = w as usize;
        let hu = h as usize;
        let mut rgb = vec![0u8; wu * hu * 3];
        // Clean studio room gradient backdrop
        for y in 0..hu {
            let t = y as f32 / hu as f32;
            let (top, mid, bot) = match view {
                SimViewWindow::TopDown => ([22.0f32, 27.0, 35.0], [28.0, 34.0, 44.0], [22.0, 27.0, 35.0]),
                SimViewWindow::RobotHead => ([20.0, 26.0, 36.0], [34.0, 42.0, 56.0], [24.0, 30.0, 40.0]),
                _ => ([24.0, 31.0, 43.0], [42.0, 50.0, 64.0], [26.0, 32.0, 43.0]),
            };
            let (r, g, b) = if t < 0.52 {
                let u = t / 0.52;
                (
                    top[0] + (mid[0] - top[0]) * u,
                    top[1] + (mid[1] - top[1]) * u,
                    top[2] + (mid[2] - top[2]) * u,
                )
            } else {
                let u = (t - 0.52) / 0.48;
                (
                    mid[0] + (bot[0] - mid[0]) * u,
                    mid[1] + (bot[1] - mid[1]) * u,
                    mid[2] + (bot[2] - mid[2]) * u,
                )
            };
            let rb = (r * bg_tint[0]).clamp(0.0, 255.0) as u8;
            let gb = (g * bg_tint[1]).clamp(0.0, 255.0) as u8;
            let bb = (b * bg_tint[2]).clamp(0.0, 255.0) as u8;
            let row = y * wu * 3;
            for x in 0..wu {
                let i = row + x * 3;
                rgb[i] = rb;
                rgb[i + 1] = gb;
                rgb[i + 2] = bb;
            }
        }
        Self {
            w: wu,
            h: hu,
            rgb,
            inv_z: vec![0.0; wu * hu],
            dr: dr_active,
        }
    }

    fn apply_sensor_postprocess(&mut self, frame_salt: u64) {
        let Some(dr) = self.dr.as_ref().filter(|d| d.enabled) else {
            return;
        };
        let gamma_on = (dr.gamma - 1.0).abs() > 1e-3;
        let noise_std = dr.noise_std.clamp(0.0, 12.0);
        if !gamma_on && noise_std <= 1e-3 {
            return;
        }
        let mut lut = [0u8; 256];
        if gamma_on {
            let inv_g = 1.0 / dr.gamma.clamp(0.5, 2.0);
            for (i, slot) in lut.iter_mut().enumerate() {
                let v = ((i as f32 / 255.0).powf(inv_g) * 255.0).clamp(0.0, 255.0);
                *slot = v as u8;
            }
        }
        let mut s = dr
            .seed
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(frame_salt.wrapping_mul(0xBF58_476D_1CE4_E5B9));
        for px in self.rgb.iter_mut() {
            let mut v = if gamma_on { lut[*px as usize] as f32 } else { *px as f32 };
            if noise_std > 1e-3 {
                s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let a = ((s >> 48) as u16) as f32 / 65535.0;
                let b = (((s >> 32) & 0xFFFF) as u16) as f32 / 65535.0;
                v += (a - b) * 2.45 * noise_std;
            }
            *px = v.clamp(0.0, 255.0) as u8;
        }
    }

    fn draw_world_tri(
        &mut self,
        cam: &Camera3D,
        p0: [f32; 3],
        p1: [f32; 3],
        p2: [f32; 3],
        mut world_n: [f32; 3],
        base_color: [u8; 3],
        double_sided: bool,
        specular: f32,
        depth_bias: f32,
    ) {
        let to_eye = sub(cam.eye, p0);
        let view_dot = dot(world_n, to_eye);
        if !double_sided && view_dot <= 0.0 {
            return;
        }
        if view_dot < 0.0 {
            world_n = [-world_n[0], -world_n[1], -world_n[2]];
        }

        let c0 = cam.world_to_cam(p0);
        let c1 = cam.world_to_cam(p1);
        let c2 = cam.world_to_cam(p2);
        let near = cam.near;
        if c0[2] < near && c1[2] < near && c2[2] < near {
            return;
        }

        let shaded = if specular < 0.0 {
            let lit = shade_studio_dr(world_n, normalize(to_eye), base_color, 0.0, self.dr.as_ref());
            blend_rgb(base_color, lit, 0.16)
        } else {
            shade_studio_dr(world_n, normalize(to_eye), base_color, specular, self.dr.as_ref())
        };

        // Clip triangle against near plane (cz >= near)
        let mut poly = [[0.0f32; 3]; 4];
        let mut n_poly = 0usize;
        let verts = [c0, c1, c2];
        for i in 0..3 {
            let a = verts[i];
            let b = verts[(i + 1) % 3];
            let a_in = a[2] >= near;
            let b_in = b[2] >= near;
            if a_in {
                poly[n_poly] = a;
                n_poly += 1;
            }
            if a_in != b_in {
                let t = (near - a[2]) / (b[2] - a[2]);
                poly[n_poly] = [
                    a[0] + (b[0] - a[0]) * t,
                    a[1] + (b[1] - a[1]) * t,
                    near,
                ];
                n_poly += 1;
            }
        }
        if n_poly < 3 {
            return;
        }

        self.raster_cam_tri(cam, poly[0], poly[1], poly[2], shaded, depth_bias);
        if n_poly == 4 {
            self.raster_cam_tri(cam, poly[0], poly[2], poly[3], shaded, depth_bias);
        }
    }

    fn raster_cam_tri(
        &mut self,
        cam: &Camera3D,
        c0: [f32; 3],
        c1: [f32; 3],
        c2: [f32; 3],
        color: [u8; 3],
        depth_bias: f32,
    ) {
        let (x0, y0, iz0) = cam.cam_to_screen(c0);
        let (x1, y1, iz1) = cam.cam_to_screen(c1);
        let (x2, y2, iz2) = cam.cam_to_screen(c2);

        let area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
        if area.abs() < 1e-4 {
            return;
        }
        let inv_area = 1.0 / area;

        let min_x = (x0.min(x1).min(x2).floor() as i32).max(0);
        let max_x = (x0.max(x1).max(x2).ceil() as i32).min(self.w as i32 - 1);
        let min_y = (y0.min(y1).min(y2).floor() as i32).max(0);
        let max_y = (y0.max(y1).max(y2).ceil() as i32).min(self.h as i32 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }

        // Normalize edge equations so interior pixels always satisfy e0 >= 0 && e1 >= 0 && e2 >= 0
        let sign = if area > 0.0 { 1.0f32 } else { -1.0f32 };
        let a01 = (y0 - y1) * sign;
        let b01 = (x1 - x0) * sign;
        let c01 = (x0 * y1 - y0 * x1) * sign;

        let a12 = (y1 - y2) * sign;
        let b12 = (x2 - x1) * sign;
        let c12 = (x1 * y2 - y1 * x2) * sign;

        let a20 = (y2 - y0) * sign;
        let b20 = (x0 - x2) * sign;
        let c20 = (x2 * y0 - y2 * x0) * sign;

        let abs_inv_area = inv_area.abs();
        let bias_mul = 1.0 + depth_bias;

        let start_x = min_x as f32 + 0.5;
        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            let mut w0 = a12 * start_x + b12 * fy + c12;
            let mut w1 = a20 * start_x + b20 * fy + c20;
            let mut w2 = a01 * start_x + b01 * fy + c01;
            let row_idx = py as usize * self.w;
            for px in min_x..=max_x {
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    let iz = (w0 * iz0 + w1 * iz1 + w2 * iz2) * abs_inv_area * bias_mul;
                    let pidx = row_idx + px as usize;
                    if iz > self.inv_z[pidx] {
                        self.inv_z[pidx] = iz;
                        let ci = pidx * 3;
                        self.rgb[ci] = color[0];
                        self.rgb[ci + 1] = color[1];
                        self.rgb[ci + 2] = color[2];
                    }
                }
                w0 += a12;
                w1 += a20;
                w2 += a01;
            }
        }
    }

    /// Draws a depth-tested 3D line segment clipped cleanly against the near plane.
    fn draw_world_line(
        &mut self,
        cam: &Camera3D,
        p0: [f32; 3],
        p1: [f32; 3],
        color: [u8; 3],
        depth_bias: f32,
        alpha: f32,
    ) {
        let mut a = cam.world_to_cam(p0);
        let mut b = cam.world_to_cam(p1);
        let near = cam.near;
        if a[2] < near && b[2] < near {
            return;
        }
        if a[2] < near {
            let t = (near - a[2]) / (b[2] - a[2]);
            a = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, near];
        } else if b[2] < near {
            let t = (near - a[2]) / (b[2] - a[2]);
            b = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, near];
        }
        let (x0, y0, iz0) = cam.cam_to_screen(a);
        let (x1, y1, iz1) = cam.cam_to_screen(b);
        let dx = x1 - x0;
        let dy = y1 - y0;
        let steps = dx.abs().max(dy.abs()).ceil() as i32;
        if steps <= 0 || steps > 2400 {
            return;
        }
        let bias_mul = 1.0 + depth_bias;
        let inv_steps = 1.0 / steps as f32;
        for i in 0..=steps {
            let t = i as f32 * inv_steps;
            let px = (x0 + dx * t).round() as i32;
            let py = (y0 + dy * t).round() as i32;
            if px < 0 || py < 0 || px >= self.w as i32 || py >= self.h as i32 {
                continue;
            }
            let iz = (iz0 + (iz1 - iz0) * t) * bias_mul;
            let pidx = py as usize * self.w + px as usize;
            if iz >= self.inv_z[pidx] {
                let ci = pidx * 3;
                if alpha >= 0.99 {
                    self.rgb[ci] = color[0];
                    self.rgb[ci + 1] = color[1];
                    self.rgb[ci + 2] = color[2];
                } else {
                    let inv_a = 1.0 - alpha;
                    self.rgb[ci] = (self.rgb[ci] as f32 * inv_a + color[0] as f32 * alpha) as u8;
                    self.rgb[ci + 1] = (self.rgb[ci + 1] as f32 * inv_a + color[1] as f32 * alpha) as u8;
                    self.rgb[ci + 2] = (self.rgb[ci + 2] as f32 * inv_a + color[2] as f32 * alpha) as u8;
                }
            }
        }
    }

    /// Soft contact shadow projected onto the floor plane beneath the robot (darkens floor pixels).
    fn draw_floor_shadow(&mut self, cam: &Camera3D, center: [f32; 3], rx: f32, ry: f32) {
        let c_cam = cam.world_to_cam(center);
        if c_cam[2] < cam.near {
            return;
        }
        // Rasterize an 18-segment shaded shadow disc slightly above floor_z, darkening existing floor
        let segs = 18usize;
        for i in 0..segs {
            let a0 = (i as f32 / segs as f32) * std::f32::consts::TAU;
            let a1 = ((i + 1) as f32 / segs as f32) * std::f32::consts::TAU;
            let p0 = [center[0], center[1], center[2] + 0.0025];
            let p1 = [center[0] + rx * a0.cos(), center[1] + ry * a0.sin(), center[2] + 0.0025];
            let p2 = [center[0] + rx * a1.cos(), center[1] + ry * a1.sin(), center[2] + 0.0025];
            self.darken_world_tri(cam, p0, p1, p2, 0.56);
        }
    }

    fn darken_world_tri(&mut self, cam: &Camera3D, p0: [f32; 3], p1: [f32; 3], p2: [f32; 3], factor: f32) {
        let c0 = cam.world_to_cam(p0);
        let c1 = cam.world_to_cam(p1);
        let c2 = cam.world_to_cam(p2);
        if c0[2] < cam.near || c1[2] < cam.near || c2[2] < cam.near {
            return;
        }
        let (x0, y0, iz0) = cam.cam_to_screen(c0);
        let (x1, y1, iz1) = cam.cam_to_screen(c1);
        let (x2, y2, iz2) = cam.cam_to_screen(c2);
        let area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
        if area.abs() < 1e-4 {
            return;
        }
        let sign = if area > 0.0 { 1.0f32 } else { -1.0f32 };
        let abs_inv_area = 1.0 / area.abs();
        let a01 = (y0 - y1) * sign;
        let b01 = (x1 - x0) * sign;
        let c01 = (x0 * y1 - y0 * x1) * sign;
        let a12 = (y1 - y2) * sign;
        let b12 = (x2 - x1) * sign;
        let c12 = (x1 * y2 - y1 * x2) * sign;
        let a20 = (y2 - y0) * sign;
        let b20 = (x0 - x2) * sign;
        let c20 = (x2 * y0 - y2 * x0) * sign;

        let min_x = (x0.min(x1).min(x2).floor() as i32).max(0);
        let max_x = (x0.max(x1).max(x2).ceil() as i32).min(self.w as i32 - 1);
        let min_y = (y0.min(y1).min(y2).floor() as i32).max(0);
        let max_y = (y0.max(y1).max(y2).ceil() as i32).min(self.h as i32 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }
        let start_x = min_x as f32 + 0.5;
        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            let mut w0 = a12 * start_x + b12 * fy + c12;
            let mut w1 = a20 * start_x + b20 * fy + c20;
            let mut w2 = a01 * start_x + b01 * fy + c01;
            let row_idx = py as usize * self.w;
            for px in min_x..=max_x {
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    let iz = (w0 * iz0 + w1 * iz1 + w2 * iz2) * abs_inv_area * 1.004;
                    let pidx = row_idx + px as usize;
                    if iz >= self.inv_z[pidx] {
                        // Soft radial falloff: w0 is 1 at center, 0 at outer rim
                        let center_w = (w0 * abs_inv_area).clamp(0.0, 1.0);
                        let k = 1.0 - (1.0 - factor) * center_w;
                        let ci = pidx * 3;
                        self.rgb[ci] = (self.rgb[ci] as f32 * k) as u8;
                        self.rgb[ci + 1] = (self.rgb[ci + 1] as f32 * k) as u8;
                        self.rgb[ci + 2] = (self.rgb[ci + 2] as f32 * k) as u8;
                    }
                }
                w0 += a12;
                w1 += a20;
                w2 += a01;
            }
        }
    }
}

fn shade_studio_dr(
    n: [f32; 3],
    view_dir: [f32; 3],
    base: [u8; 3],
    specular: f32,
    dr: Option<&DomainRandVisual>,
) -> [u8; 3] {
    let mut key_dir = [0.5145f32, -0.4287, 0.7432];
    let mut fill_dir = [-0.6396f32, 0.5330, 0.5535];
    let (key_s, fill_s, amb_s, ct) = if let Some(d) = dr.filter(|d| d.enabled) {
        let (sy, cy) = d.key_yaw_offset_deg.to_radians().sin_cos();
        key_dir = [
            key_dir[0] * cy - key_dir[1] * sy,
            key_dir[0] * sy + key_dir[1] * cy,
            key_dir[2],
        ];
        fill_dir = [
            fill_dir[0] * cy - fill_dir[1] * sy,
            fill_dir[0] * sy + fill_dir[1] * cy,
            fill_dir[2],
        ];
        (d.key_light_scale, d.fill_light_scale, d.ambient_scale, d.color_temp_rgb)
    } else {
        (1.0, 1.0, 1.0, [1.0, 1.0, 1.0])
    };

    let ndl_key = dot(n, key_dir).max(0.0);
    let ndl_fill = dot(n, fill_dir).max(0.0);
    let hemi = (0.28 + 0.14 * (n[2] * 0.5 + 0.5)) * amb_s;

    let r_lit = (hemi + 0.60 * key_s * ndl_key + 0.16 * fill_s * ndl_fill) * ct[0];
    let g_lit = (hemi + 0.59 * key_s * ndl_key + 0.19 * fill_s * ndl_fill) * ct[1];
    let b_lit = (hemi * 1.04 + 0.56 * key_s * ndl_key + 0.24 * fill_s * ndl_fill) * ct[2];

    let spec = if specular > 0.0 && ndl_key > 0.0 {
        let half = normalize([
            key_dir[0] + view_dir[0],
            key_dir[1] + view_dir[1],
            key_dir[2] + view_dir[2],
        ]);
        let ndh = dot(n, half).max(0.0);
        let p2 = ndh * ndh;
        let p4 = p2 * p2;
        let p8 = p4 * p4;
        let p16 = p8 * p8;
        p16 * specular * 255.0 * key_s
    } else {
        0.0
    };

    [
        (base[0] as f32 * r_lit + spec).clamp(0.0, 255.0) as u8,
        (base[1] as f32 * g_lit + spec).clamp(0.0, 255.0) as u8,
        (base[2] as f32 * b_lit + spec).clamp(0.0, 255.0) as u8,
    ]
}

/// Parses Scene Editor / survey asset appearance colors into balanced studio RGB.
pub fn parse_env_color(color: Option<&str>) -> [u8; 3] {
    let raw = color.unwrap_or("").trim();
    if let Some(hex) = raw.strip_prefix('#') {
        if hex.len() == 6 {
            if let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
            ) {
                return [r, g, b];
            }
        }
    }
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "white" | "off white" | "ivory" => [222, 226, 233],
        "light gray" | "light grey" | "silver" | "aluminum" | "aluminium" => [174, 181, 192],
        "gray" | "grey" | "neutral" | "concrete" | "stone" => [130, 138, 150],
        "dark gray" | "dark grey" | "charcoal" | "slate" | "graphite" => [78, 84, 96],
        "black" | "matte black" | "obsidian" => [48, 53, 62],
        "blue" | "navy" | "cobalt" | "steel blue" => [64, 136, 224],
        "light blue" | "sky" | "cyan" | "teal" => [92, 182, 232],
        "red" | "crimson" | "maroon" => [216, 76, 72],
        "green" | "emerald" | "forest" => [66, 182, 108],
        "brown" | "wood" | "oak" | "walnut" | "tan" => [172, 126, 84],
        "yellow" | "amber" | "gold" => [230, 188, 66],
        "orange" => [232, 130, 52],
        "purple" | "violet" => [146, 102, 212],
        "beige" | "cream" | "sand" => [212, 200, 178],
        _ => {
            if lower.contains("light") && (lower.contains("gray") || lower.contains("grey")) {
                [174, 181, 192]
            } else if lower.contains("dark") && (lower.contains("gray") || lower.contains("grey")) {
                [78, 84, 96]
            } else if lower.contains("white") {
                [222, 226, 233]
            } else if lower.contains("black") {
                [48, 53, 62]
            } else if lower.contains("blue") {
                [64, 136, 224]
            } else if lower.contains("red") {
                [216, 76, 72]
            } else if lower.contains("green") {
                [66, 182, 108]
            } else if lower.contains("wood") || lower.contains("brown") {
                [172, 126, 84]
            } else if lower.contains("yellow") || lower.contains("amber") {
                [230, 188, 66]
            } else if lower.contains("orange") {
                [232, 130, 52]
            } else if lower.contains("gray") || lower.contains("grey") {
                [130, 138, 150]
            } else {
                [144, 154, 170]
            }
        }
    }
}

/// Returns `true` when an environment object is a tall, thin architectural wall.
pub fn is_architectural_wall(obj: &NexusEnvObject) -> bool {
    let dx = obj.dimensions_m[0] as f32;
    let dy = obj.dimensions_m[1] as f32;
    let dz = obj.dimensions_m[2] as f32;
    let thin = dx.min(dy) <= 0.30;
    let wide = dx.max(dy) >= 1.20;
    let tall = dz >= 1.60;
    let lower = obj.name.to_ascii_lowercase();
    (thin && wide && tall) || (lower.contains("wall") && tall && thin)
}

/// Segment-vs-OBB test: checks if the ray from `p0` to `p1` intersects the object's oriented box.
pub fn segment_intersects_env_obj(p0: [f32; 3], p1: [f32; 3], obj: &NexusEnvObject, pad: f32) -> bool {
    let cx = obj.position_m[0] as f32;
    let cy = obj.position_m[1] as f32;
    let cz = (obj.position_m[2] + obj.dimensions_m[2] * 0.5) as f32;
    let hx = (obj.dimensions_m[0] * 0.5) as f32 + pad;
    let hy = (obj.dimensions_m[1] * 0.5) as f32 + pad;
    let hz = (obj.dimensions_m[2] * 0.5) as f32 + pad;
    let yaw = -(obj.yaw_deg as f32).to_radians();
    let (sy, cy_rot) = yaw.sin_cos();

    let to_local = |p: [f32; 3]| -> [f32; 3] {
        let dx = p[0] - cx;
        let dy = p[1] - cy;
        [dx * cy_rot - dy * sy, dx * sy + dy * cy_rot, p[2] - cz]
    };

    let a = to_local(p0);
    let b = to_local(p1);
    let d = sub(b, a);
    let half = [hx, hy, hz];

    let mut tmin = 0.0f32;
    let mut tmax = 0.98f32;
    for k in 0..3 {
        if d[k].abs() < 1e-6 {
            if a[k].abs() > half[k] {
                return false;
            }
        } else {
            let inv = 1.0 / d[k];
            let mut t1 = (-half[k] - a[k]) * inv;
            let mut t2 = (half[k] - a[k]) * inv;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            tmin = tmin.max(t1);
            tmax = tmax.min(t2);
            if tmin > tmax {
                return false;
            }
        }
    }
    true
}

fn select_camera(
    robot: &str,
    view: SimViewWindow,
    has_env_objects: bool,
    base_pose: Option<&nexus3d::rbd::math::Pose>,
) -> Camera3D {
    let is_g1 = robot.eq_ignore_ascii_case("G1");
    let (bx, by, bz, yaw) = base_pose
        .filter(|p| p.translation.x.is_finite() && p.translation.y.is_finite() && p.translation.z.is_finite())
        .map(|p| {
            let q = p.rotation;
            let yaw = (2.0 * (q.w * q.z + q.x * q.y))
                .atan2(1.0 - 2.0 * (q.y * q.y + q.z * q.z));
            (p.translation.x, p.translation.y, p.translation.z, yaw)
        })
        .unwrap_or((0.0, 0.0, 0.0, 0.0));
    let (sy, cy) = yaw.sin_cos();
    let local_to_world = |lx: f32, ly: f32, lz: f32| -> [f32; 3] {
        [bx + lx * cy - ly * sy, by + lx * sy + ly * cy, bz + lz]
    };

    match view {
        SimViewWindow::Operator => {
            if is_g1 {
                Camera3D::look_at(
                    [bx + 1.55, by + 1.20, bz + 0.47],
                    [bx + 0.05, by, bz - 0.10],
                    [0.0, 0.0, 1.0],
                    46.0,
                )
            } else {
                // Follow robot smoothly from an elevated 3/4 vantage
                let (ox, oy, oz) = if has_env_objects {
                    (1.32, -1.18, 1.02)
                } else {
                    (0.86, 0.83, 0.68)
                };
                Camera3D::look_at(
                    [bx + ox, by + oy, bz + oz],
                    [bx + 0.12 * cy, by + 0.12 * sy, bz + 0.27],
                    [0.0, 0.0, 1.0],
                    45.0,
                )
            }
        }
        SimViewWindow::TopDown => {
            let z = if is_g1 {
                3.35
            } else if has_env_objects {
                3.60
            } else {
                1.85
            };
            let cx = if has_env_objects { bx + 0.35 } else { bx + 0.12 };
            Camera3D::look_at([cx, by, z], [cx, by, 0.0], [1.0, 0.0, 0.0], 50.0)
        }
        SimViewWindow::SideProfile => {
            if is_g1 {
                Camera3D::look_at(
                    [bx + 0.08, by - 2.15, bz + 0.06],
                    [bx + 0.08, by, bz - 0.10],
                    [0.0, 0.0, 1.0],
                    44.0,
                )
            } else {
                let y = if has_env_objects { -1.55 } else { -1.25 };
                Camera3D::look_at(
                    [bx + 0.14, by + y, bz + 0.40],
                    [bx + 0.14, by, bz + 0.26],
                    [0.0, 0.0, 1.0],
                    44.0,
                )
            }
        }
        SimViewWindow::RobotHead => {
            if is_g1 {
                Camera3D::look_at(
                    local_to_world(-0.14, -0.04, 0.64),
                    local_to_world(1.10, 0.06, 0.05),
                    [0.0, 0.0, 1.0],
                    54.0,
                )
            } else {
                // Over-the-head egocentric perspective tracking the robot's live heading.
                Camera3D::look_at(
                    local_to_world(-0.22, -0.06, 0.64),
                    local_to_world(0.95, 0.06, 0.24),
                    [0.0, 0.0, 1.0],
                    54.0,
                )
            }
        }
    }
}

/// Encodes an RGB24 buffer (`w * h * 3`) into an in-memory PNG byte vector.
/// Used solely for onboard simulated RGB vision sensors (`/camera/head.png`, `/camera/left_wrist.png`,
/// etc.), never for simulation video recording.
pub fn encode_png(w: u32, h: u32, rgb: &[u8]) -> std::io::Result<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::ImageEncoder;
    let mut buf = Vec::with_capacity((w as usize * h as usize) / 2);
    let encoder = PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, FilterType::Sub);
    encoder
        .write_image(rgb, w, h, image::ExtendedColorType::Rgb8)
        .map_err(|e| std::io::Error::other(format!("PNG encode failed: {e}")))?;
    Ok(buf)
}

/// Renders an external monitoring view (`Operator`, `TopDown`, `SideProfile`, `RobotHead`) straight
/// into an RGB24 buffer (`640x400`) without writing temporary files.
#[allow(clippy::too_many_arguments)]
pub fn render_sim_frame_rgb(
    poses: &[nexus3d::rbd::math::Pose],
    edges: &[(usize, usize, bool)],
    link_bindings: &[LinkBodyBinding],
    robot_model: &RobotRenderModel,
    env: &NexusEnvironment,
    dynamic_env_poses: &HashMap<String, nexus3d::rbd::math::Pose>,
    contacted: &HashSet<String>,
    robot: &str,
    backend_name: &str,
    step: usize,
    view: SimViewWindow,
    hud_note: Option<&str>,
) -> Vec<u8> {
    render_sim_frame_rgb_with_cloth(
        poses,
        edges,
        link_bindings,
        robot_model,
        env,
        dynamic_env_poses,
        &[],
        contacted,
        robot,
        backend_name,
        step,
        view,
        hud_note,
    )
}

/// Renders a studio observer RGB24 frame (`640x400`), including live articulated `SoftCloth` meshes.
#[allow(clippy::too_many_arguments)]
pub fn render_sim_frame_rgb_with_cloth(
    poses: &[nexus3d::rbd::math::Pose],
    edges: &[(usize, usize, bool)],
    link_bindings: &[LinkBodyBinding],
    robot_model: &RobotRenderModel,
    env: &NexusEnvironment,
    dynamic_env_poses: &HashMap<String, nexus3d::rbd::math::Pose>,
    cloth_states: &[crate::LiveClothState],
    contacted: &HashSet<String>,
    robot: &str,
    backend_name: &str,
    step: usize,
    view: SimViewWindow,
    hud_note: Option<&str>,
) -> Vec<u8> {
    let w = FRAME_WIDTH;
    let h = FRAME_HEIGHT;
    let is_g1 = robot.eq_ignore_ascii_case("G1");
    let floor_z = if is_g1 { -0.78f32 } else { 0.0f32 };
    let has_non_floor = env.objects.iter().any(|o| !is_floor_support_object(o, floor_z));
    let has_floor = env.objects.iter().any(|o| is_floor_support_object(o, floor_z));
    let base_pose = link_bindings
        .iter()
        .find(|b| b.link_name == "base_link" || b.link_name == "pelvis")
        .and_then(|b| poses.get(b.body_idx));
    let cam = select_camera(robot, view, has_non_floor || has_floor, base_pose);
    let mut fb = Framebuffer::new(w, h, view);
    render_world_scene(
        &mut fb,
        &cam,
        poses,
        edges,
        link_bindings,
        robot_model,
        env,
        dynamic_env_poses,
        cloth_states,
        contacted,
        is_g1,
        floor_z,
        Some(view),
        None,
    );
    draw_hud_overlay(
        &mut fb.rgb,
        w,
        h,
        view,
        contacted,
        env,
        robot,
        backend_name,
        step,
        0,
        0.0,
        hud_note,
    );
    fb.rgb
}

/// Renders a rectified onboard pinhole camera RGB24 buffer (`w * h * 3`) with NO HUD text overlay,
/// culling `skip_link` (the camera's own housing STL) and using a close near plane (`0.015 m`) so
/// wrist cameras see gripper fingers and nearby cubes cleanly.
#[allow(clippy::too_many_arguments)]
pub fn render_onboard_camera_rgb(
    w: u32,
    h: u32,
    eye: [f32; 3],
    fwd: [f32; 3],
    up_hint: [f32; 3],
    fov_y_deg: f32,
    skip_link: Option<&str>,
    poses: &[nexus3d::rbd::math::Pose],
    edges: &[(usize, usize, bool)],
    link_bindings: &[LinkBodyBinding],
    robot_model: &RobotRenderModel,
    env: &NexusEnvironment,
    dynamic_env_poses: &HashMap<String, nexus3d::rbd::math::Pose>,
) -> Vec<u8> {
    render_onboard_camera_rgb_with_cloth(
        w,
        h,
        eye,
        fwd,
        up_hint,
        fov_y_deg,
        skip_link,
        poses,
        edges,
        link_bindings,
        robot_model,
        env,
        dynamic_env_poses,
        &[],
    )
}

/// Renders a rectified onboard pinhole camera RGB24 buffer including live draped `SoftCloth` meshes
/// and multi-shape procedural/external meshes for pure-RGB vision perception.
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
pub fn render_onboard_camera_rgb_with_cloth(
    w: u32,
    h: u32,
    eye: [f32; 3],
    fwd: [f32; 3],
    up_hint: [f32; 3],
    fov_y_deg: f32,
    skip_link: Option<&str>,
    poses: &[nexus3d::rbd::math::Pose],
    edges: &[(usize, usize, bool)],
    link_bindings: &[LinkBodyBinding],
    robot_model: &RobotRenderModel,
    env: &NexusEnvironment,
    dynamic_env_poses: &HashMap<String, nexus3d::rbd::math::Pose>,
    cloth_states: &[crate::LiveClothState],
) -> Vec<u8> {
    render_onboard_camera_rgb_with_cloth_dr(
        w,
        h,
        eye,
        fwd,
        up_hint,
        fov_y_deg,
        skip_link,
        poses,
        edges,
        link_bindings,
        robot_model,
        env,
        dynamic_env_poses,
        cloth_states,
        None,
        0,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_onboard_camera_rgb_with_cloth_dr(
    w: u32,
    h: u32,
    eye: [f32; 3],
    fwd: [f32; 3],
    up_hint: [f32; 3],
    fov_y_deg: f32,
    skip_link: Option<&str>,
    poses: &[nexus3d::rbd::math::Pose],
    edges: &[(usize, usize, bool)],
    link_bindings: &[LinkBodyBinding],
    robot_model: &RobotRenderModel,
    env: &NexusEnvironment,
    dynamic_env_poses: &HashMap<String, nexus3d::rbd::math::Pose>,
    cloth_states: &[crate::LiveClothState],
    dr: Option<&DomainRandVisual>,
    frame_salt: u64,
) -> Vec<u8> {
    let cam = Camera3D::pinhole(w, h, eye, fwd, up_hint, fov_y_deg, 0.015);
    let mut fb = Framebuffer::new_with_dr(w, h, SimViewWindow::RobotHead, dr);
    let empty_contacts = HashSet::new();
    render_world_scene(
        &mut fb,
        &cam,
        poses,
        edges,
        link_bindings,
        robot_model,
        env,
        dynamic_env_poses,
        cloth_states,
        &empty_contacts,
        false,
        0.0,
        None,
        skip_link,
    );
    fb.apply_sensor_postprocess(frame_salt);
    fb.rgb
}

#[allow(clippy::too_many_arguments)]
fn render_world_scene(
    fb: &mut Framebuffer,
    cam: &Camera3D,
    poses: &[nexus3d::rbd::math::Pose],
    edges: &[(usize, usize, bool)],
    link_bindings: &[LinkBodyBinding],
    robot_model: &RobotRenderModel,
    env: &NexusEnvironment,
    dynamic_env_poses: &HashMap<String, nexus3d::rbd::math::Pose>,
    cloth_states: &[crate::LiveClothState],
    contacted: &HashSet<String>,
    is_g1: bool,
    floor_z: f32,
    view: Option<SimViewWindow>,
    skip_link: Option<&str>,
) {
    let floor_tint = fb
        .dr
        .as_ref()
        .filter(|d| d.enabled)
        .map(|d| d.floor_tint_rgb)
        .unwrap_or([1.0, 1.0, 1.0]);
    let has_floor_objects = env.objects.iter().any(|o| is_floor_support_object(o, floor_z));
    if has_floor_objects {
        for obj in &env.objects {
            if !is_floor_support_object(obj, floor_z) {
                continue;
            }
            let col = tint_rgb(parse_env_color(obj.color.as_deref()), floor_tint);
            draw_env_box(fb, cam, obj, None, col, false, true);
        }
    } else {
        let pad_half = 4.0f32;
        let floor_col = tint_rgb([56u8, 64, 78], floor_tint);
        let p0 = [-pad_half, -pad_half, floor_z];
        let p1 = [pad_half, -pad_half, floor_z];
        let p2 = [pad_half, pad_half, floor_z];
        let p3 = [-pad_half, pad_half, floor_z];
        fb.draw_world_tri(cam, p0, p1, p2, [0.0, 0.0, 1.0], floor_col, false, 0.0, 0.0);
        fb.draw_world_tri(cam, p0, p2, p3, [0.0, 0.0, 1.0], floor_col, false, 0.0, 0.0);
        if view.is_some() {
            let grid_z = floor_z + 0.002;
            for g in -10..=10 {
                let f = g as f32 * 0.25;
                let col = if is_g1 {
                    [166, 175, 187]
                } else if g == 0 {
                    [88, 102, 126]
                } else {
                    [64, 74, 92]
                };
                fb.draw_world_line(cam, [f, -2.5, grid_z], [f, 2.5, grid_z], col, 0.002, 0.7);
                fb.draw_world_line(cam, [-2.5, f, grid_z], [2.5, f, grid_z], col, 0.002, 0.7);
            }
        }
    }

    if let Some(base_pose) = link_bindings
        .iter()
        .find(|b| b.link_name == "base_link" || b.link_name == "pelvis")
        .and_then(|b| poses.get(b.body_idx))
        .filter(|p| p.translation.x.is_finite() && p.translation.y.is_finite())
    {
        fb.draw_floor_shadow(
            cam,
            [base_pose.translation.x, base_pose.translation.y, floor_z],
            0.34,
            0.28,
        );
    }

    let cloth_names: HashSet<&str> = cloth_states.iter().map(|c| c.name.as_str()).collect();
    for obj in &env.objects {
        if is_floor_support_object(obj, floor_z) {
            continue;
        }
        if cloth_names.contains(obj.name.as_str()) {
            continue;
        }
        if view == Some(SimViewWindow::TopDown) && obj.position_m[2] as f32 >= 1.70 {
            continue;
        }
        if let Some(v) = view {
            if v != SimViewWindow::TopDown
                && is_architectural_wall(obj)
                && segment_intersects_env_obj(cam.eye, cam.target, obj, 0.08)
            {
                continue;
            }
        }
        let is_hit = contacted.contains(&obj.name);
        let col = if is_hit && obj.name != "disturbance_block" {
            [236, 68, 62]
        } else {
            let base_c = parse_env_color(obj.color.as_deref());
            if let Some(d) = fb.dr.as_ref().filter(|d| d.enabled) {
                if obj.movable {
                    let s = d.object_value_scale;
                    tint_rgb(base_c, [s, s, s])
                } else {
                    tint_rgb(base_c, d.furniture_tint_rgb)
                }
            } else {
                base_c
            }
        };
        let live_pose = dynamic_env_poses.get(&obj.name);
        let static_hollow = obj.shape == crate::NexusObjectShape::HollowBin
            && live_pose.is_none()
            && !obj.colliders.is_empty();
        let mesh_opt = if static_hollow {
            None
        } else {
            (!obj.id.is_empty())
                .then(|| env.meshes.get(&obj.id))
                .flatten()
                .or_else(|| env.meshes.get(&obj.name))
        };
        if let Some(mesh) = mesh_opt {
            draw_env_mesh(fb, cam, mesh, obj, live_pose, col, is_hit);
        } else {
            draw_env_box(fb, cam, obj, live_pose, col, is_hit, false);
        }
    }

    for cloth in cloth_states {
        let is_hit = contacted.contains(&cloth.name);
        let col = if is_hit {
            [236, 68, 62]
        } else {
            env.objects
                .iter()
                .find(|o| o.name == cloth.name)
                .map(|o| parse_env_color(o.color.as_deref()))
                .unwrap_or([232, 236, 244])
        };
        draw_cloth_mesh(fb, cam, cloth, col);
    }

    let mut rendered_robot_tris = 0usize;
    if robot_model.has_any_meshes() {
        for binding in link_bindings {
            if skip_link.is_some_and(|s| s == binding.link_name) {
                continue;
            }
            let Some(pose) = poses.get(binding.body_idx) else {
                continue;
            };
            if !pose.translation.x.is_finite()
                || !pose.translation.y.is_finite()
                || !pose.translation.z.is_finite()
            {
                continue;
            }
            let Some(mesh) = robot_model.links_by_name.get(&binding.link_name) else {
                continue;
            };
            let t = [pose.translation.x, pose.translation.y, pose.translation.z];
            let q = [
                pose.rotation.x,
                pose.rotation.y,
                pose.rotation.z,
                pose.rotation.w,
            ];
            // Fast bounding-sphere frustum cull: skips torso/base/wheels/rear-arm on onboard cams.
            let c_world = add(quat_rotate(q, mesh.bound_center), t);
            let c_cam = cam.world_to_cam(c_world);
            let r = mesh.bound_radius;
            if c_cam[2] + r < cam.near {
                continue;
            }
            let z_pos = c_cam[2].max(0.0);
            let pad = r * 1.25;
            if c_cam[0].abs() > (z_pos + r) * (cam.cx / cam.focal) + pad
                || c_cam[1].abs() > (z_pos + r) * (cam.cy / cam.focal) + pad
            {
                continue;
            }
            for tri in &mesh.tris {
                let p0 = add(quat_rotate(q, tri.v0), t);
                let p1 = add(quat_rotate(q, tri.v1), t);
                let p2 = add(quat_rotate(q, tri.v2), t);
                let wn = quat_rotate(q, tri.normal);
                let color = if view.is_some() && binding.is_target_link {
                    blend_rgb(tri.color, [56, 224, 240], 0.24)
                } else {
                    tri.color
                };
                fb.draw_world_tri(cam, p0, p1, p2, wn, color, tri.double_sided, 0.16, 0.0);
                rendered_robot_tris += 1;
            }
        }
    }
    if rendered_robot_tris < 120 {
        draw_solid_articulated_fallback(fb, cam, poses, edges, is_g1);
    }
}

fn draw_env_mesh(
    fb: &mut Framebuffer,
    cam: &Camera3D,
    mesh: &crate::NexusEnvMesh,
    obj: &NexusEnvObject,
    live_pose: Option<&nexus3d::rbd::math::Pose>,
    fallback_color: [u8; 3],
    is_hit: bool,
) {
    let (t, q) = if let Some(pose) = live_pose.filter(|p| {
        p.translation.x.is_finite() && p.translation.y.is_finite() && p.translation.z.is_finite()
    }) {
        (
            [pose.translation.x, pose.translation.y, pose.translation.z],
            [
                pose.rotation.x,
                pose.rotation.y,
                pose.rotation.z,
                pose.rotation.w,
            ],
        )
    } else {
        let half = (obj.yaw_deg as f32).to_radians() * 0.5;
        let dz = obj.dimensions_m[2].max(0.0004) as f32;
        (
            [
                obj.position_m[0] as f32,
                obj.position_m[1] as f32,
                obj.position_m[2] as f32 + dz * 0.5,
            ],
            [0.0, 0.0, half.sin(), half.cos()],
        )
    };
    let spec = if obj.movable { 0.14 } else { 0.05 };
    for (ti, &[i0, i1, i2]) in mesh.triangles.iter().enumerate() {
        let (Some(&v0), Some(&v1), Some(&v2)) = (
            mesh.vertices.get(i0 as usize),
            mesh.vertices.get(i1 as usize),
            mesh.vertices.get(i2 as usize),
        ) else {
            continue;
        };
        let p0 = add(quat_rotate(q, v0), t);
        let p1 = add(quat_rotate(q, v1), t);
        let p2 = add(quat_rotate(q, v2), t);
        let n = normalize(cross(sub(p1, p0), sub(p2, p0)));
        if dot(n, n) < 1e-8 {
            continue;
        }
        let col = if is_hit {
            fallback_color
        } else {
            mesh.colors.get(ti).copied().unwrap_or(fallback_color)
        };
        fb.draw_world_tri(cam, p0, p1, p2, n, col, true, spec, 0.0);
    }
}

fn draw_cloth_mesh(
    fb: &mut Framebuffer,
    cam: &Camera3D,
    cloth: &crate::LiveClothState,
    color: [u8; 3],
) {
    let Some((pos, _nrm, idx)) = crate::object_library::skin_draped_cloth_mesh(cloth, 2) else {
        return;
    };
    for tri in idx.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize * 3, tri[1] as usize * 3, tri[2] as usize * 3);
        if i0 + 2 >= pos.len() || i1 + 2 >= pos.len() || i2 + 2 >= pos.len() {
            continue;
        }
        let p0 = [pos[i0], pos[i0 + 1], pos[i0 + 2]];
        let p1 = [pos[i1], pos[i1 + 1], pos[i1 + 2]];
        let p2 = [pos[i2], pos[i2 + 1], pos[i2 + 2]];
        let n = normalize(cross(sub(p1, p0), sub(p2, p0)));
        if dot(n, n) < 1e-8 {
            continue;
        }
        fb.draw_world_tri(cam, p0, p1, p2, n, color, true, 0.04, 0.0);
    }
}

fn draw_env_box(
    fb: &mut Framebuffer,
    cam: &Camera3D,
    obj: &NexusEnvObject,
    live_pose: Option<&nexus3d::rbd::math::Pose>,
    color: [u8; 3],
    is_hit: bool,
    is_floor: bool,
) {
    if live_pose.is_none() && !obj.colliders.is_empty() {
        let cx = obj.position_m[0] as f32;
        let cy = obj.position_m[1] as f32;
        let pz = obj.position_m[2] as f32;
        let yaw = (obj.yaw_deg as f32).to_radians();
        let (sy, cy_rot) = yaw.sin_cos();
        for sub in &obj.colliders {
            let lx = sub.center_m[0] as f32;
            let ly = sub.center_m[1] as f32;
            let lz = sub.center_m[2] as f32;
            let wx = cx + lx * cy_rot - ly * sy;
            let wy = cy + lx * sy + ly * cy_rot;
            let sz = sub.size_m[2] as f32;
            let wz_bot = pz + lz - sz * 0.5;
            let sub_lower = sub.name.to_ascii_lowercase();
            let sub_col = if !is_hit && sub_lower.contains("bin_floor") {
                [
                    ((color[0] as u16 * 68) / 100) as u8,
                    ((color[1] as u16 * 68) / 100) as u8,
                    ((color[2] as u16 * 68) / 100) as u8,
                ]
            } else if !is_hit && sub_lower.contains("leg") {
                [
                    ((color[0] as u16 * 84) / 100) as u8,
                    ((color[1] as u16 * 84) / 100) as u8,
                    ((color[2] as u16 * 84) / 100) as u8,
                ]
            } else {
                color
            };
            draw_oriented_box(
                fb,
                cam,
                [wx, wy, wz_bot],
                [sub.size_m[0] as f32, sub.size_m[1] as f32, sz],
                yaw,
                None,
                sub_col,
                is_hit,
                is_floor,
            );
        }
        return;
    }

    draw_oriented_box(
        fb,
        cam,
        [
            obj.position_m[0] as f32,
            obj.position_m[1] as f32,
            obj.position_m[2] as f32,
        ],
        [
            obj.dimensions_m[0] as f32,
            obj.dimensions_m[1] as f32,
            obj.dimensions_m[2] as f32,
        ],
        (obj.yaw_deg as f32).to_radians(),
        live_pose,
        color,
        is_hit,
        is_floor,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_oriented_box(
    fb: &mut Framebuffer,
    cam: &Camera3D,
    position: [f32; 3],
    dimensions: [f32; 3],
    yaw: f32,
    live_pose: Option<&nexus3d::rbd::math::Pose>,
    color: [u8; 3],
    is_hit: bool,
    is_floor: bool,
) {
    let hx = dimensions[0] * 0.5;
    let hy = dimensions[1] * 0.5;
    let hz = dimensions[2] * 0.5;

    let (c, normals) = if let Some(pose) = live_pose.filter(|p| {
        p.translation.x.is_finite() && p.translation.y.is_finite() && p.translation.z.is_finite()
    }) {
        let t = [pose.translation.x, pose.translation.y, pose.translation.z];
        let q = [pose.rotation.x, pose.rotation.y, pose.rotation.z, pose.rotation.w];
        let world = |lx: f32, ly: f32, lz: f32| -> [f32; 3] {
            add(quat_rotate(q, [lx, ly, lz]), t)
        };
        let corners = [
            world(-hx, -hy, -hz),
            world(hx, -hy, -hz),
            world(hx, hy, -hz),
            world(-hx, hy, -hz),
            world(-hx, -hy, hz),
            world(hx, -hy, hz),
            world(hx, hy, hz),
            world(-hx, hy, hz),
        ];
        let ns = [
            quat_rotate(q, [0.0, 0.0, 1.0]),
            quat_rotate(q, [0.0, 0.0, -1.0]),
            quat_rotate(q, [1.0, 0.0, 0.0]),
            quat_rotate(q, [-1.0, 0.0, 0.0]),
            quat_rotate(q, [0.0, 1.0, 0.0]),
            quat_rotate(q, [0.0, -1.0, 0.0]),
        ];
        (corners, ns)
    } else {
        let cx = position[0];
        let cy = position[1];
        let z0 = position[2];
        let z1 = position[2] + dimensions[2];
        let (sy, cy_rot) = yaw.sin_cos();

        let world = |lx: f32, ly: f32, lz: f32| -> [f32; 3] {
            [cx + lx * cy_rot - ly * sy, cy + lx * sy + ly * cy_rot, lz]
        };
        let rot_n = |nx: f32, ny: f32, nz: f32| -> [f32; 3] {
            [nx * cy_rot - ny * sy, nx * sy + ny * cy_rot, nz]
        };
        let corners = [
            world(-hx, -hy, z0),
            world(hx, -hy, z0),
            world(hx, hy, z0),
            world(-hx, hy, z0),
            world(-hx, -hy, z1),
            world(hx, -hy, z1),
            world(hx, hy, z1),
            world(-hx, hy, z1),
        ];
        let ns = [
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
            rot_n(1.0, 0.0, 0.0),
            rot_n(-1.0, 0.0, 0.0),
            rot_n(0.0, 1.0, 0.0),
            rot_n(0.0, -1.0, 0.0),
        ];
        (corners, ns)
    };

    // Outward-facing CCW quads for all 6 box faces
    let faces: [([usize; 4], [f32; 3]); 6] = [
        ([4, 5, 6, 7], normals[0]), // +Z top
        ([0, 3, 2, 1], normals[1]), // -Z bottom
        ([1, 2, 6, 5], normals[2]), // +X
        ([3, 0, 4, 7], normals[3]), // -X
        ([2, 3, 7, 6], normals[4]), // +Y
        ([0, 1, 5, 4], normals[5]), // -Y
    ];

    let spec = if is_floor { 0.0 } else { 0.05 };
    for (idx, normal) in faces {
        if is_floor && normal[2] < 0.5 {
            continue;
        }
        fb.draw_world_tri(fb_cam(cam), c[idx[0]], c[idx[1]], c[idx[2]], normal, color, false, spec, 0.0);
        fb.draw_world_tri(fb_cam(cam), c[idx[0]], c[idx[2]], c[idx[3]], normal, color, false, spec, 0.0);
    }

    if !is_floor {
        let edge_col = if is_hit {
            [255, 198, 68]
        } else {
            [
                ((color[0] as u16 * 56) / 100) as u8,
                ((color[1] as u16 * 56) / 100) as u8,
                ((color[2] as u16 * 56) / 100) as u8,
            ]
        };
        let alpha = if is_hit { 0.95 } else { 0.65 };
        for &(a, b) in &[
            (0, 1), (1, 2), (2, 3), (3, 0),
            (4, 5), (5, 6), (6, 7), (7, 4),
            (0, 4), (1, 5), (2, 6), (3, 7),
        ] {
            fb.draw_world_line(cam, c[a], c[b], edge_col, 0.0035, alpha);
        }
    }
}

#[inline]
fn fb_cam(cam: &Camera3D) -> &Camera3D {
    cam
}

fn draw_solid_articulated_fallback(
    fb: &mut Framebuffer,
    cam: &Camera3D,
    poses: &[nexus3d::rbd::math::Pose],
    edges: &[(usize, usize, bool)],
    is_g1: bool,
) {
    // Draw solid shaded torso / base box so the humanoid / mobile base has unmistakable volume
    if is_g1 {
        let mut raw = Vec::new();
        // Pelvis & torso volumes
        append_box_tris([-0.08, -0.11, -0.05], [0.08, 0.11, 0.08], &mut raw);
        for (a, b, c) in raw.drain(..) {
            let n = normalize(cross(sub(b, a), sub(c, a)));
            fb.draw_world_tri(cam, a, b, c, n, [118, 128, 144], false, 0.14, 0.0);
        }
        append_box_tris([-0.09, -0.14, 0.08], [0.09, 0.14, 0.36], &mut raw);
        for (a, b, c) in raw.drain(..) {
            let n = normalize(cross(sub(b, a), sub(c, a)));
            fb.draw_world_tri(cam, a, b, c, n, [178, 188, 204], false, 0.16, 0.0);
        }
        // Head dome
        append_icosphere_tris([0.02, 0.0, 0.48], 0.085, &mut raw);
        for (a, b, c) in raw.drain(..) {
            let n = normalize(cross(sub(b, a), sub(c, a)));
            fb.draw_world_tri(cam, a, b, c, n, [64, 72, 86], false, 0.22, 0.0);
        }
    } else {
        let mut raw = Vec::new();
        append_box_tris([-0.17, -0.22, 0.03], [0.17, 0.22, 0.28], &mut raw);
        for (a, b, c) in raw {
            let n = normalize(cross(sub(b, a), sub(c, a)));
            fb.draw_world_tri(cam, a, b, c, n, [212, 220, 232], false, 0.14, 0.0);
        }
    }

    // Solid z-buffered 3D limb prisms + spherical joint hubs along every kinematic edge
    let mut drawn_hubs: HashSet<usize> = HashSet::new();
    for &(p, c, is_target) in edges {
        if p == 0 || c == 0 {
            continue;
        }
        let (Some(pa_pose), Some(pb_pose)) = (poses.get(p), poses.get(c)) else {
            continue;
        };
        let pa = [pa_pose.translation.x, pa_pose.translation.y, pa_pose.translation.z];
        let pb = [pb_pose.translation.x, pb_pose.translation.y, pb_pose.translation.z];
        if !pa[0].is_finite() || !pb[0].is_finite() {
            continue;
        }
        let len = length(sub(pb, pa));
        let col = if is_target {
            [56, 214, 234]
        } else if is_g1 {
            [170, 182, 200]
        } else if pa[2] > 0.25 || pb[2] > 0.25 {
            [238, 120, 32]
        } else {
            [196, 204, 218]
        };

        if len > 0.015 {
            let radius = if is_g1 { 0.032 } else { 0.026 };
            draw_3d_segment_prism(fb, cam, pa, pb, radius, col);
        }

        if drawn_hubs.insert(c) {
            let mut sphere = Vec::new();
            let hub_col = if is_target {
                [88, 236, 250]
            } else if is_g1 {
                [76, 148, 228]
            } else {
                [56, 64, 78]
            };
            append_icosphere_tris(pb, if is_g1 { 0.036 } else { 0.028 }, &mut sphere);
            for (a, b, d) in sphere {
                let n = normalize(cross(sub(b, a), sub(d, a)));
                fb.draw_world_tri(cam, a, b, d, n, hub_col, false, 0.20, 0.0);
            }
        }
    }
}

fn draw_3d_segment_prism(
    fb: &mut Framebuffer,
    cam: &Camera3D,
    a: [f32; 3],
    b: [f32; 3],
    radius: f32,
    color: [u8; 3],
) {
    let dir = normalize(sub(b, a));
    let ref_v = if dir[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
    let u = normalize(cross(dir, ref_v));
    let v = cross(dir, u);
    let sides = 8usize;
    for i in 0..sides {
        let t0 = (i as f32 / sides as f32) * std::f32::consts::TAU;
        let t1 = ((i + 1) as f32 / sides as f32) * std::f32::consts::TAU;
        let o0 = add(scale_v(u, radius * t0.cos()), scale_v(v, radius * t0.sin()));
        let o1 = add(scale_v(u, radius * t1.cos()), scale_v(v, radius * t1.sin()));
        let a0 = add(a, o0);
        let a1 = add(a, o1);
        let b0 = add(b, o0);
        let b1 = add(b, o1);
        let n1 = normalize(cross(sub(a1, a0), sub(b1, a0)));
        fb.draw_world_tri(cam, a0, a1, b1, n1, color, false, 0.16, 0.0);
        fb.draw_world_tri(cam, a0, b1, b0, n1, color, false, 0.16, 0.0);
    }
}

fn append_box_tris(min: [f32; 3], max: [f32; 3], out: &mut Vec<([f32; 3], [f32; 3], [f32; 3])>) {
    let c = [
        [min[0], min[1], min[2]],
        [max[0], min[1], min[2]],
        [max[0], max[1], min[2]],
        [min[0], max[1], min[2]],
        [min[0], min[1], max[2]],
        [max[0], min[1], max[2]],
        [max[0], max[1], max[2]],
        [min[0], max[1], max[2]],
    ];
    let quads = [
        [4, 5, 6, 7],
        [0, 3, 2, 1],
        [1, 2, 6, 5],
        [3, 0, 4, 7],
        [2, 3, 7, 6],
        [0, 1, 5, 4],
    ];
    for q in quads {
        out.push((c[q[0]], c[q[1]], c[q[2]]));
        out.push((c[q[0]], c[q[2]], c[q[3]]));
    }
}

fn append_cylinder_tris(
    radius: f32,
    length: f32,
    sides: usize,
    out: &mut Vec<([f32; 3], [f32; 3], [f32; 3])>,
) {
    let hz = (length * 0.5).max(0.002);
    let r = radius.max(0.002);
    let top_c = [0.0, 0.0, hz];
    let bot_c = [0.0, 0.0, -hz];
    for i in 0..sides {
        let a0 = (i as f32 / sides as f32) * std::f32::consts::TAU;
        let a1 = ((i + 1) as f32 / sides as f32) * std::f32::consts::TAU;
        let b0 = [r * a0.cos(), r * a0.sin(), -hz];
        let b1 = [r * a1.cos(), r * a1.sin(), -hz];
        let t0 = [r * a0.cos(), r * a0.sin(), hz];
        let t1 = [r * a1.cos(), r * a1.sin(), hz];
        out.push((b0, b1, t1));
        out.push((b0, t1, t0));
        out.push((top_c, t0, t1));
        out.push((bot_c, b1, b0));
    }
}

fn append_icosphere_tris(
    center: [f32; 3],
    radius: f32,
    out: &mut Vec<([f32; 3], [f32; 3], [f32; 3])>,
) {
    let r = radius.max(0.004);
    let t = (1.0 + 5.0f32.sqrt()) * 0.5;
    let raw_v = [
        [-1.0, t, 0.0], [1.0, t, 0.0], [-1.0, -t, 0.0], [1.0, -t, 0.0],
        [0.0, -1.0, t], [0.0, 1.0, t], [0.0, -1.0, -t], [0.0, 1.0, -t],
        [t, 0.0, -1.0], [t, 0.0, 1.0], [-t, 0.0, -1.0], [-t, 0.0, 1.0],
    ];
    let verts: Vec<[f32; 3]> = raw_v
        .iter()
        .map(|&v| add(center, scale_v(normalize(v), r)))
        .collect();
    let faces = [
        [0, 11, 5], [0, 5, 1], [0, 1, 7], [0, 7, 10], [0, 10, 11],
        [1, 5, 9], [5, 11, 4], [11, 10, 2], [10, 7, 6], [7, 1, 8],
        [3, 9, 4], [3, 4, 2], [3, 2, 6], [3, 6, 8], [3, 8, 9],
        [4, 9, 5], [2, 4, 11], [6, 2, 10], [8, 6, 7], [9, 8, 1],
    ];
    for f in faces {
        out.push((verts[f[0]], verts[f[1]], verts[f[2]]));
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_hud_overlay(
    rgb: &mut [u8],
    w: u32,
    h: u32,
    view: SimViewWindow,
    contacted: &HashSet<String>,
    env: &NexusEnvironment,
    robot: &str,
    backend_name: &str,
    step: usize,
    frame_idx: usize,
    q_rel: f32,
    hud_note: Option<&str>,
) {
    // Top-left window badge showing which simulation camera window is rendered
    let tag = view.hud_tag();
    let badge_w = (tag.len() as u32 * 7 + 16).min(w);
    for y in 10..28 {
        for x in 10..(10 + badge_w).min(w) {
            let idx = ((y * w + x) * 3) as usize;
            rgb[idx] = ((rgb[idx] as u16 * 32) / 100) as u8;
            rgb[idx + 1] = ((rgb[idx + 1] as u16 * 36) / 100) as u8;
            rgb[idx + 2] = ((rgb[idx + 2] as u16 * 46) / 100) as u8;
        }
    }
    draw_hud_text(rgb, w, h, 18, 16, tag, [156, 224, 245]);

    // Bottom translucent telemetry strip
    let hud_y0 = h.saturating_sub(30);
    for y in hud_y0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 3) as usize;
            rgb[idx] = ((rgb[idx] as u16 * 32) / 100) as u8;
            rgb[idx + 1] = ((rgb[idx + 1] as u16 * 32) / 100) as u8;
            rgb[idx + 2] = ((rgb[idx + 2] as u16 * 36) / 100) as u8;
        }
    }
    for x in 0..w {
        let idx = ((hud_y0 * w + x) * 3) as usize;
        rgb[idx] = 56;
        rgb[idx + 1] = 68;
        rgb[idx + 2] = 88;
    }

    let dot_col = if contacted.is_empty() {
        [48, 209, 88]
    } else {
        [255, 69, 58]
    };
    draw_2d_disc(rgb, w, h, 16, (hud_y0 + 15) as i32, 4, dot_col);

    let hud_text = if let Some(note) = hud_note {
        format!(
            "NEXUS3D {}  {}  S{:04}  {}",
            backend_name.to_uppercase(),
            robot.to_uppercase(),
            step,
            note.to_uppercase()
        )
    } else if !contacted.is_empty() {
        format!(
            "NEXUS3D {}  {}  S{:03}  Q {:+.3}  OBJ {}  CONTACT",
            backend_name.to_uppercase(),
            robot.to_uppercase(),
            step,
            q_rel,
            env.objects.len()
        )
    } else if !env.objects.is_empty() || env.gravity_z.abs() > 0.05 {
        format!(
            "NEXUS3D {}  {}  S{:03}  Q {:+.3}  OBJ {}  G {:.1}",
            backend_name.to_uppercase(),
            robot.to_uppercase(),
            step,
            q_rel,
            env.objects.len(),
            env.gravity_z
        )
    } else {
        format!(
            "NEXUS3D {}  {}  S{:03}  Q {:+.4} RAD  F{:02}",
            backend_name.to_uppercase(),
            robot.to_uppercase(),
            step,
            q_rel,
            frame_idx + 1
        )
    };
    draw_hud_text(rgb, w, h, 28, hud_y0 + 11, &hud_text, [224, 232, 244]);
}

fn draw_2d_disc(rgb: &mut [u8], w: u32, h: u32, cx: i32, cy: i32, r: i32, col: [u8; 3]) {
    for dy in -r..=r {
        let y = cy + dy;
        if y < 0 || y >= h as i32 {
            continue;
        }
        for dx in -r..=r {
            let x = cx + dx;
            if x < 0 || x >= w as i32 {
                continue;
            }
            if dx * dx + dy * dy <= r * r {
                let idx = ((y as u32 * w + x as u32) * 3) as usize;
                rgb[idx] = col[0];
                rgb[idx + 1] = col[1];
                rgb[idx + 2] = col[2];
            }
        }
    }
}

fn draw_hud_text(rgb: &mut [u8], w: u32, h: u32, mut x0: u32, y0: u32, text: &str, col: [u8; 3]) {
    for ch in text.chars() {
        let g = hud_glyph(ch);
        for (ry, row) in g.iter().enumerate() {
            let py = y0 + ry as u32;
            if py >= h {
                continue;
            }
            for rx in 0..5u32 {
                if (row >> (4 - rx)) & 1 != 0 {
                    let px = x0 + rx;
                    if px < w {
                        let idx = ((py * w + px) * 3) as usize;
                        rgb[idx] = col[0];
                        rgb[idx + 1] = col[1];
                        rgb[idx + 2] = col[2];
                    }
                }
            }
        }
        x0 += 7;
    }
}

fn hud_glyph(c: char) -> [u8; 7] {
    match c {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x0E, 0x11, 0x01, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x11, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        _ => [0; 7],
    }
}

#[inline]
fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale_v(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn length(a: [f32; 3]) -> f32 {
    dot(a, a).sqrt()
}

#[inline]
fn normalize(a: [f32; 3]) -> [f32; 3] {
    let l = length(a);
    if l > 1e-8 {
        [a[0] / l, a[1] / l, a[2] / l]
    } else {
        [0.0, 0.0, 1.0]
    }
}

#[inline]
fn quat_rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let u = [q[0], q[1], q[2]];
    let w = q[3];
    let t = scale_v(cross(u, v), 2.0);
    add(add(v, scale_v(t, w)), cross(u, t))
}

#[inline]
fn blend_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let inv = 1.0 - t;
    [
        (a[0] as f32 * inv + b[0] as f32 * t).clamp(0.0, 255.0) as u8,
        (a[1] as f32 * inv + b[1] as f32 * t).clamp(0.0, 255.0) as u8,
        (a[2] as f32 * inv + b[2] as f32 * t).clamp(0.0, 255.0) as u8,
    ]
}
