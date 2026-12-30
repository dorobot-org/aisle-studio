use dorobot_studio_core::{
    api::aisle::Robot,
    runtime,
    survey::{
        asset::Asset,
        scene::{
            viewport::{Camera, Viewport, HEIGHT, WIDTH},
            Revision, Scene,
        },
        task::{task_name_from_path, BoundTask, SavedTask},
        Survey,
    },
    widgets::video_player::VideoPlayerWidgetRefExt,
};
use dorobot_studio_plugin::{
    makepad_platform::file_dialogs::{FileDialog, FileDialogAction},
    *,
};
use std::{collections::HashMap, path::PathBuf};

const TASK_SAVE_AS: LiveId = live_id!(aisle_task_save_as);
const TASK_OPEN_FILE: LiveId = live_id!(aisle_task_open_file);

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*
    mod.widgets.TaskBindingBase = #(TaskBinding::register_widget(vm))
    let Row = View{width:Fill height:Fit flow:Right spacing:8 align:Align{y:0.5}}
    let LabelLine = Label{width:Fill max_lines:4}
    let Tool = mod.widgets.ux.ToolButton{}
    let IconBtn = mod.widgets.ux.IconButton{width:32 height:30 min_height:30}
    mod.widgets.TaskBinding = set_type_default() do mod.widgets.TaskBindingBase{
        width:Fill height:Fill flow:Down spacing:4
        // First-class Task Library bar (Open / New / Save / Save As / Delete parity with Scene Library)
        Row{spacing:5
            task_library := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
            open_task_file := IconBtn{a11y_name:"Open task file" draw_icon.svg:crate_resource("self:resources/modeling/folder.svg")}
            new_task := IconBtn{a11y_name:"New task" draw_icon.svg:crate_resource("self:resources/modeling/plus.svg")}
            save_task := IconBtn{a11y_name:"Save task" draw_icon.svg:crate_resource("self:resources/modeling/save.svg")}
            save_task_as := IconBtn{a11y_name:"Save task as" draw_icon.svg:crate_resource("self:resources/modeling/save-as.svg")}
            delete_task := IconBtn{a11y_name:"Delete task" draw_icon.svg:crate_resource("self:resources/modeling/delete.svg")}
        }
        // Scene Library selector bar (disambiguated names, version navigation)
        Row{spacing:5
            library := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
            reload_library := IconBtn{a11y_name:"Reload saved scenes" draw_icon.svg:crate_resource("self:resources/modeling/refresh.svg")}
            earlier_scene := IconBtn{a11y_name:"Earlier scene revision" draw_icon.svg:crate_resource("self:resources/modeling/chevron-left.svg")}
            later_scene := IconBtn{a11y_name:"Later scene revision" draw_icon.svg:crate_resource("self:resources/modeling/chevron-right.svg")}
        }
        scene_label := LabelLine{}
        View{width:Fill height:Fill flow:Right spacing:12
            preview_wrap := View{width:Fill height:Fill flow:Overlay
                empty_scene := mod.widgets.ux.Card{visible:false width:Fill height:Fill padding:24 spacing:10 flow:Down align:Align{x:0.5 y:0.5} draw_bg +:{light:mod.widgets.ux.LIGHT border_radius:6.0}
                    Label{width:Fit text:"No saved room yet" draw_text +:{text_style:mod.widgets.ux.FONT_BOLD{font_size:15}}}
                    Label{width:Fit max_lines:3 text:"Create or open a scene in Scene editor and save a revision to bind a task."}
                    open_scene_btn := mod.widgets.ux.PrimaryButton{height:40 text:"Open Scene"}
                }
                viewport := VideoPlayer{width:Fill height:Fill}
            }
            binding_inspector := ScrollYView{width:496 height:Fill flow:Down spacing:3 padding:Inset{right:8 bottom:4}
                scroll_bars +:{scroll_bar_y +:{bar_size:8.0 bar_side_margin:2.0}}
                LabelLine{text:"Task name"}
                task_name := TextInput{width:Fill height:26 empty_text:"e.g. Collect cubes onto chairs" padding:Inset{left:8 right:8 top:2 bottom:2}}
                Row{
                    instruction_label := LabelLine{width:Fill text:"Task instruction"}
                    expand_text_btn := IconBtn{width:26 height:22 min_height:22 a11y_name:"Expand full task text" draw_icon.svg:crate_resource("self:resources/modeling/expand.svg")}
                }
                bound_instruction := TextInput{width:Fill height:Fit is_multiline:true empty_text:"Describe what the robot should do in this scene" padding:Inset{left:8 right:8 top:4 bottom:4}}
                LabelLine{text:"Success criteria (optional, one per line)"}
                bound_criteria := TextInput{width:Fill height:Fit is_multiline:true empty_text:"Optional acceptance criteria (one per line)" padding:Inset{left:8 right:8 top:4 bottom:4}}
                Row{spacing:6
                    Label{width:Fit text:"Evidence video trace"}
                    task_record_video := Tool{width:Fill height:28 min_height:28 text:"Video trace · On"}
                    task_video_fps := Tool{width:Fit height:28 min_height:28 text:"20 fps"}
                }
            }
        }
        Row{spacing:10
            activate := mod.widgets.ux.PrimaryButton{text:"Use this task"}
            continue_controller := mod.widgets.ux.PrimaryButton{visible:false text:"Continue to Controller"}
            result := LabelLine{width:Fill max_lines:2}
        }
    }
}

#[derive(Script, ScriptHook, Widget)]
pub struct TaskBinding {
    #[deref]
    view: View,
    #[rust]
    saved_tasks: Vec<SavedTask>,
    #[rust]
    current_task: SavedTask,
    #[rust]
    saved: Vec<Scene>,
    #[rust]
    scene: Option<Scene>,
    #[rust]
    assets: HashMap<Revision, Asset>,
    #[rust]
    loaded: bool,
    #[rust]
    robot: Option<Robot>,
    #[rust]
    applied_lang_rev: u64,
    #[rust]
    task_file_path: Option<PathBuf>,
    #[rust]
    pending_video_sync: Option<(bool, u32)>,
    /// The workbench's video-trace setting as this form last saw it, and the robot it was for,
    /// to tell a switch flipped on the Run inspector or the Controller tab from a value that
    /// was simply already there.
    #[rust]
    seen_workbench_video: Option<(Robot, bool, u32)>,
    #[rust]
    full_text_mode: bool,
}

fn project() -> Survey {
    Survey::new(runtime::user_data().join("aisle/survey"))
}

/// Whether the workbench's video-trace setting, seen as `now`, was switched by the operator
/// since it was last seen as `before`. A first look is not a switch, and neither is another
/// robot: selecting a robot brings in that robot's own saved setup, which nobody chose for the
/// task shown in the form.
fn video_trace_switched(before: Option<(Robot, bool, u32)>, now: (Robot, bool, u32)) -> bool {
    before.is_some_and(|seen| seen.0 == now.0 && seen != now)
}

/// Disambiguate colliding scene names (e.g. legacy duplicates on disk) so dropdown items
/// are always distinguishable by revision and short ID.
pub fn disambiguated_scene_labels(scenes: &[Scene]) -> Vec<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for s in scenes {
        *counts.entry(s.name.trim().to_lowercase()).or_insert(0) += 1;
    }
    scenes
        .iter()
        .map(|s| {
            let dup = counts
                .get(&s.name.trim().to_lowercase())
                .copied()
                .unwrap_or(0)
                > 1;
            if dup {
                let short_id = s
                    .id
                    .strip_prefix("scene-")
                    .unwrap_or(&s.id)
                    .chars()
                    .take(6)
                    .collect::<String>();
                format!(
                    "{} · v{} · {} obj ({})",
                    s.name,
                    s.revision,
                    s.instances.len(),
                    short_id
                )
            } else {
                format!("{} · v{}", s.name, s.revision)
            }
        })
        .collect()
}

fn disambiguated_task_labels(tasks: &[SavedTask]) -> Vec<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for t in tasks {
        *counts.entry(t.name.trim().to_lowercase()).or_insert(0) += 1;
    }
    tasks
        .iter()
        .map(|t| {
            let dup = counts
                .get(&t.name.trim().to_lowercase())
                .copied()
                .unwrap_or(0)
                > 1;
            if dup {
                let short_id = t
                    .id
                    .strip_prefix("task-")
                    .unwrap_or(&t.id)
                    .chars()
                    .take(6)
                    .collect::<String>();
                format!("{} · v{} ({})", t.name, t.revision, short_id)
            } else {
                format!("{} · v{}", t.name, t.revision)
            }
        })
        .collect()
}

/// SavedTask::default is an example. A new user document must start empty.
fn blank_task(robot: Robot, scene: Option<Revision>, name: String) -> SavedTask {
    SavedTask {
        robot: robot.name().to_owned(),
        scene,
        name,
        instruction: String::new(),
        success_criteria: vec![],
        ..SavedTask::default()
    }
}

pub(super) fn scene_task_matches(task: &SavedTask, pin: &Revision, robot: Robot) -> bool {
    task.scene.as_ref().is_some_and(|s| s.id == pin.id)
        && (task.robot.eq_ignore_ascii_case(robot.name()) || task.robot.eq_ignore_ascii_case("Any"))
}

// Recompute this from the saved document and the displayed form. A refresh,
// language switch or edit must not hide a pending change of scene revision.
fn activation_hint(saved: &SavedTask, draft: &SavedTask, zh: bool) -> String {
    let name = &draft.name;
    let instruction = draft.instruction.split_whitespace().collect::<Vec<_>>().join(" ");
    if !saved.id.is_empty() && saved.scene != draft.scene {
        if let (Some(old), Some(new)) = (&saved.scene, &draft.scene) {
            let change = match (old.id == new.id, zh) {
                (true, true) => format!("场景 v{} → v{}", old.revision, new.revision),
                (true, false) => format!("scene v{} → v{}", old.revision, new.revision),
                (false, true) => "更换绑定场景".into(),
                (false, false) => "change bound scene".into(),
            };
            return if zh {
                format!("将保存「{name}」的新修订，{change} · {instruction}")
            } else {
                format!("Save new revision of “{name}” · {change} · {instruction}")
            };
        }
    }
    if zh {
        format!("将保存并绑定「{name}」 · {instruction}")
    } else {
        format!("Save and bind “{name}” · {instruction}")
    }
}

fn task_library_options(saved: &[SavedTask], current: &SavedTask) -> (Vec<String>, usize) {
    let mut labels = disambiguated_task_labels(saved);
    // Append the current draft so saved item indices still address saved_tasks.
    let index = saved.iter().position(|t| {
        !current.id.is_empty() && t.id == current.id && t.revision == current.revision
    }).unwrap_or_else(|| {
        let index = labels.len();
        labels.push(if current.id.is_empty() {
            dorobot_studio_core::i18n::tr("New draft")
        } else {
            format!("{} · v{}", current.name, current.revision)
        });
        index
    });
    (labels, index)
}

impl TaskBinding {
    fn note(&self, cx: &mut Cx, m: &str) {
        self.view.label(cx, ids!(result)).set_text(cx, &dorobot_studio_core::i18n::tr(m));
    }

    fn sanitize_filename(raw: &str, fallback: &str) -> String {
        let cleaned: String = raw
            .trim()
            .chars()
            .map(|c| match c {
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
                c if c.is_control() => ' ',
                c => c,
            })
            .collect();
        let trimmed = cleaned.trim().trim_matches('.');
        if trimmed.is_empty() {
            fallback.to_owned()
        } else {
            trimmed.to_owned()
        }
    }

    fn open_save_task_dialog(&self, cx: &mut Cx) {
        let typed = self.view.text_input(cx, ids!(task_name)).text();
        let base = if typed.trim().is_empty() {
            self.current_task.name.as_str()
        } else {
            typed.trim()
        };
        let stem = Self::sanitize_filename(base, "Untitled task");
        let filename = if stem.ends_with(".task.json") || stem.ends_with(".json") {
            stem
        } else {
            format!("{stem}.task.json")
        };
        cx.open_save_file_dialog(
            FileDialog::new()
                .set_id(TASK_SAVE_AS)
                .set_title("Save task as".into())
                .set_filename(filename)
                .add_filter("AISLE Task".into(), vec!["json".into()]),
        );
    }

    fn open_task_file_dialog(&self, cx: &mut Cx) {
        cx.open_select_file_dialog(
            FileDialog::new()
                .set_id(TASK_OPEN_FILE)
                .set_title("Open task file".into())
                .add_filter("AISLE Task".into(), vec!["json".into()]),
        );
    }

    fn sync_video_controls(&self, cx: &mut Cx) {
        let zh = dorobot_studio_core::i18n::language() == dorobot_studio_core::i18n::Language::Chinese;
        let on = self.current_task.record_video;
        let fps = self.current_task.video_fps.clamp(1, 60);
        let toggle_label = match (zh, on) {
            (true, true) => "视频轨迹 · 开启",
            (true, false) => "视频轨迹 · 关闭",
            (false, true) => "Video trace · On",
            (false, false) => "Video trace · Off",
        };
        self.view
            .button(cx, ids!(task_record_video))
            .set_text(cx, toggle_label);
        dorobot_studio_core::ui::frame::sync_nav_button(
            cx,
            &self.view.widget(cx, ids!(task_record_video)),
            on,
            dorobot_studio_core::ui::frame::light_mode(),
        );
        self.view
            .button(cx, ids!(task_video_fps))
            .set_text(cx, &format!("{fps} fps"));
        dorobot_studio_core::ui::frame::set_button_enabled(
            cx,
            &self.view.widget(cx, ids!(task_video_fps)),
            on,
        );
    }

    fn load_task_into_form(&mut self, cx: &mut Cx, task: SavedTask) {
        self.view
            .text_input(cx, ids!(task_name))
            .set_text(cx, &task.name);
        self.view
            .text_input(cx, ids!(bound_instruction))
            .set_text(cx, &task.instruction);
        self.view
            .text_input(cx, ids!(bound_criteria))
            .set_text(cx, &task.success_criteria.join("\n"));
        self.current_task = task;
        self.view.widget(cx, ids!(continue_controller)).set_visible(cx, false);
        self.sync_video_controls(cx);
        self.sync_activate(cx);
    }

    /// Save, or Save As, the task in the form. The Save buttons and Cmd/Ctrl+S share this path.
    fn save_task_or_dialog(&mut self, cx: &mut Cx, save_as: bool) -> Result<(), String> {
        let interactive = std::env::var_os("DOROBOT_UX_REPORT").is_none();
        let mut draft = self.collect_draft_from_form(cx);
        let is_untitled_new = draft.revision == 0
            && self.task_file_path.is_none()
            && (draft.name.is_empty()
                || draft.name.starts_with("Untitled task")
                || draft.name.starts_with("New task"));
        if interactive && (save_as || is_untitled_new) {
            self.open_save_task_dialog(cx);
            return Ok(());
        }
        let p = project();
        let mut auto_numbered = false;
        if save_as {
            let desired = draft.name.trim().to_owned();
            let unique = p.unique_task_name(&desired);
            if unique != desired {
                auto_numbered = true;
            }
            draft.name = unique;
        }
        let saved = p.save_task_doc(&draft, save_as).map_err(|e| {
            let raw = e.to_string();
            if raw.contains("already exists")
                && dorobot_studio_core::i18n::language()
                    == dorobot_studio_core::i18n::Language::Chinese
            {
                format!(
                    "已存在同名任务「{}」，禁止重名。请修改名称后再保存，或点「另存为」自动编号。",
                    draft.name.trim()
                )
            } else {
                raw
            }
        })?;
        if save_as {
            self.task_file_path = None;
        } else if let Some(path) = self.task_file_path.clone() {
            let _ = p.export_task_file(&saved, &path);
        }
        self.saved_tasks = p.saved_tasks().map_err(|e| e.to_string())?;
        self.pending_video_sync = Some((saved.record_video, saved.video_fps));
        let msg = if dorobot_studio_core::i18n::language()
            == dorobot_studio_core::i18n::Language::Chinese
        {
            if auto_numbered {
                format!(
                    "已另存为任务「{}」（原名已存在，已自动编号）· v{}",
                    saved.name, saved.revision
                )
            } else if let Some(path) = &self.task_file_path {
                format!("已保存任务「{}」· v{} ({})", saved.name, saved.revision, path.display())
            } else {
                format!("已保存任务「{}」· v{}", saved.name, saved.revision)
            }
        } else if auto_numbered {
            format!(
                "Saved task copy '{}' (auto-numbered) · v{}",
                saved.name, saved.revision
            )
        } else if let Some(path) = &self.task_file_path {
            format!("Saved task '{}' · v{} ({})", saved.name, saved.revision, path.display())
        } else {
            format!("Saved task '{}' · v{}", saved.name, saved.revision)
        };
        self.load_task_into_form(cx, saved);
        self.sync_task_library_dropdown(cx);
        self.note(cx, &msg);
        Ok(())
    }

    fn save_task_to_file(&mut self, cx: &mut Cx, path: &std::path::Path) -> Result<(), String> {
        let p = project();
        let mut draft = self.collect_draft_from_form(cx);
        let derived = task_name_from_path(path);
        draft.name = derived;
        if draft.instruction.is_empty() {
            return Err("Enter a task instruction before saving".into());
        }
        let same_doc = !draft.id.is_empty()
            && self
                .saved_tasks
                .iter()
                .any(|t| t.id == draft.id && t.name.eq_ignore_ascii_case(&draft.name));
        let save_as = !same_doc && draft.revision > 0;
        let existing_id = if save_as { "" } else { draft.id.as_str() };
        let existing = p.saved_tasks().unwrap_or_default();
        if existing
            .iter()
            .any(|t| t.id != existing_id && t.name.eq_ignore_ascii_case(&draft.name))
        {
            draft.name = p.unique_task_name(&draft.name);
        }
        let saved = p
            .save_task_doc(&draft, save_as)
            .map_err(|e| e.to_string())?;
        p.export_task_file(&saved, path)
            .map_err(|e| e.to_string())?;
        self.task_file_path = Some(path.to_path_buf());
        self.saved_tasks = p.saved_tasks().map_err(|e| e.to_string())?;
        self.pending_video_sync = Some((saved.record_video, saved.video_fps));
        let msg = if dorobot_studio_core::i18n::language()
            == dorobot_studio_core::i18n::Language::Chinese
        {
            format!("已保存任务「{}」至 {}", saved.name, path.display())
        } else {
            format!("Saved task '{}' to {}", saved.name, path.display())
        };
        self.load_task_into_form(cx, saved);
        self.sync_task_library_dropdown(cx);
        self.note(cx, &msg);
        Ok(())
    }

    fn open_task_from_file(&mut self, cx: &mut Cx, path: &std::path::Path) -> Result<(), String> {
        let p = project();
        let imported = p.import_task_file(path).map_err(|e| e.to_string())?;
        self.saved_tasks = p.saved_tasks().map_err(|e| e.to_string())?;
        self.task_file_path = Some(path.to_path_buf());
        self.pending_video_sync = Some((imported.record_video, imported.video_fps));
        let scene_pin = imported.scene.clone();
        let msg = if dorobot_studio_core::i18n::language()
            == dorobot_studio_core::i18n::Language::Chinese
        {
            format!("已打开任务「{}」（{}）", imported.name, path.display())
        } else {
            format!("Opened task '{}' from {}", imported.name, path.display())
        };
        self.load_task_into_form(cx, imported);
        self.sync_task_library_dropdown(cx);
        if let Some(pin) = scene_pin {
            let _ = self.open(cx, &pin);
        } else {
            self.sync(cx);
        }
        self.note(cx, &msg);
        Ok(())
    }

    fn sync_task_library_dropdown(&self, cx: &mut Cx) {
        let dd = self.view.drop_down(cx, ids!(task_library));
        let (labels, index) = task_library_options(&self.saved_tasks, &self.current_task);
        dd.set_disabled(cx, labels.len() <= 1);
        dd.set_labels(cx, labels);
        dd.set_selected_item(cx, index);
        dorobot_studio_core::ui::frame::set_button_enabled(
            cx,
            &self.view.widget(cx, ids!(delete_task)),
            index < self.saved_tasks.len(),
        );
    }

    fn refresh(&mut self, cx: &mut Cx, preferred: Option<Revision>) -> Result<(), String> {
        let p = project();
        let _ = p.ensure_default_scenes();
        let _ = p.ensure_default_tasks();
        self.saved = p.scenes().map_err(|e| e.to_string())?;
        self.saved_tasks = p.saved_tasks().map_err(|e| e.to_string())?;

        let library = self.view.drop_down(cx, ids!(library));
        if self.saved.is_empty() {
            library.set_labels(cx, vec![dorobot_studio_core::i18n::tr("No saved scenes")]);
            library.set_selected_item(cx, 0);
            library.set_disabled(cx, true);
        } else {
            library.set_labels(cx, disambiguated_scene_labels(&self.saved));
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

        if !self.loaded {
            let robot_name = self.robot.unwrap_or(Robot::Nano).name();
            if let Some(initial_task) = p
                .active_saved_task_for(robot_name)
                .or_else(|| self.saved_tasks.first().cloned())
            {
                self.load_task_into_form(cx, initial_task);
            } else {
                let mut draft = blank_task(
                    self.robot.unwrap_or(Robot::Nano),
                    None,
                    p.unique_task_name(&dorobot_studio_core::i18n::tr("New task")),
                );
                if let Some(a) = &active {
                    draft.instruction = a.instruction.clone();
                    draft.success_criteria = a.success_criteria.clone();
                    draft.scene = a.scene.reference();
                }
                self.load_task_into_form(cx, draft);
            }
        }
        self.sync_task_library_dropdown(cx);

        let preferred = preferred
            .or_else(|| (!self.loaded).then(|| self.current_task.scene.clone()).flatten())
            .or_else(|| {
                self.scene.as_ref()
                    .filter(|scene| self.saved.iter().any(|s| s.id == scene.id))
                    .and_then(Scene::reference)
            })
            .or_else(|| active.as_ref().and_then(|a| a.scene.reference()))
            .or_else(|| self.current_task.scene.clone())
            .or_else(|| self.saved.first().and_then(Scene::reference));

        self.loaded = true;
        self.view
            .widget(cx, ids!(continue_controller))
            .set_visible(cx, false);
        if let Some(pin) = preferred {
            self.view.widget(cx, ids!(empty_scene)).set_visible(cx, false);
            self.view.widget(cx, ids!(viewport)).set_visible(cx, true);
            self.open(cx, &pin)?;
        } else {
            self.scene = None;
            self.view.widget(cx, ids!(empty_scene)).set_visible(cx, true);
            self.view.widget(cx, ids!(viewport)).set_visible(cx, false);
            self.view.label(cx, ids!(scene_label)).set_text(
                cx,
                &dorobot_studio_core::i18n::tr("No saved scenes in this project"),
            );
            for id in [
                ids!(earlier_scene) as &[LiveId],
                ids!(later_scene),
                ids!(activate),
            ] {
                dorobot_studio_core::ui::frame::set_button_enabled(
                    cx,
                    &self.view.widget(cx, id),
                    false,
                );
            }
            self.note(
                cx,
                &dorobot_studio_core::i18n::tr("Save a room in Scene editor first"),
            );
        }
        Ok(())
    }

    fn open(&mut self, cx: &mut Cx, pin: &Revision) -> Result<(), String> {
        let p = project();
        let s = p.scene_revision(pin).map_err(|e| e.to_string())?;
        self.assets = p.pinned_assets(&s).map_err(|e| e.to_string())?;

        let library_index = self.saved.iter().position(|v| v.id == s.id)
            .ok_or("Choose a saved scene")?;
        let mut labels = disambiguated_scene_labels(&self.saved);
        if self.saved[library_index].revision != s.revision {
            labels[library_index] = format!("{} · v{}", s.name, s.revision);
        }
        let library = self.view.drop_down(cx, ids!(library));
        library.set_labels(cx, labels);
        library.set_selected_item(cx, library_index);
        self.view.widget(cx, ids!(continue_controller)).set_visible(cx, false);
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
        self.scene = Some(s);
        self.sync_scene_label(cx);
        self.sync(cx);
        Ok(())
    }

    fn sync_scene_label(&self, cx: &mut Cx) {
        let Some(s) = &self.scene else { return };
        let text = if dorobot_studio_core::i18n::language()
            == dorobot_studio_core::i18n::Language::Chinese
        {
            format!("{} · 版本 {} · {} 个实例", s.name, s.revision, s.instances.len())
        } else {
            let count = s.instances.len();
            let unit = if count == 1 { "instance" } else { "instances" };
            format!("{} · revision {} · {count} {unit}", s.name, s.revision)
        };
        self.view.label(cx, ids!(scene_label)).set_text(cx, &text);
    }

    fn sync(&self, cx: &mut Cx) {
        let Some(s) = &self.scene else { return };
        self.sync_full_text_layout(cx);
        self.sync_activate(cx);

        let cam = Camera::task_view(s, &self.assets, None, None);
        let frame = Viewport::render_bindings(s, &self.assets, cam, None, None);
        VideoPlayerWidgetRefExt::as_video_player(&self.view.widget(cx, ids!(viewport))).set_frame(
            cx,
            WIDTH as usize,
            HEIGHT as usize,
            frame.image.as_raw(),
        );
    }

    fn sync_full_text_layout(&self, cx: &mut Cx) {
        let light = dorobot_studio_core::ui::frame::light_mode();
        for id in [
            ids!(open_task_file) as &[LiveId],
            ids!(new_task),
            ids!(save_task),
            ids!(save_task_as),
            ids!(delete_task),
            ids!(reload_library),
            ids!(earlier_scene),
            ids!(later_scene),
            ids!(expand_text_btn),
        ] {
            dorobot_studio_core::ui::frame::sync_icon_button(cx, &self.view.widget(cx, id), light);
        }
        dorobot_studio_core::ui::frame::sync_nav_button(
            cx,
            &self.view.widget(cx, ids!(expand_text_btn)),
            self.full_text_mode,
            light,
        );
        self.view
            .widget(cx, ids!(preview_wrap))
            .set_visible(cx, !self.full_text_mode);
        let mut insp = self.view.widget(cx, ids!(binding_inspector));
        if self.full_text_mode {
            script_apply_eval!(cx, insp, { width: Fill });
        } else {
            script_apply_eval!(cx, insp, { width: 496 });
        }
    }

    fn sync_activate(&self, cx: &mut Cx) {
        let draft = self.collect_draft_from_form(cx);
        let ready = draft.scene.is_some() && !draft.name.is_empty() && !draft.instruction.is_empty();
        dorobot_studio_core::ui::frame::set_button_enabled(
            cx,
            &self.view.widget(cx, ids!(activate)),
            ready,
        );
        let hint = if draft.scene.is_none() {
            dorobot_studio_core::i18n::tr("Choose a saved scene")
        } else if draft.name.is_empty() {
            dorobot_studio_core::i18n::tr("Name the task before saving")
        } else if draft.instruction.is_empty() {
            dorobot_studio_core::i18n::tr("Enter a task instruction to bind this scene.")
        } else {
            activation_hint(
                &self.current_task,
                &draft,
                dorobot_studio_core::i18n::language() == dorobot_studio_core::i18n::Language::Chinese,
            )
        };
        self.note(cx, &hint);
    }

    fn collect_draft_from_form(&self, cx: &mut Cx) -> SavedTask {
        let name = self.view.text_input(cx, ids!(task_name)).text();
        let instruction = self.view.text_input(cx, ids!(bound_instruction)).text();
        let criteria: Vec<String> = self
            .view
            .text_input(cx, ids!(bound_criteria))
            .text()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();
        SavedTask {
            id: self.current_task.id.clone(),
            revision: self.current_task.revision,
            parent: self.current_task.parent.clone(),
            name: name.trim().to_owned(),
            robot: self.robot.unwrap_or(Robot::Nano).name().to_owned(),
            scene: self.scene.as_ref().and_then(Scene::reference),
            instruction: instruction.trim().to_owned(),
            // Preserve any existing structured hints untouched rather than truncating via single-select pick-and-place dropdowns.
            target_objects: self.current_task.target_objects.clone(),
            target_surfaces: self.current_task.target_surfaces.clone(),
            success_criteria: criteria,
            judge_predicates: self.current_task.judge_predicates.clone(),
            robot_start: self.current_task.robot_start,
            timeout_s: self.current_task.timeout_s,
            record_video: self.current_task.record_video,
            video_fps: self.current_task.video_fps.clamp(1, 60),
        }
    }
}

impl TaskBindingRef {
    pub fn browse(&self, cx: &mut Cx, pin: Option<Revision>, robot: Robot) {
        if let Some(mut w) = self.borrow_mut() {
            if w.robot != Some(robot) {
                w.robot = Some(robot);
                w.loaded = false;
            }
            if let Err(e) = w.refresh(cx, pin) {
                w.note(cx, &e);
            }
        }
    }

    /// Open `3 Task -> Scene & Task` locked to `pin`, automatically selecting the saved task
    /// bound to this scene (or preparing a fresh draft bound to `pin` if none exists yet).
    pub fn open_for_scene(&self, cx: &mut Cx, pin: Revision, robot: Robot) {
        if let Some(mut w) = self.borrow_mut() {
            w.robot = Some(robot);
            if let Err(e) = w.refresh(cx, Some(pin.clone())) {
                w.note(cx, &e);
                return;
            }
            let p = project();
            let zh = dorobot_studio_core::i18n::language()
                == dorobot_studio_core::i18n::Language::Chinese;
            let scene_name = w
                .scene
                .as_ref()
                .map(|s| s.name.clone())
                .unwrap_or_else(|| pin.id.clone());
            let active_id = p.active_task_source_for(robot.name()).ok().flatten();
            // Prefer this revision even when a task on an older version is still active.
            let chosen = w.saved_tasks.iter()
                .filter(|task| scene_task_matches(task, &pin, robot))
                .min_by_key(|task| {
                    (task.scene.as_ref() != Some(&pin), Some(&task.id) != active_id.as_ref())
                })
                .cloned();
            if let Some(chosen) = chosen {
                w.task_file_path = None;
                w.pending_video_sync = Some((chosen.record_video, chosen.video_fps));
                w.load_task_into_form(cx, chosen);
                w.sync_task_library_dropdown(cx);
                w.sync(cx);
            } else {
                let base_name = if zh {
                    format!("{scene_name} 任务")
                } else {
                    format!("{scene_name} task")
                };
                let draft = blank_task(robot, Some(pin), p.unique_task_name(&base_name));
                w.task_file_path = None;
                w.pending_video_sync = Some((draft.record_video, draft.video_fps));
                w.load_task_into_form(cx, draft);
                w.sync_task_library_dropdown(cx);
                w.sync(cx);
                let msg = if zh {
                    format!("场景「{scene_name}」暂无已保存任务，已为你准备好新任务草稿。")
                } else {
                    format!("No saved task for '{scene_name}' yet — prepared a new draft bound to this scene.")
                };
                w.note(cx, &msg);
            }
        }
    }

    /// Open `3 Task -> Scene & Task` locked to `pin` with a fresh blank task draft bound to `pin`.
    pub fn new_task_for_scene(&self, cx: &mut Cx, pin: Revision, robot: Robot) {
        if let Some(mut w) = self.borrow_mut() {
            w.robot = Some(robot);
            if let Err(e) = w.refresh(cx, Some(pin.clone())) {
                w.note(cx, &e);
                return;
            }
            let p = project();
            let zh = dorobot_studio_core::i18n::language()
                == dorobot_studio_core::i18n::Language::Chinese;
            let scene_name = w
                .scene
                .as_ref()
                .map(|s| s.name.clone())
                .unwrap_or_else(|| pin.id.clone());
            let base_name = if zh {
                format!("{scene_name} 任务")
            } else {
                format!("{scene_name} task")
            };
            let draft = blank_task(robot, Some(pin), p.unique_task_name(&base_name));
            w.task_file_path = None;
            w.pending_video_sync = Some((draft.record_video, draft.video_fps));
            w.load_task_into_form(cx, draft);
            w.sync_task_library_dropdown(cx);
            w.sync(cx);
            let msg = if zh {
                format!("已基于场景「{scene_name}」新建空白任务草稿，填写指令后点击「使用此任务」。")
            } else {
                format!("New draft ready for scene '{scene_name}' — enter instructions and click Use this task.")
            };
            w.note(cx, &msg);
        }
    }

    pub fn set_instruction(&self, cx: &mut Cx, text: &str) {
        if let Some(w) = self.borrow_mut() {
            w.view
                .text_input(cx, ids!(bound_instruction))
                .set_text(cx, text);
            w.view.widget(cx, ids!(continue_controller)).set_visible(cx, false);
            w.sync_activate(cx);
        }
    }

    pub fn current_task_name(&self, cx: &mut Cx) -> Option<String> {
        let w = self.borrow()?;
        if !w.loaded {
            return None;
        }
        let typed = w.view.text_input(cx, ids!(task_name)).text();
        let typed = typed.trim();
        if !typed.is_empty() {
            return Some(typed.to_owned());
        }
        let stored = w.current_task.name.trim();
        (!stored.is_empty()).then(|| stored.to_owned())
    }

    pub fn sync_external_tasks(&self, cx: &mut Cx, robot: Robot, select_task_id: Option<&str>) {
        let Some(mut w) = self.borrow_mut() else {
            return;
        };
        if !w.loaded || w.robot != Some(robot) {
            return;
        }
        let p = project();
        let Ok(saved_tasks) = p.saved_tasks() else {
            return;
        };
        w.saved_tasks = saved_tasks;
        if select_task_id.is_none() && w.current_task.id.is_empty() {
            w.sync_task_library_dropdown(cx);
            return;
        }
        let preferred = select_task_id
            .and_then(|id| w.saved_tasks.iter().find(|t| t.id == id).cloned())
            .or_else(|| p.active_saved_task_for(robot.name()))
            .or_else(|| {
                w.saved_tasks
                    .iter()
                    .find(|t| t.id == w.current_task.id)
                    .cloned()
            })
            .or_else(|| w.saved_tasks.first().cloned());
        if let Some(target) = preferred {
            let changed = target.id != w.current_task.id
                || target.revision != w.current_task.revision
                || target.name != w.current_task.name;
            if changed {
                let scene_pin = target.scene.clone();
                w.load_task_into_form(cx, target);
                if let Some(pin) = scene_pin {
                    let scene_changed = w
                        .scene
                        .as_ref()
                        .is_none_or(|s| s.id != pin.id || s.revision != pin.revision);
                    if scene_changed {
                        let _ = w.open(cx, &pin);
                    }
                }
            }
        }
        w.sync_task_library_dropdown(cx);
    }

    pub fn take_video_sync(&self) -> Option<(bool, u32)> {
        self.borrow_mut().and_then(|mut w| w.pending_video_sync.take())
    }

    /// The workbench holds the video-trace setting the next run will use, and the Run inspector
    /// and the Controller tab switch it there directly. When it is switched from outside this
    /// form, adopt it, so the task shows (and saves) the value the run will use. A change made
    /// in this form goes out through `take_video_sync` first and is never overwritten from
    /// here, and a value that was merely there is left alone: the task the form opens on is not
    /// necessarily the one the operator last ran, and selecting another robot brings in that
    /// robot's own saved setup, which nobody chose for the task shown here.
    pub fn reflect_video_trace(&self, cx: &mut Cx, robot: Robot, on: bool, fps: u32) {
        let Some(mut w) = self.borrow_mut() else { return };
        if !w.loaded || w.pending_video_sync.is_some() {
            return;
        }
        let before = w.seen_workbench_video.replace((robot, on, fps));
        let changed_outside = video_trace_switched(before, (robot, on, fps));
        if changed_outside && (w.current_task.record_video, w.current_task.video_fps) != (on, fps) {
            w.current_task.record_video = on;
            w.current_task.video_fps = fps;
            w.sync_video_controls(cx);
        }
    }

    /// Note a workbench video-trace change that belongs to another task (a task file opened from
    /// the Controller tab, which does not become the task in this form), so that
    /// `reflect_video_trace` does not hand that task's setting to the one shown here.
    pub fn acknowledge_video_trace(&self, on: bool, fps: u32) {
        if let Some(mut w) = self.borrow_mut() {
            if let Some((robot, ..)) = w.seen_workbench_video {
                w.seen_workbench_video = Some((robot, on, fps));
            }
        }
    }
}

impl Widget for TaskBinding {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        if !self.view.visible {
            return;
        }
        if let Event::Actions(ev_actions) = event {
            for a in ev_actions {
                match a.downcast_ref::<FileDialogAction>() {
                    Some(FileDialogAction::SaveFileSelected { id, path })
                        if *id == TASK_SAVE_AS =>
                    {
                        if let Err(e) = self.save_task_to_file(cx, path) {
                            self.note(cx, &e);
                        }
                    }
                    Some(FileDialogAction::FileSelected { id, paths })
                        if *id == TASK_OPEN_FILE =>
                    {
                        if let Some(path) = paths.first() {
                            if let Err(e) = self.open_task_from_file(cx, path) {
                                self.note(cx, &e);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Event::KeyDown(k) = event {
            if k.key_code == KeyCode::KeyS && (k.modifiers.logo || k.modifiers.control) {
                let focus = cx.key_focus().rect(cx);
                if focus.size.x > 0. && self.view.area().clipped_rect(cx).contains(focus.center()) {
                    // Plain Cmd/Ctrl+S stores a task that already has a revision too; Shift is
                    // Save As. A held key must not write a revision per repeat.
                    if !k.is_repeat {
                        if let Err(e) = self.save_task_or_dialog(cx, k.modifiers.shift) {
                            self.note(cx, &e);
                        }
                    }
                    return;
                }
            }
        }
        let actions = cx.capture_actions(|cx| self.view.handle_event(cx, event, scope));
        if [ids!(task_name) as &[LiveId], ids!(bound_instruction), ids!(bound_criteria)]
            .iter()
            .any(|id| self.view.text_input(cx, id).changed(&actions).is_some())
            || self.view.button(cx, ids!(task_record_video)).clicked(&actions)
            || self.view.button(cx, ids!(task_video_fps)).clicked(&actions)
        {
            self.view.widget(cx, ids!(continue_controller)).set_visible(cx, false);
            self.sync_activate(cx);
        }
        let result = (|| -> Result<(), String> {
            let click = |id: &[LiveId]| self.view.button(cx, id).clicked(&actions);
            if click(ids!(reload_library)) {
                return self.refresh(cx, None);
            }
            if click(ids!(open_task_file)) {
                self.open_task_file_dialog(cx);
                return Ok(());
            }
            if click(ids!(task_record_video)) {
                self.current_task.record_video = !self.current_task.record_video;
                self.sync_video_controls(cx);
                self.pending_video_sync =
                    Some((self.current_task.record_video, self.current_task.video_fps));
                return Ok(());
            }
            if click(ids!(task_video_fps)) {
                self.current_task.video_fps = match self.current_task.video_fps {
                    5 => 10,
                    10 => 20,
                    20 => 30,
                    _ => 5,
                };
                self.sync_video_controls(cx);
                self.pending_video_sync =
                    Some((self.current_task.record_video, self.current_task.video_fps));
                return Ok(());
            }
            if click(ids!(new_task)) {
                let p = project();
                let draft = blank_task(
                    self.robot.unwrap_or(Robot::Nano),
                    self.scene.as_ref().and_then(Scene::reference),
                    p.unique_task_name(&dorobot_studio_core::i18n::tr("New task")),
                );
                self.task_file_path = None;
                self.pending_video_sync = Some((draft.record_video, draft.video_fps));
                self.load_task_into_form(cx, draft);
                self.sync_task_library_dropdown(cx);
                self.sync(cx);
                self.note(
                    cx,
                    &dorobot_studio_core::i18n::tr("New task draft ready — edit and click Save task."),
                );
                return Ok(());
            }
            if click(ids!(save_task)) || click(ids!(save_task_as)) {
                let save_as = click(ids!(save_task_as));
                return self.save_task_or_dialog(cx, save_as);
            }
            if click(ids!(delete_task)) {
                if !self.current_task.id.is_empty() {
                    let p = project();
                    let removed_name = self.current_task.name.clone();
                    let removed_id = self.current_task.id.clone();
                    p.delete_task_doc(&removed_id).map_err(|e| e.to_string())?;
                    // The binding goes only when it was made from this very task. A copy with
                    // the same instruction is another task and leaves the binding alone.
                    let robot_name = self.robot.unwrap_or(Robot::Nano).name();
                    if p.active_task_source_for(robot_name).ok().flatten().as_deref()
                        == Some(removed_id.as_str())
                    {
                        let _ = p.clear_active_task_for(robot_name);
                    }
                    self.saved_tasks = p.saved_tasks().map_err(|e| e.to_string())?;
                    if let Some(next) = self.saved_tasks.first().cloned() {
                        let scene_pin = next.scene.clone();
                        self.load_task_into_form(cx, next);
                        if let Some(pin) = scene_pin {
                            let _ = self.open(cx, &pin);
                        }
                    } else {
                        let draft = blank_task(
                            self.robot.unwrap_or(Robot::Nano),
                            self.scene.as_ref().and_then(Scene::reference),
                            p.unique_task_name(&dorobot_studio_core::i18n::tr("New task")),
                        );
                        self.load_task_into_form(cx, draft);
                    }
                    self.pending_video_sync =
                        Some((self.current_task.record_video, self.current_task.video_fps));
                    self.sync_task_library_dropdown(cx);
                    let msg = if dorobot_studio_core::i18n::language()
                        == dorobot_studio_core::i18n::Language::Chinese
                    {
                        format!("已删除任务「{removed_name}」")
                    } else {
                        format!("Deleted task '{removed_name}'")
                    };
                    self.note(cx, &msg);
                }
                return Ok(());
            }
            if let Some(i) = self.view.drop_down(cx, ids!(task_library)).selected(&actions) {
                if let Some(chosen) = self.saved_tasks.get(i).cloned() {
                    let scene_pin = chosen.scene.clone();
                    self.task_file_path = None;
                    self.pending_video_sync = Some((chosen.record_video, chosen.video_fps));
                    self.load_task_into_form(cx, chosen);
                    self.sync_task_library_dropdown(cx);
                    if let Some(pin) = scene_pin {
                        let _ = self.open(cx, &pin);
                    } else {
                        self.sync(cx);
                    }
                }
                return Ok(());
            }
            if click(ids!(expand_text_btn)) {
                self.full_text_mode = !self.full_text_mode;
                self.sync_full_text_layout(cx);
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
            } else if click(ids!(activate)) {
                let p = project();
                let pin = self
                    .scene
                    .as_ref()
                    .and_then(Scene::reference)
                    .ok_or("Choose a saved scene")?;
                let draft = self.collect_draft_from_form(cx);
                if draft.name.is_empty() {
                    return Err("Name the task before saving".into());
                }
                if draft.instruction.is_empty() {
                    return Err("Enter a task instruction".into());
                }
                // Persist task revision in Task Library alongside binding it (never silently ignore uniqueness/validation errors!).
                let saved_doc = p.save_task_doc(&draft, false).map_err(|e| {
                    let raw = e.to_string();
                    if raw.contains("already exists")
                        && dorobot_studio_core::i18n::language()
                            == dorobot_studio_core::i18n::Language::Chinese
                    {
                        format!(
                            "已存在同名任务「{}」，禁止重名。请修改名称后再保存或使用。",
                            draft.name.trim()
                        )
                    } else {
                        raw
                    }
                })?;
                self.saved_tasks = p.saved_tasks().unwrap_or_default();
                let record_video = saved_doc.record_video;
                let video_fps = saved_doc.video_fps;
                let task_id = saved_doc.id.clone();
                self.pending_video_sync = Some((record_video, video_fps));
                self.load_task_into_form(cx, saved_doc);
                self.sync_task_library_dropdown(cx);
                let robot_name = self.robot.unwrap_or(Robot::Nano).name();
                let mut bound = p
                    .bind_general_task(
                        &pin,
                        robot_name,
                        &draft.instruction,
                        draft.target_objects.clone(),
                        draft.target_surfaces.clone(),
                        draft.success_criteria.clone(),
                    )
                    .map_err(|e| e.to_string())?;
                bound.judge_predicates = draft.judge_predicates.clone();
                bound.robot_start = draft.robot_start;
                bound.timeout_s = draft.timeout_s;
                bound.record_video = record_video;
                bound.video_fps = video_fps;
                let sha = p
                    .activate_task_from(&bound, &task_id)
                    .map_err(|e| e.to_string())?;
                self.view
                    .widget(cx, ids!(continue_controller))
                    .set_visible(cx, true);
                let msg = if dorobot_studio_core::i18n::language()
                    == dorobot_studio_core::i18n::Language::Chinese
                {
                    format!("任务 {} 已保存并绑定 · 点击「前往任务策略」准备控制器", &sha[..10])
                } else {
                    format!(
                        "Task {} saved & bound · continue to Controller to prepare it",
                        &sha[..10]
                    )
                };
                self.note(cx, &msg);
            }
            Ok(())
        })();
        if let Err(e) = result {
            self.note(cx, &e);
        }
        cx.extend_actions(actions);
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        let lang_rev = dorobot_studio_core::i18n::language_revision();
        if self.applied_lang_rev != lang_rev {
            self.applied_lang_rev = lang_rev;
            if self.loaded {
                self.sync_task_library_dropdown(cx);
                self.sync_video_controls(cx);
                self.sync_scene_label(cx);
                self.sync(cx);
            }
        }
        self.view.draw_walk(cx, scope, walk)
    }
}

#[cfg(test)]
mod tests {
    use super::{blank_task, task_library_options, video_trace_switched, Revision, Robot, SavedTask};

    #[test]
    fn a_new_task_has_its_own_library_row_and_no_example_goal() {
        let saved = SavedTask { id: "task-1".into(), revision: 2, ..Default::default() };
        let pin = Revision { id: "scene-a".into(), revision: 7 };
        let draft = blank_task(Robot::G1, Some(pin.clone()), "Reach".into());
        assert!(draft.instruction.is_empty() && draft.success_criteria.is_empty());
        assert!(draft.id.is_empty() && draft.revision == 0);
        assert_eq!(draft.scene, Some(pin));
        assert_eq!(draft.robot, "G1");
        let tasks = [saved.clone()];
        let (labels, index) = task_library_options(&tasks, &draft);
        assert_eq!(index, 1);
        assert_eq!(labels[index], dorobot_studio_core::i18n::tr("New draft"));
        assert_eq!(task_library_options(&[], &draft).0, vec![labels[index].clone()]);
        let (labels, index) = task_library_options(&tasks, &saved);
        assert_eq!((labels.len(), index), (1, 0));
    }

    #[test]
    fn activation_previews_the_edited_instruction_and_any_rebinding() {
        let saved = SavedTask {
            id: "task-1".into(),
            name: "Reach".into(),
            scene: Some(Revision { id: "scene-a".into(), revision: 3 }),
            ..Default::default()
        };
        let mut draft = saved.clone();
        draft.instruction = "Pick\nup".into();
        assert_eq!(super::activation_hint(&saved, &draft, false), "Save and bind “Reach” · Pick up");
        draft.scene.as_mut().unwrap().revision = 4;
        for zh in [true, false] {
            let hint = super::activation_hint(&saved, &draft, zh);
            assert!(hint.contains("v3 → v4") && hint.contains("Pick up"));
        }
        draft.scene.as_mut().unwrap().id = "scene-b".into();
        assert!(super::activation_hint(&saved, &draft, true).contains("更换绑定场景"));
    }

    #[test]
    fn only_a_switch_flipped_for_the_same_robot_reaches_the_task_form() {
        let nano_off = (Robot::Nano, false, 10);
        // The Run inspector or the Controller tab flipped the switch, or changed the rate.
        assert!(video_trace_switched(Some(nano_off), (Robot::Nano, true, 10)));
        assert!(video_trace_switched(Some(nano_off), (Robot::Nano, false, 20)));
        // Nothing changed, or the form is looking for the first time.
        assert!(!video_trace_switched(Some(nano_off), nano_off));
        assert!(!video_trace_switched(None, nano_off));
        // Another robot's saved setup is not a choice made for the task in the form, in
        // either direction.
        assert!(!video_trace_switched(Some(nano_off), (Robot::G1, true, 20)));
        assert!(!video_trace_switched(Some((Robot::G1, true, 20)), nano_off));
    }
}
