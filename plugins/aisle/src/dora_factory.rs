//! Native AISLE Studio workspace pane for the Dora 1.1.0 Atomic Skill Factory & Full-Auto Gate RSI.
//!
//! Lets operators run end-to-end Gate RSI (Codex / Antigravity explore trajectory -> distill into
//! 5-node atomic Dora 1.1.0 services -> multi-trial same-sim Gate >= ratio -> auto-freeze),
//! browse physics scenarios & frozen Dora Skill Packages, scrub 640×400 3D videos and keyframes,
//! inspect anti-cheat audited pure-Rust `skill_node.rs` + `dataflow.yml` + `gate_report.json`,
//! Gate-verify frozen skills offline (0 LLM calls), export 2× MP4 videos, and author/import scenes.

use crate::replay_scrubber::{ReplayCursor, ReplayScrubberAction, ReplayScrubberWidgetExt};
use crate::run_gpu::{self, LiveGpuState};
use dorobot_nexus_native::{LiveSceneFrame, NexusEnvironment, SimViewWindow};
use dorobot_studio_core::{
    api::{
        aisle::Robot,
        dora_factory::{self, DoraScenarioSummary, NewScenarioRequest, ScenarioTemplate},
    },
    data::robot_model::RobotModelLoader,
    i18n, runtime,
    ui::frame::{self, Themed},
    widgets::video_player::VideoPlayerWidgetExt,
};
use dorobot_studio_plugin::*;
use makepad_urdf_player::robot_view::RobotViewWidgetExt;
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

const COLOR_CHOICES: [&str; 6] = ["red", "green", "blue", "yellow", "cyan", "purple"];
const AGENT_CHOICES: [&str; 4] = ["codex", "agy", "claude", "octos"];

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

    mod.widgets.DoraFactoryPane = set_type_default() do mod.widgets.DoraFactoryPaneBase{
        width:Fill height:Fill flow:Right spacing:12
        df_left := Card{width:376 height:Fill padding:0
            df_left_scroll := ScrollYView{width:Fill height:Fill flow:Down padding:14 spacing:8
                Bar{
                    df_title := Title{width:Fill text:"Dora Skill Factory"}
                    df_refresh := Tool{text:"Refresh"}
                }
                df_summary := Body{max_lines:3 text:""}
                Bar{
                    df_scenario_choice := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
                }
                Section{text:"Metal Physics Arena"}
                Bar{
                    df_arena_url := Field{text:"http://127.0.0.1:8766" empty_text:"http://127.0.0.1:8766"}
                    df_check_arena := Tool{text:"Check"}
                    df_start_arena := Tool{text:"Start"}
                }
                df_arena_status := Body{max_lines:2 text:""}
                Section{text:"Auto-RSI & Gate Config (Dora 1.1.0)"}
                Bar{
                    Section{width:Fit text:"Agent"}
                    df_rsi_agent := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
                }
                Bar{
                    Section{width:Fit text:"Trials"}
                    df_gate_trials := Field{width:54 text:"5" empty_text:"5"}
                    Section{width:Fit text:"Gate %"}
                    df_gate_ratio := Field{width:54 text:"80" empty_text:"80"}
                    Section{width:Fit text:"±cm"}
                    df_gate_perturb := Field{width:50 text:"2" empty_text:"2"}
                }
                Bar{
                    df_rsi_btn := mod.widgets.ux.PrimaryButton{width:Fill height:36 min_height:36 text:"Auto-RSI (Explore → Dora → Gate)"}
                    df_stop_btn := mod.widgets.ux.StopButton{height:36 min_height:36 text:"Stop"}
                }
                Bar{
                    df_replay_btn := Tool{width:Fill text:"Verify Gate (N trials)"}
                    df_codex_btn := Tool{width:Fill text:"Direct Agent Loop"}
                }
                Bar{
                    df_mp4_btn := Tool{width:Fill text:"Export 2× MP4"}
                    df_open_folder := Tool{width:Fill text:"Skill folder"}
                    df_open_mp4 := Tool{width:Fill text:"Play MP4"}
                }
                df_status := Body{max_lines:3 text:""}
                Bar{
                    df_builder_toggle := Tool{width:Fill text:"+ New custom scenario"}
                    df_import_scene_btn := Tool{width:Fill text:"Import active scene"}
                }
                df_builder_box := View{visible:false width:Fill height:Fit flow:Down spacing:6
                    Section{text:"Scenario ID"}
                    df_new_id := Field{empty_text:"e.g. 07_cyan_crate_push"}
                    Section{text:"Scenario Title"}
                    df_new_title := Field{empty_text:"Short scenario title"}
                    Bar{
                        df_new_template := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
                    }
                    Bar{
                        Section{width:Fit text:"Target color"}
                        df_new_color := AisleChoice{width:Fill draw_text +:{max_lines:1 text_overflow:Ellipsis}}
                    }
                    Section{text:"Custom instruction (optional)"}
                    df_new_instr := TextInput{width:Fill height:68 is_multiline:true empty_text:"Leave blank to use template default"}
                    df_create_btn := mod.widgets.ux.PrimaryButton{width:Fill height:36 min_height:36 text:"Save new scenario"}
                }
                Section{text:"Physical Judge & Verification"}
                df_metrics := Body{max_lines:24 text:""}
                Section{text:"Task Instruction"}
                df_instruction := Body{max_lines:24 text:""}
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
                df_cam_bar := Bar{visible:false
                    df_cam_0 := Tool{text:"Operator 3/4"}
                    df_cam_1 := Tool{text:"Top-down"}
                    df_cam_2 := Tool{text:"Side"}
                    df_cam_3 := Tool{text:"Robot Head"}
                }
                df_kf_bar := Bar{
                    df_kf_0 := Tool{text:"Start"}
                    df_kf_1 := Tool{text:"Mid"}
                    df_kf_2 := Tool{text:"Final"}
                    df_kf_3 := Tool{text:"Top-down"}
                    df_kf_4 := Tool{text:"Robot Head"}
                }
                df_video_hint := Body{visible:false max_lines:3 text:""}
                df_player_wrap := View{width:Fill height:Fill
                    df_gpu_view := RobotView{
                        visible:false
                        width:Fill height:Fill
                        keyboard_controls:false
                        sky_zenith: #xC2CCD9
                        sky_horizon: #xE0E6EE
                        ground_color: #x8A8F99
                        ground2_color: #x8A8F99
                    }
                    df_player := VideoPlayer{width:Fill height:Fill}
                }
                df_scrubber := ReplayScrubber{visible:false}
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
    builder_open: bool,
    #[rust]
    new_template_idx: usize,
    #[rust]
    new_color_idx: usize,
    #[rust]
    rsi_agent_idx: usize,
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
    gpu_model: RobotModelLoader,
    #[rust]
    gpu_model_loaded: bool,
    #[rust]
    gpu_state: LiveGpuState,
    #[rust]
    gpu_win_idx: u8,
    #[rust]
    live_gpu_frame: Option<LiveSceneFrame>,
    #[rust]
    live_caption: String,
    #[rust]
    cached_gpu_replay_key: Option<PathBuf>,
    #[rust]
    cached_gpu_replay: Vec<LiveSceneFrame>,
}

impl DoraFactoryPane {
    fn studio_root(&self) -> PathBuf {
        runtime::root()
    }

    fn current(&self) -> Option<&DoraScenarioSummary> {
        self.scenarios.get(self.selected)
    }

    fn reload_catalog(&mut self, cx: &mut Cx, keep_id: Option<&str>) {
        let root = self.studio_root();
        let prev_id = keep_id
            .map(str::to_owned)
            .or_else(|| self.current().map(|s| s.id.clone()));
        self.scenarios = dora_factory::list_scenarios_with_user(
            &root,
            Some(&dora_factory::user_factory_dir()),
        )
        .unwrap_or_default();
        if let Some(id) = prev_id {
            if let Some(pos) = self.scenarios.iter().position(|s| s.id == id) {
                self.selected = pos;
            } else {
                self.selected = 0;
            }
        } else {
            self.selected = 0;
        }
        self.cached_code_id = None;
        self.cached_gpu_replay_key = None;
        self.cached_gpu_replay.clear();
        self.shown_frame = None;
        self.pinned_keyframe = None;
        self.cursor_key = None;
        self.populate_dropdowns(cx);
    }

    fn populate_dropdowns(&mut self, cx: &mut Cx) {
        let zh = i18n::language() == i18n::Language::Chinese;
        let labels: Vec<String> = if self.scenarios.is_empty() {
            vec![if zh {
                "未发现 Dora 场景".into()
            } else {
                "No Dora scenarios found".into()
            }]
        } else {
            self.scenarios
                .iter()
                .map(|s| {
                    let badge = match &s.frozen {
                        Some(f) if f.passed && f.verification_tier == "gate-verified" => "✓",
                        Some(f) if f.passed => "◉",
                        Some(f) if f.verification_tier == "draft-unverified" => "○",
                        Some(_) => "!",
                        None => "○",
                    };
                    format!("{badge} {} · {}", s.id, s.title)
                })
                .collect()
        };
        let dd = self.view.drop_down(cx, ids!(df_scenario_choice));
        dd.set_labels(cx, labels);
        if !self.scenarios.is_empty() {
            dd.set_selected_item(cx, self.selected.min(self.scenarios.len() - 1));
        }

        let tpl_labels: Vec<String> = ScenarioTemplate::ALL
            .iter()
            .map(|t| t.label(zh).to_owned())
            .collect();
        let tdd = self.view.drop_down(cx, ids!(df_new_template));
        tdd.set_labels(cx, tpl_labels);
        tdd.set_selected_item(cx, self.new_template_idx.min(ScenarioTemplate::ALL.len() - 1));

        let color_labels: Vec<String> = if zh {
            vec![
                "红 (Red)".into(),
                "绿 (Green)".into(),
                "蓝 (Blue)".into(),
                "黄 (Yellow)".into(),
                "青 (Cyan)".into(),
                "紫 (Purple)".into(),
            ]
        } else {
            vec![
                "Red".into(),
                "Green".into(),
                "Blue".into(),
                "Yellow".into(),
                "Cyan".into(),
                "Purple".into(),
            ]
        };
        let cdd = self.view.drop_down(cx, ids!(df_new_color));
        cdd.set_labels(cx, color_labels);
        cdd.set_selected_item(cx, self.new_color_idx.min(COLOR_CHOICES.len() - 1));

        let agent_labels: Vec<String> = vec![
            "Codex (codex)".into(),
            "Antigravity (agy)".into(),
            "Claude Code (claude)".into(),
            "Octos (octos)".into(),
        ];
        let add = self.view.drop_down(cx, ids!(df_rsi_agent));
        add.set_labels(cx, agent_labels);
        add.set_selected_item(cx, self.rsi_agent_idx.min(AGENT_CHOICES.len() - 1));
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

        std::thread::spawn(move || {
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
                let mut cached_env: Option<(u64, Arc<NexusEnvironment>)> = None;
                let mut last_sent: Option<(u64, u64)> = None;
                while !watcher_done.load(Ordering::SeqCst) {
                    if let Some(frame) = fetch_scene_frame_http(&poll_arena_url, &mut cached_env) {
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
                    if line.starts_with("[rsi] ") || line.starts_with("[arena] ") {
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
                (ids!(df_new_template), Themed::Bg),
                (ids!(df_new_color), Themed::Bg),
                (ids!(df_refresh), Themed::Both),
                (ids!(df_check_arena), Themed::Both),
                (ids!(df_start_arena), Themed::Both),
                (ids!(df_replay_btn), Themed::Both),
                (ids!(df_codex_btn), Themed::Both),
                (ids!(df_mp4_btn), Themed::Both),
                (ids!(df_open_folder), Themed::Both),
                (ids!(df_open_mp4), Themed::Both),
                (ids!(df_builder_toggle), Themed::Both),
                (ids!(df_import_scene_btn), Themed::Both),
                (ids!(df_tab_video), Themed::Both),
                (ids!(df_tab_code), Themed::Both),
                (ids!(df_tab_log), Themed::Both),
                (ids!(df_cam_0), Themed::Both),
                (ids!(df_cam_1), Themed::Both),
                (ids!(df_cam_2), Themed::Both),
                (ids!(df_cam_3), Themed::Both),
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
            self.reload_catalog(cx, None);
            self.spawn_arena_probe(cx);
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
                "5 节点原子化 Dora 1.1.0 Gate RSI · 已验证 {frozen_count} / {} 个真实物理场景（全自动探索 → 蒸馏 → 多轮 Gate 验收）",
                self.scenarios.len()
            )
        } else {
            format!(
                "5-node atomic Dora 1.1.0 Gate RSI · {frozen_count} / {} physics scenarios verified (Explore → Distill → Multi-Trial Gate)",
                self.scenarios.len()
            )
        };
        self.view.label(cx, ids!(df_summary)).set_text(cx, &summary_text);
        let arena_lbl = if self.arena_status.is_empty() {
            if zh {
                "点击「检查」探测 Metal 物理考场".into()
            } else {
                "Click Check to probe the Metal physics arena".into()
            }
        } else {
            self.arena_status.clone()
        };
        self.view.label(cx, ids!(df_arena_status)).set_text(cx, &arena_lbl);
        self.view.label(cx, ids!(df_status)).set_text(cx, &self.status_note);

        self.view
            .widget(cx, ids!(df_builder_box))
            .set_visible(cx, self.builder_open);
        self.view.button(cx, ids!(df_builder_toggle)).set_text(
            cx,
            match (zh, self.builder_open) {
                (true, true) => "收起自定义场景生成器",
                (true, false) => "+ 新建自定义场景",
                (false, true) => "Hide scenario builder",
                (false, false) => "+ New custom scenario",
            },
        );

        let cur = self.current().cloned();
        let has_frozen = cur.as_ref().and_then(|s| s.frozen.as_ref()).is_some();
        let has_mp4 = cur
            .as_ref()
            .and_then(|s| s.frozen.as_ref())
            .and_then(|f| f.mp4_path.as_ref())
            .is_some();

        for (id, enabled) in [
            (ids!(df_rsi_btn) as &[LiveId], cur.is_some() && !self.running),
            (ids!(df_replay_btn), has_frozen && !self.running),
            (ids!(df_codex_btn), cur.is_some() && !self.running),
            (ids!(df_mp4_btn), has_frozen && !self.running),
            (ids!(df_stop_btn), self.running),
            (ids!(df_open_folder), cur.is_some()),
            (ids!(df_open_mp4), has_mp4),
            (ids!(df_refresh), !self.running),
            (ids!(df_create_btn), !self.running),
        ] {
            self.view.button(cx, id).set_enabled(cx, enabled);
        }

        // Left metrics + instruction text
        if let Some(sc) = &cur {
            self.view
                .label(cx, ids!(df_instruction))
                .set_text(cx, &sc.instruction);
            let metrics = if let Some(f) = &sc.frozen {
                let mut lines = Vec::new();
                let verdict = if f.passed {
                    if f.verification_tier == "gate-verified" {
                        if zh { "✓ GATE 已验收并冻结" } else { "✓ GATE VERIFIED & FROZEN" }
                    } else if zh {
                        "✓ 已通过并冻结"
                    } else {
                        "✓ PASSED & FROZEN"
                    }
                } else if f.verification_tier == "draft-unverified" {
                    if zh { "○ 草稿（待 Gate 验收）" } else { "○ DRAFT (PENDING GATE)" }
                } else if zh {
                    "✗ 未通过 Gate"
                } else {
                    "✗ GATE FAILED"
                };
                let tilt_str = f
                    .tilt_deg
                    .map(|t| format!("{t:.2}°"))
                    .unwrap_or_else(|| "-".into());
                lines.push(format!(
                    "{verdict} [{}] · agent {} · round {}",
                    f.verification_tier, f.outer_agent, f.solved_on_round
                ));
                if let (Some(p), Some(n)) = (f.gate_passed_count, f.gate_trials) {
                    let rate = f.gate_pass_rate.unwrap_or(p as f64 / n.max(1) as f64) * 100.0;
                    let req = f.gate_ratio.unwrap_or(0.80) * 100.0;
                    lines.push(format!("Gate: {p}/{n} ({rate:.0}% · threshold ≥ {req:.0}%)"));
                }
                if !f.atomic_services.is_empty() {
                    lines.push(format!("Dora 1.1.0 services: {}", f.atomic_services.join(" + ")));
                }
                lines.push(format!(
                    "{:.2} s sim ({} ticks) · {} frames · {} contacts · tilt {}",
                    f.sim_time_s, f.ticks, f.video_frames, f.contacts_count, tilt_str
                ));
                if let Some(mp4) = &f.mp4_path {
                    lines.push(format!(
                        "2× MP4 · {}",
                        mp4.file_name().and_then(|s| s.to_str()).unwrap_or("video.mp4")
                    ));
                }
                for chk in &f.checks {
                    let icon = if chk.passed { "✓" } else { "✗" };
                    lines.push(format!("{icon} {}: {}", chk.name, chk.detail));
                }
                lines.join("\n")
            } else if zh {
                format!(
                    "○ 尚未冻结技能 · {} 个场景物体 · {} 项物理裁判规则\n点击「Auto-RSI」全自动探索轨迹 → 蒸馏原子 Dora 技能 → 多轮 Gate 验收。",
                    sc.object_count,
                    sc.predicate_names.len()
                )
            } else {
                format!(
                    "○ Not yet frozen · {} scene objects · {} judge predicates\nClick Auto-RSI to explore trajectory → distill atomic Dora services → verify multi-trial Gate.",
                    sc.object_count,
                    sc.predicate_names.len()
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
                    "尚无运行日志。点击左侧「Auto-RSI」全自动探索轨迹并过 Gate，或点击「Verify Gate」验证已冻结技能。".into()
                } else {
                    "No Dora Factory run started yet. Click Auto-RSI (Explore → Dora → Gate) or Verify Gate (N trials).".into()
                }
            } else {
                self.log_lines.join("\n")
            };
            self.view.label(cx, ids!(df_log_text)).set_text(cx, &text);
            self.view.label(cx, ids!(df_right_meta)).set_text(
                cx,
                &format!("{} lines", self.log_lines.len()),
            );
        }
    }

    fn sync_code_panel(&mut self, cx: &mut Cx, cur: Option<&DoraScenarioSummary>, zh: bool) {
        let Some(sc) = cur else { return };
        if self.cached_code_id.as_deref() != Some(sc.id.as_str()) {
            self.cached_code_id = Some(sc.id.clone());
            self.cached_code_text = if let Some(f) = &sc.frozen {
                dora_factory::read_skill_source_bundle(f)
            } else {
                std::fs::read_to_string(&sc.scenario_path).unwrap_or_else(|_| {
                    if zh {
                        "未找到场景定义或冻结技能源码。".into()
                    } else {
                        "No frozen skill source yet.".into()
                    }
                })
            };
        }
        self.view
            .label(cx, ids!(df_code_text))
            .set_text(cx, &self.cached_code_text);
        self.view.label(cx, ids!(df_right_meta)).set_text(
            cx,
            if sc.frozen.is_some() {
                "Dora 1.1.0 · 5-node atomic services · AST anti-cheat verified"
            } else {
                "Scenario JSON definition"
            },
        );
    }

    fn ensure_gpu_robot_loaded(&mut self, cx: &mut Cx) {
        if !self.gpu_model_loaded {
            let model_path = Robot::Nano.model();
            self.gpu_model.request(Some((
                model_path.clone(),
                model_path.parent().unwrap().into(),
            )));
        }
        if let Some(Ok(robot)) = self.gpu_model.take_ready() {
            let viewer_ref = self.view.robot_view(cx, ids!(df_gpu_view));
            if let Some(mut viewer) = viewer_ref.borrow_mut() {
                viewer.set_robot(cx, robot);
                run_gpu::init_studio_light(cx, &mut viewer);
                self.gpu_model_loaded = true;
                self.gpu_state.reset_pose_cache();
            };
        }
    }

    fn sync_gpu_cam_buttons(&self, cx: &mut Cx) {
        let light = frame::light_mode();
        let active_win = SimViewWindow::from_u8(self.gpu_win_idx);
        for (id, win) in [
            (ids!(df_cam_0) as &[LiveId], SimViewWindow::Operator),
            (ids!(df_cam_1), SimViewWindow::TopDown),
            (ids!(df_cam_2), SimViewWindow::SideProfile),
            (ids!(df_cam_3), SimViewWindow::RobotHead),
        ] {
            frame::sync_nav_button(cx, &self.view.widget(cx, id), active_win == win, light);
        }
    }

    fn sync_video_panel(&mut self, cx: &mut Cx, cur: Option<&DoraScenarioSummary>, zh: bool) {
        self.ensure_gpu_robot_loaded(cx);
        let active_win = SimViewWindow::from_u8(self.gpu_win_idx);
        let kf_ids: [&[LiveId]; 5] = [
            ids!(df_kf_0),
            ids!(df_kf_1),
            ids!(df_kf_2),
            ids!(df_kf_3),
            ids!(df_kf_4),
        ];

        // 1. LIVE NATIVE METAL GPU 3D MODE while an Auto-RSI or Multi-Trial Gate job is running!
        if self.running {
            self.view.widget(cx, ids!(df_cam_bar)).set_visible(cx, true);
            self.view.widget(cx, ids!(df_kf_bar)).set_visible(cx, false);
            self.sync_gpu_cam_buttons(cx);
            self.view.widget(cx, ids!(df_scrubber)).set_visible(cx, false);
            self.view.widget(cx, ids!(df_player)).set_visible(cx, false);

            if let Some(frame) = self.live_gpu_frame.clone() {
                self.view.widget(cx, ids!(df_gpu_view)).set_visible(cx, true);
                self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, false);
                let viewer_ref = self.view.robot_view(cx, ids!(df_gpu_view));
                if let Some(mut viewer) = viewer_ref.borrow_mut() {
                    run_gpu::apply_live_scene_frame(
                        cx,
                        &mut viewer,
                        &mut self.gpu_state,
                        &frame,
                        active_win,
                    );
                };
                let cadence = self.gpu_state.cadence_label();
                let cap = format!(
                    "LIVE · {cadence} · tick {} · {}",
                    frame.tick, self.live_caption
                );
                self.view.label(cx, ids!(df_right_meta)).set_text(cx, &cap);
            } else {
                self.view.widget(cx, ids!(df_gpu_view)).set_visible(cx, false);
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
            self.view.widget(cx, ids!(df_cam_bar)).set_visible(cx, false);
            self.view.widget(cx, ids!(df_kf_bar)).set_visible(cx, false);
            self.view.widget(cx, ids!(df_gpu_view)).set_visible(cx, false);
            self.view.widget(cx, ids!(df_player)).set_visible(cx, false);
            self.view.widget(cx, ids!(df_scrubber)).set_visible(cx, false);
            self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, true);
            self.view.label(cx, ids!(df_video_hint)).set_text(
                cx,
                if zh {
                    "该场景尚未冻结录制。点击左侧「Auto-RSI」或「Verify Gate」实时以 Metal 3D 渲染并验收。"
                } else {
                    "No frozen replay yet. Click Auto-RSI or Verify Gate to run in native Metal 3D."
                },
            );
            self.view.video_player(cx, ids!(df_player)).clear(cx);
            self.shown_frame = None;
            return;
        };

        // 2. OFFLINE NATIVE METAL GPU 3D REPLAY when `gpu_frames.json` exists!
        let gpu_path = f.skill_dir.join("gpu_frames.json");
        if gpu_path.is_file() {
            if self.cached_gpu_replay_key.as_ref() != Some(&gpu_path) {
                self.cached_gpu_replay_key = Some(gpu_path.clone());
                self.cached_gpu_replay = load_gpu_replay_frames(&gpu_path).unwrap_or_default();
                self.cursor_key = None;
            }
        } else if self.cached_gpu_replay_key.is_some() {
            self.cached_gpu_replay_key = None;
            self.cached_gpu_replay.clear();
        }

        if !self.cached_gpu_replay.is_empty() {
            let sc_id = cur.map(|s| s.id.clone()).unwrap_or_default();
            let total = self.cached_gpu_replay.len();
            let key = (format!("gpu:{sc_id}"), total);
            if self.cursor_key.as_ref() != Some(&key) {
                self.cursor.reset(total);
                self.cursor.seek_index(total - 1);
                self.cursor_key = Some(key);
                self.pinned_keyframe = None;
            } else {
                self.cursor.set_len(total);
                let step_ms = if total >= 250 && f.sim_time_s > 1.0 {
                    ((f.sim_time_s * 500.0) / total as f64).round().clamp(33.0, 100.0) as u64
                } else {
                    50
                };
                self.cursor.advance(Instant::now(), step_ms);
            }
            self.view.widget(cx, ids!(df_cam_bar)).set_visible(cx, true);
            self.view.widget(cx, ids!(df_kf_bar)).set_visible(cx, false);
            self.sync_gpu_cam_buttons(cx);
            self.view.widget(cx, ids!(df_video_hint)).set_visible(cx, false);
            self.view.widget(cx, ids!(df_player)).set_visible(cx, false);
            self.view.widget(cx, ids!(df_gpu_view)).set_visible(cx, true);
            self.view.widget(cx, ids!(df_scrubber)).set_visible(cx, true);

            let idx = self.cursor.index.min(total - 1);
            let frame = self.cached_gpu_replay[idx].clone();
            let viewer_ref = self.view.robot_view(cx, ids!(df_gpu_view));
            if let Some(mut viewer) = viewer_ref.borrow_mut() {
                run_gpu::apply_live_scene_frame(
                    cx,
                    &mut viewer,
                    &mut self.gpu_state,
                    &frame,
                    active_win,
                );
            }
            let caption = if zh {
                format!(
                    "Metal 3D · 帧 {} / {} · 2× 回放 · 仿真 {:.2} s（可鼠标拖拽旋转/缩放）",
                    idx + 1,
                    total,
                    f.sim_time_s
                )
            } else {
                format!(
                    "Metal 3D · frame {} / {} · 2× replay · {:.2} s sim (orbit/zoom enabled)",
                    idx + 1,
                    total,
                    f.sim_time_s
                )
            };
            self.view
                .replay_scrubber(cx, ids!(df_scrubber))
                .sync(cx, &self.cursor, &caption);
            self.view.label(cx, ids!(df_right_meta)).set_text(cx, &caption);
            return;
        }

        // 3. Fallback for legacy pre-existing frozen skills without `gpu_frames.json` yet
        self.view.widget(cx, ids!(df_cam_bar)).set_visible(cx, false);
        self.view.widget(cx, ids!(df_kf_bar)).set_visible(cx, true);
        self.view.widget(cx, ids!(df_gpu_view)).set_visible(cx, false);
        self.view.widget(cx, ids!(df_player)).set_visible(cx, true);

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
        self.view.widget(cx, ids!(df_scrubber)).set_visible(cx, total > 0);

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
                    self.view.video_player(cx, ids!(df_player)).set_frame(cx, w, h, &rgb);
                    self.shown_frame = Some(path);
                }
            }
        }
        self.view
            .replay_scrubber(cx, ids!(df_scrubber))
            .sync(cx, &self.cursor, &caption);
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
            .drop_down(cx, ids!(df_new_template))
            .selected(actions)
        {
            self.new_template_idx = idx;
        }
        if let Some(idx) = self
            .view
            .drop_down(cx, ids!(df_new_color))
            .selected(actions)
        {
            self.new_color_idx = idx;
        }
        if let Some(idx) = self
            .view
            .drop_down(cx, ids!(df_rsi_agent))
            .selected(actions)
        {
            self.rsi_agent_idx = idx;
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
                self.spawn_orchestrate_job(
                    cx,
                    format!(
                        "Auto-RSI ({agent}, {trials} trials ≥ {:.0}%) · {}",
                        ratio * 100.0,
                        sc.id
                    ),
                    vec![
                        "--rsi".into(),
                        "--scenario".into(),
                        sc.id,
                        "--outer-agent".into(),
                        agent,
                        "--gate-trials".into(),
                        trials.to_string(),
                        "--gate-ratio".into(),
                        format!("{ratio:.3}"),
                        "--gate-perturb-xy".into(),
                        format!("{perturb_m:.4}"),
                    ],
                );
            }
        }
        if self.view.button(cx, ids!(df_replay_btn)).clicked(actions) {
            if let Some(sc) = self.current().cloned() {
                let (_, trials, ratio, perturb_m) = self.read_gate_args(cx);
                self.spawn_orchestrate_job(
                    cx,
                    format!("Gate Verify ({trials} trials ≥ {:.0}%) · {}", ratio * 100.0, sc.id),
                    vec![
                        "--replay-skill".into(),
                        sc.id,
                        "--gate-trials".into(),
                        trials.to_string(),
                        "--gate-ratio".into(),
                        format!("{ratio:.3}"),
                        "--gate-perturb-xy".into(),
                        format!("{perturb_m:.4}"),
                    ],
                );
            }
        }
        if self.view.button(cx, ids!(df_codex_btn)).clicked(actions) {
            if let Some(sc) = self.current().cloned() {
                let (agent, trials, ratio, perturb_m) = self.read_gate_args(cx);
                self.spawn_orchestrate_job(
                    cx,
                    format!("Direct {agent} loop ({trials} trials ≥ {:.0}%) · {}", ratio * 100.0, sc.id),
                    vec![
                        "--scenario".into(),
                        sc.id,
                        "--outer-agent".into(),
                        agent,
                        "--gate-trials".into(),
                        trials.to_string(),
                        "--gate-ratio".into(),
                        format!("{ratio:.3}"),
                        "--gate-perturb-xy".into(),
                        format!("{perturb_m:.4}"),
                    ],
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
        if self.view.button(cx, ids!(df_builder_toggle)).clicked(actions) {
            self.builder_open = !self.builder_open;
        }
        if self.view.button(cx, ids!(df_import_scene_btn)).clicked(actions) {
            let aisle_root = runtime::user_data().join("aisle");
            let survey = dorobot_studio_core::survey::Survey::new(aisle_root.join("survey"));
            let task_name = survey.active_task_name_for("Nano");
            let instr = survey
                .active_bound_task_for("Nano")
                .ok()
                .flatten()
                .map(|b| b.instruction);
            match dora_factory::import_studio_scene_as_scenario(
                &aisle_root,
                task_name.as_deref(),
                instr.as_deref(),
            ) {
                Ok((imported_id, path)) => {
                    self.status_note = format!("Imported active scene → {}", path.display());
                    self.reload_catalog(cx, Some(&imported_id));
                }
                Err(e) => {
                    self.status_note = format!("Cannot import active scene: {e}");
                }
            }
        }
        if self.view.button(cx, ids!(df_create_btn)).clicked(actions) {
            let req = NewScenarioRequest {
                id: self.view.text_input(cx, ids!(df_new_id)).text(),
                title: self.view.text_input(cx, ids!(df_new_title)).text(),
                template: ScenarioTemplate::from_index(self.new_template_idx),
                target_color: COLOR_CHOICES
                    .get(self.new_color_idx)
                    .copied()
                    .unwrap_or("red")
                    .to_owned(),
                instruction: self.view.text_input(cx, ids!(df_new_instr)).text(),
            };
            match dora_factory::create_custom_scenario_in(&dora_factory::user_factory_dir(), &req) {
                Ok(path) => {
                    let created_id = dora_factory::sanitize_scenario_id(&req.id);
                    self.status_note = format!("Saved scenario → {}", path.display());
                    self.builder_open = false;
                    self.view.text_input(cx, ids!(df_new_id)).set_text(cx, "");
                    self.view.text_input(cx, ids!(df_new_title)).set_text(cx, "");
                    self.view.text_input(cx, ids!(df_new_instr)).set_text(cx, "");
                    self.reload_catalog(cx, Some(&created_id));
                }
                Err(e) => {
                    self.status_note = format!("Cannot save scenario: {e}");
                }
            }
        }

        for (id, idx) in [
            (ids!(df_cam_0) as &[LiveId], 0u8),
            (ids!(df_cam_1), 1u8),
            (ids!(df_cam_2), 2u8),
            (ids!(df_cam_3), 3u8),
        ] {
            if self.view.button(cx, id).clicked(actions) {
                self.gpu_win_idx = idx;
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
            .replay_scrubber(cx, ids!(df_scrubber))
            .action(actions)
        {
            ReplayScrubberAction::Seek(v) => {
                self.pinned_keyframe = None;
                self.cursor.pause();
                self.cursor.seek_norm(v);
            }
            ReplayScrubberAction::TogglePlay => {
                self.pinned_keyframe = None;
                self.cursor.toggle_play(Instant::now());
            }
            ReplayScrubberAction::StepBack => {
                self.pinned_keyframe = None;
                self.cursor.step_back();
            }
            ReplayScrubberAction::StepForward => {
                self.pinned_keyframe = None;
                self.cursor.step_forward();
            }
            ReplayScrubberAction::None => {}
        }
    }
}

impl DoraFactoryPaneRef {
    pub fn update(&self, cx: &mut Cx) {
        if let Some(mut inner) = self.borrow_mut() {
            inner.sync(cx);
        }
    }
}

impl Widget for DoraFactoryPane {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, scope: &mut Scope) {
        if !self.view.visible {
            return;
        }
        let actions = cx.capture_actions(|cx| self.view.handle_event(cx, event, scope));
        self.handle_panel_actions(cx, &actions);
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, scope: &mut Scope, walk: Walk) -> DrawStep {
        self.view.draw_walk(cx, scope, walk)
    }
}

fn parse_pose_list(val: &Value) -> Vec<(String, [f32; 3], [f32; 4])> {
    let mut out = Vec::new();
    let Some(arr) = val.as_array() else { return out };
    for item in arr {
        let Some(tup) = item.as_array() else { continue };
        if tup.len() < 3 {
            continue;
        }
        let Some(name) = tup[0].as_str() else { continue };
        let Some(p) = tup[1].as_array() else { continue };
        let Some(q) = tup[2].as_array() else { continue };
        if p.len() < 3 || q.len() < 4 {
            continue;
        }
        out.push((
            name.to_owned(),
            [
                p[0].as_f64().unwrap_or(0.0) as f32,
                p[1].as_f64().unwrap_or(0.0) as f32,
                p[2].as_f64().unwrap_or(0.0) as f32,
            ],
            [
                q[0].as_f64().unwrap_or(0.0) as f32,
                q[1].as_f64().unwrap_or(0.0) as f32,
                q[2].as_f64().unwrap_or(0.0) as f32,
                q[3].as_f64().unwrap_or(1.0) as f32,
            ],
        ));
    }
    out
}

fn parse_f32_3(val: &Value, default: [f32; 3]) -> [f32; 3] {
    val.as_array()
        .filter(|a| a.len() >= 3)
        .map(|a| {
            [
                a[0].as_f64().unwrap_or(default[0] as f64) as f32,
                a[1].as_f64().unwrap_or(default[1] as f64) as f32,
                a[2].as_f64().unwrap_or(default[2] as f64) as f32,
            ]
        })
        .unwrap_or(default)
}

fn parse_f32_4(val: &Value, default: [f32; 4]) -> [f32; 4] {
    val.as_array()
        .filter(|a| a.len() >= 4)
        .map(|a| {
            [
                a[0].as_f64().unwrap_or(default[0] as f64) as f32,
                a[1].as_f64().unwrap_or(default[1] as f64) as f32,
                a[2].as_f64().unwrap_or(default[2] as f64) as f32,
                a[3].as_f64().unwrap_or(default[3] as f64) as f32,
            ]
        })
        .unwrap_or(default)
}

fn frame_from_json(
    v: &Value,
    robot: &str,
    floor_z: f32,
    env_id: u64,
    env: Arc<NexusEnvironment>,
) -> LiveSceneFrame {
    let contacted: Vec<String> = v["contacted"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_owned))
        .collect();
    LiveSceneFrame {
        tick: v["tick"].as_u64().unwrap_or(0),
        step: v["step"].as_u64().unwrap_or(0) as usize,
        robot: robot.to_owned(),
        floor_z,
        base_pos: parse_f32_3(&v["base_pos"], [0.0, 0.0, 0.036]),
        base_quat: parse_f32_4(&v["base_quat"], [0.0, 0.0, 0.0, 1.0]),
        link_poses: parse_pose_list(&v["link_poses"]),
        dynamic_poses: parse_pose_list(&v["dynamic_poses"]),
        env,
        env_id,
        contacted,
        hud_note: v["hud_note"].as_str().map(str::to_owned),
    }
}

fn fetch_scene_frame_http(
    arena_url: &str,
    cached_env: &mut Option<(u64, Arc<NexusEnvironment>)>,
) -> Option<LiveSceneFrame> {
    let host_port = arena_url
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_end_matches('/')
        .split('/')
        .next()
        .unwrap_or("127.0.0.1:8766");
    let path = match cached_env {
        Some((id, _)) => format!("/scene/frame?have_env_id={id}"),
        None => "/scene/frame".to_owned(),
    };
    let mut stream = TcpStream::connect(host_port).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).ok()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).ok()?;
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let v: Value = serde_json::from_slice(&raw[sep + 4..]).ok()?;
    if v["ok"].as_bool() == Some(false) {
        return None;
    }
    let env_id = v["env_id"].as_u64().unwrap_or(1);
    let env_arc = if v["env"].is_object() {
        let parsed: NexusEnvironment = serde_json::from_value(v["env"].clone()).ok()?;
        let arc = Arc::new(parsed);
        *cached_env = Some((env_id, Arc::clone(&arc)));
        arc
    } else if let Some((cid, arc)) = cached_env.as_ref() {
        if *cid == env_id {
            Arc::clone(arc)
        } else {
            // Re-fetch with env on next tick
            *cached_env = None;
            return None;
        }
    } else {
        return None;
    };
    let robot = v["robot"].as_str().unwrap_or("Adora Nano");
    let floor_z = v["floor_z"].as_f64().unwrap_or(0.0) as f32;
    Some(frame_from_json(&v, robot, floor_z, env_id, env_arc))
}

fn load_gpu_replay_frames(path: &Path) -> Option<Vec<LiveSceneFrame>> {
    let bytes = std::fs::read(path).ok()?;
    let doc: Value = serde_json::from_slice(&bytes).ok()?;
    let env: NexusEnvironment = serde_json::from_value(doc["env"].clone()).ok()?;
    let env_arc = Arc::new(env);
    let robot = doc["robot"].as_str().unwrap_or("Adora Nano");
    let floor_z = doc["floor_z"].as_f64().unwrap_or(0.0) as f32;
    // Hash path bytes into a stable unique env_id so GPU mesh cache refreshes when switching skills.
    let mut h: u64 = 0xcbf29ce484222325;
    for b in path.to_string_lossy().as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let env_id = doc["env_id"].as_u64().unwrap_or(0) ^ h;
    let frames_arr = doc["frames"].as_array()?;
    let mut out = Vec::with_capacity(frames_arr.len());
    for fv in frames_arr {
        out.push(frame_from_json(fv, robot, floor_z, env_id, Arc::clone(&env_arc)));
    }
    Some(out)
}
