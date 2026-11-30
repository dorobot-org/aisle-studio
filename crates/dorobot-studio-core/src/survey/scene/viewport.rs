//! Metric floor grid and depth-tested cuboids shared by the editor's two projections.
use super::{Revision, Scene};
use crate::survey::asset::Asset;
use crate::survey::mesh::{Element, Mesh, Mode, Selection, Tessellation};
use image::{Rgb, RgbImage};
use std::collections::HashMap;

pub const WIDTH: u32 = 800;
pub const HEIGHT: u32 = 448;

#[derive(Clone, Copy)]
pub struct Camera {
    azimuth: f64,
    elevation: f64,
    scale: f64,
    origin: [f64; 2],
    z_center: f64,
    screen: [f64; 2],
}

impl Camera {
    pub fn new(room: [f64; 2], top: bool) -> Self {
        let azimuth: f64 = if top { 0. } else { 0.55 };
        let elevation: f64 = if top {
            std::f64::consts::FRAC_PI_2
        } else {
            0.84
        };
        let (s, c) = azimuth.sin_cos();
        let projected_w = room[0] * c.abs() + room[1] * s.abs();
        let projected_h = (room[0] * s.abs() + room[1] * c.abs()) * elevation.sin();
        let scale = (720. / projected_w).min(320. / projected_h);
        Self {
            azimuth,
            elevation,
            scale,
            origin: [0.; 2],
            z_center: 0.,
            screen: [0.; 2],
        }
    }

    /// Frame the two bound objects, accounting for their measured extent and the tabletop height.
    pub fn task_view(
        scene: &Scene,
        assets: &HashMap<Revision, Asset>,
        pickup: Option<&str>,
        support: Option<&str>,
    ) -> Self {
        let mut low = [f64::INFINITY; 2];
        let mut high = [f64::NEG_INFINITY; 2];
        let mut height: f64 = 0.;
        for i in scene
            .instances
            .iter()
            .filter(|i| Some(i.id.as_str()) == pickup || Some(i.id.as_str()) == support)
        {
            let Some(asset) = assets.get(&i.asset) else {
                continue;
            };
            let (sin, cos) = i.yaw_deg.to_radians().sin_cos();
            for b in &asset.geometry.colliders {
                let x = i.position_m[0] + cos * b.center_m[0] - sin * b.center_m[1];
                let y = i.position_m[1] + sin * b.center_m[0] + cos * b.center_m[1];
                let ext = [
                    (cos.abs() * b.size_m[0] + sin.abs() * b.size_m[1]) / 2.,
                    (sin.abs() * b.size_m[0] + cos.abs() * b.size_m[1]) / 2.,
                ];
                for (k, n) in [x, y].into_iter().enumerate() {
                    low[k] = low[k].min(n - ext[k]);
                    high[k] = high[k].max(n + ext[k]);
                }
                height = height.max(i.position_m[2] + b.center_m[2] + b.size_m[2] / 2.);
            }
        }
        if !low[0].is_finite() {
            return Self::new(scene.room_m, false);
        }
        let size = [
            (high[0] - low[0] + 0.65).max(1.5),
            (high[1] - low[1] + 0.65 + height).max(1.5),
        ];
        let mut cam = Self::new(size, false);
        cam.origin = [
            (low[0] + high[0]) / 2.,
            (low[1] + high[1]) / 2. + height * 0.33,
        ];
        cam
    }
    pub fn for_mesh(mesh: &Mesh) -> Self {
        let (lo, hi) = mesh.bounds();
        let extent = (0..3)
            .map(|k| (hi[k] - lo[k]).powi(2))
            .sum::<f64>()
            .sqrt()
            .max(0.001);
        let mut c = Self::new([extent; 2], false);
        c.scale = 350. / extent;
        c.origin = [(lo[0] + hi[0]) / 2., (lo[1] + hi[1]) / 2.];
        c.z_center = (lo[2] + hi[2]) / 2.;
        c.screen[1] = -23.;
        c
    }
    pub fn orbit(&mut self, dx: f64, dy: f64) {
        self.azimuth += dx * 0.009;
        self.elevation = (self.elevation + dy * 0.009).clamp(-1.56, 1.56);
        if self.elevation.abs() < 0.001 {
            self.elevation = 0.001;
        }
    }
    pub fn zoom(&mut self, steps: f64) {
        self.scale = (self.scale * (steps * 0.12).exp()).clamp(0.01, 1e7);
    }
    pub fn pan(&mut self, dx: f64, dy: f64) {
        self.screen[0] += dx;
        self.screen[1] += dy;
    }
    pub fn planar(&mut self) {
        self.azimuth = 0.;
        self.elevation = std::f64::consts::FRAC_PI_2;
    }
    pub fn project(&self, [x, y, z]: [f64; 3]) -> [f64; 3] {
        let (s, c) = self.azimuth.sin_cos();
        let (v, w) = self.elevation.sin_cos();
        let (x, y) = (x - self.origin[0], y - self.origin[1]);
        let away = x * s + y * c;
        [
            400. + self.screen[0] + self.scale * (x * c - y * s),
            247. + self.screen[1] - self.scale * (away * v + (z - self.z_center) * w),
            -away * w + z * v,
        ]
    }

    pub fn handle(&self, pivot: [f64; 3], axis: usize) -> ([f64; 2], [f64; 2]) {
        let p = self.project(pivot);
        let mut end = pivot;
        end[axis] += 1.;
        let q = self.project(end);
        let dx = q[0] - p[0];
        let dy = q[1] - p[1];
        let length = dx.hypot(dy);
        if length < 1e-6 {
            return ([p[0], p[1]], [p[0], p[1]]);
        }
        (
            [p[0], p[1]],
            [p[0] + 38. * dx / length, p[1] + 38. * dy / length],
        )
    }
    pub fn handle_at(&self, pivot: [f64; 3], px: f64, py: f64) -> Option<usize> {
        (0..3).find(|&axis| {
            let (p, q) = self.handle(pivot, axis);
            (p[0] - q[0]).hypot(p[1] - q[1]) > 10. && (q[0] - px).hypot(q[1] - py) < 8.
        })
    }
    pub fn axis_distance(&self, axis: usize, start: [f64; 2], end: [f64; 2]) -> f64 {
        let o = self.project([0.; 3]);
        let mut basis = [0.; 3];
        basis[axis] = 1.;
        let t = self.project(basis);
        let (dx, dy) = (t[0] - o[0], t[1] - o[1]);
        let n = dx * dx + dy * dy;
        if n < 1e-8 {
            return 0.;
        }
        ((end[0] - start[0]) * dx + (end[1] - start[1]) * dy) / n
    }
    pub fn floor(&self, px: f64, py: f64, height: f64) -> [f64; 2] {
        let (s, c) = self.azimuth.sin_cos();
        let (v, w) = self.elevation.sin_cos();
        let right = (px - 400. - self.screen[0]) / self.scale;
        let away = ((247. + self.screen[1] - py) / self.scale - (height - self.z_center) * w) / v;
        [
            right * c + away * s + self.origin[0],
            -right * s + away * c + self.origin[1],
        ]
    }
}

fn clip_triangle(
    points: [[f64; 3]; 3],
    heights: [f64; 3],
    limit: Option<f64>,
    mut draw: impl FnMut([[f64; 3]; 3]),
) {
    let Some(z) = limit else {
        draw(points);
        return;
    };
    if heights.iter().all(|&v| v <= z) {
        draw(points);
        return;
    }
    let mut out = [[0.; 3]; 4];
    let mut count = 0;
    for b in 0..3 {
        let a = (b + 2) % 3;
        let (za, zb) = (heights[a], heights[b]);
        if (za <= z) != (zb <= z) {
            let t = (z - za) / (zb - za);
            out[count] = std::array::from_fn(|k| points[a][k] + t * (points[b][k] - points[a][k]));
            count += 1;
        }
        if zb <= z {
            out[count] = points[b];
            count += 1;
        }
    }
    for i in 2..count {
        draw([out[0], out[i - 1], out[i]]);
    }
}

fn raster(
    image: &mut RgbImage,
    ids: &mut [Option<usize>],
    depths: &mut [f64],
    [a, b, c]: [[f64; 3]; 3],
    index: usize,
    color: Rgb<u8>,
) {
    let cross = |p: [f64; 3], q: [f64; 3], x: f64, y: f64| {
        (q[0] - p[0]) * (y - p[1]) - (q[1] - p[1]) * (x - p[0])
    };
    let area = cross(a, b, c[0], c[1]);
    if area.abs() < 1e-9 {
        return;
    }
    let lo = |k: usize| a[k].min(b[k]).min(c[k]).floor().max(0.) as u32;
    let hi = |k: usize, cap: u32| (a[k].max(b[k]).max(c[k]).ceil().max(0.) as u32).min(cap);
    for y in lo(1)..hi(1, HEIGHT) {
        for x in lo(0)..hi(0, WIDTH) {
            let (u, v) = (x as f64 + 0.5, y as f64 + 0.5);
            let p = cross(b, c, u, v) / area;
            let q = cross(c, a, u, v) / area;
            let r = 1. - p - q;
            if p.min(q).min(r) < -1e-9 {
                continue;
            }
            let z = p * a[2] + q * b[2] + r * c[2];
            let n = y as usize * WIDTH as usize + x as usize;
            if z >= depths[n] {
                depths[n] = z;
                ids[n] = Some(index);
                image.put_pixel(x, y, color);
            }
        }
    }
}

pub struct Viewport {
    pub image: RgbImage,
    ids: Vec<Option<usize>>,
}

impl Viewport {
    pub fn modeling(
        mesh: &Mesh,
        tess: &Tessellation,
        camera: Camera,
        mode: Mode,
        selection: &Selection,
    ) -> Self {
        let mut image = RgbImage::from_pixel(WIDTH, HEIGHT, Rgb([231, 237, 241]));
        let mut ids = vec![None; (WIDTH * HEIGHT) as usize];
        let mut depths = vec![f64::NEG_INFINITY; ids.len()];
        let points: Vec<_> = mesh.vertices.iter().map(|&p| camera.project(p)).collect();
        let colors: Vec<_> = mesh
            .faces
            .iter()
            .enumerate()
            .map(|(i, f)| {
                if selection.contains(&Element::Face(i)) {
                    [246, 168, 85]
                } else {
                    let n = mesh.normal(f);
                    let light = 0.65 + 0.35 * (n.x * 0.35 - n.y * 0.4 + n.z * 0.85).abs();
                    f.color.map(|c| (c as f64 * light).min(255.) as u8)
                }
            })
            .collect();
        for (t, &i) in tess.triangles.iter().zip(&tess.faces) {
            raster(
                &mut image,
                &mut ids,
                &mut depths,
                t.map(|v| points[v]),
                i,
                Rgb(colors[i]),
            );
        }
        let mut mark = |x: i32, y: i32, z: f64, r: i32, color: [u8; 3]| {
            for dy in -r..=r {
                for dx in -r..=r {
                    let (x, y) = (x + dx, y + dy);
                    if (0..WIDTH as i32).contains(&x)
                        && (0..HEIGHT as i32).contains(&y)
                        && z + 2. / camera.scale >= depths[y as usize * WIDTH as usize + x as usize]
                    {
                        image.put_pixel(x as u32, y as u32, Rgb(color));
                    }
                }
            }
        };
        for (i, f) in mesh.faces.iter().enumerate() {
            for (a, b) in f.edges() {
                let p = points[a];
                let q = points[b];
                let selected = selection.contains(&Element::Edge(a.min(b), a.max(b)))
                    || selection.contains(&Element::Face(i));
                let steps = (p[0] - q[0])
                    .abs()
                    .max((p[1] - q[1]).abs())
                    .ceil()
                    .clamp(1., 1600.) as usize;
                for k in 0..=steps {
                    let t = k as f64 / steps as f64;
                    let v: [f64; 3] = std::array::from_fn(|j| p[j] + (q[j] - p[j]) * t);
                    mark(
                        v[0].round() as i32,
                        v[1].round() as i32,
                        v[2],
                        if selected { 1 } else { 0 },
                        if selected {
                            [189, 82, 20]
                        } else {
                            [74, 93, 108]
                        },
                    );
                }
            }
        }
        if mode == Mode::Vertex {
            for (i, p) in points.iter().enumerate() {
                let hot = selection.contains(&Element::Vertex(i));
                mark(
                    p[0].round() as i32,
                    p[1].round() as i32,
                    p[2],
                    if hot { 4 } else { 2 },
                    if hot { [213, 90, 15] } else { [35, 57, 70] },
                );
            }
        }
        Self { image, ids }
    }

    /// Limit picking to the visible polygon and its immediate pixel neighbourhood.
    pub fn pick_mesh(
        &self,
        mesh: &Mesh,
        cam: Camera,
        mode: Mode,
        x: f64,
        y: f64,
    ) -> Option<Element> {
        if mode == Mode::Face {
            return self.at(x, y).map(Element::Face);
        }
        let mut candidates = std::collections::BTreeSet::new();
        for dy in [-5., 0., 5.] {
            for dx in [-5., 0., 5.] {
                if let Some(i) = self.at(x + dx, y + dy) {
                    candidates.insert(i);
                }
            }
        }
        let mut best = 11.;
        let mut hit = None;
        for i in candidates {
            for (a, b) in mesh.faces[i].edges() {
                let p = cam.project(mesh.vertices[a]);
                let q = cam.project(mesh.vertices[b]);
                let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
                let t = if mode == Mode::Edge {
                    (((x - p[0]) * dx + (y - p[1]) * dy) / (dx * dx + dy * dy).max(1e-10))
                        .clamp(0., 1.)
                } else {
                    0.
                };
                let d = (p[0] + dx * t - x).hypot(p[1] + dy * t - y);
                if d < best {
                    best = d;
                    hit = Some(if mode == Mode::Edge {
                        Element::Edge(a.min(b), a.max(b))
                    } else {
                        Element::Vertex(a)
                    });
                }
            }
        }
        hit
    }

    pub fn sketch(&mut self, cam: Camera, points: impl Iterator<Item = [f64; 3]>) {
        let mut prev = None;
        for v in points {
            let p = cam.project(v);
            let q = prev.unwrap_or(p);
            let steps = (p[0] - q[0])
                .abs()
                .max((p[1] - q[1]).abs())
                .ceil()
                .clamp(1., 1600.) as usize;
            for k in 0..=steps {
                let t = k as f64 / steps as f64;
                let x = (q[0] + t * (p[0] - q[0])).round() as i32;
                let y = (q[1] + t * (p[1] - q[1])).round() as i32;
                let r = if k == steps { 3 } else { 1 };
                for dy in -r..=r {
                    for dx in -r..=r {
                        if let Some(pixel) = self
                            .image
                            .get_pixel_mut_checked((x + dx) as u32, (y + dy) as u32)
                        {
                            *pixel = Rgb([177, 74, 20]);
                        }
                    }
                }
            }
            prev = Some(p);
        }
    }
    pub fn gizmo(&mut self, cam: Camera, pivot: [f64; 3]) {
        for (axis, color) in [[198, 68, 61], [40, 133, 93], [54, 112, 212]]
            .into_iter()
            .enumerate()
        {
            let (p, q) = cam.handle(pivot, axis);
            if (q[0] - p[0]).hypot(q[1] - p[1]) < 10. {
                continue;
            }
            for step in 0..=38 {
                let t = step as f64 / 38.;
                let (x, y) = (
                    (p[0] + (q[0] - p[0]) * t).round() as i32,
                    (p[1] + (q[1] - p[1]) * t).round() as i32,
                );
                let r = if step == 38 { 4 } else { 1 };
                for dy in -r..=r {
                    for dx in -r..=r {
                        if let Some(px) = self
                            .image
                            .get_pixel_mut_checked((x + dx) as u32, (y + dy) as u32)
                        {
                            *px = Rgb(color);
                        }
                    }
                }
            }
        }
    }
    pub fn outline(&mut self, camera: Camera, corners: [[f64; 3]; 4]) {
        let p = corners.map(|point| camera.project(point));
        for i in 0..4 {
            let (a, b) = (p[i], p[(i + 1) % 4]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let steps = dx.abs().max(dy.abs()).ceil().clamp(1., (2 * WIDTH) as f64) as u32;
            for step in 0..=steps {
                let t = f64::from(step) / f64::from(steps);
                let x = (a[0] + t * dx).round() as i64;
                let y = (a[1] + t * dy).round() as i64;
                if x < -1 || x >= i64::from(WIDTH) || y < -1 || y >= i64::from(HEIGHT) {
                    continue;
                }
                for (u, v) in [(x, y), (x + 1, y), (x, y + 1)] {
                    if (0..i64::from(WIDTH)).contains(&u) && (0..i64::from(HEIGHT)).contains(&v) {
                        self.image
                            .put_pixel(u as u32, v as u32, Rgb([14, 129, 105]));
                    }
                }
            }
        }
    }
    pub fn at(&self, x: f64, y: f64) -> Option<usize> {
        if !(0.0..WIDTH as f64).contains(&x) || !(0.0..HEIGHT as f64).contains(&y) {
            return None;
        }
        self.ids[y as usize * WIDTH as usize + x as usize]
    }

    pub fn render(
        scene: &Scene,
        assets: &HashMap<Revision, Asset>,
        camera: Camera,
        selected: Option<&str>,
    ) -> Self {
        Self::render_visible(scene, assets, camera, selected, &Default::default(), None)
    }
    pub fn render_visible(
        scene: &Scene,
        assets: &HashMap<Revision, Asset>,
        camera: Camera,
        selected: Option<&str>,
        hidden: &std::collections::HashSet<String>,
        section: Option<f64>,
    ) -> Self {
        let mut view = Self::draw_scene(scene, assets, camera, selected, None, hidden, section);
        let [x, y, yaw] = scene.registration.robot_xy_yaw;
        let (sin, cos) = yaw.to_radians().sin_cos();
        let tip = [x + 0.32 * cos, y + 0.32 * sin, 0.01];
        let left = [
            x - 0.13 * cos - 0.16 * sin,
            y - 0.13 * sin + 0.16 * cos,
            0.01,
        ];
        let right = [
            x - 0.13 * cos + 0.16 * sin,
            y - 0.13 * sin - 0.16 * cos,
            0.01,
        ];
        view.outline(camera, [tip, left, right, tip]);
        for pose in scene.registration.fixed_cameras.values() {
            let [x, y, z, ..] = *pose;
            view.outline(
                camera,
                [
                    [x - 0.08, y - 0.08, z],
                    [x + 0.08, y - 0.08, z],
                    [x + 0.08, y + 0.08, z],
                    [x - 0.08, y + 0.08, z],
                ],
            );
        }
        view
    }

    pub fn render_bindings(
        scene: &Scene,
        assets: &HashMap<Revision, Asset>,
        camera: Camera,
        selected: Option<&str>,
        support: Option<&super::validation::Support>,
    ) -> Self {
        Self::draw_scene(
            scene,
            assets,
            camera,
            selected,
            support,
            &Default::default(),
            None,
        )
    }
    fn draw_scene(
        scene: &Scene,
        assets: &HashMap<Revision, Asset>,
        camera: Camera,
        selected: Option<&str>,
        support: Option<&super::validation::Support>,
        hidden: &std::collections::HashSet<String>,
        section: Option<f64>,
    ) -> Self {
        let mut image = RgbImage::from_pixel(WIDTH, HEIGHT, Rgb([238, 241, 244]));
        let mut ids = vec![None; (WIDTH * HEIGHT) as usize];
        let mut depths = vec![f64::NEG_INFINITY; ids.len()];
        let [hx, hy] = scene.room_m.map(|m| m / 2.);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let [u, v] = camera.floor(x as f64 + 0.5, y as f64 + 0.5, 0.);
                if u.abs() > hx || v.abs() > hy {
                    continue;
                }
                let line = 0.65 / camera.scale;
                let distance = |d: f64| (d - (d * 2.).round() / 2.).abs();
                let color = if hx - u.abs() < line * 2. || hy - v.abs() < line * 2. {
                    [115, 132, 143]
                } else if v.abs() < line {
                    [185, 102, 101]
                } else if u.abs() < line {
                    [69, 143, 135]
                } else if distance(u) < line || distance(v) < line {
                    [200, 210, 215]
                } else {
                    [250, 251, 252]
                };
                image.put_pixel(x, y, Rgb(color));
            }
        }
        for (index, item) in scene.instances.iter().enumerate() {
            if hidden.contains(&item.id) {
                continue;
            }
            let active = Some(item.id.as_str()) == selected;
            let base: [u8; 3] = if active {
                if support.is_some() {
                    [212, 105, 45]
                } else {
                    [50, 148, 195]
                }
            } else {
                [136, 158, 170]
            };
            let (sa, ca) = item.yaw_deg.to_radians().sin_cos();
            let [tx, ty, tz] = item.position_m;
            let Some(asset) = assets
                .get(&item.asset)
                .filter(|a| !a.geometry.colliders.is_empty())
            else {
                // A cross locates unmeasured assets without inventing a physical extent.
                let [u, v, z] = camera.project(item.position_m);
                for d in -7_i32..=7 {
                    for (i, j) in [(u as i32 + d, v as i32), (u as i32, v as i32 + d)] {
                        if i >= 0 && j >= 0 && i < WIDTH as i32 && j < HEIGHT as i32 {
                            let n = j as usize * WIDTH as usize + i as usize;
                            if z >= depths[n] {
                                ids[n] = Some(index);
                                depths[n] = z;
                                image.put_pixel(
                                    i as u32,
                                    j as u32,
                                    Rgb(if active {
                                        [20, 115, 190]
                                    } else {
                                        [192, 122, 58]
                                    }),
                                );
                            }
                        }
                    }
                }
                continue;
            };
            if let (Some(mesh), Some(tess)) = (&asset.mesh, &asset.geometry.tessellation) {
                let points: Vec<_> = mesh
                    .vertices
                    .iter()
                    .map(|&[x, y, z]| {
                        camera.project([tx + ca * x - sa * y, ty + sa * x + ca * y, tz + z])
                    })
                    .collect();
                for (t, &face) in tess.triangles.iter().zip(&tess.faces) {
                    let f = &mesh.faces[face];
                    let n = mesh.normal(f);
                    let color = f
                        .color
                        .map(|v| ((v as f64) * (0.67 + 0.33 * n.z.abs())).round() as u8);
                    let color = if active {
                        [color[0] / 2, (color[1] / 2) + 86, (color[2] / 2) + 110]
                    } else {
                        color
                    };
                    clip_triangle(
                        t.map(|i| points[i]),
                        t.map(|i| tz + mesh.vertices[i][2]),
                        section,
                        |triangle| {
                            raster(
                                &mut image,
                                &mut ids,
                                &mut depths,
                                triangle,
                                index,
                                Rgb(color),
                            )
                        },
                    );
                }
                continue;
            }
            for body in &asset.geometry.colliders {
                let bound_surface =
                    support
                        .filter(|link| link.instance == item.id)
                        .and_then(|link| {
                            asset.geometry.surfaces.iter().find(|surface| {
                                surface.name == link.surface
                                    && (surface.center_m[2]
                                        - body.center_m[2]
                                        - body.size_m[2] / 2.)
                                        .abs()
                                        < 1e-7
                            })
                        });

                let points: [[f64; 3]; 8] = std::array::from_fn(|i| {
                    let [x, y, z]: [f64; 3] = std::array::from_fn(|k| {
                        body.center_m[k]
                            + body.size_m[k] * if i & (1 << k) == 0 { -0.5 } else { 0.5 }
                    });
                    camera.project([tx + ca * x - sa * y, ty + sa * x + ca * y, tz + z])
                });
                for (face, shade) in [
                    ([0, 1, 3, 2], 0.65),
                    ([4, 5, 7, 6], 1.18),
                    ([0, 1, 5, 4], 0.88),
                    ([2, 3, 7, 6], 0.86),
                    ([0, 2, 6, 4], 0.72),
                    ([1, 3, 7, 5], 0.81),
                ] {
                    let face_color = if bound_surface.is_some() && face == [4, 5, 7, 6] {
                        [36u8, 155, 128]
                    } else {
                        base
                    };
                    let color = Rgb(face_color.map(|v| (v as f64 * shade).min(255.) as u8));
                    for tri in [[face[0], face[1], face[2]], [face[0], face[2], face[3]]] {
                        let [a, b, c] = tri.map(|i| points[i]);
                        let heights = tri.map(|i| {
                            tz + body.center_m[2]
                                + body.size_m[2] * if i & 4 == 0 { -0.5 } else { 0.5 }
                        });
                        clip_triangle([a, b, c], heights, section, |triangle| {
                            raster(&mut image, &mut ids, &mut depths, triangle, index, color)
                        });
                    }
                }
            }
        }
        if support.is_some() {
            if let Some(obj) = scene
                .instances
                .iter()
                .find(|i| Some(i.id.as_str()) == selected)
            {
                let [x, y, _] = camera.project(obj.position_m);
                for (sx, sy) in [(-1, -1), (-1, 1), (1, -1), (1, 1)] {
                    for d in 4..=10 {
                        for (dx, dy) in [(sx * 10, sy * d), (sx * d, sy * 10)] {
                            let (cx, cy) = (x as i32 + dx, y as i32 + dy);
                            if cx >= 0 && cy >= 0 && cx < WIDTH as i32 && cy < HEIGHT as i32 {
                                image.put_pixel(cx as u32, cy as u32, Rgb([199, 88, 23]));
                            }
                        }
                    }
                }
            }
        }
        Self { image, ids }
    }
}
