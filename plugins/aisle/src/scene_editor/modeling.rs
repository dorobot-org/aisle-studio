use super::*;
use dorobot_studio_core::survey::{
    asset::{Dimension, Origin, Unit},
    mesh::{export_mesh, import_mesh, Element, Mesh, Mode, Selection, Tessellation, Tool},
};
use dorobot_studio_plugin::makepad_platform::file_dialogs::{FileDialog, FileDialogAction};
use std::path::Path;

#[derive(Clone)]
pub(super) struct State {
    pub mesh: Mesh,
    pub selection: Selection,
}
pub(super) struct Draft {
    pub state: State,
    pub mode: Mode,
    pub tess: Tessellation,
    pub camera: Camera,
    undo: Vec<State>,
    redo: Vec<State>,
    source: Asset,
    instance: Option<String>,
    parts: Vec<(String, Mesh)>,
    part: usize,
    dirty: bool,
    slide: Option<Slide>,
    pub(super) sketch: Option<Vec<(Option<usize>, [f64; 3])>>,
}
struct Slide {
    start: [f64; 2],
    before: State,
    tool: usize,
    axis: usize,
}
impl Draft {
    pub(super) fn pivot(&self) -> Option<[f64; 3]> {
        let ids = self.state.mesh.selected_vertices(&self.state.selection);
        if ids.is_empty() {
            return None;
        }
        let mut p = [0.; 3];
        for &i in &ids {
            for (k, v) in p.iter_mut().enumerate() {
                *v += self.state.mesh.vertices[i][k];
            }
        }
        Some(p.map(|v| v / ids.len() as f64))
    }

    fn new(mesh: Mesh, source: Asset, instance: Option<String>) -> Result<Self, String> {
        let tess = mesh.tessellate().map_err(|e| e.to_string())?;
        let camera = Camera::for_mesh(&mesh);
        Ok(Self {
            state: State {
                mesh,
                selection: Selection::new(),
            },
            mode: Mode::Face,
            tess,
            camera,
            undo: vec![],
            redo: vec![],
            source,
            instance,
            parts: vec![],
            part: 0,
            dirty: false,
            slide: None,
            sketch: None,
        })
    }
    fn remember(&mut self, before: State) {
        if self.undo.len() == 32 {
            self.undo.remove(0);
        }
        self.undo.push(before);
        self.redo.clear();
        self.dirty = true;
    }
    fn change(&mut self, tool: Tool, axis: usize, amount: f64) -> Result<(), String> {
        let mut next = self.state.clone();
        next.mesh
            .edit(&mut next.selection, tool, axis, amount)
            .map_err(|e| e.to_string())?;
        let tess = next.mesh.tessellate().map_err(|e| e.to_string())?;
        if next.mesh != self.state.mesh {
            let prev = std::mem::replace(&mut self.state, next);
            self.remember(prev);
            self.tess = tess;
            self.selection_mode();
        }
        Ok(())
    }
    fn selection_mode(&mut self) {
        if let Some(e) = self.state.selection.first() {
            self.mode = match e {
                Element::Vertex(_) => Mode::Vertex,
                Element::Edge(..) => Mode::Edge,
                Element::Face(_) => Mode::Face,
            };
        }
    }
    fn history(&mut self, redo: bool) {
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        if let Some(old) = from.pop() {
            to.push(std::mem::replace(&mut self.state, old));
            self.tess = self.state.mesh.tessellate().expect("validated undo state");
            self.selection_mode();
            self.dirty = true;
        }
    }
}
const IMPORT: LiveId = live_id!(aisle_mesh_open);
const EXPORT: LiveId = live_id!(aisle_mesh_export);
const NAMES: [&str; 4] = ["Cube", "Plane", "Cylinder", "Sphere"];
fn prepare_asset(asset: &mut Asset, mut mesh: Mesh) -> [f64; 3] {
    let (lo, hi) = mesh.bounds();
    let origin = [(lo[0] + hi[0]) / 2., (lo[1] + hi[1]) / 2., lo[2]];
    for v in &mut mesh.vertices {
        for i in 0..3 {
            v[i] -= origin[i];
        }
    }
    asset.dimensions = std::array::from_fn(|i| {
        Some(Dimension {
            value: (hi[i] - lo[i]).max(0.00001),
            unit: Unit::M,
            provenance: Origin::Operator,
        })
    });
    asset.mesh = Some(mesh);
    origin
}
impl SceneEditorPane {
    pub(super) fn model_panels(&self, cx: &mut Cx, on: bool) {
        self.view.widget(cx, ids!(mesh_panel)).set_visible(cx, on);
        self.view
            .widget(cx, ids!(mesh_commit_bar))
            .set_visible(cx, on);
        for id in [
            ids!(inspector) as &[LiveId],
            ids!(library_bar),
            ids!(agent_bar),
        ] {
            self.view
                .widget(cx, id)
                .set_visible(cx, !on && (!self.expanded || id == ids!(inspector)));
        }
        if on {
            for id in [
                ids!(reference_row) as &[LiveId],
                ids!(proposal_row),
                ids!(source_label),
            ] {
                self.view.widget(cx, id).set_visible(cx, false);
            }
        }
        self.view.widget(cx, ids!(grid_lock)).set_visible(cx, !on);
    }
    fn enter(&mut self, cx: &mut Cx, d: Draft) {
        self.view
            .text_input(cx, ids!(mesh_name))
            .set_text(cx, &d.source.name);
        self.view
            .drop_down(cx, ids!(mesh_parts))
            .set_labels(cx, d.parts.iter().map(|p| p.0.clone()).collect());
        self.view
            .drop_down(cx, ids!(mesh_parts))
            .set_selected_item(cx, 0);
        self.view
            .drop_down(cx, ids!(mesh_axis))
            .set_selected_item(cx, 2);
        self.view
            .drop_down(cx, ids!(mesh_tools))
            .set_selected_item(cx, 0);
        self.view
            .text_input(cx, ids!(mesh_value))
            .set_text(cx, "0.1");
        self.model = Some(d);
        self.drag = None;
        self.model_sync(cx);
        self.note(cx,"Click to select · Shift-click to extend · Alt-drag to orbit · Shift-Alt-drag to pan · scroll to zoom");
    }
    pub(super) fn model_sync(&mut self, cx: &mut Cx) {
        self.model_panels(cx, true);
        let d = self.model.as_ref().unwrap();
        self.view
            .widget(cx, ids!(mesh_parts_row))
            .set_visible(cx, d.parts.len() > 1);
        self.view
            .label(cx, ids!(header))
            .set_text(cx, &format!("Mesh editor   /   {}", d.source.name));
        self.view
            .label(cx, ids!(viewpoint))
            .set_text(cx, "Mesh view");
        self.view
            .button(cx, ids!(top_view))
            .set_text(cx, "Top view");
        self.view
            .button(cx, ids!(undo))
            .set_enabled(cx, !d.undo.is_empty());
        self.view
            .button(cx, ids!(redo))
            .set_enabled(cx, !d.redo.is_empty());
        self.view.label(cx, ids!(mesh_stats)).set_text(
            cx,
            &format!(
                "{} vertices · {} faces\n{} selected · {:?} mode",
                d.state.mesh.vertices.len(),
                d.state.mesh.faces.len(),
                d.state.selection.len(),
                d.mode
            ),
        );
        self.view
            .widget(cx, ids!(place_parts))
            .set_visible(cx, d.parts.len() > 1 && !d.dirty);
        self.view
            .widget(cx, ids!(sketch_row))
            .set_visible(cx, d.sketch.is_some());
        self.view.button(cx, ids!(sketch)).set_text(
            cx,
            if d.sketch.is_some() {
                "Cancel drawing"
            } else {
                "Draw face"
            },
        );
        self.view
            .button(cx, ids!(mesh_apply))
            .set_enabled(cx, d.sketch.is_none());
        let op = self.view.drop_down(cx, ids!(mesh_tools)).selected_item();
        self.view
            .widget(cx, ids!(mesh_axis_row))
            .set_visible(cx, matches!(op, 0..=3 | 6 | 16));
        self.view
            .widget(cx, ids!(mesh_value_row))
            .set_visible(cx, op <= 4 || matches!(op, 6 | 13 | 15));
        self.view
            .widget(cx, ids!(mesh_color))
            .set_visible(cx, op == 11);
        self.view.label(cx, ids!(mesh_unit)).set_text(
            cx,
            match op {
                1 => "Degrees",
                2 => "Factor",
                4 | 13 | 15 => "Fraction",
                _ => "Metres",
            },
        );
        let help = match op {
            0..=2 => "G / R / S, then drag along X, Y or Z. Release to apply. Esc cancels.",
            3 => "Extrude the selected face region along the chosen axis.",
            4 => "Inset each selected face by a fraction of its radius.",
            5 => "Split selected edges, or divide each selected face into quads.",
            6 => "Copy the selected faces and offset them along the chosen axis.",
            7 => "Remove selected components and their incident faces.",
            8 => "Weld selected vertices at their average position.",
            9 => "Select the vertices or edges around one open boundary.",
            10 => "Reverse the winding of selected faces.",
            11 => "Enter a six-digit RGB colour for the selected faces.",
            12 => "Select one shared edge to join its adjacent faces.",
            13 => "Select one edge of a quad strip. Fraction sets the cut position.",
            14 => "Select two non-adjacent vertices on one face.",
            15 => "Trim selected corners on a closed mesh. Use a fraction below 0.5.",
            16 => "Reflect the selection across its centre on X, Y or Z.",
            _ => "Connect two open boundary edges with a new quad.",
        };
        self.view.label(cx, ids!(mesh_help)).set_text(cx, help);
        self.draw_frame(cx);
    }
    fn activate_mode(&mut self, cx: &mut Cx, mode: Mode) {
        let d = self.model.as_mut().unwrap();
        if mode != d.mode {
            d.state.selection.clear();
            d.mode = mode;
        }
        self.model_sync(cx);
    }
    fn load_file(&mut self, cx: &mut Cx, path: &Path) -> Result<(), String> {
        if self.model.is_some() || self.review_active() {
            return Err("Apply or discard the current draft first".into());
        }
        let parts = import_mesh(path).map_err(|e| e.to_string())?;
        let (name, mesh) = parts.first().ok_or("File contains no meshes")?;
        let mut draft = Draft::new(
            mesh.clone(),
            Asset {
                name: name.clone(),
                ..Default::default()
            },
            None,
        )?;
        draft.parts = parts;
        self.enter(cx, draft);
        Ok(())
    }
    pub(super) fn model_files(&mut self, cx: &mut Cx, event: &Event) -> Result<(), String> {
        if let Event::Actions(actions) = event {
            for a in actions {
                match a.downcast_ref::<FileDialogAction>() {
                    Some(FileDialogAction::FileSelected { id, paths }) if *id == IMPORT => {
                        if let Some(path) = paths.first() {
                            self.load_file(cx, path)?;
                        }
                    }
                    Some(FileDialogAction::SaveFileSelected { id, path }) if *id == EXPORT => {
                        if let Some(d) = &self.model {
                            export_mesh(path, &d.state.mesh).map_err(|e| e.to_string())?;
                            self.note(cx, &format!("Exported {}", path.display()));
                        }
                    }
                    _ => {}
                }
            }
        }
        let area = self.view.widget(cx, ids!(canvas)).area();
        match event.drag_hits(cx, area) {
            DragHit::Drag(e) if self.model.is_none() && !self.review_active() => {
                *e.response.lock().unwrap() = DragResponse::Copy;
            }
            DragHit::Drop(e) => {
                if let Some(DragItem::FilePath { path, .. }) = e.items.first() {
                    self.load_file(cx, Path::new(path))?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn selected_draft(&self) -> Result<Draft, String> {
        let obj = self
            .editor
            .scene
            .instances
            .iter()
            .find(|o| Some(&o.id) == self.selected.as_ref())
            .ok_or("Select a scene object")?;
        let a = self
            .pinned
            .get(&obj.asset)
            .ok_or("The pinned asset is missing")?
            .clone();
        let mesh = a.mesh.clone().unwrap_or_else(|| {
            let mut mesh = Mesh::from_boxes(&a.geometry.colliders);
            let linear: [f64; 3] = match a.physics.appearance.value.as_str() {
                "red" => [0.94, 0.1, 0.08],
                "green" => [0.1, 0.86, 0.12],
                "blue" => [0.1, 0.26, 0.94],
                "oak" => [0.38, 0.23, 0.12],
                _ => [0.48, 0.50, 0.52],
            };
            for f in &mut mesh.faces {
                f.color = linear.map(|v| (v.powf(1. / 2.2) * 255.).round() as u8);
            }
            mesh
        });
        Draft::new(mesh, a, Some(obj.id.clone()))
    }
    fn apply_mesh(&mut self, cx: &mut Cx) -> Result<(), String> {
        let d = self.model.as_ref().unwrap();
        let mut asset = d.source.clone();
        asset.name = self.text(cx, ids!(mesh_name));
        let origin = prepare_asset(&mut asset, d.state.mesh.clone());
        let mut scene = self.editor.scene.clone();
        if let Some(id) = &d.instance {
            if !scene.instances.iter().any(|i| &i.id == id) {
                return Err("The edited instance is missing".into());
            }
        }
        // An older pinned revision can be edited independently of a newer library revision.
        if self
            .catalog
            .iter()
            .any(|a| a.id == asset.id && a.revision > asset.revision)
        {
            asset.id.clear();
            asset.revision = 0;
        }
        let saved = project().save_asset(&asset).map_err(|e| e.to_string())?;
        let pin = Revision {
            id: saved.id.clone(),
            revision: saved.revision,
        };
        if let Some(item) = scene
            .instances
            .iter_mut()
            .find(|i| Some(&i.id) == d.instance.as_ref())
        {
            let (s, c) = item.yaw_deg.to_radians().sin_cos();
            item.position_m[0] += c * origin[0] - s * origin[1];
            item.position_m[1] += s * origin[0] + c * origin[1];
            item.position_m[2] += origin[2];
            item.asset = pin.clone();
        } else {
            self.selected = Some(
                scene
                    .place(&saved, [0., 0., 0.])
                    .map_err(|e| e.to_string())?,
            );
        }
        self.pinned.insert(pin, saved);
        self.model = None;
        self.commit(cx, scene);
        self.refresh(cx)?;
        self.sync(cx);
        self.note(
            cx,
            "Mesh applied to this instance. Save the scene revision to keep its placement.",
        );
        Ok(())
    }
    fn place_import(&mut self, cx: &mut Cx) -> Result<(), String> {
        let d = self.model.as_ref().unwrap();
        if d.parts.len() < 2 || d.dirty {
            return Err("Use Place all before editing a part".into());
        }
        let mut scene = self.editor.scene.clone();
        let store = project();
        let mut assets = Vec::new();
        for (name, mesh) in &d.parts {
            let mut asset = Asset {
                name: name.clone(),
                ..Default::default()
            };
            let origin = prepare_asset(&mut asset, mesh.clone());
            // Preflight the entire layout before publishing any new library revisions.
            asset.geometry = asset.calculate_geometry().map_err(|e| e.to_string())?;
            let b = &asset.geometry.colliders[0];
            for k in 0..2 {
                scene.room_m[k] =
                    scene.room_m[k].max(2. * (origin[k].abs() + b.size_m[k] / 2.) + 0.1);
            }
            assets.push((asset, origin));
        }
        let count = assets.len();
        let mut assembly = None;
        for (asset, origin) in assets {
            let saved = store.import_mesh_asset(&asset).map_err(|e| e.to_string())?;
            let id = scene.place(&saved, origin).map_err(|e| e.to_string())?;
            scene.instances.last_mut().unwrap().assembly =
                Some(assembly.get_or_insert_with(|| id.clone()).clone());
            self.selected = Some(id);
            self.pinned.insert(
                Revision {
                    id: saved.id.clone(),
                    revision: saved.revision,
                },
                saved,
            );
        }
        self.model = None;
        self.scene_camera = None;
        self.commit(cx, scene);
        self.refresh(cx)?;
        self.sync(cx);
        self.note(
            cx,
            &format!(
                "Placed {count} named parts at their file coordinates. Save the scene revision."
            ),
        );
        Ok(())
    }
    fn run_model_tool(&mut self, cx: &mut Cx) -> Result<(), String> {
        let i = self.view.drop_down(cx, ids!(mesh_tools)).selected_item();
        let axis = self.view.drop_down(cx, ids!(mesh_axis)).selected_item();
        let value = if i <= 4 || matches!(i, 6 | 13 | 15) {
            self.number(cx, ids!(mesh_value), "tool amount")?
        } else {
            0.
        };
        let tool = match i {
            0 => Tool::Move,
            1 => Tool::Rotate,
            2 => Tool::Scale,
            3 => Tool::Extrude,
            4 => Tool::Inset,
            5 => Tool::Subdivide,
            6 => Tool::Duplicate,
            7 => Tool::Delete,
            8 => Tool::Merge,
            9 => Tool::Fill,
            10 => Tool::Reverse,
            11 => {
                let v = self.text(cx, ids!(mesh_color));
                let v = v.trim_start_matches('#');
                if v.len() != 6 {
                    return Err("Enter six hex digits, for example #6297AC".into());
                }
                let c = u32::from_str_radix(v, 16).map_err(|_| "Enter a hex RGB colour")?;
                Tool::Paint([(c >> 16) as u8, (c >> 8) as u8, c as u8])
            }
            12 => Tool::Dissolve,
            13 => Tool::LoopCut,
            14 => Tool::Split,
            15 => Tool::Bevel,
            16 => Tool::Mirror,
            _ => Tool::Bridge,
        };
        self.model.as_mut().unwrap().change(tool, axis, value)?;
        self.model_sync(cx);
        self.note(cx, "Tool applied");
        Ok(())
    }
    pub(super) fn model_actions(&mut self, cx: &mut Cx, a: &Actions) -> Result<bool, String> {
        if self.review_active() {
            return Ok(false);
        }
        let click = |id: &[LiveId]| self.view.button(cx, id).clicked(a);
        if self.model.is_none() {
            if click(ids!(section_view)) {
                self.section = if self.section.is_some() {
                    None
                } else {
                    Some(self.number(cx, ids!(section_height), "section height in metres")?)
                };
                self.sync(cx);
                return Ok(true);
            }
            if click(ids!(focus_object)) {
                let id = self.selected.as_deref().ok_or("Select a scene object")?;
                self.scene_camera = Some(Camera::task_view(
                    &self.editor.scene,
                    &self.pinned,
                    Some(id),
                    None,
                ));
                self.sync(cx);
                return Ok(true);
            }
            if click(ids!(hide_object)) || click(ids!(reveal_objects)) {
                if click(ids!(reveal_objects)) {
                    self.hidden.clear();
                } else if let Some(id) = &self.selected {
                    if !self.hidden.insert(id.clone()) {
                        self.hidden.remove(id);
                    }
                }
                self.sync(cx);
                return Ok(true);
            }
            if click(ids!(fit_view)) {
                self.scene_camera = None;
                self.sync(cx);
                return Ok(true);
            }
            if click(ids!(grid_lock)) {
                self.grid = !self.grid;
                self.view
                    .button(cx, ids!(grid_lock))
                    .set_text(cx, if self.grid { "Grid 10 cm" } else { "Grid off" });
                return Ok(true);
            }
            if click(ids!(mesh_import)) {
                cx.open_select_file_dialog(
                    FileDialog::new()
                        .set_title("Import mesh".into())
                        .set_id(IMPORT)
                        .add_filter("3D geometry".into(), vec!["glb".into(), "obj".into()]),
                );
                return Ok(true);
            }
            if click(ids!(mesh_create)) {
                let i = self.view.drop_down(cx, ids!(primitive)).selected_item();
                self.enter(
                    cx,
                    Draft::new(
                        Mesh::primitive(i),
                        Asset {
                            name: NAMES[i].into(),
                            ..Default::default()
                        },
                        None,
                    )?,
                );
                return Ok(true);
            }
            if click(ids!(apply_object)) {
                let amount = self.number(cx, ids!(object_amount), "object transform")?;
                let axis = self.view.drop_down(cx, ids!(object_axis)).selected_item();
                let tool = if self
                    .view
                    .drop_down(cx, ids!(object_transform))
                    .selected_item()
                    == 0
                {
                    Tool::Rotate
                } else {
                    Tool::Scale
                };
                let mut draft = self.selected_draft()?;
                draft.state.selection = draft.state.mesh.all(Mode::Face);
                draft.change(tool, axis, amount)?;
                self.enter(cx, draft);
                self.apply_mesh(cx)?;
                return Ok(true);
            }
            if click(ids!(mesh_edit)) {
                self.enter(cx, self.selected_draft()?);
                return Ok(true);
            }
            return Ok(false);
        }
        if click(ids!(place_parts)) {
            self.place_import(cx)?;
            return Ok(true);
        }
        if click(ids!(sketch)) {
            let d = self.model.as_mut().unwrap();
            d.sketch = if d.sketch.is_some() {
                None
            } else {
                Some(vec![])
            };
            d.slide = None;
            self.model_sync(cx);
            self.note(
                cx,
                "Click corners in order. Existing vertices snap. Finish face closes the polygon.",
            );
            return Ok(true);
        }
        if click(ids!(sketch_end)) {
            self.finish_sketch(cx)?;
            return Ok(true);
        }
        if click(ids!(mesh_apply)) {
            self.apply_mesh(cx)?;
            return Ok(true);
        }
        if click(ids!(mesh_cancel)) {
            self.model = None;
            self.nav_drag = None;
            self.sync(cx);
            self.note(cx, "Mesh draft discarded");
            return Ok(true);
        }
        if click(ids!(mesh_export)) {
            let name = self.text(cx, ids!(mesh_name));
            cx.open_save_file_dialog(
                FileDialog::new()
                    .set_id(EXPORT)
                    .set_title("Export mesh".into())
                    .set_filename(format!("{name}.glb")),
            );
            return Ok(true);
        }
        if click(ids!(mesh_run)) {
            self.run_model_tool(cx)?;
            return Ok(true);
        }
        for (id, mode) in [
            (ids!(vertices) as &[LiveId], Mode::Vertex),
            (ids!(edges), Mode::Edge),
            (ids!(faces), Mode::Face),
        ] {
            if click(id) {
                self.activate_mode(cx, mode);
                return Ok(true);
            }
        }
        let d = self.model.as_mut().unwrap();
        if let Some(i) = self.view.drop_down(cx, ids!(mesh_parts)).selected(a) {
            if d.dirty {
                self.view
                    .drop_down(cx, ids!(mesh_parts))
                    .set_selected_item(cx, d.part);
                return Err("Apply or discard your edits before switching parts".into());
            }
            if let Some((name, mesh)) = d.parts.get(i) {
                d.state = State {
                    mesh: mesh.clone(),
                    selection: Selection::new(),
                };
                d.tess = mesh.tessellate().map_err(|e| e.to_string())?;
                d.part = i;
                d.source.name = name.clone();
                d.camera = Camera::for_mesh(mesh);
                self.view.text_input(cx, ids!(mesh_name)).set_text(cx, name);
            }
        } else if click(ids!(undo)) || click(ids!(redo)) {
            d.history(click(ids!(redo)));
        } else if click(ids!(mesh_all)) {
            d.state.selection = d.state.mesh.all(d.mode);
        } else if click(ids!(mesh_clear)) {
            d.state.selection.clear();
        } else if click(ids!(fit_view)) {
            d.camera = Camera::for_mesh(&d.state.mesh);
        } else if click(ids!(top_view)) {
            d.camera.planar();
        } else if self
            .view
            .drop_down(cx, ids!(mesh_tools))
            .selected(a)
            .is_none()
        {
            return Ok(true);
        }
        self.model_sync(cx);
        Ok(true)
    }
    pub(super) fn viewport_input(&mut self, cx: &mut Cx, hit: &Hit, area: Area) -> bool {
        let mut camera = self
            .model
            .as_ref()
            .map(|d| d.camera)
            .unwrap_or_else(|| self.camera());
        match hit {
            Hit::FingerDown(e) if e.modifiers.alt => {
                if let Some(p) = self.pixel(cx, e.abs) {
                    cx.set_key_focus(area);
                    self.nav_drag = Some((p, e.modifiers.shift));
                }
                return true;
            }
            Hit::FingerMove(e) if self.nav_drag.is_some() => {
                let Some(p) = self.pixel(cx, e.abs) else {
                    return true;
                };
                let (last, pan) = self
                    .nav_drag
                    .replace((p, self.nav_drag.unwrap().1))
                    .unwrap();
                let (dx, dy) = (p[0] - last[0], p[1] - last[1]);
                if pan {
                    camera.pan(dx, dy);
                } else {
                    camera.orbit(dx, dy);
                }
            }
            Hit::FingerUp(_) if self.nav_drag.is_some() => {
                self.nav_drag = None;
                return true;
            }
            Hit::FingerScroll(e) => camera.zoom((-e.scroll.y / 32.).clamp(-3., 3.)),
            _ => {
                if self.model.is_none() {
                    return false;
                }
                if let Err(msg) = self.mesh_input(cx, hit, area) {
                    self.note(cx, &msg);
                }
                return true;
            }
        }
        if let Some(d) = &mut self.model {
            d.camera = camera;
        } else {
            self.scene_camera = Some(camera);
        }
        self.draw_frame(cx);
        true
    }
    fn finish_sketch(&mut self, cx: &mut Cx) -> Result<(), String> {
        let d = self.model.as_mut().unwrap();
        let points = d.sketch.as_ref().ok_or("Start a face first")?;
        let mut next = d.state.clone();
        let id = next.mesh.add_polygon(points).map_err(|e| e.to_string())?;
        let tess = next.mesh.tessellate().map_err(|e| e.to_string())?;
        next.selection = Selection::from([Element::Face(id)]);
        let old = std::mem::replace(&mut d.state, next);
        d.remember(old);
        d.mode = Mode::Face;
        d.tess = tess;
        d.sketch = None;
        self.model_sync(cx);
        self.note(cx, "Face created");
        Ok(())
    }
    fn mesh_input(&mut self, cx: &mut Cx, hit: &Hit, area: Area) -> Result<(), String> {
        match hit {
            Hit::FingerDown(e) => {
                let Some([x, y]) = self.pixel(cx, e.abs) else {
                    return Ok(());
                };
                cx.set_key_focus(area);
                if self.model.as_ref().unwrap().sketch.is_some() {
                    let z = self.number(cx, ids!(sketch_z), "drawing plane height")?;
                    let d = self.model.as_mut().unwrap();
                    let hit = self
                        .frame
                        .as_ref()
                        .and_then(|f| f.pick_mesh(&d.state.mesh, d.camera, Mode::Vertex, x, y));
                    let point = if let Some(Element::Vertex(i)) = hit {
                        (Some(i), d.state.mesh.vertices[i])
                    } else {
                        let [a, b] = d.camera.floor(x, y, z);
                        (None, [a, b, z])
                    };
                    let pts = d.sketch.as_mut().unwrap();
                    if pts.last() != Some(&point) {
                        pts.push(point);
                    }
                    self.draw_frame(cx);
                    return Ok(());
                }
                let d = self.model.as_mut().unwrap();
                if let Some(drag) = &mut d.slide {
                    drag.start = [x, y];
                    return Ok(());
                }
                if !e.modifiers.shift {
                    if let Some(axis) = d.pivot().and_then(|p| d.camera.handle_at(p, x, y)) {
                        d.slide = Some(Slide {
                            before: d.state.clone(),
                            start: [x, y],
                            tool: 0,
                            axis,
                        });
                        return Ok(());
                    }
                }
                let hit = self
                    .frame
                    .as_ref()
                    .and_then(|f| f.pick_mesh(&d.state.mesh, d.camera, d.mode, x, y));
                if !e.modifiers.shift {
                    d.state.selection.clear();
                }
                if let Some(v) = hit {
                    if !d.state.selection.insert(v.clone()) && e.modifiers.shift {
                        d.state.selection.remove(&v);
                    }
                }
                self.model_sync(cx);
            }
            Hit::FingerMove(e) => {
                let Some(p) = self.pixel(cx, e.abs) else {
                    return Ok(());
                };
                let d = self.model.as_mut().unwrap();
                if let Some(slide) = &d.slide {
                    if !slide.start[0].is_finite() {
                        return Ok(());
                    }
                    let origin = d.camera.project([0.; 3]);
                    let mut unit = [0.; 3];
                    unit[slide.axis.min(2)] = 1.;
                    let endpoint = d.camera.project(unit);
                    let (dx, dy) = (endpoint[0] - origin[0], endpoint[1] - origin[1]);
                    let screen = p[0] - slide.start[0] - (p[1] - slide.start[1]);
                    let amount = match slide.tool {
                        0 => {
                            let norm = dx * dx + dy * dy;
                            if norm < 1. {
                                screen * 0.003
                            } else {
                                ((p[0] - slide.start[0]) * dx + (p[1] - slide.start[1]) * dy) / norm
                            }
                        }
                        1 => screen * 0.6,
                        _ => (screen / 120.).exp(),
                    };
                    let mut next = slide.before.clone();
                    let tool = match slide.tool {
                        0 => Tool::Move,
                        1 => Tool::Rotate,
                        _ => Tool::Scale,
                    };
                    next.mesh
                        .edit(&mut next.selection, tool, slide.axis, amount)
                        .map_err(|e| e.to_string())?;
                    if let Ok(tess) = next.mesh.tessellate() {
                        d.state = next;
                        d.tess = tess;
                        self.draw_frame(cx);
                    }
                }
            }
            Hit::FingerUp(_) => {
                let d = self.model.as_mut().unwrap();
                if let Some(slide) = d.slide.take() {
                    if d.state.mesh != slide.before.mesh {
                        d.remember(slide.before);
                    }
                    self.model_sync(cx);
                }
            }
            Hit::KeyDown(k) => {
                let d = self.model.as_mut().unwrap();
                match k.key_code {
                    KeyCode::Backspace if d.sketch.is_some() => {
                        d.sketch.as_mut().unwrap().pop();
                    }
                    _ if d.sketch.is_some()
                        && !matches!(k.key_code, KeyCode::ReturnKey | KeyCode::Escape) =>
                    {
                        return Ok(())
                    }
                    KeyCode::KeyZ if k.modifiers.logo || k.modifiers.control => {
                        d.history(k.modifiers.shift)
                    }
                    KeyCode::ReturnKey if d.sketch.is_some() => {
                        self.finish_sketch(cx)?;
                        return Ok(());
                    }
                    KeyCode::Escape if d.sketch.is_some() => {
                        d.sketch = None;
                    }
                    KeyCode::Escape => {
                        if let Some(slide) = d.slide.take() {
                            d.state = slide.before;
                            d.tess = d.state.mesh.tessellate().map_err(|e| e.to_string())?;
                        } else {
                            d.state.selection.clear();
                        }
                    }
                    KeyCode::KeyA => d.state.selection = d.state.mesh.all(d.mode),
                    KeyCode::KeyX | KeyCode::KeyY | KeyCode::KeyZ if d.slide.is_some() => {
                        let axis = match k.key_code {
                            KeyCode::KeyX => 0,
                            KeyCode::KeyY => 1,
                            _ => 2,
                        };
                        d.slide.as_mut().unwrap().axis = axis;
                        self.view
                            .drop_down(cx, ids!(mesh_axis))
                            .set_selected_item(cx, axis);
                    }
                    KeyCode::KeyG | KeyCode::KeyR | KeyCode::KeyS
                        if !d.state.selection.is_empty() =>
                    {
                        let tool = match k.key_code {
                            KeyCode::KeyG => 0,
                            KeyCode::KeyR => 1,
                            _ => 2,
                        };
                        self.view
                            .drop_down(cx, ids!(mesh_tools))
                            .set_selected_item(cx, tool);
                        let axis = self.view.drop_down(cx, ids!(mesh_axis)).selected_item();
                        d.slide = Some(Slide {
                            before: d.state.clone(),
                            start: [f64::NAN; 2],
                            tool,
                            axis,
                        });
                        self.note(cx,"Drag to transform · X / Y / Z constrains the axis · release to apply · Esc to cancel");
                    }
                    KeyCode::Key1 | KeyCode::Key2 | KeyCode::Key3 => {
                        let mode = match k.key_code {
                            KeyCode::Key1 => Mode::Vertex,
                            KeyCode::Key2 => Mode::Edge,
                            _ => Mode::Face,
                        };
                        self.activate_mode(cx, mode);
                        return Ok(());
                    }
                    KeyCode::Backspace | KeyCode::Delete => d.change(Tool::Delete, 0, 0.)?,
                    KeyCode::KeyE | KeyCode::KeyI => {
                        self.view
                            .drop_down(cx, ids!(mesh_tools))
                            .set_selected_item(cx, if k.key_code == KeyCode::KeyE { 3 } else { 4 });
                        self.run_model_tool(cx)?;
                        return Ok(());
                    }
                    _ => return Ok(()),
                }
                self.model_sync(cx);
            }
            _ => {}
        }
        Ok(())
    }
}
