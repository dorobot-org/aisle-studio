use super::*;
use dorobot_studio_core::{
    survey::scene::{
        viewport::{Camera, Viewport, HEIGHT, WIDTH},
        Revision, Scene,
    },
    widgets::video_player::VideoPlayerWidgetRefExt,
};
use std::{io::Write, sync::mpsc};

struct RenderedLayout {
    rgb: Vec<u8>,
    caption: PreviewCaption,
}

struct PreviewCaption {
    heading: String,
    object_count: usize,
    dimensions: String,
    compliant: bool,
    sampled: Vec<String>,
}

#[derive(Default)]
pub(super) struct LayoutPreview {
    pub(super) repetition: usize,
    pending: Option<mpsc::Receiver<Result<RenderedLayout, String>>>,
    caption: Option<PreviewCaption>,
}

impl ExperimentPane {
    fn show_preview(&self, cx: &mut Cx, open: bool) {
        self.view
            .widget(cx, ids!(exp_batch_history))
            .set_visible(cx, !open);
        self.view
            .widget(cx, ids!(exp_preview_panel))
            .set_visible(cx, open);
        self.view.label(cx, ids!(exp_history_title)).set_text(
            cx,
            if open {
                "Sampled layout"
            } else {
                "Batch history"
            },
        );
        self.view.button(cx, ids!(exp_preview)).set_text(
            cx,
            if open {
                "Back to history"
            } else {
                "Preview layout"
            },
        );
    }

    pub(super) fn close_preview(&mut self, cx: &mut Cx) {
        self.preview = LayoutPreview::default();
        self.show_preview(cx, false);
    }

    pub(super) fn request_preview(&mut self, cx: &mut Cx, repetition: usize) -> Result<(), String> {
        let cfg = self.config_input(cx)?;
        let count = cfg["repeat_count"]
            .as_u64()
            .ok_or("Enter the repeat count")? as usize;
        if !(1..=count).contains(&repetition) {
            return Err("Choose a repetition in this experiment".into());
        }
        if self.use_native() {
            if let Some(controller) = &self.controller {
                super::native_batch::validate_controller(controller)?;
            }
            let seed = super::native_batch::seeds(&cfg)?[repetition - 1];
            // The layout this repetition's trial will simulate: the bound scene with the values
            // drawn for its seed.
            let task_doc = match &self.controller {
                Some(controller) => match super::bound_task_source(controller)? {
                    Some(path) => Some(super::json_file(&path).map_err(|e| e.to_string())?),
                    None => None,
                },
                None => None,
            };
            let layout = dorobot_nexus_native::sample_trial_layout(task_doc.as_ref(), &cfg, seed)?;
            let scene: Scene = if task_doc.is_some() {
                serde_json::from_value(layout["scene"].clone()).map_err(|e| e.to_string())?
            } else {
                Scene::default()
            };
            let sampled = layout["values"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, sample)| super::sampled_label(name, sample).trim_end().to_owned())
                .chain(super::placement_labels(&layout["placements"]))
                .collect::<Vec<_>>();
            let assets = self
                .task
                .as_ref()
                .map(|t| {
                    t.assets
                        .iter()
                        .map(|a| {
                            (
                                Revision {
                                    id: a.id.clone(),
                                    revision: a.revision,
                                },
                                a.clone(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            let robot = if self.robot_name.is_empty() {
                "Nano".to_owned()
            } else {
                self.robot_name.clone()
            };
            let compliant = self.compliant;
            let (tx, rx) = mpsc::channel();
            self.preview = LayoutPreview {
                repetition,
                pending: Some(rx),
                caption: None,
            };
            self.show_preview(cx, true);
            self.view
                .button(cx, ids!(exp_preview_prev))
                .set_enabled(cx, repetition > 1);
            self.view
                .button(cx, ids!(exp_preview_next))
                .set_enabled(cx, repetition < count);
            self.view
                .label(cx, ids!(exp_preview_status))
                .set_text(cx, &format!("Rendering repetition {repetition} of {count}…"));
            self.view.label(cx, ids!(exp_preview_values)).set_text(cx, "");
            std::thread::spawn(move || {
                let camera = Camera::new(scene.room_m, true);
                let view = Viewport::render(&scene, &assets, camera, None);
                let heading = format!(
                    "Repetition {repetition} of {count} · Seed {seed} · Nexus3D Native ({robot})"
                );
                let caption = PreviewCaption {
                    heading,
                    object_count: scene.instances.len(),
                    dimensions: format!("{:.1} × {:.1} m", scene.room_m[0], scene.room_m[1]),
                    compliant,
                    sampled,
                };
                let _ = tx.send(Ok(RenderedLayout {
                    rgb: view.image.into_raw(),
                    caption,
                }));
                SignalToUI::set_ui_signal();
            });
            return Ok(());
        }
        Err("Remote Python preview worker removed; select the local pure-Rust worker.".into())
    }

    pub(super) fn preview_labels(&self, cx: &mut Cx) {
        let Some(caption) = &self.preview.caption else {
            return;
        };
        let count = caption.object_count;
        let dimensions = &caption.dimensions;
        let mut values = if i18n::language() == Language::Chinese {
            let fixture = if caption.compliant { "柔顺" } else { "标准" };
            format!("{count} 个物体 · {dimensions} · {fixture}工况")
        } else {
            let unit = if count == 1 { "object" } else { "objects" };
            let fixture = if caption.compliant { "compliant" } else { "standard" };
            format!("{count} {unit} · {dimensions} · fixture {fixture}")
        };
        for sample in &caption.sampled {
            values.push_str("  ·  ");
            values.push_str(sample);
        }
        self.view.label(cx, ids!(exp_preview_status)).set_text(cx, &i18n::tr(&caption.heading));
        self.view.label(cx, ids!(exp_preview_values)).set_text(cx, &values);
    }

    pub(super) fn poll_preview(&mut self, cx: &mut Cx) {
        let Some(rx) = &self.preview.pending else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(item) => item,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("Layout preview worker stopped".into()),
        };
        self.preview.pending = None;
        match result {
            Ok(layout) => {
                self.preview.caption = Some(layout.caption);
                self.preview_labels(cx);
                VideoPlayerWidgetRefExt::as_video_player(
                    &self.view.widget(cx, ids!(exp_preview_image)),
                )
                .set_frame(cx, WIDTH as usize, HEIGHT as usize, &layout.rgb);
            }
            Err(reason) => self.view.label(cx, ids!(exp_preview_status)).set_text(
                cx,
                &format!(
                    "Repetition {} unavailable · {reason}",
                    self.preview.repetition
                ),
            ),
        }
    }
}
