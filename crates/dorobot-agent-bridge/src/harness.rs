//! Unified Agent Harness layer shared across ALL external coding-agent callers:
//! 1. Sidebar persistent chat (`src/main.rs`)
//! 2. Task controller synthesis, scene composition & asset suggestions (`dorobot-studio-core`)
//! 3. Dora 1.1.0 Skill Factory Auto-RSI & direct outer-loop authoring (`dorobot-dora-factory`)
//!
//! Centralizes runtime alias parsing, Finder-safe binary discovery, read-only vs unrestricted
//! sandbox policy mapping, `idle_timeout` + `wall_timeout` + `TurnStop` cancellation,
//! normalized `BridgeEvent` streaming, and persistent multi-turn session management.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use crate::runtime_path::{is_executable_file, which_binary};
use crate::security::{short_runtime_dir, BridgeCredentials};
use crate::transports::{antigravity, claude, codex, octos, TurnStop};
use crate::types::{
    AgentError, AgentPolicy, BridgeEvent, LocalAgentProfile, RuntimeKind, TurnOutcome,
};

/// Unified execution sandbox tier across all 4 coding-agent runtimes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxMode {
    /// Strict read-only sandbox; runtime approvals declined automatically.
    /// Used by Task `prepare`, `scene_composition`, `asset_suggestions`, and Dora Factory distill/repair.
    ReadOnly,
    /// Workspace writes permitted subject to host approval gates.
    WorkspaceWrite,
    /// Unrestricted runtime (no sandbox, runtime approvals auto-accepted).
    /// Used when operator enables FullAccess/YOLO or during Dora Factory Phase 1 Exploration.
    DangerFullAccess,
}

impl SandboxMode {
    pub fn from_profile(profile: &LocalAgentProfile) -> Self {
        let yolo = profile.yolo_runtimes.contains(&profile.runtime);
        if yolo || profile.policy.unrestricted_runtime() {
            Self::DangerFullAccess
        } else {
            match profile.policy {
                AgentPolicy::ReadOnlyAdvisor => Self::ReadOnly,
                AgentPolicy::PreviewFirst | AgentPolicy::AutoApplyWithUndo => Self::ReadOnly,
                AgentPolicy::FullAccess => Self::DangerFullAccess,
            }
        }
    }

    pub fn is_unrestricted(self) -> bool {
        self == Self::DangerFullAccess
    }

    pub fn to_codex(self) -> codex::CodexSandbox {
        match self {
            Self::ReadOnly => codex::CodexSandbox::ReadOnly,
            Self::WorkspaceWrite => codex::CodexSandbox::WorkspaceWrite,
            Self::DangerFullAccess => codex::CodexSandbox::DangerFullAccess,
        }
    }

    pub fn to_octos(self, policy: AgentPolicy) -> octos::OctosPermissionProfile {
        if self.is_unrestricted() {
            octos::OctosPermissionProfile::DangerFullAccess
        } else {
            octos::OctosPermissionProfile::from_policy(policy, false)
        }
    }
}

/// Optional host MCP attachment for interactive studio turns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpAttachment {
    pub creds: BridgeCredentials,
    pub bridge_exe: PathBuf,
    pub bridge_args: Vec<String>,
    pub runtime_dir: PathBuf,
}

/// Complete specification for a one-shot streaming agent turn.
#[derive(Clone, Debug)]
pub struct AgentRunSpec {
    pub runtime: RuntimeKind,
    pub binary_override: Option<PathBuf>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub cwd: PathBuf,
    pub sandbox: SandboxMode,
    pub policy: AgentPolicy,
    pub turn_id: String,
    pub prompt: String,
    /// Optional local camera/evidence image files attached directly to the turn as native
    /// multimodal inputs (`localImage` on Codex app-server, `media` `FileRef` on Octos OUP).
    pub images: Vec<PathBuf>,
    pub ack_timeout: Duration,
    pub idle_timeout: Duration,
    pub wall_timeout: Option<Duration>,
}

impl AgentRunSpec {
    /// Build a run spec inheriting runtime, model, reasoning effort, and sandbox from a profile.
    pub fn from_profile(
        profile: &LocalAgentProfile,
        cwd: PathBuf,
        turn_id: impl Into<String>,
        prompt: impl Into<String>,
    ) -> Self {
        let sandbox = SandboxMode::from_profile(profile);
        let idle = match profile.runtime {
            RuntimeKind::Codex => {
                if sandbox.is_unrestricted() {
                    Duration::from_secs(900)
                } else {
                    Duration::from_secs(300)
                }
            }
            RuntimeKind::Octos => {
                if sandbox.is_unrestricted() {
                    Duration::from_secs(900)
                } else {
                    Duration::from_secs(300)
                }
            }
            RuntimeKind::Antigravity => Duration::from_secs(if sandbox.is_unrestricted() { 600 } else { 300 }),
            RuntimeKind::ClaudeCode => Duration::from_secs(if sandbox.is_unrestricted() { 600 } else { 300 }),
        };
        Self {
            runtime: profile.runtime,
            binary_override: None,
            model: (!profile.model_or_profile.trim().is_empty())
                .then(|| profile.model_or_profile.clone()),
            reasoning_effort: (!profile.reasoning_effort.trim().is_empty())
                .then(|| profile.reasoning_effort.clone()),
            cwd,
            sandbox,
            policy: profile.policy,
            turn_id: turn_id.into(),
            prompt: prompt.into(),
            images: Vec::new(),
            ack_timeout: profile.runtime.default_ack_timeout(),
            idle_timeout: idle,
            wall_timeout: None,
        }
    }

    /// Build a strictly read-only run spec (never inherits `FullAccess` or `yolo_runtimes`),
    /// enforcing the ADR 0003 synthesis security boundary structurally across all callers.
    pub fn read_only_from_profile(
        profile: &LocalAgentProfile,
        runtime_override: Option<RuntimeKind>,
        cwd: PathBuf,
        turn_id: impl Into<String>,
        prompt: impl Into<String>,
    ) -> Self {
        let mut safe_profile = profile.clone();
        if safe_profile.policy.unrestricted_runtime() {
            safe_profile.policy = AgentPolicy::default();
        }
        safe_profile.yolo_runtimes.clear();
        if let Some(rt) = runtime_override {
            if safe_profile.runtime != rt {
                safe_profile.runtime = rt;
                safe_profile.model_or_profile.clear();
            }
        }
        let mut spec = Self::from_profile(&safe_profile, cwd, turn_id, prompt);
        spec.sandbox = SandboxMode::ReadOnly;
        spec.wall_timeout = Some(Duration::from_secs(480));
        spec
    }
}

/// Structured result of a unified streaming agent turn.
#[derive(Clone, Debug)]
pub struct AgentRunResult {
    pub reply: String,
    pub runtime: RuntimeKind,
    pub binary: PathBuf,
    pub model: Option<String>,
    pub session_id: Option<String>,
    pub outcome: TurnOutcome,
    pub elapsed: Duration,
    pub tool_calls: usize,
}

/// Resolve the executable path for `runtime` in strict precedence order:
/// 1. Explicit `override_bin` (if executable file)
/// 2. Runtime-specific env var (`CODEX_BIN` / `AGY_BIN` / `CLAUDE_BIN` / `OCTOS_BIN`)
/// 3. Finder-safe `which_binary(runtime.default_binary())` using `agent_path()`
pub fn resolve_binary(
    runtime: RuntimeKind,
    override_bin: Option<&Path>,
) -> Result<PathBuf, AgentError> {
    if let Some(p) = override_bin {
        if is_executable_file(p) {
            return Ok(p.to_path_buf());
        }
    }
    if let Some(env_val) = std::env::var_os(runtime.binary_env_key()) {
        let p = PathBuf::from(env_val);
        if is_executable_file(&p) {
            return Ok(p);
        }
    }
    which_binary(runtime.default_binary()).ok_or_else(|| {
        AgentError::ProcessFailed(format!(
            "`{}` CLI not found locally",
            runtime.default_binary()
        ))
    })
}

/// Load a saved `LocalAgentProfile` from `path`, returning `None` if absent or unreadable.
pub fn load_profile_from_path(path: &Path) -> Option<LocalAgentProfile> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice::<LocalAgentProfile>(&bytes).ok()
}

fn next_event_with_deadlines(
    stop: &TurnStop,
    idle: Duration,
    wall_timeout: Option<Duration>,
    wall_deadline: Option<Instant>,
    mut poll: impl FnMut(Duration) -> Result<Option<BridgeEvent>, AgentError>,
) -> Result<Option<BridgeEvent>, AgentError> {
    const SLICE: Duration = Duration::from_millis(200);
    let mut quiet = Duration::ZERO;
    loop {
        if stop.is_stopped() {
            return Err(AgentError::Cancelled {
                outcome_unknown: true,
            });
        }
        if let Some(deadline) = wall_deadline {
            if Instant::now() >= deadline {
                return Err(AgentError::Timeout(
                    wall_timeout.unwrap_or(idle).as_millis().max(1) as u64,
                ));
            }
        }
        let step = match wall_deadline {
            Some(deadline) => SLICE
                .min(idle)
                .min(deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))),
            None => SLICE.min(idle),
        };
        match poll(step) {
            Err(AgentError::Timeout(_)) => {
                quiet += step;
                if quiet >= idle {
                    return Err(AgentError::Timeout(idle.as_millis() as u64));
                }
            }
            other => return other,
        }
    }
}

/// Execute one streaming agent turn over the unified native stdio bridge for any of the 4
/// runtimes (`Codex`, `Antigravity`, `ClaudeCode`, `Octos`), enforcing `SandboxMode`,
/// `idle_timeout`, `wall_timeout`, `TurnStop` cancellation, and process-group cleanup.
pub fn run_prompt_streaming<F>(
    spec: &AgentRunSpec,
    mut on_event: F,
    stop: &TurnStop,
) -> Result<AgentRunResult, AgentError>
where
    F: FnMut(BridgeEvent) -> Result<(), AgentError>,
{
    let started = Instant::now();
    let wall_deadline = spec.wall_timeout.map(|d| started + d);
    let bin = resolve_binary(spec.runtime, spec.binary_override.as_deref())?;
    let mut reply = String::new();
    let mut final_msg: Option<String> = None;
    let mut session_id: Option<String> = None;
    let mut outcome = TurnOutcome::Completed;
    let mut tool_calls = 0usize;

    let mut observe = |ev: BridgeEvent| -> Result<bool, AgentError> {
        let done = matches!(ev, BridgeEvent::TurnCompleted { .. });
        match &ev {
            BridgeEvent::SessionReady { session_id: sid, .. } => {
                if sid.is_some() {
                    session_id = sid.clone();
                }
            }
            BridgeEvent::AssistantDelta { text, .. } => reply.push_str(text),
            BridgeEvent::AssistantMessage { text, .. } => final_msg = Some(text.clone()),
            BridgeEvent::ToolStarted { .. } => tool_calls += 1,
            BridgeEvent::TurnCompleted { outcome: o, .. } => outcome = o.clone(),
            _ => {}
        }
        on_event(ev)?;
        Ok(done)
    };

    match spec.runtime {
        RuntimeKind::Codex => {
            let sandbox = spec.sandbox.to_codex();
            let mut cfg = codex::CodexLaunchConfig::native(
                bin.clone(),
                spec.cwd.clone(),
                spec.model.clone(),
                sandbox,
            );
            cfg.ack_timeout_ms = spec.ack_timeout.as_millis() as u64;
            let mut session = codex::CodexAppServerSession::spawn(&cfg, None)?;
            session.initialize()?;
            let thread_id = session.thread_start(&spec.cwd, sandbox)?;
            let _ = observe(BridgeEvent::SessionReady {
                runtime: RuntimeKind::Codex,
                protocol: "codex app-server --listen stdio://".into(),
                session_id: Some(thread_id.clone()),
            })?;
            let start_res = session.turn_start_with_images(
                &thread_id,
                &spec.prompt,
                &spec.images,
                sandbox,
                spec.model.as_deref(),
                spec.reasoning_effort.as_deref(),
            )?;
            let active_turn_id = start_res["turn"]["id"]
                .as_str()
                .or_else(|| start_res["id"].as_str())
                .map(str::to_owned);
            let soft_warn_at = spec
                .wall_timeout
                .filter(|d| d.as_secs() >= 60)
                .map(|d| started + Duration::from_secs_f64(d.as_secs_f64() * 0.85));
            let mut soft_warn_sent = false;
            let ended = (|| {
                while let Some(ev) = next_event_with_deadlines(
                    stop,
                    spec.idle_timeout,
                    spec.wall_timeout,
                    wall_deadline,
                    |slice| {
                        if !soft_warn_sent {
                            if let (Some(warn_at), Some(deadline)) = (soft_warn_at, wall_deadline) {
                                if Instant::now() >= warn_at {
                                    soft_warn_sent = true;
                                    let rem_s = deadline
                                        .saturating_duration_since(Instant::now())
                                        .as_secs()
                                        .max(1);
                                    let _ = session.turn_steer_async(
                                        &thread_id,
                                        active_turn_id.as_deref(),
                                        &format!(
                                            "Budget notice: ~{rem_s}s remaining before wall timeout. Please wrap up and emit your final output cleanly."
                                        ),
                                    );
                                }
                            }
                        }
                        session.next_event(slice, |_method, _params| {
                            sandbox.accepts_runtime_approvals() && !stop.is_stopped()
                        })
                    },
                )?
                {
                    if observe(ev)? {
                        break;
                    }
                }
                Ok(())
            })();
            session.interrupt_and_kill();
            ended?;
        }
        RuntimeKind::Antigravity => {
            let cfg = antigravity::AgyHarnessConfig {
                binary: bin.clone(),
                cwd: spec.cwd.clone(),
                model: spec.model.clone(),
                effort: spec.reasoning_effort.clone(),
                policy: if spec.sandbox.is_unrestricted() {
                    AgentPolicy::FullAccess
                } else {
                    spec.policy
                },
                yolo: spec.sandbox.is_unrestricted(),
                resume_session_id: None,
                creds: None,
                mcp_bridge_exe: None,
                mcp_bridge_args: Vec::new(),
                ack_timeout_ms: spec.ack_timeout.as_millis() as u64,
            };
            let client = antigravity::AgyHarnessClient::connect(cfg)?;
            let _ = observe(BridgeEvent::SessionReady {
                runtime: RuntimeKind::Antigravity,
                protocol: "agy acp --stdio".into(),
                session_id: Some(client.session_id().to_owned()),
            })?;
            let (turn_tx, turn_rx) = mpsc::channel::<BridgeEvent>();
            client.start_turn(
                spec.prompt.clone(),
                spec.model.clone(),
                spec.reasoning_effort.clone(),
                turn_tx,
                Arc::new(|| {}),
            )?;
            let mut last_activity = Instant::now();
            let ended = (|| {
                loop {
                    if stop.is_stopped() {
                        let _ = client.interrupt_turn();
                        return Err(AgentError::Cancelled {
                            outcome_unknown: false,
                        });
                    }
                    if let Some(deadline) = wall_deadline {
                        if Instant::now() >= deadline {
                            let _ = client.interrupt_turn();
                            return Err(AgentError::Timeout(
                                spec.wall_timeout.unwrap_or(spec.idle_timeout).as_millis() as u64,
                            ));
                        }
                    }
                    if last_activity.elapsed() >= spec.idle_timeout {
                        let _ = client.interrupt_turn();
                        return Err(AgentError::Timeout(spec.idle_timeout.as_millis() as u64));
                    }
                    match turn_rx.recv_timeout(Duration::from_millis(120)) {
                        Ok(ev) => {
                            last_activity = Instant::now();
                            if observe(ev)? {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                Ok(())
            })();
            client.shutdown();
            ended?;
        }
        RuntimeKind::ClaudeCode => {
            let mut cfg = claude::ClaudeLaunchConfig::native(
                bin.clone(),
                spec.cwd.clone(),
                spec.model.clone(),
            );
            cfg.effort = spec.reasoning_effort.clone();
            cfg.bypass_permissions = spec.sandbox.is_unrestricted();
            cfg.ack_timeout_ms = spec.ack_timeout.as_millis() as u64;
            let mut runner = claude::ClaudeTurnRunner::start(&cfg, &spec.prompt, None)?;
            let idle = spec.idle_timeout.max(runner.idle_allowance());
            let ended = (|| {
                while let Some(ev) = next_event_with_deadlines(
                    stop,
                    idle,
                    spec.wall_timeout,
                    wall_deadline,
                    |slice| runner.next_event_within(slice),
                )?
                {
                    if observe(ev)? {
                        break;
                    }
                }
                Ok(())
            })();
            runner.interrupt_and_kill();
            ended?;
        }
        RuntimeKind::Octos => {
            let profile_name = spec
                .model
                .clone()
                .filter(|s| octos::is_valid_profile_id(s))
                .unwrap_or_else(|| "default".into());
            // Use a short isolated instance dir when available so one-shot Octos turns
            // never contend with Sidebar Chat's persistent Octos runtime socket.
            let temp_instance_dir = short_runtime_dir("octos-1").ok();
            let cfg = octos::OctosLaunchConfig {
                binary: bin.clone(),
                mode: octos::OctosMode::OupStdio,
                solo_full_access: spec.sandbox.is_unrestricted(),
                cwd: spec.cwd.clone(),
                instance_data_dir: temp_instance_dir.clone(),
                provider: None,
                model: None,
                ack_timeout_ms: spec.ack_timeout.as_millis() as u64,
            };
            let mut session = octos::OctosStdioSession::spawn(&cfg, None)?;
            let ended = (|| {
                session.handshake()?;
                let sid = session.open_session(&profile_name, &spec.cwd)?;
                let _ = observe(BridgeEvent::SessionReady {
                    runtime: RuntimeKind::Octos,
                    protocol: octos::OUP_PROTOCOL.into(),
                    session_id: Some(sid.clone()),
                })?;
                session.send_turn_with_images(&sid, &spec.prompt, &spec.images)?;
                let soft_warn_at = spec
                    .wall_timeout
                    .filter(|d| d.as_secs() >= 60)
                    .map(|d| started + Duration::from_secs_f64(d.as_secs_f64() * 0.85));
                let mut soft_warn_sent = false;
                while let Some(ev) = next_event_with_deadlines(
                    stop,
                    spec.idle_timeout,
                    spec.wall_timeout,
                    wall_deadline,
                    |slice| {
                        if !soft_warn_sent {
                            if let (Some(warn_at), Some(deadline)) = (soft_warn_at, wall_deadline) {
                                if Instant::now() >= warn_at {
                                    soft_warn_sent = true;
                                    let rem_s = deadline
                                        .saturating_duration_since(Instant::now())
                                        .as_secs()
                                        .max(1);
                                    let _ = session.steer_turn_async(
                                        &sid,
                                        None,
                                        &format!(
                                            "Budget notice: ~{rem_s}s remaining before wall timeout. Please wrap up and emit your final output cleanly."
                                        ),
                                    );
                                }
                            }
                        }
                        session.next_event(slice)
                    },
                )?
                {
                    if observe(ev)? {
                        break;
                    }
                }
                Ok(())
            })();
            session.interrupt_and_kill();
            if let Some(dir) = temp_instance_dir {
                let _ = fs::remove_dir_all(dir);
            }
            ended?;
        }
    }

    Ok(AgentRunResult {
        reply: final_msg.unwrap_or(reply),
        runtime: spec.runtime,
        binary: bin,
        model: spec.model.clone(),
        session_id,
        outcome,
        elapsed: started.elapsed(),
        tool_calls,
    })
}

/// Persistent multi-turn session manager unifying Codex app-server, Antigravity ACP,
/// and Octos OUP harnesses behind ONE handle (replacing 3 separate `*HarnessClient` slots).
#[derive(Default)]
pub struct AgentHarness {
    codex: Option<codex::CodexHarnessClient>,
    antigravity: Option<antigravity::AgyHarnessClient>,
    octos: Option<octos::OctosHarnessClient>,
}

impl AgentHarness {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn shutdown_runtime(&mut self, runtime: RuntimeKind) {
        match runtime {
            RuntimeKind::Codex => {
                if let Some(c) = self.codex.take() {
                    c.shutdown();
                }
            }
            RuntimeKind::Antigravity => {
                if let Some(c) = self.antigravity.take() {
                    c.shutdown();
                }
            }
            RuntimeKind::Octos => {
                if let Some(c) = self.octos.take() {
                    c.shutdown();
                }
            }
            RuntimeKind::ClaudeCode => {}
        }
    }

    pub fn shutdown_all(&mut self) {
        for rt in RuntimeKind::ALL {
            self.shutdown_runtime(rt);
        }
    }

    pub fn has_live_session(&self, runtime: RuntimeKind) -> bool {
        match runtime {
            RuntimeKind::Codex => self.codex.is_some(),
            RuntimeKind::Antigravity => self.antigravity.is_some(),
            RuntimeKind::Octos => self.octos.is_some(),
            RuntimeKind::ClaudeCode => false,
        }
    }

    pub fn ensure_codex(
        &mut self,
        cfg: codex::CodexHarnessConfig,
    ) -> Result<&codex::CodexHarnessClient, AgentError> {
        let compatible = self.codex.as_ref().is_some_and(|c| c.compatible_with(&cfg));
        if !compatible {
            self.shutdown_runtime(RuntimeKind::Codex);
            let client = codex::CodexHarnessClient::connect(cfg)?;
            self.codex = Some(client);
        }
        Ok(self.codex.as_ref().expect("connected codex client"))
    }

    pub fn ensure_antigravity(
        &mut self,
        cfg: antigravity::AgyHarnessConfig,
    ) -> Result<&antigravity::AgyHarnessClient, AgentError> {
        let compatible = self
            .antigravity
            .as_ref()
            .is_some_and(|c| c.compatible_with(&cfg));
        if !compatible {
            self.shutdown_runtime(RuntimeKind::Antigravity);
            let client = antigravity::AgyHarnessClient::connect(cfg)?;
            self.antigravity = Some(client);
        }
        Ok(self
            .antigravity
            .as_ref()
            .expect("connected antigravity client"))
    }

    pub fn ensure_octos(
        &mut self,
        cfg: octos::OctosHarnessConfig,
    ) -> Result<&octos::OctosHarnessClient, AgentError> {
        let compatible = self.octos.as_ref().is_some_and(|c| c.compatible_with(&cfg));
        if !compatible {
            self.shutdown_runtime(RuntimeKind::Octos);
            let client = octos::OctosHarnessClient::connect(cfg)?;
            self.octos = Some(client);
        } else if let Some(existing) = self.octos.as_mut() {
            if existing.config().permission != cfg.permission {
                existing.update_permission(cfg.permission)?;
            }
        }
        Ok(self.octos.as_ref().expect("connected octos client"))
    }

    /// Gracefully interrupts any currently active persistent turn across all connected runtimes.
    pub fn interrupt_active_turns(&self) {
        if let Some(c) = self.octos.as_ref() {
            if c.active_turn_id().is_some() {
                let _ = c.interrupt_turn();
            }
        }
        if let Some(c) = self.codex.as_ref() {
            if c.active_turn_id().is_some() {
                let _ = c.interrupt_turn();
            }
        }
        if let Some(c) = self.antigravity.as_ref() {
            if c.active_turn_id().is_some() {
                let _ = c.interrupt_turn();
            }
        }
    }

    pub fn steer_turn(&self, runtime: RuntimeKind, text: String) -> Result<bool, AgentError> {
        match runtime {
            RuntimeKind::Codex => match self.codex.as_ref() {
                Some(c) => {
                    c.steer_turn(text)?;
                    Ok(true)
                }
                None => Ok(false),
            },
            RuntimeKind::Octos => match self.octos.as_ref() {
                Some(c) => {
                    c.steer_turn(text)?;
                    Ok(true)
                }
                None => Ok(false),
            },
            RuntimeKind::Antigravity | RuntimeKind::ClaudeCode => Ok(false),
        }
    }

    pub fn interrupt_turn(&self, runtime: RuntimeKind) -> Result<(), AgentError> {
        match runtime {
            RuntimeKind::Codex => {
                if let Some(c) = self.codex.as_ref() {
                    c.interrupt_turn()?;
                }
                Ok(())
            }
            RuntimeKind::Antigravity => {
                if let Some(c) = self.antigravity.as_ref() {
                    c.interrupt_turn()?;
                }
                Ok(())
            }
            RuntimeKind::Octos => {
                if let Some(c) = self.octos.as_ref() {
                    c.interrupt_turn()?;
                }
                Ok(())
            }
            RuntimeKind::ClaudeCode => Ok(()),
        }
    }

    pub fn respond_approval(
        &self,
        runtime: RuntimeKind,
        approval_id: &str,
        approve: bool,
        note: &str,
    ) {
        match runtime {
            RuntimeKind::Octos => {
                if let Some(c) = self.octos.as_ref() {
                    let _ = c.respond_approval(
                        approval_id.to_owned(),
                        approve,
                        None,
                        Some(note.to_owned()),
                    );
                }
            }
            RuntimeKind::Codex => {
                if let Some(c) = self.codex.as_ref() {
                    let _ = c.respond_approval(approval_id.to_owned(), approve);
                }
            }
            RuntimeKind::Antigravity => {
                if let Some(c) = self.antigravity.as_ref() {
                    let _ = c.respond_approval(approval_id.to_owned(), approve);
                }
            }
            RuntimeKind::ClaudeCode => {}
        }
    }

    pub fn respond_question(
        &self,
        runtime: RuntimeKind,
        question_id: String,
        selected_labels: Vec<String>,
        free_text: Option<String>,
    ) -> Result<(), AgentError> {
        match runtime {
            RuntimeKind::Octos => match self.octos.as_ref() {
                Some(c) => c.respond_question(question_id, selected_labels, free_text),
                None => Err(AgentError::ProcessFailed("Octos harness unavailable".into())),
            },
            RuntimeKind::Codex => match self.codex.as_ref() {
                Some(c) => c.respond_question(question_id, selected_labels, free_text),
                None => Err(AgentError::ProcessFailed("Codex harness unavailable".into())),
            },
            RuntimeKind::Antigravity => match self.antigravity.as_ref() {
                Some(c) => c.respond_question(question_id, selected_labels, free_text),
                None => Err(AgentError::ProcessFailed(
                    "Antigravity harness unavailable".into(),
                )),
            },
            RuntimeKind::ClaudeCode => Err(AgentError::InvalidArgs(
                "Claude Code does not support mid-turn questions".into(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_alias_parser_and_read_only_sandbox_invariant() {
        assert_eq!(RuntimeKind::parse_alias("codex"), Some(RuntimeKind::Codex));
        assert_eq!(RuntimeKind::parse_alias("AGY"), Some(RuntimeKind::Antigravity));
        assert_eq!(
            RuntimeKind::parse_alias("antigravity"),
            Some(RuntimeKind::Antigravity)
        );
        assert_eq!(
            RuntimeKind::parse_alias("claude-code"),
            Some(RuntimeKind::ClaudeCode)
        );
        assert_eq!(
            RuntimeKind::parse_alias("octos-deepseek"),
            Some(RuntimeKind::Octos)
        );
        assert_eq!(RuntimeKind::parse_alias("unknown"), None);

        let mut profile = LocalAgentProfile::default();
        profile.runtime = RuntimeKind::Codex;
        profile.policy = AgentPolicy::FullAccess;
        profile.yolo_runtimes.insert(RuntimeKind::Codex);
        profile.model_or_profile = "gpt-5".into();

        // Standard profile preserves DangerFullAccess; read_only_from_profile strips it unconditionally.
        assert_eq!(SandboxMode::from_profile(&profile), SandboxMode::DangerFullAccess);
        let ro = AgentRunSpec::read_only_from_profile(
            &profile,
            None,
            PathBuf::from("."),
            "test-turn",
            "hello",
        );
        assert_eq!(ro.sandbox, SandboxMode::ReadOnly);
        assert!(!ro.policy.unrestricted_runtime());
        assert_eq!(ro.model.as_deref(), Some("gpt-5"));

        // Overriding runtime clears mismatched model.
        let ro_octos = AgentRunSpec::read_only_from_profile(
            &profile,
            Some(RuntimeKind::Octos),
            PathBuf::from("."),
            "test-turn",
            "hello",
        );
        assert_eq!(ro_octos.runtime, RuntimeKind::Octos);
        assert_eq!(ro_octos.model, None);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_binary_prefers_explicit_override() {
        use std::os::unix::fs::PermissionsExt;
        let dir = short_runtime_dir("harness-bin").unwrap();
        let exe = dir.join("fake-codex");
        fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();

        let got = resolve_binary(RuntimeKind::Codex, Some(&exe)).unwrap();
        assert_eq!(got, exe);
        let _ = fs::remove_dir_all(dir);
    }
}
