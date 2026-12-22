//! Native AISLE Studio workspace pane for the Dora 1.1.0 Atomic Skill Factory & Full-Auto Gate RSI.
//!
//! Lets operators run end-to-end Gate RSI (Codex / Antigravity explore trajectory -> distill into
//! 5-node atomic Dora 1.1.0 services -> multi-trial same-sim Gate >= ratio -> auto-freeze),
//! browse physics scenarios & frozen Dora Skill Packages, scrub 640×400 3D videos and keyframes,
//! inspect anti-cheat audited pure-Rust `skill_node.rs` + `dataflow.yml` + `gate_report.json`,
//! Gate-verify frozen skills offline (0 LLM calls), export 2× MP4 videos, and author/import scenes.

use crate::metal_replay_view::{MetalReplayAction, MetalReplayViewWidgetExt};
use crate::replay_scrubber::{ReplayCursor, ReplayScrubberAction};
use crate::run_gpu;
use dorobot_nexus_native::LiveSceneFrame;
use dorobot_studio_core::{
    api::dora_factory::{self, DoraScenarioSummary, ScenarioSource},
    i18n, runtime,
    ui::frame::{self, Themed},
};
use dorobot_studio_plugin::*;
use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Command},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

const AGENT_CHOICES: [&str; 4] = ["codex", "agy", "claude", "octos"];
const ARCH_CHOICES: [&str; 2] = ["l2", "l1"];
const PERC_CHOICES: [&str; 3] = ["rust", "vlm-dryrun", "vlm"];
const TARGET_CHOICES: [&str; 3] = ["sim", "real-nano-mock", "real-nano"];

fn humanize_predicates_summary(preds: &[String], zh: bool) -> String {
    if preds.is_empty() {
        return if zh {
            "无障碍碰撞 + 轮地稳定".to_owned()
        } else {
            "zero collisions + wheel stability".to_owned()
        };
    }
    let mut placed_n = 0usize;
    let mut zero_contacts = false;
    let mut wheel_ok = false;
    let mut other: Vec<&str> = Vec::new();
    for p in preds {
        let lc = p.to_ascii_lowercase();
        if lc.ends_with("_placed") || lc.contains("on_surface") || lc.contains("placed") {
            placed_n += 1;
        } else if lc.contains("zero_obstacle") || lc.contains("zero_contact") || lc.contains("collision") {
            zero_contacts = true;
        } else if lc.contains("upright") || lc.contains("wheel") || lc.contains("guard") {
            wheel_ok = true;
        } else {
            other.push(p.as_str());
        }
    }
    let mut parts = Vec::new();
    if placed_n > 0 {
        parts.push(if zh {
            format!("{placed_n} 项物体放置验收")
        } else {
            format!("{placed_n} object placement checks")
        });
    }
    if zero_contacts {
        parts.push(if zh {
            "无障碍碰撞".to_owned()
        } else {
            "zero obstacle collisions".to_owned()
        });
    }
    if wheel_ok {
        parts.push(if zh {
            "轮地平衡稳定".to_owned()
        } else {
            "wheel stability".to_owned()
        });
    }
    for o in other.iter().take(2) {
        parts.push((*o).to_owned());
    }
    if other.len() > 2 {
        parts.push(if zh {
            format!("等 {} 项规则", preds.len())
        } else {
            format!("+{} more", other.len() - 2)
        });
    }
    if zh {
        parts.join(" + ")
    } else {
        parts.join(" + ")
    }
}

script_mod! {
    use mod.prelude.widgets.*
    use mod.widgets.*
    mod.widgets.DoraFactoryPaneBase = #(DoraFactoryPane::register_widget(vm))
    let Card = mod.widgets.ux.Card{padding:14.0 spacing:8.0 flow:Down draw_bg +:{light:mod.widgets.ux.LIGHT border_radius:6.0}}
    let Bar = View{width:Fill height:Fit flow:Right spacing:6 align:Align{y:0.5}}
    let Section = Label{width:Fill text:"" draw_text +:{text_style:mod.widgets.ux.TEXT_META{}}}
    let Title = Label{width:Fill text:"" draw_text +:{text_style:mod.widgets.ux.TEXT_TITLE{}}}
    let Body = Label{width:Fill max_lines:0 text:""}
    let Field = TextInput{width:Fill height:32}
    let Tool = mod.widgets.ux.ToolButton{height:32 min_height:32}
    let IconBtn = mod.widgets.ux.IconButton{width:32 height:32 min_height:32}
    let StopIconBtn = mod.widgets.ux.StopIconButton{width:36 height:34 min_height:34}

    mod.widgets.DoraFactoryPane = set_type_default() do mod.widgets.DoraFactoryPaneBase{
        width:Fill height:Fill flow:Right spacing:12
        df_left := Card{width:396 height:Fill padding:0
            df_left_scroll := ScrollYView{width:Fill height:Fill flow:Down padding:Inset{left:10 right:10 top:8 bottom:8} spacing:4
                scroll_bars +:{scroll_bar_y +:{bar_size:8.0 bar_side_margin:2.0}}
                Bar{
                    df_title := Title{width:Fill text:"Dora Skill Factory"}
                    df_refresh := IconBtn{a11y_name:"Refresh task & skill list" draw_icon.svg:crate_resource("self:resources/modeling/refresh.svg")}
                }
                df_summary := Body{max_lines:2 text:""}
                df_task_sec := Section{text:"1. Task & Scene (synced with main workflow)"}
                Bar{
                    df_scenario_choice := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
                }
                Bar{
                    df_edit_task_btn := Tool{width:Fill text:"Edit / New in Task"}
                    df_open_folder := IconBtn{a11y_name:"Open frozen skill folder" draw_icon.svg:crate_resource("self:resources/modeling/folder.svg")}
                }
                df_arena_sec := Section{text:"2. Metal Physics Arena"}
                Bar{
                    df_arena_url := Field{text:"http://127.0.0.1:8766" empty_text:"http://127.0.0.1:8766"}
                    df_check_arena := IconBtn{a11y_name:"Check Metal physics arena status" draw_icon.svg:crate_resource("self:resources/modeling/pulse.svg")}
                    df_start_arena := IconBtn{a11y_name:"Start Metal physics arena" draw_icon.svg:crate_resource("self:resources/modeling/play.svg")}
                }
                df_arena_status := Body{max_lines:2 text:""}
                df_gate_sec := Section{text:"3. Auto-RSI & Gate Verification"}
                Bar{
                    df_agent_lbl := Section{width:Fit text:"Agent"}
                    df_rsi_agent := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
                }
                Bar{
                    df_arch_lbl := Section{width:Fit text:"Arch"}
                    df_arch_choice := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
                }
                Bar{
                    df_perc_choice := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
                    df_target_choice := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
                }
                Bar{spacing:6
                    df_trials_lbl := Section{width:Fit text:"Trials"}
                    df_gate_trials := Field{width:44 text:"5" empty_text:"5"}
                    df_ratio_lbl := Section{width:Fit text:"Pass %"}
                    df_gate_ratio := Field{width:44 text:"80" empty_text:"80"}
                    df_perturb_lbl := Section{width:Fit text:"±cm"}
                    df_gate_perturb := Field{width:44 text:"2" empty_text:"2"}
                }
                Bar{
                    df_rsi_btn := mod.widgets.ux.PrimaryButton{width:Fill height:34 min_height:34 text:"Run Auto-RSI"}
                    df_stop_btn := StopIconBtn{a11y_name:"Stop active Auto-RSI or Gate job" draw_icon.svg:crate_resource("self:resources/modeling/stop.svg")}
                }
                Bar{
                    df_replay_btn := Tool{width:Fill height:30 min_height:30 text:"Verify Gate (N trials)"}
                    df_codex_btn := Tool{width:Fill height:30 min_height:30 text:"Direct Agent Loop"}
                }
                df_mp4_bar := Bar{visible:false
                    df_mp4_btn := Tool{width:Fill text:"Export 2× MP4"}
                    df_open_mp4 := Tool{width:Fill text:"Play MP4"}
                }
                df_status := Body{visible:false max_lines:2 text:""}
                df_judge_sec := Section{text:"Physical Judge & Verification"}
                df_metrics := Body{max_lines:4 text_overflow:Ellipsis text:""}
                df_instr_sec := Section{text:"Task Instruction"}
                df_instruction := Body{max_lines:3 text_overflow:Ellipsis text:""}
            }
        }
        df_right := Card{width:Fill height:Fill spacing:8
            Bar{
                df_tab_video := Tool{text:"Video & Keyframes"}
                df_tab_code := Tool{text:"Dora Skill Code"}
                df_tab_log := Tool{text:"Live Run Log"}
                df_right_meta := Section{width:Fill max_lines:1 text_overflow:Ellipsis text:""}
            }
            df_video_panel := View{width:Fill height:Fill flow:Down spacing:8
                df_kf_bar := Bar{
                    df_kf_0 := Tool{text:"Start"}
                    df_kf_1 := Tool{text:"Mid"}
                    df_kf_2 := Tool{text:"Final"}
                    df_kf_3 := Tool{text:"Top-down"}
                    df_kf_4 := Tool{text:"Robot Head"}
                }
                df_video_hint := Body{visible:false max_lines:3 text:""}
                df_replay := MetalReplayView{width:Fill height:Fill show_scrubber:true compact_cam_labels:false}
            }
            df_code_panel := ScrollYView{visible:false width:Fill height:Fill flow:Down padding:8
                df_code_text := Body{max_lines:0 text:""}
            }
            df_log_panel := ScrollYView{visible:false width:Fill height:Fill flow:Down padding:8
                df_log_text := Body{max_lines:0 text:"No Dora Factory run started yet."}
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DoraFactoryAction {
    #[default]
    None,
    JobFinished,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum RightTab {
    #[default]
    Video,
    Code,
    Log,
}

enum RunnerMsg {
    Log(String),
    LiveStatus(String),
    LiveGpuFrame(Box<LiveSceneFrame>),
    Arena(Result<String, String>),
    Finished { ok: bool, summary: String },
}

#[derive(Script, ScriptHook, Widget)]
pub struct DoraFactoryPane {
    #[deref]
    view: View,
    #[rust]
    loaded: bool,
    #[rust]
    theme_rev: u64,
    #[rust]
    lang_rev: u64,
    #[rust]
    scenarios: Vec<DoraScenarioSummary>,
    #[rust]
    selected: usize,
    #[rust]
    right_tab: RightTab,
    #[rust]
    rsi_agent_idx: usize,
    #[rust]
    arch_idx: usize,
    #[rust]
    perc_idx: usize,
    #[rust]
    target_idx: usize,
    #[rust]
    last_catalog_sync: Option<Instant>,
    #[rust]
    last_synced_scene_id: Option<String>,
    #[rust]
    arena_status: String,
    #[rust]
    status_note: String,
    #[rust]
    log_lines: Vec<String>,
    #[rust]
    running: bool,
    #[rust]
    active_child: Arc<Mutex<Option<Child>>>,
    #[rust]
    cancel_flag: Arc<AtomicBool>,
    #[rust]
    rx: Option<mpsc::Receiver<RunnerMsg>>,
    #[rust]
    cursor: ReplayCursor,
    #[rust]
    cursor_key: Option<(String, usize)>,
    #[rust]
    shown_frame: Option<PathBuf>,
    #[rust]
    pinned_keyframe: Option<(String, PathBuf)>,
    #[rust]
    cached_code_id: Option<String>,
    #[rust]
    cached_code_text: String,
    #[rust]
    live_gpu_frame: Option<LiveSceneFrame>,
    #[rust]
    live_caption: String,
    #[rust]
    arena_preview_bridge: run_gpu::ArenaLiveBridge,
    #[rust]
    cached_preview_key: Option<PathBuf>,
    #[rust]
    cached_preview_frame: Option<LiveSceneFrame>,
    #[rust]
    pending_job_finished: bool,
}

impl DoraFactoryPane {
    fn studio_root(&self) -> PathBuf {
        runtime::root()
    }

    fn current(&self) -> Option<&DoraScenarioSummary> {
        self.scenarios.get(self.selected)
    }

    fn find_scenario_for_active_scene(
        scenarios: &[DoraScenarioSummary],
        scene: &dorobot_studio_core::studio_state::ActiveSceneRef,
    ) -> Option<usize> {
        let s_name = scene.name.trim().to_ascii_lowercase();
        let s_id = scene.id.trim().to_ascii_lowercase();
        // Priority 1: Active Studio task bound to this exact scene name.
        if !s_name.is_empty() {
            if let Some(pos) = scenarios.iter().position(|sc| {
                sc.source == ScenarioSource::ActiveStudioTask
                    && sc
                        .scene_name
                        .as_deref()
                        .is_some_and(|n| n.trim().eq_ignore_ascii_case(&s_name))
            }) {
                return Some(pos);
            }
            // Priority 2: Saved Studio task bound to this exact scene name.
            if let Some(pos) = scenarios.iter().position(|sc| {
                sc.scene_name
                    .as_deref()
                    .is_some_and(|n| n.trim().eq_ignore_ascii_case(&s_name))
            }) {
                return Some(pos);
            }
        }
        // Priority 3: Known built-in TidyBot scenes -> exact matching verified TidyBot scenario.
        let tidy_match = match s_id.as_str() {
            "scene-tidy01" => Some("07_tidybot_living_room_sort"),
            "scene-tidy02" => Some("tidybot_01_laundry_sort"),
            "scene-tidy03" => Some("tidybot_02_toys_table_box"),
            "scene-tidy04" => Some("tidybot_03_three_shelves"),
            "scene-tidy05" => Some("tidybot_04_clothes_bags_snacks"),
            "scene-tidy06" => Some("tidybot_05_recycling_trash_utensils"),
            "scene-tidy07" => Some("tidybot_06_study_bedroom_drawer"),
            "scene-tidy08" => Some("tidybot_07_wardrobe_5way"),
            "scene-tidy09" => Some("tidybot_08_full_5way_sort"),
            _ if s_name.contains("tidybot") => Some("07_tidybot_living_room_sort"),
            _ => None,
        };
        if let Some(target_sid) = tidy_match {
            if let Some(pos) = scenarios.iter().position(|sc| sc.id == target_sid) {
                return Some(pos);
            }
        }
        None
    }

    fn reload_catalog(&mut self, cx: &mut Cx, keep_id: Option<&str>) {
        let root = self.studio_root();
        let aisle_root = runtime::user_data().join("aisle");
        let prev_id = keep_id
            .map(str::to_owned)
            .or_else(|| self.current().map(|s| s.id.clone()));
        self.scenarios =
            dora_factory::list_unified_tasks_and_demos(&root, &aisle_root).unwrap_or_default();
        self.last_catalog_sync = Some(Instant::now());
        if let Some(id) = keep_id {
            if let Some(pos) = self.scenarios.iter().position(|s| s.id == id) {
                self.selected = pos;
            } else {
                self.selected = 0;
            }
        } else if let Some(active_scene) =
            dorobot_studio_core::studio_state::active_editor_scene()
        {
            let scene_changed = self.last_synced_scene_id.as_deref() != Some(active_scene.id.as_str());
            if scene_changed {
                self.last_synced_scene_id = Some(active_scene.id.clone());
                if let Some(pos) = Self::find_scenario_for_active_scene(&self.scenarios, &active_scene)
                {
                    self.selected = pos;
                } else if let Some(id) = prev_id {
                    self.selected = self.scenarios.iter().position(|s| s.id == id).unwrap_or(0);
                } else {
                    self.selected = 0;
                }
            } else if let Some(id) = prev_id {
                self.selected = self.scenarios.iter().position(|s| s.id == id).unwrap_or(0);
            } else {
                self.selected = 0;
            }
        } else if let Some(id) = prev_id {
            if let Some(pos) = self.scenarios.iter().position(|s| s.id == id) {
                self.selected = pos;
            } else {
                self.selected = 0;
            }
        } else {
            self.selected = 0;
        }
        self.cached_code_id = None;
        self.view.metal_replay_view(cx, ids!(df_replay)).clear_gpu_frames();
        self.cached_preview_key = None;
        self.cached_preview_frame = None;
        self.shown_frame = None;
        self.pinned_keyframe = None;
        self.cursor_key = None;
        self.populate_dropdowns(cx);
    }

    fn populate_dropdowns(&mut self, cx: &mut Cx) {
        let zh = i18n::language() == i18n::Language::Chinese;
        let labels: Vec<String> = if self.scenarios.is_empty() {
            vec![if zh {
                "请先在「任务」页创建或绑定任务".into()
            } else {
                "Create or bind a task in Task first".into()
            }]
        } else {
            self.scenarios
                .iter()
                .map(|s| {
                    let friendly = dorobot_studio_core::api::skill_registry::friendly_scenario_title(
                        &s.id, &s.title, zh,
                    );
                    let badge = match &s.frozen {
                        Some(f) if f.passed && f.verification_tier == "gate-verified" => {
                            if let (Some(p), Some(n)) = (f.gate_passed_count, f.gate_trials) {
                                if zh {
                                    format!("✓ 已验证 ({p}/{n})")
                                } else {
                                    format!("✓ Verified ({p}/{n})")
                                }
                            } else if zh {
                                "✓ 已验证".to_owned()
                            } else {
                                "✓ Verified".to_owned()
                            }
                        }
                        Some(f) if f.passed => {
                            if zh {
                                "✓ 单次通过".to_owned()
                            } else {
                                "✓ Passed".to_owned()
                            }
                        }
                        Some(f) if f.verification_tier == "draft-unverified" => {
                            if zh {
                                "○ 草稿".to_owned()
                            } else {
                                "○ Draft".to_owned()
                            }
                        }
                        Some(_) => "!".to_owned(),
                        None => "○".to_owned(),
                    };
                    let origin = match (s.source, zh) {
                        (ScenarioSource::ActiveStudioTask, true) => "★ 当前任务 · ",
                        (ScenarioSource::ActiveStudioTask, false) => "★ Active · ",
                        (ScenarioSource::SavedStudioTask, true) => "我的任务 · ",
                        (ScenarioSource::SavedStudioTask, false) => "My Task · ",
                        (ScenarioSource::BuiltinDemo, true) => "示例 · ",
                        (ScenarioSource::BuiltinDemo, false) => "Example · ",
                    };
                    format!("{badge} · {origin}{friendly}")
                })
                .collect()
        };
        let dd = self.view.drop_down(cx, ids!(df_scenario_choice));
        dd.set_labels(cx, labels);
        if !self.scenarios.is_empty() {
            dd.set_selected_item(cx, self.selected.min(self.scenarios.len() - 1));
        }

        let agent_labels: Vec<String> = vec![
            "Codex (codex)".into(),
            "Antigravity (agy)".into(),
            "Claude Code (claude)".into(),
            "Octos (octos)".into(),
        ];
        let add = self.view.drop_down(cx, ids!(df_rsi_agent));
        add.set_labels(cx, agent_labels);
        add.set_selected_item(cx, self.rsi_agent_idx.min(AGENT_CHOICES.len() - 1));

        let arch_labels: Vec<String> = if zh {
            vec![
                "L2 组合技能节点 (零编译 · PoseTree)".into(),
                "L1 单体技能节点 (传统 Rust)".into(),
            ]
        } else {
            vec![
                "L2 Composable Nodes (Zero-Compile · PoseTree)".into(),
                "L1 Monolithic Skill (Legacy Rust)".into(),
            ]
        };
        let arch_dd = self.view.drop_down(cx, ids!(df_arch_choice));
        arch_dd.set_labels(cx, arch_labels);
        arch_dd.set_selected_item(cx, self.arch_idx.min(ARCH_CHOICES.len() - 1));

        let perc_labels: Vec<String> = if zh {
            vec![
                "感知: 纯 Rust RGB".into(),
                "感知: VLM 协议自检".into(),
                "感知: dorobot VLM".into(),
            ]
        } else {
            vec![
                "Vision: Pure Rust RGB".into(),
                "Vision: VLM Dry-Run".into(),
                "Vision: dorobot VLM".into(),
            ]
        };
        let perc_dd = self.view.drop_down(cx, ids!(df_perc_choice));
        perc_dd.set_labels(cx, perc_labels);
        perc_dd.set_selected_item(cx, self.perc_idx.min(PERC_CHOICES.len() - 1));

        let target_labels: Vec<String> = if zh {
            vec![
                "目标: Nexus 仿真".into(),
                "目标: Nano 真机干跑".into(),
                "目标: Nano 真机 USB".into(),
            ]
        } else {
            vec![
                "Target: Nexus Sim".into(),
                "Target: Real Nano Dry-Run".into(),
                "Target: Real Nano USB".into(),
            ]
        };
        let tgt_dd = self.view.drop_down(cx, ids!(df_target_choice));
        tgt_dd.set_labels(cx, target_labels);
        tgt_dd.set_selected_item(cx, self.target_idx.min(TARGET_CHOICES.len() - 1));
    }

    fn is_l2_selected(&self) -> bool {
        self.arch_idx == 0
    }

    fn selected_perception_mode(&self) -> &'static str {
        PERC_CHOICES.get(self.perc_idx).copied().unwrap_or("rust")
    }

    fn selected_execution_target(&self) -> &'static str {
        TARGET_CHOICES.get(self.target_idx).copied().unwrap_or("sim")
    }

    fn read_gate_args(&self, cx: &mut Cx) -> (String, usize, f64, f64) {
        let agent = AGENT_CHOICES
            .get(self.rsi_agent_idx)
            .copied()
            .unwrap_or("codex")
            .to_owned();
        let trials = self
            .view
            .text_input(cx, ids!(df_gate_trials))
            .text()
            .trim()
            .parse::<usize>()
            .unwrap_or(5)
            .clamp(1, 50);
        let ratio_pct = self
            .view
            .text_input(cx, ids!(df_gate_ratio))
            .text()
            .trim()
            .parse::<f64>()
            .unwrap_or(80.0);
        let ratio = if ratio_pct > 1.0 {
            (ratio_pct / 100.0).clamp(0.01, 1.0)
        } else {
            ratio_pct.clamp(0.01, 1.0)
        };
        let perturb_cm = self
            .view
            .text_input(cx, ids!(df_gate_perturb))
            .text()
            .trim()
            .parse::<f64>()
            .unwrap_or(2.0)
            .clamp(0.0, 20.0);
        (agent, trials, ratio, perturb_cm / 100.0)
    }

    fn spawn_arena_probe(&mut self, cx: &mut Cx) {
        let url = self.view.text_input(cx, ids!(df_arena_url)).text();
        let (tx, rx) = mpsc::channel();
        // Reuse existing channel only if no active job is streaming.
        if !self.running {
            self.rx = Some(rx);
            std::thread::spawn(move || {
                let res = dora_factory::probe_arena_health(&url);
                let _ = tx.send(RunnerMsg::Arena(res));
                SignalToUI::set_ui_signal();
            });
        }
    }

    fn spawn_orchestrate_job(&mut self, cx: &mut Cx, label: String, extra_args: Vec<String>) {
        if self.running {
            return;
        }
        let arena_url = self.view.text_input(cx, ids!(df_arena_url)).text();
        let root = self.studio_root();
        let arg_refs: Vec<&str> = extra_args.iter().map(String::as_str).collect();
        let mut cmd = dora_factory::build_orchestrate_command(&root, &arena_url, &arg_refs);

        self.running = true;
        // Stay on Video tab so the operator immediately sees native Metal GPU 3D simulation;
        // they can switch to Live Run Log at any time.
        self.right_tab = RightTab::Video;
        self.live_gpu_frame = None;
        self.live_caption = label.clone();
        self.shown_frame = None;
        self.cancel_flag.store(false, Ordering::SeqCst);
        self.log_lines.clear();
        self.log_lines.push(format!("[studio] Starting {label} on {arena_url} ..."));
        self.status_note = format!("Running · {label}");

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let child_slot = Arc::clone(&self.active_child);
        let cancel_flag = Arc::clone(&self.cancel_flag);
        let poll_arena_url = arena_url.clone();
        let auto_start_root = root.clone();

        std::thread::spawn(move || {
            // Zero-setup UX: automatically start the Metal physics arena if it isn't running yet!
            if dora_factory::probe_arena_health(&poll_arena_url).is_err() {
                let _ = tx.send(RunnerMsg::LiveStatus(
                    "正在自动启动 Metal 3D 物理考场 (nano_sim_server)...".into(),
                ));
                let _ = tx.send(RunnerMsg::Log(format!(
                    "[studio] Arena offline at {poll_arena_url} — auto-starting nano_sim_server..."
                )));
                SignalToUI::set_ui_signal();
                if let Ok(mut arena_cmd) =
                    dora_factory::build_start_arena_command(&auto_start_root, &poll_arena_url)
                {
                    let _ = arena_cmd.spawn();
                    let wait_t0 = Instant::now();
                    while wait_t0.elapsed() < Duration::from_secs(12) {
                        if cancel_flag.load(Ordering::SeqCst) {
                            break;
                        }
                        if let Ok(info) = dora_factory::probe_arena_health(&poll_arena_url) {
                            let _ = tx.send(RunnerMsg::Arena(Ok(info)));
                            let _ = tx.send(RunnerMsg::Log(format!(
                                "[studio] Metal physics arena ready at {poll_arena_url}"
                            )));
                            SignalToUI::set_ui_signal();
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    let _ = tx.send(RunnerMsg::Finished {
                        ok: false,
                        summary: format!("Failed to launch pure-Rust dora_skill_factory: {e}"),
                    });
                    SignalToUI::set_ui_signal();
                    return;
                }
            };
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();
            if let Ok(mut guard) = child_slot.lock() {
                *guard = Some(child);
            }

            // Poll native Metal GPU `LiveSceneFrame` poses from `nano_sim_server` (`GET /scene/frame`)
            // at ~15 FPS with ZERO CPU software rasterization!
            let watcher_stop = Arc::new(AtomicBool::new(false));
            let watcher_done = Arc::clone(&watcher_stop);
            let tx_gpu = tx.clone();
            let gpu_thread = std::thread::spawn(move || {
                let mut cached_env = None;
                let mut last_sent: Option<(u64, u64)> = None;
                while !watcher_done.load(Ordering::SeqCst) {
                    if let Some(frame) = run_gpu::fetch_scene_frame_http(&poll_arena_url, &mut cached_env) {
                        let key = (frame.env_id, frame.tick);
                        if last_sent != Some(key) {
                            last_sent = Some(key);
                            let _ = tx_gpu.send(RunnerMsg::LiveGpuFrame(Box::new(frame)));
                            SignalToUI::set_ui_signal();
                        }
                    }
                    std::thread::sleep(Duration::from_millis(65));
                }
            });

            let tx_err = tx.clone();
            let err_thread = stderr.map(|err| {
                std::thread::spawn(move || {
                    for line in BufReader::new(err).lines().map_while(Result::ok) {
                        let _ = tx_err.send(RunnerMsg::Log(line));
                        SignalToUI::set_ui_signal();
                    }
                })
            });
            if let Some(out) = stdout {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if line.starts_with("[rsi] ")
                        || line.starts_with("[arena] ")
                        || line.starts_with("[agent:")
                    {
                        let _ = tx.send(RunnerMsg::LiveStatus(line.clone()));
                    }
                    let _ = tx.send(RunnerMsg::Log(line));
                    SignalToUI::set_ui_signal();
                }
            }
            watcher_stop.store(true, Ordering::SeqCst);
            let _ = gpu_thread.join();
            if let Some(handle) = err_thread {
                let _ = handle.join();
            }
            let status = child_slot
                .lock()
                .ok()
                .and_then(|mut g| g.take())
                .and_then(|mut c| c.wait().ok());
            let cancelled = cancel_flag.load(Ordering::SeqCst);
            let ok = !cancelled && status.is_some_and(|s| s.success());
            let summary = if cancelled {
                format!("Stopped · {label}")
            } else if ok {
                format!("Completed · {label}")
            } else {
                format!(
                    "Failed (exit {:?}) · {label}",
                    status.and_then(|s| s.code())
                )
            };
            let _ = tx.send(RunnerMsg::Finished { ok, summary });
            SignalToUI::set_ui_signal();
        });
    }

    fn stop_active_job(&mut self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.active_child.lock() {
            if let Some(child) = guard.as_mut() {
                #[cfg(unix)]
                {
                    let pgid = child.id() as i32;
                    if pgid > 0 {
                        let _ = std::process::Command::new("/bin/kill")
                            .args(["-TERM", &format!("-{pgid}")])
                            .status();
                    }
                }
                let _ = child.kill();
            }
        }
    }

    fn drain_messages(&mut self, cx: &mut Cx) {
        let mut finished = false;
        let mut need_reload = false;
        if let Some(rx) = &self.rx {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    RunnerMsg::Log(line) => {
                        self.log_lines.push(line);
                        if self.log_lines.len() > 260 {
                            let drop_n = self.log_lines.len() - 260;
                            self.log_lines.drain(0..drop_n);
                        }
                    }
                    RunnerMsg::LiveStatus(s) => {
                        self.live_caption = s.clone();
                        self.status_note = s;
                    }
                    RunnerMsg::LiveGpuFrame(frame) => {
                        self.live_gpu_frame = Some(*frame);
                    }
                    RunnerMsg::Arena(res) => match res {
                        Ok(ok) => self.arena_status = ok,
                        Err(err) => self.arena_status = err,
                    },
                    RunnerMsg::Finished { ok, summary } => {
                        self.running = false;
                        self.live_gpu_frame = None;
                        self.status_note = summary.clone();
                        self.log_lines.push(format!("[studio] {summary}"));
                        finished = true;
                        need_reload = ok;
                    }
                }
            }
        }
        if finished {
            self.rx = None;
            self.pending_job_finished = true;
            if need_reload {
                self.reload_catalog(cx, None);
                self.right_tab = RightTab::Video;
            }
        }
    }

    fn sync_theme_and_lang(&mut self, cx: &mut Cx) {
        let light = frame::light_mode();
        let theme_rev = frame::theme_revision();
        if self.theme_rev != theme_rev {
            for (id, kind) in [
                (ids!(df_left) as &[LiveId], Themed::Bg),
                (ids!(df_right), Themed::Bg),
                (ids!(df_scenario_choice), Themed::Bg),
                (ids!(df_rsi_agent), Themed::Bg),
                (ids!(df_arch_choice), Themed::Bg),
                (ids!(df_perc_choice), Themed::Bg),
                (ids!(df_target_choice), Themed::Bg),
                (ids!(df_refresh), Themed::Both),
                (ids!(df_edit_task_btn), Themed::Both),
                (ids!(df_check_arena), Themed::Both),
                (ids!(df_start_arena), Themed::Both),
                (ids!(df_replay_btn), Themed::Both),
                (ids!(df_codex_btn), Themed::Both),
                (ids!(df_mp4_btn), Themed::Both),
                (ids!(df_open_folder), Themed::Both),
                (ids!(df_open_mp4), Themed::Both),
                (ids!(df_tab_video), Themed::Both),
                (ids!(df_tab_code), Themed::Both),
                (ids!(df_tab_log), Themed::Both),
                (ids!(df_kf_0), Themed::Both),
                (ids!(df_kf_1), Themed::Both),
                (ids!(df_kf_2), Themed::Both),
                (ids!(df_kf_3), Themed::Both),
                (ids!(df_kf_4), Themed::Both),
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
                ids!(df_refresh) as &[LiveId],
                ids!(df_open_folder),
                ids!(df_check_arena),
                ids!(df_start_arena),
            ] {
                frame::sync_icon_button(cx, &self.view.widget(cx, id), light);
            }
            self.theme_rev = theme_rev;
        }
        let lang_rev = i18n::language_revision();
        if self.lang_rev != lang_rev {
            self.lang_rev = lang_rev;
            self.populate_dropdowns(cx);
        }
    }

    pub fn sync(&mut self, cx: &mut Cx) {
        if !self.loaded {
            self.loaded = true;
            // Sync initial outer-agent choice with Studio's unified `agent_profile.json`.
            if let Some(raw) =
                std::fs::read(dorobot_studio_core::runtime::user_data().join("agent_profile.json")).ok()
            {
                if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&raw) {
                    self.rsi_agent_idx = match val["runtime"].as_str() {
                        Some("antigravity") => 1,
                        Some("claude_code") => 2,
                        Some("octos") => 3,
                        _ => 0,
                    };
                }
            }
            let pending = dorobot_studio_core::studio_state::take_pending_dora_factory_scenario();
            self.reload_catalog(cx, pending.as_deref());
            self.spawn_arena_probe(cx);
        } else if let Some(pending) =
            dorobot_studio_core::studio_state::take_pending_dora_factory_scenario()
        {
            self.reload_catalog(cx, Some(&pending));
        } else if !self.running {
            let scene_changed = dorobot_studio_core::studio_state::active_editor_scene()
                .is_some_and(|sc| self.last_synced_scene_id.as_deref() != Some(sc.id.as_str()));
            if scene_changed
                || self
                    .last_catalog_sync
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(4))
            {
                // Automatically stay in sync whenever the user switches Scene in 2 Scene or edits a Task.
                self.reload_catalog(cx, None);
            }
        }
        self.drain_messages(cx);
        self.sync_theme_and_lang(cx);

        let light = frame::light_mode();
        let zh = i18n::language() == i18n::Language::Chinese;
        let frozen_count = self
            .scenarios
            .iter()
            .filter(|s| s.frozen.as_ref().is_some_and(|f| f.passed))
            .count();
        let summary_text = if zh {
            format!(
                "同步主流程任务与内置示例 · 已验证可用 {frozen_count} / {} 项",
                self.scenarios.len()
            )
        } else {
            format!(
                "Synced with tasks & examples · {frozen_count} / {} verified ready",
                self.scenarios.len()
            )
        };
        self.view.label(cx, ids!(df_title)).set_text(
            cx,
            if zh { "自动学习与验收" } else { "Learn & Verify" },
        );
        self.view.label(cx, ids!(df_summary)).set_text(cx, &summary_text);
        self.view.label(cx, ids!(df_task_sec)).set_text(
            cx,
            if zh {
                "1. 选择任务或示例项目"
            } else {
                "1. Choose Task or Example"
            },
        );
        self.view.label(cx, ids!(df_arena_sec)).set_text(
            cx,
            if zh {
                "2. 3D 物理仿真引擎"
            } else {
                "2. 3D Physics Engine"
            },
        );
        self.view.label(cx, ids!(df_gate_sec)).set_text(
            cx,
            if zh {
                "3. 自动学习与多轮扰动验收"
            } else {
                "3. Auto-Learn & Perturbation Test"
            },
        );
        self.view.label(cx, ids!(df_agent_lbl)).set_text(cx, if zh { "AI 智能体" } else { "AI Agent" });
        self.view.label(cx, ids!(df_arch_lbl)).set_text(cx, if zh { "执行架构" } else { "Arch" });
        self.view
            .widget(cx, ids!(df_perc_choice))
            .set_visible(cx, self.is_l2_selected());
        self.view
            .widget(cx, ids!(df_target_choice))
            .set_visible(cx, self.is_l2_selected());
        self.view.label(cx, ids!(df_trials_lbl)).set_text(cx, if zh { "测试局数" } else { "Trials" });
        self.view.label(cx, ids!(df_ratio_lbl)).set_text(cx, if zh { "通过率%" } else { "Pass %" });
        self.view.label(cx, ids!(df_perturb_lbl)).set_text(cx, if zh { "扰动cm" } else { "±cm" });
        self.view.label(cx, ids!(df_judge_sec)).set_text(
            cx,
            if zh { "验收结果与安全指标" } else { "Verification & Safety" },
        );
        self.view.label(cx, ids!(df_instr_sec)).set_text(
            cx,
            if zh { "任务内容" } else { "Task Summary" },
        );
        self.view.button(cx, ids!(df_edit_task_btn)).set_text(
            cx,
            if zh { "编辑或新建任务…" } else { "Edit / New Task…" },
        );
        self.view.button(cx, ids!(df_rsi_btn)).set_text(
            cx,
            if zh { "一键学习并验收" } else { "Learn & Verify" },
        );
        self.view.button(cx, ids!(df_replay_btn)).set_text(
            cx,
            if zh { "多轮扰动复测" } else { "Re-test (N trials)" },
        );
        self.view.button(cx, ids!(df_codex_btn)).set_text(
            cx,
            if zh { "智能体直接优化" } else { "Agent Optimize" },
        );
        self.view.button(cx, ids!(df_tab_video)).set_text(
            cx,
            if zh { "3D 画面" } else { "3D View" },
        );
        self.view.button(cx, ids!(df_tab_code)).set_text(
            cx,
            if zh { "生成代码" } else { "Generated Code" },
        );
        self.view.button(cx, ids!(df_tab_log)).set_text(
            cx,
            if zh { "运行日志" } else { "Run Log" },
        );

        let arena_online = self.arena_status.starts_with("Online");
        let arena_lbl = if self.arena_status.is_empty() {
            if zh {
                "点击检测图标连接 Metal 物理考场（运行 Auto-RSI 时自动启动）".into()
            } else {
                "Click probe icon to check Metal physics arena (auto-starts on Auto-RSI)".into()
            }
        } else if zh {
            let mut s = self.arena_status.clone();
            s = s.replace("Online · metal · ", "● 在线 · Metal GPU · ");
            s = s.replace("Online · ", "● 在线 · ");
            s = s.replace(" · tick ", " · 仿真步 ");
            if s.starts_with("Offline") || s.contains("Connection refused") {
                "○ 未启动（点击启动图标或「一键 Auto-RSI」自动启动）".into()
            } else {
                s
            }
        } else {
            self.arena_status.clone()
        };
        let arena_col = if arena_online {
            if light > 0.5 { vec4(0.082, 0.502, 0.239, 1.0) } else { vec4(0.204, 0.827, 0.600, 1.0) }
        } else if light > 0.5 {
            vec4(0.294, 0.322, 0.369, 1.0)
        } else {
            vec4(0.784, 0.804, 0.839, 1.0)
        };
        let mut arena_w = self.view.widget(cx, ids!(df_arena_status));
        script_apply_eval!(cx, arena_w, { draw_text +: { color: #(arena_col) } });
        self.view.label(cx, ids!(df_arena_status)).set_text(cx, &arena_lbl);
        self.view
            .button(cx, ids!(df_start_arena))
            .set_enabled(cx, !arena_online && !self.running);
        self.view
            .widget(cx, ids!(df_status))
            .set_visible(cx, !self.status_note.is_empty());
        self.view.label(cx, ids!(df_status)).set_text(cx, &self.status_note);

        let cur = self.current().cloned();
        let has_frozen = cur.as_ref().and_then(|s| s.frozen.as_ref()).is_some();
        let has_mp4 = cur
            .as_ref()
            .and_then(|s| s.frozen.as_ref())
            .and_then(|f| f.mp4_path.as_ref())
            .is_some();
        self.view.widget(cx, ids!(df_mp4_bar)).set_visible(cx, has_mp4);

        for (id, enabled) in [
            (ids!(df_rsi_btn) as &[LiveId], cur.is_some() && !self.running),
            (ids!(df_replay_btn), has_frozen && !self.running),
            (ids!(df_codex_btn), cur.is_some() && !self.running),
            (ids!(df_mp4_btn), has_frozen && !self.running),
            (ids!(df_stop_btn), self.running),
            (ids!(df_open_folder), cur.is_some()),
            (ids!(df_open_mp4), has_mp4),
            (ids!(df_refresh), !self.running),
        ] {
            self.view.button(cx, id).set_enabled(cx, enabled);
        }

        // Left metrics + instruction text
        if let Some(sc) = &cur {
            let summary_instr = dorobot_studio_core::api::skill_registry::friendly_scenario_summary(
                &sc.id, zh,
            )
            .map(str::to_owned)
            .unwrap_or_else(|| sc.instruction.clone());
            self.view
                .label(cx, ids!(df_instruction))
                .set_text(cx, &summary_instr);
            let metrics = if let Some(f) = &sc.frozen {
                let mut lines = Vec::new();
                let verdict = if f.passed {
                    if f.verification_tier == "gate-verified" {
                        if zh { "✓ 已学会并通过多轮验收（可离线运行）" } else { "✓ Learned & Verified (Offline Ready)" }
                    } else if zh {
                        "✓ 单次验收通过（可离线复测）"
                    } else {
                        "✓ Single-run Verified"
                    }
                } else if f.verification_tier == "draft-unverified" {
                    if zh { "○ 草稿（待多轮扰动验收）" } else { "○ Draft (Pending Verification)" }
                } else if zh {
                    "✗ 验收未通过"
                } else {
                    "✗ Verification Failed"
                };
                let tilt_str = f
                    .tilt_deg
                    .map(|t| format!("{t:.2}°"))
                    .unwrap_or_else(|| "-".into());
                if zh {
                    lines.push(format!("{verdict} · 智能体 {}", f.outer_agent));
                    if let (Some(p), Some(n)) = (f.gate_passed_count, f.gate_trials) {
                        let rate = f.gate_pass_rate.unwrap_or(p as f64 / n.max(1) as f64) * 100.0;
                        let req = f.gate_ratio.unwrap_or(0.80) * 100.0;
                        lines.push(format!("扰动大考：{p}/{n} 通过（{rate:.0}% · 门槛 ≥ {req:.0}%）"));
                    }
                    lines.push(format!(
                        "安全性：0 外部依赖 · 障碍碰撞 {} 次 · 最大晃动 {} · 仿真 {:.1} 秒",
                        f.contacts_count, tilt_str, f.sim_time_s
                    ));
                } else {
                    lines.push(format!("{verdict} · agent {}", f.outer_agent));
                    if let (Some(p), Some(n)) = (f.gate_passed_count, f.gate_trials) {
                        let rate = f.gate_pass_rate.unwrap_or(p as f64 / n.max(1) as f64) * 100.0;
                        let req = f.gate_ratio.unwrap_or(0.80) * 100.0;
                        lines.push(format!("Perturbation tests: {p}/{n} ({rate:.0}% · req ≥ {req:.0}%)"));
                    }
                    lines.push(format!(
                        "Safety: 0-LLM offline · {} contacts · peak tilt {} · {:.1}s sim",
                        f.contacts_count, tilt_str, f.sim_time_s
                    ));
                }
                for chk in &f.checks {
                    lines.push(dorobot_studio_core::api::skill_registry::humanize_judge_check(
                        &chk.name,
                        &chk.detail,
                        chk.passed,
                        zh,
                    ));
                }
                lines.join("\n")
            } else if zh {
                let scene_part = sc
                    .scene_name
                    .as_deref()
                    .map(|n| format!("房间：{n} · "))
                    .unwrap_or_default();
                format!(
                    "○ 尚未学习验收 · {scene_part}{} 个物体 · {} 个待操作目标\n验收标准：0 次碰撞 · 机身倾角 < 5.0° · 扰动通过率 ≥ 80%",
                    sc.object_count,
                    sc.dynamic_objects.len()
                )
            } else {
                let scene_part = sc
                    .scene_name
                    .as_deref()
                    .map(|n| format!("Room: {n} · "))
                    .unwrap_or_default();
                format!(
                    "○ Not yet verified · {scene_part}{} objects · {} movable targets\nCriteria: 0 collisions · tilt < 5.0° · pass rate ≥ 80%",
                    sc.object_count,
                    sc.dynamic_objects.len()
                )
            };
            self.view.label(cx, ids!(df_metrics)).set_text(cx, &metrics);
        } else {
            self.view.label(cx, ids!(df_metrics)).set_text(cx, "");
            self.view.label(cx, ids!(df_instruction)).set_text(cx, "");
        }

        // Right tabs visibility & highlights
        for (id, on) in [
            (ids!(df_tab_video) as &[LiveId], self.right_tab == RightTab::Video),
            (ids!(df_tab_code), self.right_tab == RightTab::Code),
            (ids!(df_tab_log), self.right_tab == RightTab::Log),
        ] {
            frame::sync_nav_button(cx, &self.view.widget(cx, id), on, light);
        }
        self.view
            .widget(cx, ids!(df_video_panel))
            .set_visible(cx, self.right_tab == RightTab::Video);
        self.view
            .widget(cx, ids!(df_code_panel))
            .set_visible(cx, self.right_tab == RightTab::Code);
        self.view
            .widget(cx, ids!(df_log_panel))
            .set_visible(cx, self.right_tab == RightTab::Log);

        // Sync Video & Keyframes viewer
        if self.right_tab == RightTab::Video {
            self.sync_video_panel(cx, cur.as_ref(), zh);
        } else if self.right_tab == RightTab::Code {
            self.sync_code_panel(cx, cur.as_ref(), zh);
        } else {
            let text = if self.log_lines.is_empty() {
                if zh {
                    "尚无运行日志。点击左侧「一键 Auto-RSI」全自动探索轨迹并过 Gate，或点击「多轮 Gate 复验」验证已冻结技能。".into()
                } else {
                    "No Dora Factory run started yet. Click Run Auto-RSI or Verify Gate (N trials).".into()
                }
            } else {
                self.log_lines.join("\n")
            };
            self.view.label(cx, ids!(df_log_text)).set_text(cx, &text);
            let light_now = frame::light_mode();
            let meta_col = if light_now > 0.5 { vec4(0.357, 0.384, 0.439, 1.0) } else { vec4(0.659, 0.690, 0.737, 1.0) };
            let mut meta_w = self.view.widget(cx, ids!(df_right_meta));
            script_apply_eval!(cx, meta_w, { draw_text +: { color: #(meta_col) } });
            self.view.label(cx, ids!(df_right_meta)).set_text(
                cx,
                &if zh {
                    format!("共 {} 行日志", self.log_lines.len())
                } else {
                    format!("{} lines", self.log_lines.len())
                },
            );
        }
    }

    fn sync_code_panel(&mut self, cx: &mut Cx, cur: Option<&DoraScenarioSummary>, zh: bool) {
        let Some(sc) = cur else { return };
        let code_cache_key = format!(
            "{}:{}",
            sc.id,
            if self.is_l2_selected() { "l2" } else { "l1" }
        );
        if self.cached_code_id.as_deref() != Some(code_cache_key.as_str()) {
            self.cached_code_id = Some(code_cache_key);
            let mut body = if self.is_l2_selected() {
                dora_factory::read_l2_catalog_preview(&self.studio_root())
            } else {
                String::new()
            };
            if let Some(f) = &sc.frozen {
                body.push_str(&dora_factory::read_skill_source_bundle(f));
            } else {
                body.push_str(&std::fs::read_to_string(&sc.scenario_path).unwrap_or_else(|_| {
                    if zh {
                        "未找到场景定义或冻结技能源码。".into()
                    } else {
                        "No frozen skill source yet.".into()
                    }
                }));
            }
            self.cached_code_text = body;
        }
        self.view
            .label(cx, ids!(df_code_text))
            .set_text(cx, &self.cached_code_text);
        let light_now = frame::light_mode();
        let meta_col = if light_now > 0.5 { vec4(0.357, 0.384, 0.439, 1.0) } else { vec4(0.659, 0.690, 0.737, 1.0) };
        let mut meta_w = self.view.widget(cx, ids!(df_right_meta));
        script_apply_eval!(cx, meta_w, { draw_text +: { color: #(meta_col) } });
        let l2_nodes_n = dora_factory::load_l2_node_catalog(&self.studio_root())
            .map_or(9, |c| c.node_count);
        self.view.label(cx, ids!(df_right_meta)).set_text(
            cx,
            &if self.is_l2_selected() {
                if zh {
                    format!("Dora 1.1.0 L2 · {l2_nodes_n} 个可组合节点 · PoseTree + dorobot VLM + Feetech")
                } else {
                    format!("Dora 1.1.0 L2 · {l2_nodes_n} composable nodes · PoseTree + dorobot VLM + Feetech")
                }
            } else if sc.frozen.is_some() {
                if zh {
                    "Dora 1.1.0 L1 · 5 节点原子化服务 · 已通过防作弊静态审计".into()
                } else {
                    "Dora 1.1.0 L1 · 5-node atomic services · AST anti-cheat verified".into()
                }
            } else if zh {
                "当前任务的统一场景与物理裁判 JSON 定义".into()
            } else {
                "Unified task scene & physical judge JSON definition".into()
            },
        );
    }

    fn sync_video_panel(&mut self, cx: &mut Cx, cur: Option<&DoraScenarioSummary>, zh: bool) {
        let light = frame::light_mode();
        let replay = self.view.metal_replay_view(cx, ids!(df_replay));
        let kf_ids: [&[LiveId]; 5] = [
            ids!(df_kf_0),
            ids!(df_kf_1),
            ids!(df_kf_2),
            ids!(df_kf_3),
            ids!(df_kf_4),
        ];

        // 1. LIVE NATIVE METAL GPU 3D MODE while an Auto-RSI or Multi-Trial Gate job is running!
        if self.running {
            self.arena_preview_bridge.set_enabled(false);
            self.view.widget(cx, ids!(df_kf_bar)).set_visible(cx, false);
            if let Some(frame) = self.live_gpu_frame.clone() {
                self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, false);
                replay.show_single_frame(cx, &frame, light);
                let cadence = replay.cadence_label();
                let cap = format!(
                    "LIVE · {cadence} · tick {} · {}",
                    frame.tick, self.live_caption
                );
                self.view.label(cx, ids!(df_right_meta)).set_text(cx, &cap);
            } else {
                replay.show_live_waiting(cx, light);
                self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, true);
                self.view.label(cx, ids!(df_video_hint)).set_text(
                    cx,
                    if zh {
                        "LIVE Metal 3D · 正在启动 5 节点原子 Dora 1.1.0 仿真并同步 GPU 场景..."
                    } else {
                        "LIVE Metal 3D · Starting 5-node atomic Dora 1.1.0 simulation..."
                    },
                );
                self.view
                    .label(cx, ids!(df_right_meta))
                    .set_text(cx, &format!("LIVE Metal 3D · {}", self.live_caption));
            }
            return;
        }

        let frozen = cur.and_then(|s| s.frozen.as_ref());
        let Some(f) = frozen else {
            // 1.5 LIVE / STATIC INTERACTIVE METAL 3D PREVIEW for unfrozen tasks (never an empty black box!).
            let is_active_task = cur.is_some_and(|s| s.source == ScenarioSource::ActiveStudioTask);
            self.arena_preview_bridge.set_enabled(is_active_task);
            let live_arena_frame = is_active_task
                .then(|| self.arena_preview_bridge.latest_frame().map(|(f, _)| (*f).clone()))
                .flatten();

            let preview_frame = if let Some(lf) = live_arena_frame {
                Some((lf, true))
            } else if let Some(sc) = cur {
                if self.cached_preview_key.as_ref() != Some(&sc.scenario_path) {
                    self.cached_preview_key = Some(sc.scenario_path.clone());
                    self.cached_preview_frame =
                        run_gpu::preview_frame_from_scenario_json(&sc.scenario_path, &sc.id);
                }
                self.cached_preview_frame.clone().map(|f| (f, false))
            } else {
                None
            };

            self.view.widget(cx, ids!(df_kf_bar)).set_visible(cx, false);
            replay.clear_legacy_rgb(cx);
            self.shown_frame = None;

            if let Some((frame, is_live)) = preview_frame {
                replay.show_single_frame(cx, &frame, light);
                let (_, g_trials, g_ratio, g_perturb_m) = self.read_gate_args(cx);
                let g_pct = (g_ratio * 100.0).round() as u32;
                let g_cm = (g_perturb_m * 100.0).round() as u32;
                let judge_banner = if let Some(sc) = cur {
                    let scene_nm = sc.scene_name.as_deref().unwrap_or(&sc.title);
                    let preds_text = humanize_predicates_summary(&sc.predicate_names, zh);
                    if zh {
                        format!(
                            "物理门禁验收（{scene_nm} · {} 物体）：{preds_text} · 碰撞 = 0 次 · 倾角 < 5.0° · 门禁通过率 ≥ {g_pct}%（{g_trials} 轮扰动 ±{g_cm} cm）",
                            sc.object_count
                        )
                    } else {
                        format!(
                            "Physical Gate ({scene_nm} · {} objects): {preds_text} · 0 collisions · tilt < 5.0° · pass ≥ {g_pct}% ({g_trials} trials ±{g_cm} cm)",
                            sc.object_count
                        )
                    }
                } else {
                    String::new()
                };
                self.view
                    .widget(cx, ids!(df_video_hint))
                    .set_visible(cx, !judge_banner.is_empty());
                self.view
                    .label(cx, ids!(df_video_hint))
                    .set_text(cx, &judge_banner);
                let meta_col = if is_live {
                    if light > 0.5 { vec4(0.082, 0.502, 0.239, 1.0) } else { vec4(0.204, 0.827, 0.600, 1.0) }
                } else if light > 0.5 {
                    vec4(0.357, 0.384, 0.439, 1.0)
                } else {
                    vec4(0.659, 0.690, 0.737, 1.0)
                };
                let mut meta_w = self.view.widget(cx, ids!(df_right_meta));
                script_apply_eval!(cx, meta_w, { draw_text +: { color: #(meta_col) } });
                let meta = if is_live {
                    if zh {
                        format!("● 实时联动 Metal 3D 考场 · 仿真步 {} · 可拖拽旋转/缩放", frame.tick)
                    } else {
                        format!("● Live Metal 3D Arena · tick {} · drag to orbit", frame.tick)
                    }
                } else if zh {
                    "Metal 3D 场景预览 · 可拖拽旋转/缩放".into()
                } else {
                    "Metal 3D scene preview · drag to orbit".into()
                };
                self.view.label(cx, ids!(df_right_meta)).set_text(cx, &meta);
            } else {
                replay.clear(cx);
                self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, true);
                self.view.label(cx, ids!(df_video_hint)).set_text(
                    cx,
                    if zh {
                        "该任务尚未冻结录制。点击左侧「一键 Auto-RSI」即可实时以 Metal 3D 渲染并验收。"
                    } else {
                        "No frozen replay yet. Click Run Auto-RSI to run in native Metal 3D."
                    },
                );
                self.view.label(cx, ids!(df_right_meta)).set_text(cx, "");
            }
            return;
        };
        self.arena_preview_bridge.set_enabled(false);

        // 2. OFFLINE NATIVE METAL GPU 3D REPLAY when `gpu_frames.json` exists!
        let gpu_path = f.skill_dir.join("gpu_frames.json");
        let gpu_total = if gpu_path.is_file() {
            replay.load_gpu_frames_cached(&gpu_path)
        } else {
            replay.clear_gpu_frames();
            0
        };

        if gpu_total > 0 {
            let sc_id = cur.map(|s| s.id.clone()).unwrap_or_default();
            let key = (format!("gpu:{sc_id}"), gpu_total);
            if self.cursor_key.as_ref() != Some(&key) {
                self.cursor.reset(gpu_total);
                self.cursor.seek_index(gpu_total - 1);
                self.cursor_key = Some(key);
                self.pinned_keyframe = None;
            } else {
                self.cursor.set_len(gpu_total);
                let step_ms = if gpu_total >= 250 && f.sim_time_s > 1.0 {
                    ((f.sim_time_s * 500.0) / gpu_total as f64).round().clamp(33.0, 100.0) as u64
                } else {
                    50
                };
                self.cursor.advance(Instant::now(), step_ms);
            }
            self.view.widget(cx, ids!(df_kf_bar)).set_visible(cx, false);
            self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, false);
            let idx = self.cursor.index.min(gpu_total - 1);
            let caption = if zh {
                format!(
                    "Metal 3D · 帧 {} / {} · 2× 回放 · 仿真 {:.2} s（可鼠标拖拽旋转/缩放）",
                    idx + 1,
                    gpu_total,
                    f.sim_time_s
                )
            } else {
                format!(
                    "Metal 3D · frame {} / {} · 2× replay · {:.2} s sim (orbit/zoom enabled)",
                    idx + 1,
                    gpu_total,
                    f.sim_time_s
                )
            };
            replay.sync_playback(cx, &self.cursor, &caption, light);
            self.view.label(cx, ids!(df_right_meta)).set_text(cx, &caption);
            return;
        }

        // 3. Fallback for legacy pre-existing frozen skills without `gpu_frames.json` yet
        self.view.widget(cx, ids!(df_kf_bar)).set_visible(cx, true);

        for (i, id) in kf_ids.iter().enumerate() {
            if let Some((lbl, _)) = f.keyframes.get(i) {
                self.view.widget(cx, id).set_visible(cx, true);
                self.view.button(cx, id).set_text(cx, lbl);
            } else {
                self.view.widget(cx, id).set_visible(cx, false);
            }
        }

        let sc_id = cur.map(|s| s.id.clone()).unwrap_or_default();
        let total = f.frames.len();
        let key = (sc_id, total);
        if self.cursor_key.as_ref() != Some(&key) {
            self.cursor.reset(total);
            if total > 0 {
                self.cursor.seek_index(total - 1);
            }
            self.cursor_key = Some(key);
            self.pinned_keyframe = None;
        } else {
            self.cursor.set_len(total);
            // Play full-frame recordings at 2x sim speed (~100 ms/frame for 5fps capture, 50 ms for 10fps).
            let step_ms = if total >= 250 && f.sim_time_s > 1.0 {
                ((f.sim_time_s * 500.0) / total as f64).round().clamp(33.0, 120.0) as u64
            } else if total > 10 {
                100
            } else {
                650
            };
            self.cursor.advance(Instant::now(), step_ms);
        }

        self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, total == 0);

        let (frame_to_show, caption) = if let Some((kf_label, kf_path)) = &self.pinned_keyframe {
            (
                Some(kf_path.clone()),
                format!("Keyframe · {kf_label} (640×400 Nexus3D Metal)"),
            )
        } else if let Some(p) = f.frames.get(self.cursor.index) {
            (
                Some(p.clone()),
                if zh {
                    format!(
                        "帧 {} / {} · 2× 预览 · 仿真 {:.2} s",
                        self.cursor.index + 1,
                        total,
                        f.sim_time_s
                    )
                } else {
                    format!(
                        "frame {} / {} · 2× preview · {:.2} s sim",
                        self.cursor.index + 1,
                        total,
                        f.sim_time_s
                    )
                },
            )
        } else {
            (None, String::new())
        };

        if let Some(path) = frame_to_show {
            if self.shown_frame.as_ref() != Some(&path) {
                if let Ok((w, h, rgb)) = dorobot_nexus_native::load_rgb_frame(&path) {
                    replay.set_legacy_rgb(cx, w, h, &rgb);
                    self.shown_frame = Some(path);
                }
            }
        }
        replay.sync_legacy_mode(cx, &self.cursor, &caption, total > 0);
        self.view
            .label(cx, ids!(df_right_meta))
            .set_text(cx, &caption);
    }

    fn handle_panel_actions(&mut self, cx: &mut Cx, actions: &Actions) {
        if let Some(idx) = self
            .view
            .drop_down(cx, ids!(df_scenario_choice))
            .selected(actions)
        {
            if idx < self.scenarios.len() {
                self.selected = idx;
                self.cached_code_id = None;
                self.shown_frame = None;
                self.pinned_keyframe = None;
                self.cursor_key = None;
            }
        }
        if let Some(idx) = self
            .view
            .drop_down(cx, ids!(df_rsi_agent))
            .selected(actions)
        {
            self.rsi_agent_idx = idx;
        }
        if let Some(idx) = self
            .view
            .drop_down(cx, ids!(df_arch_choice))
            .selected(actions)
        {
            self.arch_idx = idx;
            self.cached_code_id = None;
        }
        if let Some(idx) = self
            .view
            .drop_down(cx, ids!(df_perc_choice))
            .selected(actions)
        {
            self.perc_idx = idx;
        }
        if let Some(idx) = self
            .view
            .drop_down(cx, ids!(df_target_choice))
            .selected(actions)
        {
            self.target_idx = idx;
        }
        if self.view.button(cx, ids!(df_refresh)).clicked(actions) {
            self.reload_catalog(cx, None);
            self.spawn_arena_probe(cx);
        }
        if self.view.button(cx, ids!(df_check_arena)).clicked(actions) {
            self.spawn_arena_probe(cx);
        }
        if self.view.button(cx, ids!(df_start_arena)).clicked(actions) {
            let url = self.view.text_input(cx, ids!(df_arena_url)).text();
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
        if self.view.button(cx, ids!(df_rsi_btn)).clicked(actions) {
            if let Some(sc) = self.current().cloned() {
                let (agent, trials, ratio, perturb_m) = self.read_gate_args(cx);
                let args = if self.is_l2_selected() {
                    vec![
                        "--l2".into(),
                        "--l2-compose-agent".into(),
                        "--scenario".into(),
                        sc.id.clone(),
                        "--outer-agent".into(),
                        agent.clone(),
                        "--perception-mode".into(),
                        self.selected_perception_mode().into(),
                        "--target".into(),
                        self.selected_execution_target().into(),
                        "--gate-trials".into(),
                        trials.to_string(),
                        "--gate-ratio".into(),
                        format!("{ratio:.3}"),
                        "--gate-perturb-xy".into(),
                        format!("{perturb_m:.4}"),
                    ]
                } else {
                    vec![
                        "--rsi".into(),
                        "--scenario".into(),
                        sc.id.clone(),
                        "--outer-agent".into(),
                        agent.clone(),
                        "--gate-trials".into(),
                        trials.to_string(),
                        "--gate-ratio".into(),
                        format!("{ratio:.3}"),
                        "--gate-perturb-xy".into(),
                        format!("{perturb_m:.4}"),
                    ]
                };
                self.spawn_orchestrate_job(
                    cx,
                    format!(
                        "{} ({agent}, {trials} trials ≥ {:.0}%) · {}",
                        if self.is_l2_selected() { "L2 Zero-Compile" } else { "Auto-RSI" },
                        ratio * 100.0,
                        sc.id
                    ),
                    args,
                );
            }
        }
        if self.view.button(cx, ids!(df_replay_btn)).clicked(actions) {
            if let Some(sc) = self.current().cloned() {
                let (_, trials, ratio, perturb_m) = self.read_gate_args(cx);
                let args = if self.is_l2_selected() {
                    vec![
                        "--l2".into(),
                        "--scenario".into(),
                        sc.id.clone(),
                        "--perception-mode".into(),
                        self.selected_perception_mode().into(),
                        "--target".into(),
                        self.selected_execution_target().into(),
                        "--gate-trials".into(),
                        trials.to_string(),
                        "--gate-ratio".into(),
                        format!("{ratio:.3}"),
                        "--gate-perturb-xy".into(),
                        format!("{perturb_m:.4}"),
                    ]
                } else {
                    vec![
                        "--replay-skill".into(),
                        sc.id.clone(),
                        "--gate-trials".into(),
                        trials.to_string(),
                        "--gate-ratio".into(),
                        format!("{ratio:.3}"),
                        "--gate-perturb-xy".into(),
                        format!("{perturb_m:.4}"),
                    ]
                };
                self.spawn_orchestrate_job(
                    cx,
                    format!(
                        "{} Gate Verify ({trials} trials ≥ {:.0}%) · {}",
                        if self.is_l2_selected() { "L2" } else { "L1" },
                        ratio * 100.0,
                        sc.id
                    ),
                    args,
                );
            }
        }
        if self.view.button(cx, ids!(df_codex_btn)).clicked(actions) {
            if let Some(sc) = self.current().cloned() {
                let (agent, trials, ratio, perturb_m) = self.read_gate_args(cx);
                let mut args = vec![
                    "--scenario".into(),
                    sc.id.clone(),
                    "--outer-agent".into(),
                    agent.clone(),
                    "--gate-trials".into(),
                    trials.to_string(),
                    "--gate-ratio".into(),
                    format!("{ratio:.3}"),
                    "--gate-perturb-xy".into(),
                    format!("{perturb_m:.4}"),
                ];
                if self.is_l2_selected() {
                    args.push("--l2".into());
                    args.push("--l2-compose-agent".into());
                    args.push("--perception-mode".into());
                    args.push(self.selected_perception_mode().into());
                    args.push("--target".into());
                    args.push(self.selected_execution_target().into());
                }
                self.spawn_orchestrate_job(
                    cx,
                    format!(
                        "{} {agent} loop ({trials} trials ≥ {:.0}%) · {}",
                        if self.is_l2_selected() { "L2" } else { "Direct" },
                        ratio * 100.0,
                        sc.id
                    ),
                    args,
                );
            }
        }
        if self.view.button(cx, ids!(df_mp4_btn)).clicked(actions) {
            if let Some(sc) = self.current().cloned() {
                self.spawn_orchestrate_job(
                    cx,
                    format!("Record 2× MP4 · {}", sc.id),
                    vec![
                        "--replay-skill".into(),
                        sc.id,
                        "--video-fps".into(),
                        "10".into(),
                        "--export-mp4".into(),
                        "--speed".into(),
                        "2.0".into(),
                    ],
                );
            }
        }
        if self.view.button(cx, ids!(df_stop_btn)).clicked(actions) {
            self.stop_active_job();
        }
        if self.view.button(cx, ids!(df_open_folder)).clicked(actions) {
            if let Some(sc) = self.current() {
                let target = sc
                    .frozen
                    .as_ref()
                    .map(|f| f.skill_dir.clone())
                    .unwrap_or_else(|| dora_factory::scenarios_dir(&self.studio_root()));
                let _ = Command::new("open").arg(target).spawn();
            }
        }
        if self.view.button(cx, ids!(df_open_mp4)).clicked(actions) {
            if let Some(mp4) = self
                .current()
                .and_then(|s| s.frozen.as_ref())
                .and_then(|f| f.mp4_path.as_ref())
            {
                let _ = Command::new("open").arg(mp4).spawn();
            }
        }

        for (id, tab) in [
            (ids!(df_tab_video) as &[LiveId], RightTab::Video),
            (ids!(df_tab_code), RightTab::Code),
            (ids!(df_tab_log), RightTab::Log),
        ] {
            if self.view.button(cx, id).clicked(actions) {
                self.right_tab = tab;
            }
        }

        let kf_ids: [&[LiveId]; 5] = [
            ids!(df_kf_0),
            ids!(df_kf_1),
            ids!(df_kf_2),
            ids!(df_kf_3),
            ids!(df_kf_4),
        ];
        for (i, id) in kf_ids.iter().enumerate() {
            if self.view.button(cx, id).clicked(actions) {
                if let Some((lbl, p)) = self
                    .current()
                    .and_then(|s| s.frozen.as_ref())
                    .and_then(|f| f.keyframes.get(i))
                    .cloned()
                {
                    self.cursor.pause();
                    self.pinned_keyframe = Some((lbl, p));
                }
            }
        }

        match self
            .view
            .metal_replay_view(cx, ids!(df_replay))
            .action(actions)
        {
            MetalReplayAction::Scrubber(ReplayScrubberAction::Seek(v)) => {
                self.pinned_keyframe = None;
                self.cursor.pause();
                self.cursor.seek_norm(v);
            }
            MetalReplayAction::Scrubber(ReplayScrubberAction::TogglePlay) => {
                self.pinned_keyframe = None;
                self.cursor.toggle_play(Instant::now());
            }
            MetalReplayAction::Scrubber(ReplayScrubberAction::StepBack) => {
                self.pinned_keyframe = None;
                self.cursor.step_back();
            }
            MetalReplayAction::Scrubber(ReplayScrubberAction::StepForward) => {
                self.pinned_keyframe = None;
                self.cursor.step_forward();
            }
            MetalReplayAction::CameraChanged(_)
            | MetalReplayAction::Scrubber(ReplayScrubberAction::None)
            | MetalReplayAction::None => {}
        }
    }
}

impl DoraFactoryPaneRef {
    pub fn update(&self, cx: &mut Cx) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.sync(cx);
        }
    }

    pub fn job_finished(&self, actions: &Actions) -> bool {
        actions
            .find_widget_action(self.widget_uid())
            .is_some_and(|a| matches!(a.cast(), DoraFactoryAction::JobFinished))
    }
}

impl Widget for DoraFactoryPane {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        if !self.view.visible {
            return;
        }
        self.drain_messages(cx);
        if self.pending_job_finished {
            self.pending_job_finished = false;
            cx.widget_action(self.widget_uid(), DoraFactoryAction::JobFinished);
        }
        let actions = cx.capture_actions(|cx| self.view.handle_event(cx, event, scope));
        self.handle_panel_actions(cx, &actions);
        cx.extend_actions(actions);
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        self.view.draw_walk(cx, scope, walk)
    }
}
