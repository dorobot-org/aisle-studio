use dorobot_studio_core::{
    api::aisle::Robot,
    runtime,
    survey::{
        asset::Asset,
        scene::{
            validation::Support,
            viewport::{Camera, Viewport, HEIGHT, WIDTH},
            Revision, Scene,
        },
        task::{BoundTask, Impact, SceneGoal, StandingReach},
        Survey,
    },
    widgets::video_player::VideoPlayerWidgetRefExt,
};
use dorobot_studio_plugin::*;
use std::collections::HashMap;

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*
    mod.widgets.TaskBindingBase = #(TaskBinding::register_widget(vm))
    let Row = View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}}
    let LabelLine=Label{width:Fill max_lines:4}
    let Tool=mod.widgets.ux.ToolButton{}
    mod.widgets.TaskBinding=set_type_default() do mod.widgets.TaskBindingBase{
        width:Fill height:Fill flow:Down spacing:9
        Row{library := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}} reload_library := Tool{text:"Reload scenes"} earlier_scene := Tool{text:"Earlier revision"} later_scene := Tool{text:"Later revision"}}
        scene_label := LabelLine{}
        View{width:Fill height:Fill flow:Right spacing:12
            View{width:Fill height:Fill flow:Overlay
                empty_scene := mod.widgets.ux.Card{visible:false width:Fill height:Fill padding:24 spacing:10 flow:Down align:Align{x:0.5 y:0.5} draw_bg +:{light:mod.widgets.ux.LIGHT border_radius:6.0}
                    Label{width:Fit text:"No saved room yet" draw_text +:{text_style:mod.widgets.ux.FONT_BOLD{font_size:15}}}
                    Label{width:Fit max_lines:3 text:"Create or import a room in Scene and save a revision before binding objects or surfaces."}
                    open_scene_btn := mod.widgets.ux.PrimaryButton{height:40 text:"Open Scene"}
                }
                viewport := VideoPlayer{width:Fill height:Fill}
            }
            binding_inspector := ScrollYView{width:330 height:Fill flow:Down spacing:7
                instruction_label := LabelLine{text:"Nano pickup instruction"}
                bound_instruction := TextInput{width:Fill height:68 is_multiline:true}
                pickup_fields := View{width:Fill height:Fit flow:Down spacing:7
                LabelLine{text:"Object to grasp"}
                pickup := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
                LabelLine{text:"Placement surface"}
                placement := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
                LabelLine{text:"Controller inputs · onboard RGB and encoders"}
                LabelLine{text:"Success · physical grasp, release and settled contact on the selected surface"}}
                standing_fields := View{visible:false width:Fill height:Fit flow:Down spacing:6
                    LabelLine{text:"Standing shoulder reach"} g1_joint := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
                    Row{Label{text:"Target (rad)"} g1_delta := TextInput{width:Fill height:32}}
                    LabelLine{text:"Bounded torso impact"}
                    Row{Label{text:"Mass (kg)"} g1_mass := TextInput{width:Fill height:32}}
                    Row{Label{text:"Speed (m/s)"} g1_speed := TextInput{width:Fill height:32}}
                    Row{Label{text:"Lateral (m)"} g1_offset := TextInput{width:Fill height:32}}
                    LabelLine{text:"Inputs · joint encoders and IMU. The operator camera records evidence."}
                }
                selection := LabelLine{}
            }
        }
        result := LabelLine{}
        Row{activate := mod.widgets.ux.PrimaryButton{text:"Use this task"} continue_controller := mod.widgets.ux.PrimaryButton{visible:false text:"Continue to Controller"} clear := Tool{text:"Use built-in scene"}}
    }
}
#[derive(Script, ScriptHook, Widget)]
pub struct TaskBinding {
    #[deref]
    view: View,
    #[rust]
    saved: Vec<Scene>,
    #[rust]
    scene: Option<Scene>,
    #[rust]
    assets: HashMap<Revision, Asset>,
    #[rust]
    pickup: Option<String>,
    #[rust]
    placement: Option<Support>,
    #[rust]
    pickup_choices: Vec<(String, String)>,
    #[rust]
    supports: Vec<(String, Support)>,
    #[rust]
    loaded: bool,
    #[rust]
    robot: Option<Robot>,
}
fn project() -> Survey {
    Survey::new(runtime::user_data().join("aisle/survey"))
}
impl TaskBinding {
    fn note(&self, cx: &mut Cx, m: &str) {
        self.view.label(cx, ids!(result)).set_text(cx, m);
    }
    fn refresh(&mut self, cx: &mut Cx, preferred: Option<Revision>) -> Result<(), String> {
        let p = project();
        self.saved = p.scenes().map_err(|e| e.to_string())?;
        let library = self.view.drop_down(cx, ids!(library));
        if self.saved.is_empty() {
            library.set_labels(cx, vec![dorobot_studio_core::i18n::tr("No saved scenes")]);
            library.set_selected_item(cx, 0);
            library.set_disabled(cx, true);
        } else {
            library.set_labels(cx, self.saved.iter().map(|s| s.name.clone()).collect());
            library.set_disabled(cx, false);
        }
        let active = p
            .active_task_for(self.robot.unwrap_or(Robot::Nano).name())
            .map_err(|e| e.to_string())?
            .map(|(_, f)| {
                std::fs::read(f).map_err(|e| e.to_string()).and_then(|b| {
                    serde_json::from_slice::<BoundTask>(&b).map_err(|e| e.to_string())
                })
            })
            .transpose()?;
        let preferred = preferred
            .or_else(|| {
                self.scene.as_ref().and_then(|s| {
                    self.saved
                        .iter()
                        .find(|latest| s.id == latest.id)
                        .and_then(Scene::reference)
                })
            })
            .or_else(|| active.as_ref().and_then(|a| a.scene.reference()))
            .or_else(|| self.saved.first().and_then(Scene::reference));
        if !self.loaded {
            self.view.text_input(cx, ids!(bound_instruction)).set_text(
                cx,
                active.as_ref().map(|a| a.instruction.as_str()).unwrap_or(
                    if self.robot == Some(Robot::G1) {
                        "Stand and track a positive left shoulder displacement of 0.10 radians."
                    } else {
                        "Pick up the cube and put it on the coffee table."
                    },
                ),
            );
        }
        if let Some(t) = active
            .as_ref()
            .filter(|t| Some(&t.scene.id) == preferred.as_ref().map(|p| &p.id))
        {
            if let SceneGoal::Pickup { pickup, placement } = &t.goal {
                if !self.loaded || self.pickup.is_none() || self.scene.as_ref().map(|s| &s.id) != Some(&t.scene.id) {
                    self.pickup = Some(pickup.clone());
                    self.placement = Some(placement.clone());
                }
            }
        }
        if !self.loaded && self.robot == Some(Robot::G1) {
            let target = active
                .as_ref()
                .and_then(|t| match &t.goal {
                    SceneGoal::Standing { standing } => Some(standing.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            self.view.drop_down(cx, ids!(g1_joint)).set_labels(
                cx,
                dorobot_studio_core::i18n::tr_list(&["Left shoulder pitch", "Right shoulder pitch"]),
            );
            self.view
                .drop_down(cx, ids!(g1_joint))
                .set_selected_item(cx, usize::from(target.joint.starts_with("right")));
            for (id, value) in [
                (ids!(g1_delta) as &[LiveId], target.delta_rad),
                (ids!(g1_mass), target.impact.mass_kg),
                (ids!(g1_speed), target.impact.speed_m_s),
                (ids!(g1_offset), target.impact.lateral_m),
            ] {
                self.view
                    .text_input(cx, id)
                    .set_text(cx, &value.to_string());
            }
        }
        self.loaded = true;
        self.view.widget(cx, ids!(continue_controller)).set_visible(cx, false);
        if let Some(pin) = preferred {
            self.view.widget(cx, ids!(empty_scene)).set_visible(cx, false);
            self.view.widget(cx, ids!(viewport)).set_visible(cx, true);
            self.open(cx, &pin)?;
        } else {
            self.scene = None;
            self.view.widget(cx, ids!(empty_scene)).set_visible(cx, true);
            self.view.widget(cx, ids!(viewport)).set_visible(cx, false);
            self.view.label(cx, ids!(scene_label)).set_text(cx, "No saved scenes in this project");
            self.view.label(cx, ids!(selection)).set_text(cx, "");
            for id in [ids!(earlier_scene) as &[LiveId], ids!(later_scene), ids!(activate)] {
                dorobot_studio_core::ui::frame::set_button_enabled(cx, &self.view.widget(cx, id), false);
            }
            for (id, placeholder) in [
                (ids!(pickup) as &[LiveId], "No saved scene"),
                (ids!(placement), "No saved scene"),
            ] {
                let dd = self.view.drop_down(cx, id);
                dd.set_labels(cx, vec![dorobot_studio_core::i18n::tr(placeholder)]);
                dd.set_selected_item(cx, 0);
                dd.set_disabled(cx, true);
            }
            self.note(cx, "Save a room in Scene editor first");
        }
        Ok(())
    }
    fn open(&mut self, cx: &mut Cx, pin: &Revision) -> Result<(), String> {
        let p = project();
        let s = p.scene_revision(pin).map_err(|e| e.to_string())?;
        let same = self.scene.as_ref().is_some_and(|old| old.id == s.id);
        if self.scene.is_some() && !same {
            self.pickup = None;
            self.placement = None;
        }
        self.assets = p.pinned_assets(&s).map_err(|e| e.to_string())?;
        self.pickup_choices.clear();
        self.supports.clear();
        for i in &s.instances {
            let asset = &self.assets[&i.asset];
            if asset.physics.graspable.value && asset.physics.movable.value {
                self.pickup_choices.push((i.name.clone(), i.id.clone()));
            }
            if !asset.physics.movable.value {
                for surface in &asset.geometry.surfaces {
                    self.supports.push((
                        format!("{} / {}", i.name, surface.name),
                        Support {
                            instance: i.id.clone(),
                            surface: surface.name.clone(),
                        },
                    ));
                }
            }
        }
        if self.pickup.is_none() && self.pickup_choices.len() == 1 {
            self.pickup = Some(self.pickup_choices[0].1.clone());
        }
        if self.placement.is_none() && self.supports.len() == 1 {
            self.placement = Some(self.supports[0].1.clone());
        }
        let library_index = self.saved.iter().position(|v| v.id == s.id).unwrap_or(0);
        self.view
            .drop_down(cx, ids!(library))
            .set_selected_item(cx, library_index);
        dorobot_studio_core::ui::frame::set_button_enabled(
            cx,
            &self.view.widget(cx, ids!(earlier_scene)),
            s.revision > 1,
        );
        dorobot_studio_core::ui::frame::set_button_enabled(
            cx,
            &self.view.widget(cx, ids!(later_scene)),
            self.saved
                .get(library_index)
                .is_some_and(|t| t.revision > s.revision),
        );
        self.view.label(cx, ids!(scene_label)).set_text(
            cx,
            &format!(
                "{} · revision {} · {} instances",
                s.name,
                s.revision,
                s.instances.len()
            ),
        );
        self.scene = Some(s);
        self.sync(cx);
        Ok(())
    }
    fn sync(&self, cx: &mut Cx) {
        let Some(s) = &self.scene else { return };
        let standing = self.robot == Some(Robot::G1);
        self.view
            .widget(cx, ids!(standing_fields))
            .set_visible(cx, standing);
        self.view
            .widget(cx, ids!(pickup_fields))
            .set_visible(cx, !standing);
        self.view.label(cx, ids!(instruction_label)).set_text(
            cx,
            if standing {
                "G1 standing instruction"
            } else {
                "Nano pickup instruction"
            },
        );
        if standing {
            dorobot_studio_core::ui::frame::set_button_enabled(cx, &self.view.widget(cx, ids!(activate)), true);
            self.view.label(cx,ids!(selection)).set_text(cx,"Judge · foot support, wrist error, measured torso impact, recovery and furniture contacts");
            self.note(
                cx,
                "G1 stands at the room origin. The floor follows its measured neutral sole height.",
            );
            let frame = Viewport::render_bindings(
                s,
                &self.assets,
                Camera::new(s.room_m, false),
                None,
                None,
            );
            VideoPlayerWidgetRefExt::as_video_player(&self.view.widget(cx, ids!(viewport)))
                .set_frame(cx, WIDTH as usize, HEIGHT as usize, frame.image.as_raw());
            return;
        }
        let pick = self
            .pickup_choices
            .iter()
            .position(|(_, id)| Some(id) == self.pickup.as_ref());
        let place = self
            .supports
            .iter()
            .position(|(_, link)| Some(link) == self.placement.as_ref());
        let pick_hint = dorobot_studio_core::i18n::tr(if self.pickup.is_some() && pick.is_none() {
            "Bound pickup is missing"
        } else {
            "Choose object"
        });
        let surface_hint = dorobot_studio_core::i18n::tr(if self.placement.is_some() && place.is_none() {
            "Bound surface is missing"
        } else {
            "Choose surface"
        });
        for (id, hint, names, selection) in [
            (
                ids!(pickup) as &[LiveId],
                pick_hint.as_str(),
                self.pickup_choices
                    .iter()
                    .map(|x| x.0.clone())
                    .collect::<Vec<_>>(),
                pick,
            ),
            (
                ids!(placement),
                surface_hint.as_str(),
                self.supports.iter().map(|x| x.0.clone()).collect(),
                place,
            ),
        ] {
            let chooser = self.view.drop_down(cx, id);
            chooser.set_disabled(cx, names.is_empty());
            chooser.set_labels(cx, std::iter::once(hint.to_string()).chain(names).collect());
            chooser.set_selected_item(cx, selection.map_or(0, |n| n + 1));
        }
        let picked = pick
            .map(|i| self.pickup_choices[i].0.as_str())
            .unwrap_or(pick_hint.as_str());
        let support = place
            .map(|i| self.supports[i].0.as_str())
            .unwrap_or(surface_hint.as_str());
        self.view
            .label(cx, ids!(selection))
            .set_text(cx, &format!("Pickup · {picked}\nSurface · {support}"));
        dorobot_studio_core::ui::frame::set_button_enabled(
            cx,
            &self.view.widget(cx, ids!(activate)),
            pick.is_some() && place.is_some(),
        );
        let message = dorobot_studio_core::i18n::tr(if self.pickup.is_some() && pick.is_none() {
            "The bound pickup object was deleted from this revision. Choose a replacement."
        } else if self.placement.is_some() && place.is_none() {
            "The bound placement surface is missing from this revision. Choose a replacement."
        } else if pick.is_none() && self.pickup_choices.len() > 1 {
            "Multiple graspable objects. Choose the intended pickup object."
        } else if pick.is_none() {
            "The scene needs a movable, graspable object."
        } else if place.is_none() {
            "Choose the destination surface."
        } else {
            "Orange brackets mark the pickup. Teal marks the placement surface."
        });
        self.note(cx, &message);
        let frame = Viewport::render_bindings(
            s,
            &self.assets,
            Camera::task_view(
                s,
                &self.assets,
                self.pickup.as_deref(),
                self.placement.as_ref().map(|p| p.instance.as_str()),
            ),
            self.pickup.as_deref(),
            self.placement.as_ref(),
        );
        VideoPlayerWidgetRefExt::as_video_player(&self.view.widget(cx, ids!(viewport))).set_frame(
            cx,
            WIDTH as usize,
            HEIGHT as usize,
            frame.image.as_raw(),
        );
    }
}
impl TaskBindingRef {
    pub fn browse(&self, cx: &mut Cx, pin: Option<Revision>, robot: Robot) {
        if let Some(mut w) = self.borrow_mut() {
            if w.robot != Some(robot) {
                w.robot = Some(robot);
                w.loaded = false;
                w.pickup = None;
                w.placement = None;
            }
            if let Err(e) = w.refresh(cx, pin) {
                w.note(cx, &e);
            }
        }
    }
    pub fn set_instruction(&self, cx: &mut Cx, text: &str) {
        if let Some(w) = self.borrow_mut() {
            w.view
                .text_input(cx, ids!(bound_instruction))
                .set_text(cx, text);
        }
    }
}
impl Widget for TaskBinding {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        if !self.view.visible {
            return;
        }
        let actions = cx.capture_actions(|cx| self.view.handle_event(cx, event, scope));
        let result = (|| -> Result<(), String> {
            let click = |id: &[LiveId]| self.view.button(cx, id).clicked(&actions);
            if click(ids!(reload_library)) {
                return self.refresh(cx, None);
            }
            if click(ids!(clear)) {
                project()
                    .clear_active_task_for(self.robot.unwrap_or(Robot::Nano).name())
                    .map_err(|e| e.to_string())?;
                self.note(cx, "Built-in scene selected");
                return Ok(());
            }
            if let Some(i) = self.view.drop_down(cx, ids!(library)).selected(&actions) {
                if let Some(pin) = self.saved.get(i).and_then(Scene::reference) {
                    self.open(cx, &pin)?;
                }
            } else if click(ids!(earlier_scene)) || click(ids!(later_scene)) {
                if let Some(mut r) = self.scene.as_ref().and_then(Scene::reference) {
                    if click(ids!(earlier_scene)) {
                        r.revision = r.revision.saturating_sub(1)
                    } else {
                        r.revision += 1
                    };
                    self.open(cx, &r)?;
                }
            } else if let Some(i) = self.view.drop_down(cx, ids!(pickup)).selected(&actions) {
                self.pickup = i
                    .checked_sub(1)
                    .and_then(|i| self.pickup_choices.get(i))
                    .map(|v| v.1.clone());
                self.sync(cx);
            } else if let Some(i) = self.view.drop_down(cx, ids!(placement)).selected(&actions) {
                self.placement = i
                    .checked_sub(1)
                    .and_then(|i| self.supports.get(i))
                    .map(|v| v.1.clone());
                self.sync(cx);
            } else if click(ids!(activate)) {
                let pin = self
                    .scene
                    .as_ref()
                    .and_then(Scene::reference)
                    .ok_or("Choose a saved scene")?;
                let instruction = self.view.text_input(cx, ids!(bound_instruction)).text();
                let task = if self.robot == Some(Robot::G1) {
                    let number = |id: &[LiveId]| {
                        self.view
                            .text_input(cx, id)
                            .text()
                            .trim()
                            .parse::<f64>()
                            .map_err(|_| "Enter numeric reach and impact values")
                    };
                    let reach = StandingReach {
                        joint: if self.view.drop_down(cx, ids!(g1_joint)).selected_item() == 0 {
                            "left_shoulder_pitch_joint"
                        } else {
                            "right_shoulder_pitch_joint"
                        }
                        .into(),
                        delta_rad: number(ids!(g1_delta))?,
                        impact: Impact {
                            mass_kg: number(ids!(g1_mass))?,
                            speed_m_s: number(ids!(g1_speed))?,
                            lateral_m: number(ids!(g1_offset))?,
                        },
                    };
                    project().bind_standing(&pin, &instruction, reach)
                } else {
                    project().bind_pickup(
                        &pin,
                        &instruction,
                        self.pickup.as_deref().ok_or("Choose a pickup")?,
                        self.placement.as_ref().ok_or("Choose a surface")?,
                    )
                }
                .map_err(|e| e.to_string())?;
                let sha = project().activate_task(&task).map_err(|e| e.to_string())?;
                self.view
                    .widget(cx, ids!(continue_controller))
                    .set_visible(cx, true);
                self.note(
                    cx,
                    &format!(
                        "Task {} saved · continue to Controller to prepare it",
                        &sha[..10]
                    ),
                );
            }
            Ok(())
        })();
        if let Err(e) = result {
            self.note(cx, &e);
        }
        cx.extend_actions(actions);
    }
    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        self.view.draw_walk(cx, scope, walk)
    }
}
