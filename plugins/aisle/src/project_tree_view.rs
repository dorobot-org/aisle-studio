//! Foldable `Scene ▸ Task ▸ Run` project tree sidebar widget backed by Makepad `PortalList`.

use std::collections::HashSet;
use std::path::Path;

use dorobot_studio_core::{
    api::project_tree::{ProjectTree, RunOutcome, TreeRow},
    i18n,
    ui::frame,
};
use dorobot_studio_plugin::*;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ProjectTreeAction {
    #[default]
    None,
    SelectRun(usize),
    SelectLive,
    ToggledCollapse(bool),
}

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*
    mod.widgets.ProjectTreeViewBase = #(ProjectTreeView::register_widget(vm))

    let TreeSceneBtn = mod.widgets.nx.NxBtn {
        width: Fill height: 28 min_height: 28
        align: Align{x: 0.0 y: 0.5}
        padding: Inset{left: 6 right: 6 top: 0 bottom: 0}
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_BOLD{font_size: 12.0}
            max_lines: 1 text_overflow: Ellipsis
            get_color: fn() {
                let idle = mix(#xEEF1F6, #x1B222C, self.light)
                let hov = mix(#xFFFFFF, #x0055B8, self.light)
                return mix(idle, hov, self.hover * 0.7)
            }
        }
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 1.0, self.rect_size.x - 1.0, self.rect_size.y - 2.0, 5.0)
                let base = mix(#x22252C, #xEEF2F7, self.light)
                let hov = mix(#x2B303A, #xE2EAF5, self.light)
                sdf.fill(mix(base, hov, self.hover))
                return sdf.result
            }
        }
    }

    let TreeChevronBtn = mod.widgets.nx.NxBtn {
        width: 20 height: 24 min_height: 24
        align: Align{x: 0.5 y: 0.5}
        padding: 0
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 11.0}
            get_color: fn() {
                return mix(#x9CA3B2, #x5A6475, self.light)
            }
        }
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 4.0)
                let hov = mix(#x2D313A, #xE5ECF6, self.light)
                let clear = vec4(hov.xyz, 0.0)
                sdf.fill(mix(clear, hov, self.hover))
                return sdf.result
            }
        }
    }

    let TreeTaskBtn = mod.widgets.nx.NxBtn {
        width: Fill height: 26 min_height: 26
        align: Align{x: 0.0 y: 0.5}
        padding: Inset{left: 5 right: 6 top: 0 bottom: 0}
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 11.5}
            max_lines: 1 text_overflow: Ellipsis
            get_color: fn() {
                let idle = mix(#xD5DBE5, #x2A323F, self.light)
                let active = mix(#x64B5FF, #x0066CC, self.light)
                return mix(idle, active, self.on)
            }
        }
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 1.0, self.rect_size.x - 1.0, self.rect_size.y - 2.0, 4.0)
                let hov = mix(#x2A2E37, #xEAF0F8, self.light)
                let sel = mix(#x19334D, #xDCEBFF, self.light)
                let clear = vec4(hov.xyz, 0.0)
                let face = mix(mix(clear, hov, self.hover), sel, self.on)
                sdf.fill(face)
                return sdf.result
            }
        }
    }

    let TreeRunBtn = mod.widgets.nx.NxBtn {
        width: Fill height: 26 min_height: 26
        align: Align{x: 0.0 y: 0.5}
        padding: Inset{left: 7 right: 6 top: 0 bottom: 0}
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            tone: instance(0.0)
            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 11.2}
            max_lines: 1 text_overflow: Ellipsis
            get_color: fn() {
                let neutral = mix(#xB8C0CE, #x4B5563, self.light)
                let ok_c = mix(#x4ADE80, #x15803D, self.light)
                let fail_c = mix(#xF87171, #xC81E1E, self.light)
                let is_ok = step(0.5, self.tone) * step(self.tone, 1.5)
                let is_fail = step(2.5, self.tone)
                let base = mix(mix(neutral, ok_c, is_ok), fail_c, is_fail)
                let active = mix(#xFFFFFF, #x0052B4, self.light)
                return mix(base, active, self.on)
            }
        }
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 1.0, self.rect_size.x - 1.0, self.rect_size.y - 2.0, 4.0)
                let idle = mix(#x1D2026, #xF6F8FB, self.light)
                let hov = mix(#x282D37, #xE7EFFA, self.light)
                let sel = mix(#x16395E, #xD6E8FF, self.light)
                let edge_idle = vec4(0.0, 0.0, 0.0, 0.0)
                let edge_sel = mix(#x0A84FF, #x007AFF, self.light)
                let face = mix(mix(idle, hov, self.hover), sel, self.on)
                sdf.fill_keep(face)
                sdf.stroke(mix(edge_idle, edge_sel, self.on), 1.0)
                return sdf.result
            }
        }
    }

    let TreeLiveBtn = mod.widgets.nx.NxBtn {
        width: Fill height: 28 min_height: 28
        align: Align{x: 0.5 y: 0.5}
        padding: Inset{left: 10 right: 10 top: 0 bottom: 0}
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            on_air: instance(0.0)
            pulse: instance(0.0)
            text_style: mod.widgets.ux.FONT_BOLD{font_size: 11.5}
            max_lines: 1 text_overflow: Ellipsis
            get_color: fn() {
                let idle = mix(#xD5DBE5, #x2A323F, self.light)
                let sel = mix(#x64B5FF, #x0066CC, self.light)
                let normal = mix(idle, sel, self.on)
                let air_txt = mix(#xFFF5F5, #xFFFFFF, self.pulse)
                return mix(normal, air_txt, self.on_air)
            }
        }
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            on_air: instance(0.0)
            pulse: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                let idle = mix(#x2B2E35, #xFFFFFF, self.light)
                let hov = mix(#x343842, #xF0F4FA, self.light)
                let sel = mix(#x19334D, #xDCEBFF, self.light)
                let normal_fill = mix(mix(idle, hov, self.hover), sel, self.on)
                let normal_edge = mix(mix(#x3E424B, #xD1D1D6, self.light), mix(#x0A84FF, #x007AFF, self.light), self.on)

                // Broadcast studio ON AIR pulsing tally-red pill
                let p = 0.28 + 0.72 * self.pulse
                let air_dark = mix(#x6E141B, #xDC2626, p)
                let air_light = mix(#xB91C1C, #xEF4444, p)
                let air_fill = mix(air_dark, air_light, self.light)
                let air_edge = mix(#xF87171, #xFF6B6B, self.pulse)

                sdf.fill_keep(mix(normal_fill, air_fill, self.on_air))
                sdf.stroke(mix(normal_edge, air_edge, self.on_air), mix(1.0, 1.35, self.on_air))

                // Glowing pulsing ON AIR tally LED dot on left edge when live
                if self.on_air > 0.5 {
                    let cy = self.rect_size.y * 0.5
                    let cx = 13.0
                    sdf.circle(cx, cy, 6.4)
                    sdf.fill(vec4(1.0, 0.30, 0.30, 0.14 + 0.38 * self.pulse))
                    sdf.circle(cx, cy, 3.5)
                    sdf.fill(mix(vec4(1.0, 0.50, 0.50, 1.0), vec4(1.0, 1.0, 1.0, 1.0), self.pulse * 0.8))
                }
                return sdf.result
            }
        }
    }

    let TreeMeta = Label {
        width: Fit height: Fit max_lines: 1
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 10.2}
            get_color: fn() {
                return mix(#x858D9D, #x6B7280, self.light)
            }
        }
    }

    mod.widgets.ProjectTreeView = set_type_default() do mod.widgets.ProjectTreeViewBase {
        width: Fit height: Fill flow: Right spacing: 0

        tree_collapsed := mod.widgets.ux.Card {
            visible: false
            width: 38 height: Fill
            padding: Inset{left: 5 right: 5 top: 8 bottom: 8}
            flow: Down align: Align{x: 0.5} spacing: 8
            draw_bg +: {light: mod.widgets.ux.LIGHT border_radius: 6.0}
            tree_expand_btn := mod.widgets.ux.ToolButton {
                width: 28 height: 28 min_height: 28 padding: 0 text: "›"
            }
            tree_collapsed_count := TreeMeta { text: "0" }
        }

        tree_expanded := mod.widgets.ux.Card {
            visible: true
            width: 276 height: Fill
            padding: Inset{left: 10 right: 10 top: 10 bottom: 10}
            flow: Down spacing: 6
            draw_bg +: {light: mod.widgets.ux.LIGHT border_radius: 6.0}

            View {
                width: Fill height: Fit flow: Right align: Align{y: 0.5} spacing: 6
                tree_heading := Label {
                    width: Fit height: Fit max_lines: 1
                    draw_text +: {
                        light: mod.widgets.ux.LIGHT
                        text_style: mod.widgets.ux.FONT_BOLD{font_size: 12.5}
                        get_color: fn() { return mix(#xF3F4F6, #x111827, self.light) }
                    }
                    text: "Project tree"
                }
                tree_summary := TreeMeta { width: Fill align: Align{x: 1.0 y: 0.5} text: "" }
                tree_collapse_btn := mod.widgets.ux.ToolButton {
                    width: 26 height: 24 min_height: 24 padding: 0 text: "‹"
                }
            }

            View {
                width: Fill height: Fit flow: Right align: Align{y: 0.5} spacing: 5
                tree_live_btn := TreeLiveBtn {
                    text: "▶ Live Run"
                }
                tree_filter_pass := mod.widgets.ux.ToolButton {
                    width: Fit height: 28 min_height: 28 text: "Passed"
                }
            }

            View {
                width: Fill height: Fill flow: Overlay
                tree_empty := Label {
                    visible: false
                    width: Fill height: Fit max_lines: 3
                    margin: Inset{top: 16 left: 4 right: 4}
                    draw_text +: {
                        light: mod.widgets.ux.LIGHT
                        text_style: mod.widgets.ux.FONT_REGULAR{font_size: 11.5}
                        get_color: fn() { return mix(#x858D9D, #x6B7280, self.light) }
                    }
                    text: "No simulation runs yet."
                }
                tree_list := PortalList {
                    width: Fill height: Fill
                    SceneRow := View {
                        width: Fill height: 30 flow: Right spacing: 4 align: Align{y: 0.5}
                        padding: Inset{top: 1 bottom: 1}
                        row_btn := TreeSceneBtn {}
                        badge := TreeMeta {}
                    }
                    TaskRow := View {
                        width: Fill height: 28 flow: Right spacing: 2 align: Align{y: 0.5}
                        padding: Inset{left: 8 top: 1 bottom: 1}
                        toggle_btn := TreeChevronBtn { text: "▾" }
                        row_btn := TreeTaskBtn {}
                        badge := TreeMeta {}
                    }
                    RunRow := View {
                        width: Fill height: 28 flow: Right spacing: 4 align: Align{y: 0.5}
                        padding: Inset{left: 24 top: 1 bottom: 1}
                        row_btn := TreeRunBtn {}
                    }
                }
            }
        }
    }
}

#[derive(Script, ScriptHook, Widget)]
pub struct ProjectTreeView {
    #[deref]
    view: View,
    #[rust]
    collapsed: bool,
    #[rust]
    only_passed: bool,
    #[rust]
    initialized_fold: bool,
    #[rust]
    collapsed_scenes: HashSet<String>,
    #[rust]
    collapsed_tasks: HashSet<String>,
    #[rust]
    rows: Vec<TreeRow>,
    #[rust]
    in_live_mode: bool,
    #[rust]
    on_air: bool,
    #[rust]
    pulse_timer: Timer,
    #[rust]
    total_runs: usize,
    #[rust]
    passed_runs: usize,
}

fn on_air_pulse_value() -> f64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    // Smooth broadcast studio tally pulse (~0.9 Hz)
    0.5 + 0.5 * (secs * std::f64::consts::TAU * 0.9).sin()
}

impl ProjectTreeView {
    fn sync_on_air_visual(&mut self, cx: &mut Cx, light: f64) {
        let on_air_f = if self.on_air { 1.0 } else { 0.0 };
        let pulse = if self.on_air { on_air_pulse_value() } else { 0.0 };
        let on_f = if self.in_live_mode { 1.0 } else { 0.0 };
        let mut live_btn = self.view.widget(cx, ids!(tree_live_btn));
        script_apply_eval!(cx, live_btn, {
            draw_bg +: { light: #(light) on: #(on_f) on_air: #(on_air_f) pulse: #(pulse) }
            draw_text +: { light: #(light) on: #(on_f) on_air: #(on_air_f) pulse: #(pulse) }
        });
    }

    fn rebuild_rows(
        &mut self,
        tree: &ProjectTree,
        selected_run_dir: Option<&Path>,
        in_live_mode: bool,
        active_live_task_key: Option<&str>,
        zh: bool,
    ) {
        if !self.initialized_fold && !tree.scenes.is_empty() {
            self.initialized_fold = true;
            for sc in &tree.scenes {
                if sc.total_runs == 0 {
                    self.collapsed_scenes.insert(sc.scene_id.clone());
                }
                for tk in &sc.tasks {
                    if tk.runs.is_empty() {
                        self.collapsed_tasks.insert(tk.key.clone());
                    }
                }
            }
        }
        self.in_live_mode = in_live_mode;
        self.total_runs = tree.total_runs;
        self.passed_runs = tree.passed_runs;
        self.rows = tree.visible_rows(
            &self.collapsed_scenes,
            &self.collapsed_tasks,
            self.only_passed,
            selected_run_dir,
            in_live_mode,
            active_live_task_key,
            zh,
        );
    }

    fn sync_chrome(&mut self, cx: &mut Cx, light: f64, zh: bool, on_air: bool) {
        self.on_air = on_air;
        if on_air {
            if self.pulse_timer.is_empty() {
                self.pulse_timer = cx.start_interval(0.08);
            }
        } else if !self.pulse_timer.is_empty() {
            cx.stop_timer(self.pulse_timer);
            self.pulse_timer = Timer::empty();
        }
        self.view
            .widget(cx, ids!(tree_collapsed))
            .set_visible(cx, self.collapsed);
        self.view
            .widget(cx, ids!(tree_expanded))
            .set_visible(cx, !self.collapsed);

        for id in [ids!(tree_collapsed) as &[LiveId], ids!(tree_expanded)] {
            let mut w = self.view.widget(cx, id);
            script_apply_eval!(cx, w, { draw_bg +: { light: #(light) } });
        }
        for id in [
            ids!(tree_heading) as &[LiveId],
            ids!(tree_summary),
            ids!(tree_collapsed_count),
            ids!(tree_empty),
        ] {
            let mut w = self.view.widget(cx, id);
            script_apply_eval!(cx, w, { draw_text +: { light: #(light) } });
        }
        for id in [
            ids!(tree_expand_btn) as &[LiveId],
            ids!(tree_collapse_btn),
            ids!(tree_live_btn),
            ids!(tree_filter_pass),
        ] {
            let mut w = self.view.widget(cx, id);
            script_apply_eval!(cx, w, {
                draw_bg +: { light: #(light) }
                draw_text +: { light: #(light) }
            });
        }

        self.view
            .label(cx, ids!(tree_heading))
            .set_text(cx, if zh { "场景 · 任务树" } else { "Scene · Task Tree" });
        let summary = if zh {
            format!("{} 次 · {} 通过", self.total_runs, self.passed_runs)
        } else {
            format!("{} runs · {} pass", self.total_runs, self.passed_runs)
        };
        self.view.label(cx, ids!(tree_summary)).set_text(cx, &summary);
        self.view
            .label(cx, ids!(tree_collapsed_count))
            .set_text(cx, &self.total_runs.to_string());
        self.view
            .button(cx, ids!(tree_live_btn))
            .set_text(
                cx,
                if on_air {
                    if zh { "   ON AIR · 实时运行中" } else { "   ON AIR · Live" }
                } else if zh {
                    "▶ 实时运行台"
                } else {
                    "▶ Live Run"
                },
            );
        self.view.button(cx, ids!(tree_filter_pass)).set_text(
            cx,
            if self.only_passed {
                if zh { "✓ 仅通过" } else { "✓ Passed" }
            } else if zh {
                "仅通过"
            } else {
                "Passed"
            },
        );
        self.sync_on_air_visual(cx, light);
        frame::sync_nav_button(
            cx,
            &self.view.widget(cx, ids!(tree_filter_pass)),
            self.only_passed,
            light,
        );

        let empty = self.rows.is_empty();
        self.view.widget(cx, ids!(tree_empty)).set_visible(cx, empty);
        self.view.widget(cx, ids!(tree_list)).set_visible(cx, !empty);
        if empty {
            self.view.label(cx, ids!(tree_empty)).set_text(
                cx,
                if self.only_passed {
                    if zh {
                        "暂无已通过的仿真记录，可取消「仅通过」筛选查看全部。"
                    } else {
                        "No passed runs yet. Clear Passed filter to view all."
                    }
                } else if zh {
                    "还没有仿真记录。点击「▶ 实时运行台」开始第一次仿真。"
                } else {
                    "No simulation runs yet. Click Live Run to start one."
                },
            );
        }
    }
}

impl Widget for ProjectTreeView {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        if !self.view.visible {
            return;
        }
        if self.on_air && self.pulse_timer.is_event(event).is_some() {
            let light = frame::light_mode();
            self.sync_on_air_visual(cx, light);
            self.view.widget(cx, ids!(tree_live_btn)).redraw(cx);
            return;
        }
        let uid = self.widget_uid();
        let actions = cx.capture_actions(|cx| self.view.handle_event(cx, event, scope));
        if self.view.button(cx, ids!(tree_collapse_btn)).clicked(&actions) {
            self.collapsed = true;
            cx.widget_action(uid, ProjectTreeAction::ToggledCollapse(true));
            self.view.redraw(cx);
        } else if self.view.button(cx, ids!(tree_expand_btn)).clicked(&actions) {
            self.collapsed = false;
            cx.widget_action(uid, ProjectTreeAction::ToggledCollapse(false));
            self.view.redraw(cx);
        } else if self.view.button(cx, ids!(tree_live_btn)).clicked(&actions) {
            cx.widget_action(uid, ProjectTreeAction::SelectLive);
        } else if self.view.button(cx, ids!(tree_filter_pass)).clicked(&actions) {
            self.only_passed = !self.only_passed;
            cx.widget_action(uid, ProjectTreeAction::ToggledCollapse(self.collapsed));
            self.view.redraw(cx);
        } else if !self.collapsed {
            let list = self.view.portal_list(cx, ids!(tree_list));
            for (item_id, item) in list.items_with_actions(&actions) {
                let Some(row) = self.rows.get(item_id).cloned() else {
                    continue;
                };
                match row {
                    TreeRow::Scene { scene_id, .. } => {
                        if item.button(cx, ids!(row_btn)).clicked(&actions) {
                            if !self.collapsed_scenes.insert(scene_id.clone()) {
                                self.collapsed_scenes.remove(&scene_id);
                            }
                            cx.widget_action(uid, ProjectTreeAction::ToggledCollapse(self.collapsed));
                            self.view.redraw(cx);
                            break;
                        }
                    }
                    TreeRow::Task {
                        task_key,
                        newest_history_idx,
                        ..
                    } => {
                        if item.button(cx, ids!(toggle_btn)).clicked(&actions) {
                            if !self.collapsed_tasks.insert(task_key.clone()) {
                                self.collapsed_tasks.remove(&task_key);
                            }
                            cx.widget_action(uid, ProjectTreeAction::ToggledCollapse(self.collapsed));
                            self.view.redraw(cx);
                            break;
                        }
                        if item.button(cx, ids!(row_btn)).clicked(&actions) {
                            self.collapsed_tasks.remove(&task_key);
                            if let Some(idx) = newest_history_idx {
                                cx.widget_action(uid, ProjectTreeAction::SelectRun(idx));
                            } else {
                                cx.widget_action(uid, ProjectTreeAction::SelectLive);
                            }
                            self.view.redraw(cx);
                            break;
                        }
                    }
                    TreeRow::Run { history_idx, .. } => {
                        if item.button(cx, ids!(row_btn)).clicked(&actions) {
                            cx.widget_action(uid, ProjectTreeAction::SelectRun(history_idx));
                            break;
                        }
                    }
                }
            }
        }
        cx.extend_actions(actions);
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        let light = frame::light_mode();
        while let Some(item) = self.view.draw_walk(cx, scope, walk).step() {
            if let Some(mut list) = item.as_portal_list().borrow_mut() {
                list.set_item_range(cx, 0, self.rows.len());
                while let Some(item_id) = list.next_visible_item(cx) {
                    let Some(row) = self.rows.get(item_id) else {
                        continue;
                    };
                    match row {
                        TreeRow::Scene {
                            title,
                            badge,
                            expanded,
                            ..
                        } => {
                            let view = list.item(cx, item_id, id!(SceneRow));
                            let chevron = if *expanded { "▾" } else { "▸" };
                            let mut btn = view.widget(cx, ids!(row_btn));
                            btn.set_text(cx, &format!("{chevron} {title}"));
                            script_apply_eval!(cx, btn, {
                                draw_bg +: {light: #(light)}
                                draw_text +: {light: #(light)}
                            });
                            let mut b = view.widget(cx, ids!(badge));
                            b.set_text(cx, badge);
                            script_apply_eval!(cx, b, {draw_text +: {light: #(light)}});
                            view.draw_all(cx, scope);
                        }
                        TreeRow::Task {
                            title,
                            badge,
                            expanded,
                            active_live,
                            ..
                        } => {
                            let view = list.item(cx, item_id, id!(TaskRow));
                            let chevron = if *expanded { "▾" } else { "▸" };
                            let mut tog = view.widget(cx, ids!(toggle_btn));
                            tog.set_text(cx, chevron);
                            script_apply_eval!(cx, tog, {
                                draw_bg +: {light: #(light)}
                                draw_text +: {light: #(light)}
                            });
                            let on = if *active_live { 1.0 } else { 0.0 };
                            let mut btn = view.widget(cx, ids!(row_btn));
                            btn.set_text(cx, title);
                            script_apply_eval!(cx, btn, {
                                draw_bg +: {on: #(on) light: #(light)}
                                draw_text +: {on: #(on) light: #(light)}
                            });
                            let mut b = view.widget(cx, ids!(badge));
                            b.set_text(cx, badge);
                            script_apply_eval!(cx, b, {draw_text +: {light: #(light)}});
                            view.draw_all(cx, scope);
                        }
                        TreeRow::Run {
                            label,
                            outcome,
                            selected,
                            ..
                        } => {
                            let view = list.item(cx, item_id, id!(RunRow));
                            let on = if *selected { 1.0 } else { 0.0 };
                            let tone = match outcome {
                                RunOutcome::Passed => 1.0,
                                RunOutcome::Failed | RunOutcome::Error => 3.0,
                                RunOutcome::Stopped | RunOutcome::Unscored => 0.0,
                            };
                            let mut btn = view.widget(cx, ids!(row_btn));
                            btn.set_text(cx, label);
                            script_apply_eval!(cx, btn, {
                                draw_bg +: {on: #(on) light: #(light)}
                                draw_text +: {on: #(on) tone: #(tone) light: #(light)}
                            });
                            view.draw_all(cx, scope);
                        }
                    }
                }
            }
        }
        DrawStep::done()
    }
}

impl ProjectTreeViewRef {
    pub fn sync(
        &self,
        cx: &mut Cx,
        tree: &ProjectTree,
        selected_run_dir: Option<&Path>,
        in_live_mode: bool,
        on_air: bool,
        active_live_task_key: Option<&str>,
        light: f64,
    ) {
        if let Some(mut inner) = self.borrow_mut() {
            let zh = i18n::language() == i18n::Language::Chinese;
            inner.rebuild_rows(tree, selected_run_dir, in_live_mode, active_live_task_key, zh);
            inner.sync_chrome(cx, light, zh, on_air);
        }
    }

    pub fn action(&self, actions: &Actions) -> ProjectTreeAction {
        if let Some(item) = actions.find_widget_action(self.widget_uid()) {
            item.cast()
        } else {
            ProjectTreeAction::None
        }
    }

    pub fn is_collapsed(&self) -> bool {
        self.borrow().is_some_and(|i| i.collapsed)
    }

    pub fn toggle_collapsed(&self, cx: &mut Cx) -> bool {
        if let Some(mut inner) = self.borrow_mut() {
            inner.collapsed = !inner.collapsed;
            inner.view.redraw(cx);
            inner.collapsed
        } else {
            false
        }
    }

    pub fn expand_scene_and_task(&self, scene_id: &str, task_key: &str) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.collapsed_scenes.remove(scene_id);
            inner.collapsed_tasks.remove(task_key);
        }
    }
}
