//! Unified IDE-style foldable Scene + Task + Runs Browser shared across all `4 Run` modes
//! (`Live Simulation`, `RSI Experiments`, and `Batch Experiments`).
//!
//! Tree structure per Scenario+Task node (`▸` / `▾`):
//!   ▾ TidyBot Scene 7 · Wardrobe Sort        [● LIVE] / [L2 4/5]
//!       ● Live Stage                         (Live 3D / run skill)
//!       ★ Frozen Skill · L2 (4/5)            (when a verified/draft skill exists)
//!       ✓ #14 · Dora L2 · 12-22 15:40        (click to replay directly in Live Sim)
//!       ✕ #13 · Dora L2 · 12-22 14:12
//!
//! Keeps one persistent selected `DoraScenarioSummary`, search/filter state,
//! native JSON `Open / Load…`, `+ New / Edit` shortcut, and pinned global physics
//! arena pool status footer (without duplicating the primary `ON AIR` header badge).

use dorobot_studio_core::{
    api::{
        dora_factory::{self, DoraScenarioSummary, ScenarioSource},
        project_tree::{ProjectTree, RunOutcome},
        skill_registry::friendly_scenario_title,
    },
    i18n, runtime,
    ui::frame::{self, Themed},
};
use dorobot_studio_plugin::*;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_RUN_LEAVES_PER_SCENARIO: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum BrowserFilter {
    #[default]
    All,
    Mine,
    Verified,
    Pending,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SceneTaskBrowserAction {
    #[default]
    None,
    SelectedScenario(String),
    SelectedLiveStage(String),
    SelectedFrozenSkill(String),
    SelectedHistoryRun {
        scenario_id: String,
        history_idx: usize,
    },
    ClickOnAir,
    RequestImportDialog,
    ToggledCollapse(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScenarioRunLeaf {
    history_idx: usize,
    run_number: usize,
    outcome: RunOutcome,
    short_meta: String,
    dir: PathBuf,
}

#[derive(Clone, Debug)]
enum BrowserTreeRow {
    Scenario {
        sc_idx: usize,
        expanded: bool,
        run_count: usize,
    },
    LiveStage {
        sc_idx: usize,
    },
    FrozenSkill {
        sc_idx: usize,
    },
    HistoryRun {
        sc_idx: usize,
        leaf: ScenarioRunLeaf,
    },
}

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*
    mod.widgets.SceneTaskBrowserBase = #(SceneTaskBrowser::register_widget(vm))

    let Card = mod.widgets.ux.Card{padding:10.0 spacing:6.0 flow:Down draw_bg +:{light:mod.widgets.ux.LIGHT border_radius:6.0}}
    let Bar = View{width:Fill height:Fit flow:Right spacing:5 align:Align{y:0.5}}
    let Body = Label{width:Fill max_lines:0 text:"" draw_text +:{light:mod.widgets.ux.LIGHT}}
    let Tool = mod.widgets.ux.ToolButton{height:27 min_height:27}
    let IconBtn = mod.widgets.ux.IconButton{width:24 height:24 min_height:24}

    let Field = TextInput{
        width: Fill height: 28 min_height: 0 margin: 0
        padding: Inset{left: 8 right: 8 top: 4 bottom: 4}
        draw_bg +: {
            light: uniform(mod.widgets.ux.LIGHT)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 4.0)
                let base = mix(#x1A1C21, #xFFFFFF, self.light)
                let hov = mix(#x22252C, #xF7F9FC, self.light)
                let edge = mix(#x3A3E48, #xC7CCD4, self.light)
                let acc = mix(#x0A84FF, #x007AFF, self.light)
                sdf.fill_keep(mix(base, hov, self.hover * 0.65))
                sdf.stroke(mix(edge, acc, self.focus), 1.0)
                return sdf.result
            }
        }
        draw_text +: {
            light: uniform(mod.widgets.ux.LIGHT)
            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 11.2}
            get_color: fn() {
                let normal = mix(#xF3F4F6, #x1C1C1E, self.light)
                let empty = mix(#x717888, #x8E95A2, self.light)
                return mix(normal, empty, self.empty)
            }
        }
    }

    let ScenarioRowBg = mod.widgets.nx.NxBtn {
        width: Fill height: 46 min_height: 46
        align: Align{x: 0.0 y: 0.0}
        padding: Inset{left: 10 right: 10 top: 3 bottom: 3}
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 11.3}
            max_lines: 1 text_overflow: Ellipsis
            get_color: fn() { return vec4(0.0, 0.0, 0.0, 0.0) }
        }
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            tone: instance(0.0)
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 1.0, self.rect_size.x - 1.0, self.rect_size.y - 2.0, 5.0)
                let idle = mix(#x1D2026, #xF8FAFC, self.light)
                let hov = mix(#x272B35, #xECF3FC, self.light)
                let sel = mix(#x163454, #xDDEEFF, self.light)
                let face = mix(mix(idle, hov, self.hover), sel, self.on)
                let edge_idle = mix(#x2A2E38, #xE4E7EC, self.light)
                let edge_sel = mix(#x0A84FF, #x007AFF, self.light)
                sdf.fill_keep(face)
                sdf.stroke(mix(edge_idle, edge_sel, self.on), mix(0.8, 1.2, self.on))

                let is_ok = step(0.5, self.tone) * step(self.tone, 1.5)
                let is_warn = step(1.5, self.tone) * step(self.tone, 2.5)
                let is_fail = step(2.5, self.tone)
                let c_none = mix(#x4A5160, #xCBD5E1, self.light)
                let c_ok = mix(#x22C55E, #x16A34A, self.light)
                let c_warn = mix(#xF59E0B, #xD97706, self.light)
                let c_fail = mix(#xEF4444, #xDC2626, self.light)
                let bar_c = mix(mix(mix(c_none, c_ok, is_ok), c_warn, is_warn), c_fail, is_fail)
                sdf.box(2.0, 6.0, 3.0, self.rect_size.y - 12.0, 1.5)
                sdf.fill(bar_c)
                return sdf.result
            }
        }
    }

    let FoldChevronBtn = mod.widgets.nx.NxBtn {
        width: 22 height: 22 min_height: 22
        padding: 0
        align: Align{x: 0.5 y: 0.5}
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(1.0, 1.0, self.rect_size.x - 2.0, self.rect_size.y - 2.0, 4.0)
                let hov = mix(#x303644, #xDBE6F6, self.light)
                sdf.fill(vec4(hov.rgb, self.hover * 0.85))
                return sdf.result
            }
        }
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_BOLD{font_size: 11.5}
            get_color: fn() { return mix(#x9CA3AF, #x4B5563, self.light) }
        }
    }

    let ChildLeafBg = mod.widgets.nx.NxBtn {
        width: Fill height: 28 min_height: 28
        align: Align{x: 0.0 y: 0.5}
        padding: Inset{left: 26 right: 8 top: 0 bottom: 0}
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 10.9}
            max_lines: 1 text_overflow: Ellipsis
            get_color: fn() { return vec4(0.0, 0.0, 0.0, 0.0) }
        }
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                // Subtle IDE vertical tree guide line
                let guide = mix(#x303542, #xDCE2EC, self.light)
                sdf.rect(12.0, 0.0, 1.0, self.rect_size.y)
                sdf.fill(guide)
                sdf.rect(13.0, self.rect_size.y * 0.5, 7.0, 1.0)
                sdf.fill(guide)

                // Pill background for hovered / active child leaf
                sdf.box(21.0, 1.0, self.rect_size.x - 22.0, self.rect_size.y - 2.0, 4.0)
                let idle = vec4(0.0, 0.0, 0.0, 0.0)
                let hov = mix(#x252A34, #xEFF4FC, self.light)
                let sel = mix(#x193759, #xE2EFFF, self.light)
                let face = mix(mix(idle, hov, self.hover), sel, self.on)
                sdf.fill_keep(face)
                let edge = mix(#x0A84FF, #x1E6DF8, self.light)
                sdf.stroke(vec4(edge.rgb, self.on * 0.75), 1.0)
                return sdf.result
            }
        }
    }

    let CardTitleLabel = Label {
        width: Fill height: Fit padding: 0 max_lines: 1 text_overflow: Ellipsis
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            on: instance(0.0)
            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 11.4}
            get_color: fn() {
                let idle = mix(#xE5E9F0, #x1B222C, self.light)
                let sel = mix(#xFFFFFF, #x004EA8, self.light)
                return mix(idle, sel, self.on)
            }
        }
    }

    let LeafTitleLabel = Label {
        width: Fill height: Fit padding: 0 max_lines: 1 text_overflow: Ellipsis
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            on: instance(0.0)
            tone: instance(0.0)
            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 10.8}
            get_color: fn() {
                let is_ok = step(0.5, self.tone) * step(self.tone, 1.5)
                let is_warn = step(1.5, self.tone) * step(self.tone, 2.5)
                let is_fail = step(2.5, self.tone)
                let c_none = mix(#xC6CDD8, #x334155, self.light)
                let c_ok = mix(#x4ADE80, #x15803D, self.light)
                let c_warn = mix(#xFBBF24, #xB45309, self.light)
                let c_fail = mix(#xF87171, #xDC2626, self.light)
                let base = mix(mix(mix(c_none, c_ok, is_ok), c_warn, is_warn), c_fail, is_fail)
                let sel = mix(#x93C5FD, #x0052CC, self.light)
                return mix(base, sel, self.on * (1.0 - is_fail * 0.5))
            }
        }
    }

    let CardSubLabel = Label {
        width: Fill height: Fit padding: 0 max_lines: 1 text_overflow: Ellipsis
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_REGULAR{font_size: 10.0}
            get_color: fn() { return mix(#x8B93A3, #x64748B, self.light) }
        }
    }

    let CardBadgeLabel = Label {
        width: Fit height: Fit padding: 0 max_lines: 1
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            tone: instance(0.0)
            text_style: mod.widgets.ux.FONT_BOLD{font_size: 10.0}
            get_color: fn() {
                let is_ok = step(0.5, self.tone) * step(self.tone, 1.5)
                let is_warn = step(1.5, self.tone) * step(self.tone, 2.5)
                let is_fail = step(2.5, self.tone)
                let c_none = mix(#x8B93A3, #x6B7280, self.light)
                let c_ok = mix(#x4ADE80, #x15803D, self.light)
                let c_warn = mix(#xFBBF24, #xB45309, self.light)
                let c_fail = mix(#xF87171, #xDC2626, self.light)
                return mix(mix(mix(c_none, c_ok, is_ok), c_warn, is_warn), c_fail, is_fail)
            }
        }
    }

    let FilterPill = mod.widgets.nx.NxBtn {
        width: Fit height: 24 min_height: 24
        padding: Inset{left: 6 right: 6 top: 0 bottom: 0}
        align: Align{x: 0.5 y: 0.5}
        draw_text +: {
            light: mod.widgets.ux.LIGHT
            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 10.5}
            get_color: fn() {
                let idle = mix(#xAEB6C4, #x4B5563, self.light)
                let sel = mix(#x64B5FF, #x0066CC, self.light)
                return mix(idle, sel, self.on)
            }
        }
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 4.0)
                let idle = mix(#x242831, #xEFF2F7, self.light)
                let hov = mix(#x2E333F, #xE2E9F5, self.light)
                let sel = mix(#x19334D, #xDCEBFF, self.light)
                sdf.fill_keep(mix(mix(idle, hov, self.hover), sel, self.on))
                let edge_i = mix(#x343844, #xD6DCE6, self.light)
                let edge_s = mix(#x0A84FF, #x007AFF, self.light)
                sdf.stroke(mix(edge_i, edge_s, self.on), 1.0)
                return sdf.result
            }
        }
    }

    let SubBanner = View {
        width: Fill height: Fit flow: Down spacing: 4
        padding: Inset{left: 8 right: 8 top: 6 bottom: 6}
        show_bg: true
        draw_bg +: {
            light: mod.widgets.ux.LIGHT
            pixel: fn() {
                let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                sdf.fill_keep(mix(#x1B1E24, #xF4F6FA, self.light))
                sdf.stroke(mix(#x2D313B, #xDCE1EA, self.light), 1.0)
                return sdf.result
            }
        }
    }

    mod.widgets.SceneTaskBrowser = set_type_default() do mod.widgets.SceneTaskBrowserBase {
        width: Fit height: Fill flow: Right spacing: 0

        stb_collapsed := Card {
            visible: false
            width: 38 height: Fill
            padding: Inset{left: 5 right: 5 top: 8 bottom: 8}
            flow: Down align: Align{x: 0.5} spacing: 8
            stb_expand := Tool{width: 28 height: 28 min_height: 28 padding: 0 text: "›"}
            stb_count_mini := CardSubLabel{width: Fit text: "0"}
            stb_collapsed_on_air := mod.widgets.nx.NxBtn {
                visible: false
                width: 26 height: 26 min_height: 26 padding: 0 align: Align{x: 0.5 y: 0.5}
                text: "●"
                draw_bg +: {
                    pulse: instance(0.5)
                    pixel: fn() {
                        let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                        sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                        sdf.fill_keep(mix(#x991B1B, #xEF4444, 0.35 + 0.65 * self.pulse))
                        sdf.stroke(#xFCA5A5, 1.0)
                        return sdf.result
                    }
                }
                draw_text +: {
                    text_style: mod.widgets.ux.FONT_BOLD{font_size: 11.0}
                    get_color: fn() { return #xFFFFFF }
                }
            }
            View{width: 1 height: Fill}
            stb_collapsed_arena_btn := mod.widgets.nx.NxBtn {
                width: 26 height: 26 min_height: 26
                padding: 0 align: Align{x: 0.5 y: 0.5}
                text: "●"
                draw_bg +: {
                    light: mod.widgets.ux.LIGHT
                    pixel: fn() {
                        let sdf = Sdf2d.viewport(self.pos * self.rect_size)
                        sdf.box(0.5, 0.5, self.rect_size.x - 1.0, self.rect_size.y - 1.0, 5.0)
                        let base = mix(#x1F242D, #xEEF2F7, self.light)
                        let hov = mix(#x2B313E, #xE2E8F0, self.light)
                        sdf.fill_keep(mix(base, hov, self.hover))
                        sdf.stroke(mix(#x333945, #xCBD5E1, self.light), 1.0)
                        return sdf.result
                    }
                }
                draw_text +: {
                    light: mod.widgets.ux.LIGHT
                    online: instance(0.0)
                    text_style: mod.widgets.ux.FONT_BOLD{font_size: 12.0}
                    get_color: fn() {
                        let off = mix(#xF59E0B, #xB45309, self.light)
                        let on = mix(#x4ADE80, #x16A34A, self.light)
                        return mix(off, on, self.online)
                    }
                }
            }
        }

        stb_expanded := Card {
            width: 278 height: Fill
            padding: Inset{left: 10 right: 10 top: 10 bottom: 8}
            spacing: 6

            // Header
            Bar{spacing: 4
                stb_title := Label{
                    width: Fit height: Fit max_lines: 1
                    draw_text +: {
                        light: mod.widgets.ux.LIGHT
                        text_style: mod.widgets.ux.FONT_BOLD{font_size: 12.2}
                        get_color: fn() { return mix(#xF3F4F6, #x111827, self.light) }
                    }
                    text: "Scene · Task Browser"
                }
                stb_summary := CardSubLabel{width: Fill align: Align{x: 1.0 y: 0.5} text: ""}
                stb_refresh := IconBtn{a11y_name: "Refresh tasks & skills" draw_icon.svg: crate_resource("self:resources/modeling/refresh.svg")}
                stb_collapse := Tool{width: 24 height: 24 min_height: 24 padding: 0 text: "‹"}
            }

            // Open / Load saved Scene+Task from disk + Create/Edit in Task page
            Bar{spacing: 5
                stb_import_btn := Tool{width: Fill text: "Open / Load…"}
                stb_edit_task_btn := Tool{width: Fill text: "+ New / Edit"}
            }

            // Instant search
            stb_search := Field{height: 28 text: "" empty_text: "Search scene, task, object…"}

            // Filter pills
            Bar{spacing: 4
                stb_flt_all := FilterPill{width: Fill text: "All"}
                stb_flt_mine := FilterPill{width: Fill text: "Mine"}
                stb_flt_verified := FilterPill{width: Fill text: "Pass"}
                stb_flt_pending := FilterPill{width: Fill text: "Todo"}
            }

            // Foldable IDE-style Scene+Task+Runs File Tree
            View{width: Fill height: Fill flow: Overlay
                stb_empty := Body{
                    visible: false
                    margin: Inset{top: 20 left: 4 right: 4}
                    text: "No matching scenes or tasks."
                }
                stb_scenario_list := PortalList{
                    width: Fill height: Fill
                    ScenarioRow := View{
                        width: Fill height: 50 flow: Overlay
                        padding: Inset{top: 2 bottom: 2}
                        row_btn := ScenarioRowBg{}
                        View{
                            width: Fill height: Fill flow: Right
                            padding: Inset{left: 6 right: 8 top: 4 bottom: 4}
                            spacing: 4 align: Align{y: 0.5}
                            fold_btn := FoldChevronBtn{text: "▸"}
                            View{
                                width: Fill height: Fill flow: Down
                                spacing: 2 align: Align{y: 0.5}
                                Bar{height: 17 spacing: 5 align: Align{y: 0.5}
                                    title_lbl := CardTitleLabel{text: ""}
                                    badge := CardBadgeLabel{text: ""}
                                }
                                sub := CardSubLabel{height: 14 text: ""}
                            }
                        }
                    }
                    ChildRow := View{
                        width: Fill height: 28 flow: Overlay
                        padding: Inset{top: 0 bottom: 0}
                        leaf_btn := ChildLeafBg{}
                        Bar{
                            width: Fill height: Fill
                            padding: Inset{left: 28 right: 8 top: 0 bottom: 0}
                            spacing: 5 align: Align{y: 0.5}
                            leaf_lbl := LeafTitleLabel{text: ""}
                            leaf_badge := CardBadgeLabel{text: ""}
                        }
                    }
                }
            }

            // Pinned Global Physics Engine Footer
            stb_arena_footer := SubBanner{spacing: 5
                Bar{spacing: 4
                    stb_arena_status := Label{
                        width: Fill height: Fit max_lines: 1 text_overflow: Ellipsis
                        draw_text +: {
                            light: mod.widgets.ux.LIGHT
                            online: instance(0.0)
                            text_style: mod.widgets.ux.FONT_MEDIUM{font_size: 11.0}
                            get_color: fn() {
                                let off = mix(#xF59E0B, #xB45309, self.light)
                                let on = mix(#x4ADE80, #x15803D, self.light)
                                return mix(off, on, self.online)
                            }
                        }
                        text: "● Checking arena…"
                    }
                    stb_check_arena := IconBtn{a11y_name: "Check physics arena health" draw_icon.svg: crate_resource("self:resources/modeling/pulse.svg")}
                    stb_start_arena := IconBtn{a11y_name: "Start physics arena" draw_icon.svg: crate_resource("self:resources/modeling/play.svg")}
                    stb_arena_cfg_btn := IconBtn{a11y_name: "Configure arena URL" draw_icon.svg: crate_resource("self:resources/modeling/gear.svg")}
                }
                stb_arena_url_row := Bar{visible: false
                    stb_arena_url := Field{height: 26 text: "http://127.0.0.1:8766" empty_text: "http://127.0.0.1:8766"}
                }
            }
        }
    }
}

#[derive(Script, ScriptHook, Widget)]
pub struct SceneTaskBrowser {
    #[deref]
    view: View,
    #[rust]
    loaded: bool,
    #[rust]
    theme_rev: u64,
    #[rust]
    lang_rev: u64,
    #[rust]
    collapsed: bool,
    #[rust]
    arena_cfg_open: bool,
    #[rust]
    filter: BrowserFilter,
    #[rust]
    search_query: String,
    #[rust]
    scenarios: Vec<DoraScenarioSummary>,
    #[rust]
    filtered_indices: Vec<usize>,
    #[rust]
    expanded_scenarios: HashSet<String>,
    #[rust]
    tree_rows: Vec<BrowserTreeRow>,
    #[rust]
    selected: usize,
    #[rust]
    history_run_counts: HashMap<String, usize>,
    #[rust]
    scenario_run_leaves: HashMap<String, Vec<ScenarioRunLeaf>>,
    #[rust]
    selected_history_dir: Option<PathBuf>,
    #[rust]
    in_live_mode: bool,
    #[rust]
    active_worker_count: usize,
    #[rust]
    last_catalog_sync: Option<Instant>,
    #[rust]
    last_synced_scene_id: Option<String>,
    #[rust]
    arena_status: String,
    #[rust]
    arena_rx: Option<mpsc::Receiver<Result<String, String>>>,
    #[rust]
    on_air_scenario_id: Option<String>,
    #[rust]
    pending_action: Option<SceneTaskBrowserAction>,
}

impl SceneTaskBrowser {
    fn studio_root(&self) -> PathBuf {
        runtime::root()
    }

    fn aisle_root(&self) -> PathBuf {
        runtime::user_data().join("aisle")
    }

    fn is_mine(sc: &DoraScenarioSummary) -> bool {
        matches!(
            sc.source,
            ScenarioSource::ActiveStudioTask
                | ScenarioSource::SavedStudioTask
                | ScenarioSource::CustomScenario
        )
    }

    fn is_verified(sc: &DoraScenarioSummary) -> bool {
        sc.frozen.as_ref().is_some_and(|f| f.passed)
    }

    fn combined_runs(&self, sc: &DoraScenarioSummary) -> usize {
        let hist = self.history_run_counts.get(&sc.id).copied().unwrap_or(0);
        sc.training_run_count.max(hist)
    }

    fn find_scenario_for_active_scene(
        scenarios: &[DoraScenarioSummary],
        scene: &dorobot_studio_core::studio_state::ActiveSceneRef,
    ) -> Option<usize> {
        let s_name = scene.name.trim().to_ascii_lowercase();
        let s_id = scene.id.trim().to_ascii_lowercase();
        if s_name.is_empty() && s_id.is_empty() {
            return None;
        }
        if let Some(pos) = scenarios.iter().position(|sc| {
            sc.source == ScenarioSource::ActiveStudioTask
                && sc
                    .scene_name
                    .as_deref()
                    .is_some_and(|n| n.trim().eq_ignore_ascii_case(&s_name))
        }) {
            return Some(pos);
        }
        if let Some(pos) = scenarios.iter().position(|sc| {
            sc.scene_name
                .as_deref()
                .is_some_and(|n| n.trim().eq_ignore_ascii_case(&s_name))
        }) {
            return Some(pos);
        }
        if s_id == "scene-tidy01" || s_name.contains("tidybot") {
            if let Some(pos) = scenarios
                .iter()
                .position(|sc| sc.id == "07_tidybot_living_room_sort")
            {
                return Some(pos);
            }
        }
        if !s_name.is_empty() {
            if let Some(pos) = scenarios.iter().position(|sc| {
                let t = sc.title.to_ascii_lowercase();
                let sn = sc.scene_name.as_deref().unwrap_or("").to_ascii_lowercase();
                t.contains(&s_name) || (!sn.is_empty() && s_name.contains(&sn))
            }) {
                return Some(pos);
            }
        }
        None
    }

    fn rebuild_tree_rows(&mut self) {
        self.tree_rows.clear();
        for &sc_idx in &self.filtered_indices {
            let Some(sc) = self.scenarios.get(sc_idx) else {
                continue;
            };
            let expanded = self.expanded_scenarios.contains(&sc.id);
            let run_count = self.combined_runs(sc);
            self.tree_rows.push(BrowserTreeRow::Scenario {
                sc_idx,
                expanded,
                run_count,
            });
            if expanded {
                self.tree_rows.push(BrowserTreeRow::LiveStage { sc_idx });
                if sc.frozen.is_some() {
                    self.tree_rows.push(BrowserTreeRow::FrozenSkill { sc_idx });
                }
                if let Some(leaves) = self.scenario_run_leaves.get(&sc.id) {
                    for leaf in leaves.iter().take(MAX_RUN_LEAVES_PER_SCENARIO) {
                        self.tree_rows.push(BrowserTreeRow::HistoryRun {
                            sc_idx,
                            leaf: leaf.clone(),
                        });
                    }
                }
            }
        }
    }

    fn rebuild_filtered_list(&mut self, zh: bool) {
        let q = self.search_query.trim().to_ascii_lowercase();
        self.filtered_indices.clear();
        for (i, sc) in self.scenarios.iter().enumerate() {
            let pass_filter = match self.filter {
                BrowserFilter::All => true,
                BrowserFilter::Mine => Self::is_mine(sc),
                BrowserFilter::Verified => Self::is_verified(sc),
                BrowserFilter::Pending => !Self::is_verified(sc),
            };
            if !pass_filter {
                continue;
            }
            if !q.is_empty() {
                let friendly = friendly_scenario_title(&sc.id, &sc.title, zh).to_ascii_lowercase();
                let hay = format!(
                    "{} {} {} {} {}",
                    sc.id.to_ascii_lowercase(),
                    sc.title.to_ascii_lowercase(),
                    friendly,
                    sc.scene_name.as_deref().unwrap_or("").to_ascii_lowercase(),
                    sc.dynamic_objects.join(" ").to_ascii_lowercase()
                );
                if !hay.contains(&q) {
                    continue;
                }
            }
            self.filtered_indices.push(i);
        }
        let scenarios = &self.scenarios;
        let hist_counts = &self.history_run_counts;
        let on_air_id = self.on_air_scenario_id.as_deref();
        self.filtered_indices.sort_by_key(|&idx| {
            let sc = &scenarios[idx];
            let runs = sc
                .training_run_count
                .max(hist_counts.get(&sc.id).copied().unwrap_or(0));
            let has_activity = Self::is_verified(sc) || runs > 0;
            let tier = if on_air_id == Some(sc.id.as_str()) {
                0u8
            } else if sc.source == ScenarioSource::ActiveStudioTask {
                1u8
            } else if Self::is_mine(sc) && has_activity {
                2u8
            } else if Self::is_verified(sc) {
                3u8
            } else if Self::is_mine(sc) {
                4u8
            } else {
                5u8
            };
            (tier, std::cmp::Reverse(runs), idx)
        });
        self.rebuild_tree_rows();
    }

    pub fn reload_catalog(&mut self, cx: &mut Cx, preferred_id: Option<&str>) {
        let old_id = self.scenarios.get(self.selected).map(|s| s.id.clone());
        let prev_id = preferred_id.map(str::to_owned).or(old_id);
        let active_scene = dorobot_studio_core::studio_state::active_editor_scene();
        let active_scene_id = active_scene.as_ref().map(|s| s.id.clone());
        let scene_switched =
            active_scene_id.is_some() && active_scene_id != self.last_synced_scene_id;
        self.last_synced_scene_id = active_scene_id;

        self.scenarios =
            dora_factory::list_unified_tasks_and_demos(&self.studio_root(), &self.aisle_root())
                .unwrap_or_default();
        self.last_catalog_sync = Some(Instant::now());

        if preferred_id.is_some() {
            if let Some(id) = prev_id {
                self.selected = self.scenarios.iter().position(|s| s.id == id).unwrap_or(0);
            }
        } else if scene_switched {
            if let Some(scene) = active_scene.as_ref() {
                if let Some(pos) = Self::find_scenario_for_active_scene(&self.scenarios, scene) {
                    self.selected = pos;
                } else if let Some(id) = prev_id {
                    self.selected = self.scenarios.iter().position(|s| s.id == id).unwrap_or(0);
                } else {
                    self.selected = 0;
                }
            } else {
                self.selected = 0;
            }
        } else if let Some(id) = prev_id {
            self.selected = self.scenarios.iter().position(|s| s.id == id).unwrap_or(0);
        } else {
            self.selected = 0;
        }
        // Auto-expand the initially selected scenario so the IDE tree is immediately discoverable.
        if self.expanded_scenarios.is_empty() {
            if let Some(sc) = self.scenarios.get(self.selected) {
                self.expanded_scenarios.insert(sc.id.clone());
            }
        }
        let zh = i18n::language() == i18n::Language::Chinese;
        self.rebuild_filtered_list(zh);
        self.view.redraw(cx);
    }

    pub fn import_scenario_file(&mut self, cx: &mut Cx, path: &Path) -> Result<String, String> {
        match dora_factory::import_scenario_or_task_file(&self.aisle_root(), path) {
            Ok(imported_id) => {
                self.filter = BrowserFilter::All;
                self.search_query.clear();
                self.view.text_input(cx, ids!(stb_search)).set_text(cx, "");
                self.expanded_scenarios.insert(imported_id.clone());
                self.reload_catalog(cx, Some(&imported_id));
                self.pending_action =
                    Some(SceneTaskBrowserAction::SelectedScenario(imported_id.clone()));
                Ok(imported_id)
            }
            Err(e) => Err(e.to_string()),
        }
    }

    fn spawn_arena_probe(&mut self, cx: &mut Cx) {
        let url = self.arena_url(cx);
        let (tx, rx) = mpsc::channel();
        self.arena_rx = Some(rx);
        std::thread::spawn(move || {
            let res = dora_factory::probe_arena_health(&url);
            let _ = tx.send(res);
            SignalToUI::set_ui_signal();
        });
    }

    fn drain_arena_probe(&mut self) {
        let mut done = false;
        if let Some(rx) = &self.arena_rx {
            while let Ok(res) = rx.try_recv() {
                match res {
                    Ok(ok) => self.arena_status = ok,
                    Err(err) => self.arena_status = err,
                }
                done = true;
            }
        }
        if done {
            self.arena_rx = None;
        }
    }

    pub fn arena_url(&self, cx: &Cx) -> String {
        let raw = self.view.text_input(cx, ids!(stb_arena_url)).text();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            "http://127.0.0.1:8766".to_owned()
        } else {
            trimmed.to_owned()
        }
    }

    fn sync_theme_and_lang(&mut self, cx: &mut Cx) {
        let light = frame::light_mode();
        let theme_rev = frame::theme_revision();
        if self.theme_rev != theme_rev {
            for (id, kind) in [
                (ids!(stb_collapsed) as &[LiveId], Themed::Bg),
                (ids!(stb_expanded), Themed::Bg),
                (ids!(stb_arena_footer), Themed::Bg),
                (ids!(stb_title), Themed::Text),
                (ids!(stb_summary), Themed::Text),
                (ids!(stb_count_mini), Themed::Text),
                (ids!(stb_empty), Themed::Text),
                (ids!(stb_arena_status), Themed::Text),
                (ids!(stb_expand), Themed::Both),
                (ids!(stb_collapsed_arena_btn), Themed::Both),
                (ids!(stb_collapse), Themed::Both),
                (ids!(stb_import_btn), Themed::Both),
                (ids!(stb_edit_task_btn), Themed::Both),
                (ids!(stb_flt_all), Themed::Both),
                (ids!(stb_flt_mine), Themed::Both),
                (ids!(stb_flt_verified), Themed::Both),
                (ids!(stb_flt_pending), Themed::Both),
                (ids!(stb_search), Themed::Both),
                (ids!(stb_arena_url), Themed::Both),
            ] {
                let mut w = self.view.widget(cx, id);
                match kind {
                    Themed::Bg => script_apply_eval!(cx, w, { draw_bg +: { light: #(light) } }),
                    Themed::Text => script_apply_eval!(cx, w, { draw_text +: { light: #(light) } }),
                    Themed::Both => script_apply_eval!(cx, w, {
                        draw_bg +: { light: #(light) }
                        draw_text +: { light: #(light) }
                    }),
                }
            }
            for id in [
                ids!(stb_refresh) as &[LiveId],
                ids!(stb_check_arena),
                ids!(stb_start_arena),
                ids!(stb_arena_cfg_btn),
            ] {
                frame::sync_icon_button(cx, &self.view.widget(cx, id), light);
            }
            self.theme_rev = theme_rev;
        }
        let lang_rev = i18n::language_revision();
        if self.lang_rev != lang_rev {
            self.lang_rev = lang_rev;
            let zh = i18n::language() == i18n::Language::Chinese;
            self.rebuild_filtered_list(zh);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync(
        &mut self,
        cx: &mut Cx,
        project_tree: &ProjectTree,
        active_live_task_key: Option<&str>,
        is_on_air: bool,
        on_air_scenario_id: Option<&str>,
        selected_history_dir: Option<&Path>,
        in_live_mode: bool,
        active_worker_count: usize,
        job_running: bool,
    ) {
        if !self.loaded {
            self.loaded = true;
            let pending = dorobot_studio_core::studio_state::take_pending_dora_factory_scenario();
            self.reload_catalog(cx, pending.as_deref());
            self.spawn_arena_probe(cx);
        } else if let Some(pending) =
            dorobot_studio_core::studio_state::take_pending_dora_factory_scenario()
        {
            self.expanded_scenarios.insert(pending.clone());
            self.reload_catalog(cx, Some(&pending));
        } else if !job_running {
            let active_scene_id =
                dorobot_studio_core::studio_state::active_editor_scene().map(|s| s.id);
            let scene_changed =
                active_scene_id.is_some() && active_scene_id != self.last_synced_scene_id;
            if scene_changed
                || self
                    .last_catalog_sync
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(6))
            {
                self.reload_catalog(cx, None);
            }
        }
        self.drain_arena_probe();
        self.sync_theme_and_lang(cx);

        let zh = i18n::language() == i18n::Language::Chinese;
        let light = frame::light_mode();
        let on_air_changed = self.on_air_scenario_id.as_deref() != on_air_scenario_id;
        self.on_air_scenario_id = on_air_scenario_id.map(str::to_owned);
        self.selected_history_dir = selected_history_dir.map(Path::to_path_buf);
        self.in_live_mode = in_live_mode;
        self.active_worker_count = active_worker_count;

        // Refresh matching run leaves from ProjectTree (in-memory, fast) for expanded scenarios
        // and run counts for every scenario.
        let mut tree_dirty = on_air_changed;
        for sc in &self.scenarios {
            let matches = project_tree.matching_runs_for_scenario(sc, active_live_task_key);
            let n = matches.len();
            if self.history_run_counts.get(&sc.id).copied() != Some(n) {
                self.history_run_counts.insert(sc.id.clone(), n);
                tree_dirty = true;
            }
            let new_leaves: Vec<ScenarioRunLeaf> = matches
                .into_iter()
                .take(MAX_RUN_LEAVES_PER_SCENARIO)
                .map(|(_, _, run)| ScenarioRunLeaf {
                    history_idx: run.history_idx,
                    run_number: run.run_number,
                    outcome: run.outcome,
                    short_meta: run.short_meta.clone(),
                    dir: run.dir.clone(),
                })
                .collect();
            if self.scenario_run_leaves.get(&sc.id) != Some(&new_leaves) {
                self.scenario_run_leaves.insert(sc.id.clone(), new_leaves);
                tree_dirty = true;
            }
        }

        let cur_search = self.view.text_input(cx, ids!(stb_search)).text();
        if cur_search != self.search_query {
            self.search_query = cur_search;
            self.rebuild_filtered_list(zh);
        } else if tree_dirty {
            self.rebuild_filtered_list(zh);
        }

        self.view
            .widget(cx, ids!(stb_collapsed))
            .set_visible(cx, self.collapsed);
        self.view
            .widget(cx, ids!(stb_expanded))
            .set_visible(cx, !self.collapsed);

        let total_n = self.scenarios.len();
        let mine_n = self.scenarios.iter().filter(|s| Self::is_mine(s)).count();
        let verified_n = self.scenarios.iter().filter(|s| Self::is_verified(s)).count();
        let pending_n = total_n.saturating_sub(verified_n);

        self.view.label(cx, ids!(stb_title)).set_text(
            cx,
            if zh {
                "场景 · 任务树"
            } else {
                "Scene · Task Tree"
            },
        );
        self.view
            .label(cx, ids!(stb_summary))
            .set_text(cx, &format!("{verified_n}/{total_n} ✓"));
        self.view
            .label(cx, ids!(stb_count_mini))
            .set_text(cx, &total_n.to_string());
        self.view
            .button(cx, ids!(stb_import_btn))
            .set_text(cx, if zh { "打开 / 导入…" } else { "Open / Load…" });
        self.view
            .button(cx, ids!(stb_edit_task_btn))
            .set_text(cx, if zh { "+ 新建 / 编辑" } else { "+ New / Edit" });
        if let Some(mut search_in) = self.view.text_input(cx, ids!(stb_search)).borrow_mut() {
            let ph = if zh {
                "搜索场景、任务或物体…"
            } else {
                "Search scene, task, object…"
            };
            if search_in.empty_text() != ph {
                search_in.set_empty_text(cx, ph.to_owned());
            }
        }

        // Only show the collapsed mini pulsing indicator when sidebar is collapsed (eliminates
        // duplicate red ON AIR banner alongside the right-side primary status pill).
        self.view
            .widget(cx, ids!(stb_collapsed_on_air))
            .set_visible(cx, is_on_air);
        if is_on_air {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            let pulse = 0.5 + 0.5 * (secs * std::f64::consts::TAU * 0.9).sin();
            let mut air_col = self.view.widget(cx, ids!(stb_collapsed_on_air));
            script_apply_eval!(cx, air_col, {
                draw_bg +: { pulse: #(pulse) }
            });
        }

        let filter_specs: [(&[LiveId], BrowserFilter, String); 4] = [
            (
                ids!(stb_flt_all),
                BrowserFilter::All,
                if zh {
                    format!("全部 {total_n}")
                } else {
                    format!("All {total_n}")
                },
            ),
            (
                ids!(stb_flt_mine),
                BrowserFilter::Mine,
                if zh {
                    format!("我的 {mine_n}")
                } else {
                    format!("Mine {mine_n}")
                },
            ),
            (
                ids!(stb_flt_verified),
                BrowserFilter::Verified,
                if zh {
                    format!("已过 {verified_n}")
                } else {
                    format!("Pass {verified_n}")
                },
            ),
            (
                ids!(stb_flt_pending),
                BrowserFilter::Pending,
                if zh {
                    format!("待训 {pending_n}")
                } else {
                    format!("Todo {pending_n}")
                },
            ),
        ];
        for (id, kind, label) in filter_specs {
            self.view.button(cx, id).set_text(cx, &label);
            let on = if self.filter == kind { 1.0 } else { 0.0 };
            let mut b = self.view.widget(cx, id);
            script_apply_eval!(cx, b, {
                draw_bg +: { on: #(on) light: #(light) }
                draw_text +: { on: #(on) light: #(light) }
            });
        }

        let empty_browser = self.tree_rows.is_empty();
        self.view
            .widget(cx, ids!(stb_empty))
            .set_visible(cx, empty_browser);
        self.view
            .widget(cx, ids!(stb_scenario_list))
            .set_visible(cx, !empty_browser);
        if empty_browser {
            self.view.label(cx, ids!(stb_empty)).set_text(
                cx,
                if zh {
                    "当前筛选条件下无匹配场景/任务，可点击「打开 / 导入…」加载本地 JSON，或切换「全部」。"
                } else {
                    "No matching scenes/tasks. Click Open / Load… to import a saved JSON or switch to All."
                },
            );
        }

        // Global Physics Engine / Worker Pool Footer
        self.view
            .widget(cx, ids!(stb_arena_url_row))
            .set_visible(cx, self.arena_cfg_open);
        let arena_online = self.arena_status.starts_with("Online");
        let url_now = self.arena_url(cx);
        let port = url_now.rsplit(':').next().unwrap_or("8766").to_owned();
        let arena_lbl = if self.active_worker_count > 0 {
            if zh {
                format!("● 并发引擎池 {}/4 活跃", self.active_worker_count)
            } else {
                format!("● Worker pool {}/4 active", self.active_worker_count)
            }
        } else if self.arena_status.is_empty() {
            if zh {
                "○ 检测物理引擎…"
            } else {
                "○ Checking arena…"
            }
            .into()
        } else if arena_online {
            if zh {
                format!("● 物理引擎在线 :{port}")
            } else {
                format!("● Arena Online :{port}")
            }
        } else if zh {
            "○ 物理引擎离线（点 ▶ 启动）".into()
        } else {
            "○ Arena offline (click ▶)".into()
        };
        let online_f = if arena_online || self.active_worker_count > 0 {
            1.0
        } else {
            0.0
        };
        let mut st_w = self.view.widget(cx, ids!(stb_arena_status));
        script_apply_eval!(cx, st_w, { draw_text +: { light: #(light) online: #(online_f) } });
        self.view
            .label(cx, ids!(stb_arena_status))
            .set_text(cx, &arena_lbl);
        let mut col_dot = self.view.widget(cx, ids!(stb_collapsed_arena_btn));
        script_apply_eval!(cx, col_dot, {
            draw_bg +: { light: #(light) }
            draw_text +: { light: #(light) online: #(online_f) }
        });
        self.view
            .button(cx, ids!(stb_collapsed_arena_btn))
            .set_text(cx, if online_f > 0.5 { "●" } else { "○" });
        self.view
            .button(cx, ids!(stb_start_arena))
            .set_enabled(cx, !arena_online && !job_running);
    }

    fn handle_browser_actions(&mut self, cx: &mut Cx, actions: &Actions) {
        let zh = i18n::language() == i18n::Language::Chinese;

        if self.view.button(cx, ids!(stb_collapse)).clicked(actions) {
            self.collapsed = true;
            self.pending_action = Some(SceneTaskBrowserAction::ToggledCollapse(true));
            self.view.redraw(cx);
        } else if self.view.button(cx, ids!(stb_expand)).clicked(actions) {
            self.collapsed = false;
            self.pending_action = Some(SceneTaskBrowserAction::ToggledCollapse(false));
            self.view.redraw(cx);
        } else if self
            .view
            .button(cx, ids!(stb_collapsed_arena_btn))
            .clicked(actions)
        {
            self.collapsed = false;
            self.arena_cfg_open = true;
            self.pending_action = Some(SceneTaskBrowserAction::ToggledCollapse(false));
            self.view.redraw(cx);
        } else if self
            .view
            .button(cx, ids!(stb_collapsed_on_air))
            .clicked(actions)
        {
            if let Some(sid) = self.on_air_scenario_id.clone() {
                if let Some(pos) = self.scenarios.iter().position(|s| s.id == sid) {
                    self.selected = pos;
                    self.expanded_scenarios.insert(sid);
                    self.rebuild_tree_rows();
                }
            }
            self.pending_action = Some(SceneTaskBrowserAction::ClickOnAir);
            self.view.redraw(cx);
        }

        if self
            .view
            .button(cx, ids!(stb_arena_cfg_btn))
            .clicked(actions)
        {
            self.arena_cfg_open = !self.arena_cfg_open;
            self.view.redraw(cx);
        }
        if self.view.button(cx, ids!(stb_import_btn)).clicked(actions) {
            self.pending_action = Some(SceneTaskBrowserAction::RequestImportDialog);
        }
        if self.view.button(cx, ids!(stb_refresh)).clicked(actions) {
            self.reload_catalog(cx, None);
            self.spawn_arena_probe(cx);
        }
        if self.view.button(cx, ids!(stb_check_arena)).clicked(actions) {
            self.spawn_arena_probe(cx);
        }
        if self.view.button(cx, ids!(stb_start_arena)).clicked(actions) {
            let url = self.arena_url(cx);
            match dora_factory::build_start_arena_command(&self.studio_root(), &url)
                .and_then(|mut c| c.spawn())
            {
                Ok(_) => {
                    self.arena_status = format!("Starting nano_sim_server at {url} ...");
                }
                Err(e) => {
                    self.arena_status = format!("Cannot start arena: {e}");
                }
            }
        }

        for (id, kind) in [
            (ids!(stb_flt_all) as &[LiveId], BrowserFilter::All),
            (ids!(stb_flt_mine), BrowserFilter::Mine),
            (ids!(stb_flt_verified), BrowserFilter::Verified),
            (ids!(stb_flt_pending), BrowserFilter::Pending),
        ] {
            if self.view.button(cx, id).clicked(actions) {
                self.filter = kind;
                self.rebuild_filtered_list(zh);
                self.view.redraw(cx);
            }
        }

        if !self.collapsed {
            let list = self.view.portal_list(cx, ids!(stb_scenario_list));
            for (item_id, item) in list.items_with_actions(actions) {
                let Some(row) = self.tree_rows.get(item_id).cloned() else {
                    continue;
                };
                match row {
                    BrowserTreeRow::Scenario { sc_idx, .. } => {
                        if item.button(cx, ids!(fold_btn)).clicked(actions) {
                            if let Some(sc) = self.scenarios.get(sc_idx) {
                                let id = sc.id.clone();
                                if !self.expanded_scenarios.remove(&id) {
                                    self.expanded_scenarios.insert(id);
                                }
                                self.rebuild_tree_rows();
                                self.view.redraw(cx);
                            }
                            break;
                        }
                        if item.button(cx, ids!(row_btn)).clicked(actions) {
                            if let Some(sc) = self.scenarios.get(sc_idx) {
                                let id = sc.id.clone();
                                let was_selected = self.selected == sc_idx;
                                self.selected = sc_idx;
                                if was_selected {
                                    if !self.expanded_scenarios.remove(&id) {
                                        self.expanded_scenarios.insert(id.clone());
                                    }
                                } else {
                                    self.expanded_scenarios.insert(id.clone());
                                }
                                self.rebuild_tree_rows();
                                self.pending_action =
                                    Some(SceneTaskBrowserAction::SelectedScenario(id));
                                self.view.redraw(cx);
                            }
                            break;
                        }
                    }
                    BrowserTreeRow::LiveStage { sc_idx } => {
                        if item.button(cx, ids!(leaf_btn)).clicked(actions) {
                            if let Some(sc) = self.scenarios.get(sc_idx) {
                                self.selected = sc_idx;
                                self.pending_action = Some(
                                    SceneTaskBrowserAction::SelectedLiveStage(sc.id.clone()),
                                );
                                self.view.redraw(cx);
                            }
                            break;
                        }
                    }
                    BrowserTreeRow::FrozenSkill { sc_idx } => {
                        if item.button(cx, ids!(leaf_btn)).clicked(actions) {
                            if let Some(sc) = self.scenarios.get(sc_idx) {
                                self.selected = sc_idx;
                                self.pending_action = Some(
                                    SceneTaskBrowserAction::SelectedFrozenSkill(sc.id.clone()),
                                );
                                self.view.redraw(cx);
                            }
                            break;
                        }
                    }
                    BrowserTreeRow::HistoryRun { sc_idx, leaf } => {
                        if item.button(cx, ids!(leaf_btn)).clicked(actions) {
                            if let Some(sc) = self.scenarios.get(sc_idx) {
                                self.selected = sc_idx;
                                self.pending_action =
                                    Some(SceneTaskBrowserAction::SelectedHistoryRun {
                                        scenario_id: sc.id.clone(),
                                        history_idx: leaf.history_idx,
                                    });
                                self.view.redraw(cx);
                            }
                            break;
                        }
                    }
                }
            }
        }
    }
}

impl SceneTaskBrowserRef {
    #[allow(clippy::too_many_arguments)]
    pub fn sync(
        &self,
        cx: &mut Cx,
        project_tree: &ProjectTree,
        active_live_task_key: Option<&str>,
        is_on_air: bool,
        on_air_scenario_id: Option<&str>,
        selected_history_dir: Option<&Path>,
        in_live_mode: bool,
        active_worker_count: usize,
        job_running: bool,
    ) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.sync(
                cx,
                project_tree,
                active_live_task_key,
                is_on_air,
                on_air_scenario_id,
                selected_history_dir,
                in_live_mode,
                active_worker_count,
                job_running,
            );
        }
    }

    pub fn selected_scenario(&self) -> Option<DoraScenarioSummary> {
        self.borrow()
            .and_then(|i| i.scenarios.get(i.selected).cloned())
    }

    pub fn all_scenarios(&self) -> Vec<DoraScenarioSummary> {
        self.borrow()
            .map(|i| i.scenarios.clone())
            .unwrap_or_default()
    }

    pub fn arena_url(&self, cx: &Cx) -> String {
        self.borrow()
            .map(|i| i.arena_url(cx))
            .unwrap_or_else(|| "http://127.0.0.1:8766".to_owned())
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

    pub fn select_by_id(&self, cx: &mut Cx, id: &str) {
        if let Some(mut inner) = self.borrow_mut() {
            if let Some(pos) = inner.scenarios.iter().position(|s| s.id == id) {
                inner.selected = pos;
                inner.expanded_scenarios.insert(id.to_owned());
                inner.rebuild_tree_rows();
                inner.view.redraw(cx);
            }
        }
    }

    pub fn refresh_catalog(&self, cx: &mut Cx, preferred_id: Option<&str>) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.reload_catalog(cx, preferred_id);
        }
    }

    pub fn import_scenario_file(&self, cx: &mut Cx, path: &Path) -> Result<String, String> {
        if let Some(mut inner) = self.borrow_mut() {
            inner.import_scenario_file(cx, path)
        } else {
            Err("SceneTaskBrowser not mounted".into())
        }
    }

    pub fn action(&self, actions: &Actions) -> SceneTaskBrowserAction {
        if let Some(item) = actions.find_widget_action(self.widget_uid()) {
            item.cast()
        } else {
            SceneTaskBrowserAction::None
        }
    }
}

impl Widget for SceneTaskBrowser {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        if !self.view.visible {
            return;
        }
        self.drain_arena_probe();
        let uid = self.widget_uid();
        let actions = cx.capture_actions(|cx| self.view.handle_event(cx, event, scope));
        self.handle_browser_actions(cx, &actions);
        if let Some(act) = self.pending_action.take() {
            cx.widget_action(uid, act);
        }
        cx.extend_actions(actions);
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        let light = frame::light_mode();
        let zh = i18n::language() == i18n::Language::Chinese;
        while let Some(item) = self.view.draw_walk(cx, scope, walk).step() {
            if let Some(mut list) = item.as_portal_list().borrow_mut() {
                if item.widget_uid()
                    == self
                        .view
                        .portal_list(cx, ids!(stb_scenario_list))
                        .widget_uid()
                {
                    list.set_item_range(cx, 0, self.tree_rows.len());
                    while let Some(item_id) = list.next_visible_item(cx) {
                        let Some(row) = self.tree_rows.get(item_id) else {
                            continue;
                        };
                        match row {
                            BrowserTreeRow::Scenario {
                                sc_idx,
                                expanded,
                                run_count,
                            } => {
                                let Some(sc) = self.scenarios.get(*sc_idx) else {
                                    continue;
                                };
                                let view = list.item(cx, item_id, id!(ScenarioRow));
                                let selected = *sc_idx == self.selected;
                                let on = if selected { 1.0 } else { 0.0 };
                                let friendly = friendly_scenario_title(&sc.id, &sc.title, zh);
                                let runs = *run_count;
                                let is_live_sc =
                                    self.on_air_scenario_id.as_deref() == Some(sc.id.as_str());
                                let (badge, tone): (String, f64) = if is_live_sc {
                                    ("● LIVE".into(), 3.0)
                                } else {
                                    match &sc.frozen {
                                        Some(f) if f.passed => {
                                            let arch = if f.architecture.contains("l2") {
                                                "L2"
                                            } else {
                                                "L1"
                                            };
                                            let b = match (f.gate_passed_count, f.gate_trials) {
                                                (Some(p), Some(n)) => format!("{arch} {p}/{n}"),
                                                _ => format!("{arch} ✓"),
                                            };
                                            (b, 1.0)
                                        }
                                        Some(_) => {
                                            (if zh { "草稿" } else { "Draft" }.into(), 2.0)
                                        }
                                        None if runs > 0 => (
                                            if zh {
                                                format!("{runs} 次")
                                            } else {
                                                format!("{runs}x")
                                            },
                                            2.0,
                                        ),
                                        None => (if zh { "待训" } else { "Todo" }.into(), 0.0),
                                    }
                                };
                                let origin = match (sc.source, zh) {
                                    (ScenarioSource::ActiveStudioTask, true) => "★ 当前",
                                    (ScenarioSource::ActiveStudioTask, false) => "★ Active",
                                    (ScenarioSource::SavedStudioTask, true) => "我的",
                                    (ScenarioSource::SavedStudioTask, false) => "Saved",
                                    (ScenarioSource::CustomScenario, true) => "自定义",
                                    (ScenarioSource::CustomScenario, false) => "Custom",
                                    (ScenarioSource::BuiltinDemo, true) => "示例",
                                    (ScenarioSource::BuiltinDemo, false) => "Demo",
                                };
                                let runs_part = if runs > 0 {
                                    if zh {
                                        format!(" · {runs} 次记录")
                                    } else {
                                        format!(" · {runs} runs")
                                    }
                                } else {
                                    String::new()
                                };
                                let sub = if zh {
                                    format!("{origin} · {} 物体{runs_part}", sc.object_count)
                                } else {
                                    format!("{origin} · {} objs{runs_part}", sc.object_count)
                                };
                                let chev = if *expanded { "▾" } else { "▸" };
                                let mut fold = view.widget(cx, ids!(fold_btn));
                                fold.set_text(cx, chev);
                                script_apply_eval!(cx, fold, {
                                    draw_bg +: { light: #(light) }
                                    draw_text +: { light: #(light) }
                                });
                                let mut btn = view.widget(cx, ids!(row_btn));
                                btn.set_text(cx, &friendly);
                                script_apply_eval!(cx, btn, {
                                    draw_bg +: { on: #(on) tone: #(tone) light: #(light) }
                                });
                                let mut t = view.widget(cx, ids!(title_lbl));
                                t.set_text(cx, &friendly);
                                script_apply_eval!(cx, t, { draw_text +: { on: #(on) light: #(light) } });
                                let mut b = view.widget(cx, ids!(badge));
                                b.set_text(cx, &badge);
                                script_apply_eval!(cx, b, { draw_text +: { tone: #(tone) light: #(light) } });
                                let mut s = view.widget(cx, ids!(sub));
                                s.set_text(cx, &sub);
                                script_apply_eval!(cx, s, { draw_text +: { light: #(light) } });
                                view.draw_all(cx, scope);
                            }
                            BrowserTreeRow::LiveStage { sc_idx } => {
                                let Some(sc) = self.scenarios.get(*sc_idx) else {
                                    continue;
                                };
                                let view = list.item(cx, item_id, id!(ChildRow));
                                let is_live_sc =
                                    self.on_air_scenario_id.as_deref() == Some(sc.id.as_str());
                                let active = *sc_idx == self.selected && self.in_live_mode;
                                let on = if active { 1.0 } else { 0.0 };
                                let tone = if is_live_sc { 3.0 } else { 1.0 };
                                let lbl = if zh {
                                    "● 实时 3D 视图"
                                } else {
                                    "● Live 3D View"
                                };
                                let badge = if is_live_sc { "LIVE" } else { "" };
                                let mut btn = view.widget(cx, ids!(leaf_btn));
                                btn.set_text(cx, lbl);
                                script_apply_eval!(cx, btn, { draw_bg +: { on: #(on) light: #(light) } });
                                let mut l = view.widget(cx, ids!(leaf_lbl));
                                l.set_text(cx, lbl);
                                script_apply_eval!(cx, l, { draw_text +: { on: #(on) tone: #(tone) light: #(light) } });
                                let mut b = view.widget(cx, ids!(leaf_badge));
                                b.set_text(cx, badge);
                                script_apply_eval!(cx, b, { draw_text +: { tone: #(tone) light: #(light) } });
                                view.draw_all(cx, scope);
                            }
                            BrowserTreeRow::FrozenSkill { sc_idx } => {
                                let Some(sc) = self.scenarios.get(*sc_idx) else {
                                    continue;
                                };
                                let view = list.item(cx, item_id, id!(ChildRow));
                                let (lbl, badge, tone) = match &sc.frozen {
                                    Some(f) if f.passed => {
                                        let arch = if f.architecture.contains("l2") {
                                            "L2"
                                        } else {
                                            "L1"
                                        };
                                        let gate = match (f.gate_passed_count, f.gate_trials) {
                                            (Some(p), Some(n)) => format!("{p}/{n}"),
                                            _ => "✓".into(),
                                        };
                                        (
                                            if zh {
                                                format!("★ 冻结技能 · {arch}")
                                            } else {
                                                format!("★ Frozen · {arch}")
                                            },
                                            gate,
                                            1.0,
                                        )
                                    }
                                    _ => (
                                        if zh {
                                            "◐ 草稿技能".into()
                                        } else {
                                            "◐ Draft Skill".into()
                                        },
                                        String::new(),
                                        2.0,
                                    ),
                                };
                                let mut btn = view.widget(cx, ids!(leaf_btn));
                                btn.set_text(cx, &lbl);
                                script_apply_eval!(cx, btn, { draw_bg +: { on: 0.0 light: #(light) } });
                                let mut l = view.widget(cx, ids!(leaf_lbl));
                                l.set_text(cx, &lbl);
                                script_apply_eval!(cx, l, { draw_text +: { on: 0.0 tone: #(tone) light: #(light) } });
                                let mut b = view.widget(cx, ids!(leaf_badge));
                                b.set_text(cx, &badge);
                                script_apply_eval!(cx, b, { draw_text +: { tone: #(tone) light: #(light) } });
                                view.draw_all(cx, scope);
                            }
                            BrowserTreeRow::HistoryRun { sc_idx, leaf } => {
                                let view = list.item(cx, item_id, id!(ChildRow));
                                let active = !self.in_live_mode
                                    && *sc_idx == self.selected
                                    && self.selected_history_dir.as_deref()
                                        == Some(leaf.dir.as_path());
                                let on = if active { 1.0 } else { 0.0 };
                                let tone = leaf.outcome.tone();
                                let lbl = format!(
                                    "{} #{} · {}",
                                    leaf.outcome.symbol(),
                                    leaf.run_number,
                                    leaf.short_meta
                                );
                                let badge = match leaf.outcome {
                                    RunOutcome::Passed => {
                                        if zh { "通过" } else { "Pass" }
                                    }
                                    RunOutcome::Failed | RunOutcome::Error => {
                                        if zh { "失败" } else { "Fail" }
                                    }
                                    RunOutcome::Stopped => {
                                        if zh { "已停" } else { "Stop" }
                                    }
                                    RunOutcome::Unscored => "",
                                };
                                let mut btn = view.widget(cx, ids!(leaf_btn));
                                btn.set_text(cx, &lbl);
                                script_apply_eval!(cx, btn, { draw_bg +: { on: #(on) light: #(light) } });
                                let mut l = view.widget(cx, ids!(leaf_lbl));
                                l.set_text(cx, &lbl);
                                script_apply_eval!(cx, l, { draw_text +: { on: #(on) tone: #(tone) light: #(light) } });
                                let mut b = view.widget(cx, ids!(leaf_badge));
                                b.set_text(cx, badge);
                                script_apply_eval!(cx, b, { draw_text +: { tone: #(tone) light: #(light) } });
                                view.draw_all(cx, scope);
                            }
                        }
                    }
                }
            }
        }
        DrawStep::done()
    }
}
