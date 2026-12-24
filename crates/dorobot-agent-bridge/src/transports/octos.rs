//! Octos native stdio transports & persistent OUP harness (ADR 0003 D3.1):
//! 1. Full persistent OUP harness (`OctosHarnessClient`): long-lived `octos serve --stdio`
//!    speaking `octos-ui/v1alpha1` with `--instance-data-dir`, Studio MCP skill attachment
//!    (`OCTOS_SKILLS_PATH` with env-var-name forwarding — zero secrets on disk), multi-turn
//!    session continuity, graceful `turn/interrupt`, mid-turn `turn/steer`, interactive
//!    `approval/respond` & `user_question/respond`, and rich `projection/envelope` v2 parsing.
//! 2. Low-level `OctosStdioSession` supporting OUP (`octos serve --stdio`) and ACP fallback
//!    (`octos acp --profile coding-full`).

use crate::security::{
    apply_sanitized_env, short_runtime_dir, write_owner_only_file, BridgeCredentials,
    ProcessGroupChild, ENV_AGENT_CAPABILITY, ENV_CONTROL_SOCK, ENV_FENCE_GEN, ENV_SESSION_ID,
};
use crate::types::{
    AgentError, AgentPolicy, BridgeEvent, QuestionOption, RuntimeKind, TurnOutcome,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

pub const OUP_PROTOCOL: &str = "octos-ui/v1alpha1";

pub const OUP_FEATURES: &[&str] = &[
    "projection.envelope.v2",
    "approval.typed.v1",
    "session.workspace_cwd.v1",
    "user_question.v1",
    "turn.steer_active_only.v1",
    "runtime.host_scoped_profile.v1",
    "plan.todos.v1",
    "event.turn_steer_dropped.v1",
    "coding.agent_control.v1",
    "coding.goal_runtime.v1",
    "context.lifecycle.v1",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OctosMode {
    /// Primary Hagency Desktop OUP transport (`octos serve --stdio`).
    OupStdio,
    /// Fallback ACP transport (`octos acp --profile coding-full`).
    AcpCodingFull,
}

/// Octos session permission profile mapped from AISLE Studio's `AgentPolicy` + YOLO toggle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OctosPermissionProfile {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

impl OctosPermissionProfile {
    pub fn from_policy(policy: AgentPolicy, yolo: bool) -> Self {
        if yolo || policy == AgentPolicy::FullAccess {
            Self::DangerFullAccess
        } else if policy == AgentPolicy::ReadOnlyAdvisor {
            Self::ReadOnly
        } else {
            Self::WorkspaceWrite
        }
    }

    pub fn needs_solo_flag(self) -> bool {
        matches!(self, Self::WorkspaceWrite | Self::DangerFullAccess)
    }

    pub fn as_update_json(self) -> Value {
        match self {
            Self::ReadOnly => {
                json!({ "mode": "read_only", "network": "deny", "approval_policy": "on-request" })
            }
            Self::WorkspaceWrite => {
                json!({ "mode": "workspace_write", "network": "allow", "approval_policy": "on-request" })
            }
            Self::DangerFullAccess => {
                json!({ "mode": "danger_full_access", "network": "allow", "approval_policy": "never" })
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct OctosLaunchConfig {
    pub binary: PathBuf,
    pub mode: OctosMode,
    /// Operator-selected full access for a dedicated local stdio session.
    pub solo_full_access: bool,
    pub cwd: PathBuf,
    pub instance_data_dir: Option<PathBuf>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub ack_timeout_ms: u64,
}

impl OctosLaunchConfig {
    /// Writes isolated Octos config (`sessions_in_cwd: false`, no unintended project hooks).
    pub fn write_isolated_config(&self, dir: &Path) -> std::io::Result<PathBuf> {
        let path = dir.join("octos-isolated.json");
        let bytes = br#"{"version":1,"hooks":[],"mcp_servers":[],"appui":{"sessions_in_cwd":false}}"#;
        write_owner_only_file(&path, bytes)?;
        Ok(path)
    }

    pub fn build_args(&self, config_path: Option<&Path>) -> Vec<String> {
        match self.mode {
            OctosMode::OupStdio => {
                let mut args = vec![
                    "serve".to_owned(),
                    "--stdio".into(),
                    "--cwd".into(),
                    self.cwd.to_string_lossy().into_owned(),
                ];
                if self.solo_full_access {
                    args.push("--solo".into());
                }
                if let Some(inst) = &self.instance_data_dir {
                    args.push("--instance-data-dir".into());
                    args.push(inst.to_string_lossy().into_owned());
                }
                if let Some(cfg) = config_path {
                    args.push("--config".into());
                    args.push(cfg.to_string_lossy().into_owned());
                }
                args
            }
            OctosMode::AcpCodingFull => {
                // Mandatory `--profile coding-full` so MCP tools stay active.
                let mut args = vec![
                    "acp".to_owned(),
                    "--profile".into(),
                    "coding-full".into(),
                    "--cwd".into(),
                    self.cwd.to_string_lossy().into_owned(),
                ];
                if let Some(p) = &self.provider {
                    args.push("--provider".into());
                    args.push(p.clone());
                }
                if let Some(m) = &self.model {
                    args.push("--model".into());
                    args.push(m.clone());
                }
                if let Some(cfg) = config_path {
                    args.push("--config".into());
                    args.push(cfg.to_string_lossy().into_owned());
                }
                args
            }
        }
    }
}

/// Configuration for the full persistent Octos OUP harness (`OctosHarnessClient`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OctosHarnessConfig {
    pub binary: PathBuf,
    pub profile_id: String,
    pub cwd: PathBuf,
    pub permission: OctosPermissionProfile,
    pub instance_data_dir: PathBuf,
    pub session_id: String,
    pub creds: Option<BridgeCredentials>,
    pub mcp_bridge_exe: Option<PathBuf>,
    pub ack_timeout_ms: u64,
}

impl OctosHarnessConfig {
    /// Deterministic, workspace-scoped persistent session key so Octos keeps multi-turn
    /// history, compaction, memory, and goals across Studio turns.
    pub fn stable_session_id(profile_id: &str, cwd: &Path) -> String {
        let safe_profile = if is_valid_profile_id(profile_id) {
            profile_id
        } else {
            "default"
        };
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in cwd.to_string_lossy().as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{safe_profile}:local:aisle-studio-{h:08x}")
    }
}

/// Writes an Octos extras-only skill manifest (`<skills_root>/aisle-studio-mcp/manifest.json`)
/// that attaches AISLE Studio's local MCP bridge (`<bridge_exe> --mcp-bridge`).
///
/// Only environment variable NAMES are written to disk (`SkillMcpServer::env: Vec<String>`);
/// the ephemeral socket path and capability token stay strictly in the child process environment.
pub fn write_aisle_mcp_skill(skills_root: &Path, bridge_exe: &Path) -> std::io::Result<PathBuf> {
    let skill_dir = skills_root.join("aisle-studio-mcp");
    let manifest_path = skill_dir.join("manifest.json");
    let manifest = json!({
        "id": "aisle-studio-mcp",
        "name": "aisle-studio-mcp",
        "version": "1.0.0",
        "mcp_servers": [
            {
                "command": bridge_exe.to_string_lossy(),
                "args": ["--mcp-bridge"],
                "env": [
                    ENV_CONTROL_SOCK,
                    ENV_AGENT_CAPABILITY,
                    ENV_SESSION_ID,
                    ENV_FENCE_GEN
                ]
            }
        ]
    });
    let bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    write_owner_only_file(&manifest_path, &bytes)?;
    Ok(manifest_path)
}

/// Active Octos stdio session supporting both primary OUP (`octos serve --stdio`)
/// and fallback ACP (`octos acp --profile coding-full`).
pub struct OctosStdioSession {
    mode: OctosMode,
    solo_full_access: bool,
    child: ProcessGroupChild,
    stdin: std::process::ChildStdin,
    rx: mpsc::Receiver<Result<String, String>>,
    stderr_tail: Arc<Mutex<String>>,
    next_id: u64,
    ack_timeout: Duration,
    pending_events: std::collections::VecDeque<BridgeEvent>,
}

impl OctosStdioSession {
    pub fn spawn(
        cfg: &OctosLaunchConfig,
        creds: Option<&BridgeCredentials>,
    ) -> Result<Self, AgentError> {
        let config_path = if let Some(inst) = &cfg.instance_data_dir {
            Some(
                cfg.write_isolated_config(inst)
                    .map_err(|e| AgentError::ProcessFailed(format!("write octos config: {e}")))?,
            )
        } else {
            None
        };
        let mut cmd = Command::new(&cfg.binary);
        cmd.args(cfg.build_args(config_path.as_deref()));
        cmd.current_dir(&cfg.cwd);
        apply_sanitized_env(&mut cmd, creds);
        Self::from_command(
            cmd,
            cfg.mode,
            cfg.solo_full_access,
            Duration::from_millis(cfg.ack_timeout_ms),
        )
    }

    /// Spawns a full-harness `octos serve --stdio` process with its own `--instance-data-dir`
    /// (preserving the user's `~/.octos` profiles, skills, hooks, and LLM keys without lock
    /// contention) and optional Studio MCP skill attachment via `OCTOS_SKILLS_PATH`.
    pub fn spawn_harness(cfg: &OctosHarnessConfig) -> Result<Self, AgentError> {
        std::fs::create_dir_all(&cfg.instance_data_dir).map_err(|e| {
            AgentError::ProcessFailed(format!("create octos instance_data_dir: {e}"))
        })?;
        let mut args = vec![
            "serve".to_owned(),
            "--stdio".into(),
            "--cwd".into(),
            cfg.cwd.to_string_lossy().into_owned(),
            "--instance-data-dir".into(),
            cfg.instance_data_dir.to_string_lossy().into_owned(),
        ];
        if cfg.permission.needs_solo_flag() {
            args.push("--solo".into());
        }
        let mut cmd = Command::new(&cfg.binary);
        cmd.args(&args);
        cmd.current_dir(&cfg.cwd);
        apply_sanitized_env(&mut cmd, cfg.creds.as_ref());

        // Wire AISLE Studio's local MCP bridge into Octos's native plugin loader without writing
        // any bridge secrets to disk.
        if let (Some(_creds), Some(bridge_exe)) = (&cfg.creds, &cfg.mcp_bridge_exe) {
            let skills_root = cfg.instance_data_dir.join("aisle-skills");
            write_aisle_mcp_skill(&skills_root, bridge_exe).map_err(|e| {
                AgentError::ProcessFailed(format!("write aisle-studio-mcp skill: {e}"))
            })?;
            let skills_path = match std::env::var("OCTOS_SKILLS_PATH") {
                Ok(existing) if !existing.trim().is_empty() => {
                    format!("{}:{existing}", skills_root.to_string_lossy())
                }
                _ => skills_root.to_string_lossy().into_owned(),
            };
            cmd.env("OCTOS_SKILLS_PATH", skills_path);
        } else if let Ok(existing) = std::env::var("OCTOS_SKILLS_PATH") {
            if !existing.trim().is_empty() {
                cmd.env("OCTOS_SKILLS_PATH", existing);
            }
        }

        Self::from_command(
            cmd,
            OctosMode::OupStdio,
            cfg.permission.needs_solo_flag(),
            Duration::from_millis(cfg.ack_timeout_ms),
        )
    }

    fn from_command(
        cmd: Command,
        mode: OctosMode,
        solo_full_access: bool,
        ack_timeout: Duration,
    ) -> Result<Self, AgentError> {
        let mut child = ProcessGroupChild::spawn(cmd)
            .map_err(|e| AgentError::ProcessFailed(format!("spawn octos: {e}")))?;
        let stdin = child
            .inner_mut()
            .stdin
            .take()
            .ok_or_else(|| AgentError::ProcessFailed("octos stdin unavailable".into()))?;
        let stdout = child
            .inner_mut()
            .stdout
            .take()
            .ok_or_else(|| AgentError::ProcessFailed("octos stdout unavailable".into()))?;
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(mut stderr) = child.inner_mut().stderr.take() {
            let sink = Arc::clone(&stderr_tail);
            let _ = std::thread::Builder::new()
                .name("aisle-octos-stderr".into())
                .spawn(move || {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = stderr.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        let chunk = String::from_utf8_lossy(&buf[..n]);
                        let mut guard = sink.lock().unwrap_or_else(|e| e.into_inner());
                        guard.push_str(&chunk);
                        if guard.len() > 8192 {
                            let trim = guard.len() - 4096;
                            guard.drain(..trim);
                        }
                    }
                });
        }

        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("aisle-octos-stdout".into())
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    match line {
                        Ok(l) => {
                            if tx.send(Ok(l)).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e.to_string()));
                            break;
                        }
                    }
                }
            })
            .map_err(|e| AgentError::ProcessFailed(e.to_string()))?;

        Ok(Self {
            mode,
            solo_full_access,
            child,
            stdin,
            rx,
            stderr_tail,
            next_id: 0,
            ack_timeout,
            pending_events: std::collections::VecDeque::new(),
        })
    }

    pub fn stderr_snapshot(&self) -> String {
        self.stderr_tail
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Performs the verified handshake for the active mode:
    /// - OUP (`octos serve --stdio`): `client_hello` -> verifies `server_hello` + `octos-ui/v1alpha1`.
    /// - ACP (`octos acp --profile coding-full`): standard ACP `initialize`.
    pub fn handshake(&mut self) -> Result<Value, AgentError> {
        match self.mode {
            OctosMode::OupStdio => {
                let answer = self.rpc_call_str_id(
                    "client_hello",
                    json!({
                        "transport": "stdio",
                        "client": "aisle-studio",
                        "supported_features": OUP_FEATURES
                    }),
                )?;
                let protocol = answer
                    .get("capabilities")
                    .and_then(|c| c.get("version"))
                    .and_then(|v| v.get("protocol"))
                    .and_then(Value::as_str);
                if answer.get("type").and_then(Value::as_str) != Some("server_hello")
                    || protocol != Some(OUP_PROTOCOL)
                {
                    return Err(AgentError::Protocol(format!(
                        "unexpected Octos OUP hello response: {answer}"
                    )));
                }
                Ok(answer)
            }
            OctosMode::AcpCodingFull => self.rpc_call_num_id(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {}
                }),
            ),
        }
    }

    /// Opens an ephemeral OUP session bound to `profile_id` and `cwd` (legacy one-shot contract):
    /// `permission/profile/set` -> `session/open`.
    pub fn open_session(&mut self, profile_id: &str, cwd: &Path) -> Result<String, AgentError> {
        let safe_profile = if is_valid_profile_id(profile_id) {
            profile_id
        } else {
            "default"
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let session_id = format!("{safe_profile}:local:aisle-{nanos:x}");
        let permission = if self.solo_full_access {
            OctosPermissionProfile::DangerFullAccess
        } else {
            OctosPermissionProfile::ReadOnly
        };
        self.open_session_with_options(safe_profile, cwd, &session_id, permission)
    }

    /// Opens or resumes a specific OUP session ID with an explicit `OctosPermissionProfile`.
    /// Calls `session/open` BEFORE `permission/profile/set` because Octos 2.1.0+ strictly validates
    /// that the session exists (`-32100 unknown_session` otherwise).
    pub fn open_session_with_options(
        &mut self,
        profile_id: &str,
        cwd: &Path,
        session_id: &str,
        permission: OctosPermissionProfile,
    ) -> Result<String, AgentError> {
        let safe_profile = if is_valid_profile_id(profile_id) {
            profile_id
        } else {
            "default"
        };
        let cwd_str = cwd.to_string_lossy().into_owned();
        let open_with_cwd = self.rpc_call_str_id(
            "session/open",
            json!({
                "session_id": session_id,
                "profile_id": safe_profile,
                "cwd": cwd_str
            }),
        );
        if let Err(err) = open_with_cwd {
            if err.to_string().contains("cwd_runtime_unavailable") {
                let _ = self.rpc_call_str_id(
                    "session/open",
                    json!({
                        "session_id": session_id,
                        "profile_id": safe_profile
                    }),
                )?;
            } else {
                return Err(err);
            }
        }
        self.set_permission_profile(session_id, permission)?;
        Ok(session_id.to_owned())
    }

    pub fn set_permission_profile(
        &mut self,
        session_id: &str,
        permission: OctosPermissionProfile,
    ) -> Result<Value, AgentError> {
        let permissions = self.rpc_call_str_id(
            "permission/profile/set",
            json!({ "session_id": session_id, "update": permission.as_update_json() }),
        )?;
        if permission == OctosPermissionProfile::DangerFullAccess
            && (permissions["current"]["mode"] != "danger_full_access"
                || permissions["current"]["network"] != "allow")
        {
            return Err(AgentError::Protocol(
                "Octos did not grant full access for this session".into(),
            ));
        }
        Ok(permissions)
    }

    /// Dispatches one native turn over OUP (`turn/start` with canonical lowercase UUID) or ACP (`session/prompt`).
    pub fn send_turn(&mut self, session_id: &str, prompt: &str) -> Result<String, AgentError> {
        self.send_turn_with_images(session_id, prompt, &[])
    }

    /// Dispatches one native turn with optional local image attachments (`media: [FileRef]` on OUP).
    pub fn send_turn_with_images(
        &mut self,
        session_id: &str,
        prompt: &str,
        images: &[PathBuf],
    ) -> Result<String, AgentError> {
        match self.mode {
            OctosMode::OupStdio => {
                let turn_uuid = fresh_lowercase_uuid();
                let mut media = Vec::new();
                for img in images {
                    if let Ok(meta) = std::fs::metadata(img) {
                        if meta.is_file() && meta.len() > 0 {
                            let abs = std::fs::canonicalize(img).unwrap_or_else(|_| img.clone());
                            let ext = abs
                                .extension()
                                .and_then(|s| s.to_str())
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            let mime = match ext.as_str() {
                                "jpg" | "jpeg" => "image/jpeg",
                                "webp" => "image/webp",
                                _ => "image/png",
                            };
                            media.push(json!({
                                "path": abs.to_string_lossy(),
                                "mime": mime,
                                "size_bytes": meta.len(),
                            }));
                        }
                    }
                }
                let mut params = json!({
                    "session_id": session_id,
                    "turn_id": turn_uuid,
                    "input": [{ "kind": "text", "text": prompt }]
                });
                if !media.is_empty() {
                    params["media"] = Value::Array(media);
                }
                let _ = self.rpc_call_str_id("turn/start", params)?;
                Ok(turn_uuid)
            }
            OctosMode::AcpCodingFull => {
                self.next_id += 1;
                self.send_json(&json!({
                    "jsonrpc": "2.0",
                    "id": self.next_id,
                    "method": "session/prompt",
                    "params": { "prompt": [{ "type": "text", "text": prompt }] }
                }))?;
                Ok(format!("acp-{}", self.next_id))
            }
        }
    }

    /// Sends a JSON-RPC request asynchronously (returns the wire `id`) without blocking on the
    /// response — used by the persistent harness actor so streaming notifications are never dropped.
    pub fn send_rpc_async(&mut self, method: &str, params: Value) -> Result<String, AgentError> {
        self.next_id += 1;
        let id = format!("aisle-{}", self.next_id);
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))?;
        Ok(id)
    }

    pub fn respond_approval_async(
        &mut self,
        session_id: &str,
        approval_id: &str,
        approve: bool,
        scope: Option<&str>,
        client_note: Option<&str>,
    ) -> Result<String, AgentError> {
        let mut params = json!({
            "session_id": session_id,
            "approval_id": approval_id,
            "decision": if approve { "approve" } else { "deny" },
        });
        if let Some(s) = scope {
            params["approval_scope"] = Value::String(s.to_owned());
        }
        if let Some(n) = client_note {
            params["client_note"] = Value::String(n.to_owned());
        }
        self.send_rpc_async("approval/respond", params)
    }

    pub fn respond_question_async(
        &mut self,
        session_id: &str,
        question_id: &str,
        selected_labels: Vec<String>,
        free_text: Option<String>,
        client_note: Option<&str>,
    ) -> Result<String, AgentError> {
        let mut answer = json!({});
        if !selected_labels.is_empty() {
            answer["selected_labels"] = json!(selected_labels);
        }
        if let Some(ft) = free_text.filter(|s| !s.trim().is_empty()) {
            answer["free_text"] = Value::String(ft);
        }
        let mut params = json!({
            "session_id": session_id,
            "question_id": question_id,
            "answers": [answer],
        });
        if let Some(n) = client_note {
            params["client_note"] = Value::String(n.to_owned());
        }
        self.send_rpc_async("user_question/respond", params)
    }

    pub fn interrupt_turn_async(
        &mut self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<String, AgentError> {
        self.send_rpc_async(
            "turn/interrupt",
            json!({
                "session_id": session_id,
                "turn_id": turn_id,
            }),
        )
    }

    pub fn steer_turn_async(
        &mut self,
        session_id: &str,
        expected_turn_id: Option<&str>,
        text: &str,
    ) -> Result<String, AgentError> {
        let mut params = json!({
            "session_id": session_id,
            "input": [{ "kind": "text", "text": text }],
        });
        if let Some(tid) = expected_turn_id {
            params["expected_turn_id"] = Value::String(tid.to_owned());
        }
        self.send_rpc_async("turn/steer", params)
    }

    pub fn list_tools(&mut self, session_id: &str, profile_id: &str) -> Result<Value, AgentError> {
        self.rpc_call_str_id(
            "tool/status/list",
            json!({
                "session_id": session_id,
                "profile_id": profile_id,
            }),
        )
    }

    pub fn read_raw_frame(&mut self, timeout: Duration) -> Result<Option<Value>, AgentError> {
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(AgentError::Timeout(timeout.as_millis() as u64));
            }
            let raw = match self.rx.recv_timeout(rem) {
                Ok(Ok(line)) => line,
                Ok(Err(e)) => return Err(AgentError::Protocol(format!("octos stdout error: {e}"))),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(AgentError::Timeout(timeout.as_millis() as u64))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            };
            if raw.trim().is_empty() {
                continue;
            }
            let frame: Value = serde_json::from_str(&raw)
                .map_err(|e| AgentError::Protocol(format!("malformed Octos JSONL: {e}")))?;
            return Ok(Some(frame));
        }
    }

    pub fn next_event(&mut self, timeout: Duration) -> Result<Option<BridgeEvent>, AgentError> {
        if let Some(ev) = self.pending_events.pop_front() {
            return Ok(Some(ev));
        }
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(AgentError::Timeout(timeout.as_millis() as u64));
            }
            let Some(frame) = self.read_raw_frame(rem)? else {
                return Ok(None);
            };
            let events = parse_octos_frames(&frame);
            if !events.is_empty() {
                let mut iter = events.into_iter();
                let first = iter.next();
                self.pending_events.extend(iter);
                return Ok(first);
            }
        }
    }

    pub fn interrupt_and_kill(&mut self) {
        self.child.kill_group();
    }

    fn rpc_call_str_id(&mut self, method: &str, params: Value) -> Result<Value, AgentError> {
        self.next_id += 1;
        let id = format!("aisle-{}", self.next_id);
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))?;
        self.await_response(&Value::String(id), method)
    }

    fn rpc_call_num_id(&mut self, method: &str, params: Value) -> Result<Value, AgentError> {
        self.next_id += 1;
        let id = self.next_id;
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))?;
        self.await_response(&json!(id), method)
    }

    fn await_response(&mut self, wanted_id: &Value, method: &str) -> Result<Value, AgentError> {
        let deadline = Instant::now() + self.ack_timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(AgentError::Timeout(self.ack_timeout.as_millis() as u64));
            }
            let raw = match self.rx.recv_timeout(rem) {
                Ok(Ok(line)) => line,
                Ok(Err(e)) => return Err(AgentError::Protocol(format!("octos read error: {e}"))),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(AgentError::Timeout(self.ack_timeout.as_millis() as u64))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(Duration::from_millis(50));
                    let err_tail = self.stderr_snapshot();
                    return Err(AgentError::ProcessFailed(format!(
                        "octos exited before answering `{method}`; stderr: {}",
                        err_tail
                            .lines()
                            .rev()
                            .take(18)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect::<Vec<_>>()
                            .join(" | ")
                    )));
                }
            };
            if raw.trim().is_empty() {
                continue;
            }
            let frame: Value = serde_json::from_str(&raw)
                .map_err(|e| AgentError::Protocol(format!("malformed Octos JSONL: {e}")))?;
            if frame.get("id") == Some(wanted_id) {
                if let Some(err) = frame.get("error") {
                    return Err(AgentError::Protocol(format!(
                        "octos `{method}` error: {err}"
                    )));
                }
                return Ok(frame.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    fn send_json(&mut self, value: &Value) -> Result<(), AgentError> {
        let encoded =
            serde_json::to_string(value).map_err(|e| AgentError::Protocol(e.to_string()))?;
        writeln!(self.stdin, "{encoded}")
            .and_then(|_| self.stdin.flush())
            .map_err(|e| AgentError::ProcessFailed(format!("octos stdin write failed: {e}")))
    }
}

/// Long-lived persistent Octos OUP harness client.
///
/// Owns a single background `octos serve --stdio` process across multiple Studio Agent turns
/// so Octos retains full session memory, compaction, skills, goals, and Studio MCP tools while
/// supporting concurrent mid-turn `approval/respond`, `user_question/respond`, `turn/steer`,
/// `turn/interrupt`, and live `permission/profile/set`.
pub struct OctosHarnessClient {
    config: OctosHarnessConfig,
    session_id: String,
    mcp_tool_count: usize,
    cmd_tx: mpsc::Sender<HarnessCmd>,
    alive: Arc<AtomicBool>,
    active_turn: Arc<Mutex<Option<String>>>,
}

enum HarnessCmd {
    StartTurn {
        prompt: String,
        event_tx: mpsc::Sender<BridgeEvent>,
        on_signal: Arc<dyn Fn() + Send + Sync>,
        reply: mpsc::Sender<Result<String, AgentError>>,
    },
    SteerTurn {
        text: String,
        reply: mpsc::Sender<Result<(), AgentError>>,
    },
    InterruptTurn {
        reply: mpsc::Sender<Result<(), AgentError>>,
    },
    RespondApproval {
        approval_id: String,
        approve: bool,
        scope: Option<String>,
        note: Option<String>,
        reply: mpsc::Sender<Result<(), AgentError>>,
    },
    RespondQuestion {
        question_id: String,
        selected_labels: Vec<String>,
        free_text: Option<String>,
        reply: mpsc::Sender<Result<(), AgentError>>,
    },
    UpdatePermission {
        permission: OctosPermissionProfile,
        reply: mpsc::Sender<Result<(), AgentError>>,
    },
    Compact {
        reply: mpsc::Sender<Result<(), AgentError>>,
    },
    Shutdown,
}

impl OctosHarnessClient {
    /// Connects and handshakes a persistent Octos OUP harness session.
    pub fn connect(config: OctosHarnessConfig) -> Result<Self, AgentError> {
        let mut session = OctosStdioSession::spawn_harness(&config)?;
        session.handshake()?;
        let session_id = session.open_session_with_options(
            &config.profile_id,
            &config.cwd,
            &config.session_id,
            config.permission,
        )?;
        let mcp_tool_count = match session.list_tools(&session_id, &config.profile_id) {
            Ok(val) => count_aisle_mcp_tools(&val),
            Err(_) => 0,
        };

        let (cmd_tx, cmd_rx) = mpsc::channel();
        let alive = Arc::new(AtomicBool::new(true));
        let active_turn = Arc::new(Mutex::new(None));
        let actor_alive = Arc::clone(&alive);
        let actor_turn = Arc::clone(&active_turn);
        let actor_session_id = session_id.clone();

        std::thread::Builder::new()
            .name("aisle-octos-harness".into())
            .spawn(move || {
                run_harness_actor(
                    session,
                    actor_session_id,
                    cmd_rx,
                    actor_alive,
                    actor_turn,
                );
            })
            .map_err(|e| AgentError::ProcessFailed(format!("spawn octos harness actor: {e}")))?;

        Ok(Self {
            config,
            session_id,
            mcp_tool_count,
            cmd_tx,
            alive,
            active_turn,
        })
    }

    pub fn config(&self) -> &OctosHarnessConfig {
        &self.config
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Number of AISLE Studio MCP tools discovered by Octos at connect time (0 if MCP disabled
    /// or not exposed by mock server).
    pub fn mcp_tool_count(&self) -> usize {
        self.mcp_tool_count
    }

    /// True if this live harness can be reused for `desired` (same binary/profile/cwd/solo/MCP/data_dir).
    /// Non-solo permission transitions (`ReadOnly` <-> `WorkspaceWrite`) can be applied live via
    /// [`Self::update_permission`] without restarting the process.
    pub fn compatible_with(&self, desired: &OctosHarnessConfig) -> bool {
        self.is_alive()
            && self.config.binary == desired.binary
            && self.config.profile_id == desired.profile_id
            && self.config.cwd == desired.cwd
            && self.config.permission.needs_solo_flag() == desired.permission.needs_solo_flag()
            && self.config.instance_data_dir == desired.instance_data_dir
            && self.config.session_id == desired.session_id
            && self.config.creds == desired.creds
            && self.config.mcp_bridge_exe == desired.mcp_bridge_exe
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    pub fn active_turn_id(&self) -> Option<String> {
        self.active_turn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn start_turn(
        &self,
        prompt: String,
        event_tx: mpsc::Sender<BridgeEvent>,
        on_signal: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<String, AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(HarnessCmd::StartTurn {
                prompt,
                event_tx,
                on_signal,
                reply: reply_tx,
            })
            .map_err(|_| AgentError::ProcessFailed("Octos harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| AgentError::Timeout(30_000))?
    }

    pub fn steer_turn(&self, text: String) -> Result<(), AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(HarnessCmd::SteerTurn {
                text,
                reply: reply_tx,
            })
            .map_err(|_| AgentError::ProcessFailed("Octos harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| AgentError::Timeout(10_000))?
    }

    /// Gracefully interrupts the active OUP turn (`turn/interrupt`) without killing the persistent
    /// Octos session.
    pub fn interrupt_turn(&self) -> Result<(), AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(HarnessCmd::InterruptTurn { reply: reply_tx })
            .map_err(|_| AgentError::ProcessFailed("Octos harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| AgentError::Timeout(10_000))?
    }

    pub fn respond_approval(
        &self,
        approval_id: String,
        approve: bool,
        scope: Option<String>,
        note: Option<String>,
    ) -> Result<(), AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(HarnessCmd::RespondApproval {
                approval_id,
                approve,
                scope,
                note,
                reply: reply_tx,
            })
            .map_err(|_| AgentError::ProcessFailed("Octos harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| AgentError::Timeout(10_000))?
    }

    pub fn respond_question(
        &self,
        question_id: String,
        selected_labels: Vec<String>,
        free_text: Option<String>,
    ) -> Result<(), AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(HarnessCmd::RespondQuestion {
                question_id,
                selected_labels,
                free_text,
                reply: reply_tx,
            })
            .map_err(|_| AgentError::ProcessFailed("Octos harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| AgentError::Timeout(10_000))?
    }

    pub fn update_permission(&mut self, permission: OctosPermissionProfile) -> Result<(), AgentError> {
        if self.config.permission == permission {
            return Ok(());
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(HarnessCmd::UpdatePermission {
                permission,
                reply: reply_tx,
            })
            .map_err(|_| AgentError::ProcessFailed("Octos harness disconnected".into()))?;
        let res = reply_rx
            .recv_timeout(Duration::from_secs(15))
            .map_err(|_| AgentError::Timeout(15_000))?;
        if res.is_ok() {
            self.config.permission = permission;
        }
        res
    }

    pub fn compact_session(&self) -> Result<(), AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(HarnessCmd::Compact { reply: reply_tx })
            .map_err(|_| AgentError::ProcessFailed("Octos harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(15))
            .map_err(|_| AgentError::Timeout(15_000))?
    }

    pub fn shutdown(&self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.cmd_tx.send(HarnessCmd::Shutdown);
    }
}

impl Drop for OctosHarnessClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn count_aisle_mcp_tools(val: &Value) -> usize {
    let list = val
        .get("tools")
        .and_then(Value::as_array)
        .or_else(|| val.as_array());
    let Some(arr) = list else {
        return 0;
    };
    arr.iter()
        .filter(|t| {
            let name = t
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| t.as_str())
                .unwrap_or("");
            let prefixes = [
                "shell.", "robot.", "scene.", "survey.", "task.", "run.", "evidence.", "studio.",
                "shell_", "robot_", "scene_", "survey_", "task_", "run_", "evidence_", "studio_",
            ];
            prefixes.iter().any(|p| name.contains(p)) || name.contains("aisle")
        })
        .count()
}

struct ActiveTurnSink {
    turn_id: String,
    event_tx: mpsc::Sender<BridgeEvent>,
    on_signal: Arc<dyn Fn() + Send + Sync>,
    last_activity: Instant,
    waiting_on_operator: bool,
    interrupt_sent_at: Option<Instant>,
}

fn run_harness_actor(
    mut session: OctosStdioSession,
    session_id: String,
    cmd_rx: mpsc::Receiver<HarnessCmd>,
    alive: Arc<AtomicBool>,
    active_turn_state: Arc<Mutex<Option<String>>>,
) {
    const POLL_SLICE: Duration = Duration::from_millis(25);
    const ACTIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(900);
    const INTERRUPT_GRACE: Duration = Duration::from_secs(5);

    let mut active: Option<ActiveTurnSink> = None;
    let mut pending_rpcs: HashMap<String, (String, Option<mpsc::Sender<Result<(), AgentError>>>)> =
        HashMap::new();
    let mut pending_turn_start: HashMap<String, (String, mpsc::Sender<Result<String, AgentError>>)> =
        HashMap::new();
    const MAX_SEEN_ENVELOPES: usize = 4096;
    let mut seen_envelopes: HashSet<String> = HashSet::new();
    let mut seen_order: VecDeque<String> = VecDeque::new();

    let clear_active = |active: &mut Option<ActiveTurnSink>| {
        *active = None;
        *active_turn_state.lock().unwrap_or_else(|e| e.into_inner()) = None;
    };

    loop {
        // 1. Drain any pending commands from the Studio UI / callers.
        let mut should_exit = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                HarnessCmd::Shutdown => {
                    should_exit = true;
                    break;
                }
                HarnessCmd::StartTurn {
                    prompt,
                    event_tx,
                    on_signal,
                    reply,
                } => {
                    let turn_uuid = fresh_lowercase_uuid();
                    match session.send_rpc_async(
                        "turn/start",
                        json!({
                            "session_id": session_id,
                            "turn_id": turn_uuid,
                            "input": [{ "kind": "text", "text": prompt }],
                        }),
                    ) {
                        Ok(rpc_id) => {
                            *active_turn_state.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(turn_uuid.clone());
                            active = Some(ActiveTurnSink {
                                turn_id: turn_uuid.clone(),
                                event_tx,
                                on_signal,
                                last_activity: Instant::now(),
                                waiting_on_operator: false,
                                interrupt_sent_at: None,
                            });
                            pending_turn_start.insert(rpc_id, (turn_uuid, reply));
                        }
                        Err(err) => {
                            let _ = reply.send(Err(err));
                            should_exit = true;
                            break;
                        }
                    }
                }
                HarnessCmd::SteerTurn { text, reply } => {
                    let expected = active.as_ref().map(|a| a.turn_id.as_str());
                    match session.steer_turn_async(&session_id, expected, &text) {
                        Ok(rpc_id) => {
                            if let Some(a) = active.as_mut() {
                                a.last_activity = Instant::now();
                            }
                            pending_rpcs.insert(rpc_id, ("turn/steer".into(), Some(reply)));
                        }
                        Err(err) => {
                            let _ = reply.send(Err(err));
                        }
                    }
                }
                HarnessCmd::InterruptTurn { reply } => {
                    if let Some(a) = active.as_mut() {
                        let tid = a.turn_id.clone();
                        match session.interrupt_turn_async(&session_id, &tid) {
                            Ok(rpc_id) => {
                                a.interrupt_sent_at = Some(Instant::now());
                                a.waiting_on_operator = false;
                                pending_rpcs
                                    .insert(rpc_id, ("turn/interrupt".into(), Some(reply)));
                            }
                            Err(err) => {
                                let _ = reply.send(Err(err));
                            }
                        }
                    } else {
                        let _ = reply.send(Ok(()));
                    }
                }
                HarnessCmd::RespondApproval {
                    approval_id,
                    approve,
                    scope,
                    note,
                    reply,
                } => {
                    match session.respond_approval_async(
                        &session_id,
                        &approval_id,
                        approve,
                        scope.as_deref(),
                        note.as_deref(),
                    ) {
                        Ok(rpc_id) => {
                            if let Some(a) = active.as_mut() {
                                a.waiting_on_operator = false;
                                a.last_activity = Instant::now();
                            }
                            pending_rpcs.insert(rpc_id, ("approval/respond".into(), Some(reply)));
                        }
                        Err(err) => {
                            let _ = reply.send(Err(err));
                        }
                    }
                }
                HarnessCmd::RespondQuestion {
                    question_id,
                    selected_labels,
                    free_text,
                    reply,
                } => {
                    match session.respond_question_async(
                        &session_id,
                        &question_id,
                        selected_labels,
                        free_text,
                        None,
                    ) {
                        Ok(rpc_id) => {
                            if let Some(a) = active.as_mut() {
                                a.waiting_on_operator = false;
                                a.last_activity = Instant::now();
                            }
                            pending_rpcs
                                .insert(rpc_id, ("user_question/respond".into(), Some(reply)));
                        }
                        Err(err) => {
                            let _ = reply.send(Err(err));
                        }
                    }
                }
                HarnessCmd::UpdatePermission { permission, reply } => {
                    match session.send_rpc_async(
                        "permission/profile/set",
                        json!({
                            "session_id": session_id,
                            "update": permission.as_update_json(),
                        }),
                    ) {
                        Ok(rpc_id) => {
                            pending_rpcs
                                .insert(rpc_id, ("permission/profile/set".into(), Some(reply)));
                        }
                        Err(err) => {
                            let _ = reply.send(Err(err));
                        }
                    }
                }
                HarnessCmd::Compact { reply } => {
                    match session.send_rpc_async(
                        "session/compact",
                        json!({ "session_id": session_id }),
                    ) {
                        Ok(rpc_id) => {
                            pending_rpcs.insert(rpc_id, ("session/compact".into(), Some(reply)));
                        }
                        Err(err) => {
                            let _ = reply.send(Err(err));
                        }
                    }
                }
            }
        }
        if should_exit {
            break;
        }

        // 2. Poll Octos stdout for frames (both RPC responses and streaming notifications).
        match session.read_raw_frame(POLL_SLICE) {
            Ok(Some(frame)) => {
                // JSON-RPC response frame?
                if let Some(id_str) = frame.get("id").and_then(Value::as_str) {
                    if let Some((turn_uuid, reply)) = pending_turn_start.remove(id_str) {
                        if let Some(err) = frame.get("error") {
                            let msg = format!("octos `turn/start` error: {err}");
                            let _ = reply.send(Err(AgentError::Protocol(msg)));
                            clear_active(&mut active);
                        } else {
                            let server_turn = frame
                                .get("result")
                                .and_then(|r| r.get("turn_id"))
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                                .unwrap_or(turn_uuid);
                            if let Some(a) = active.as_mut() {
                                a.turn_id = server_turn.clone();
                                a.last_activity = Instant::now();
                            }
                            *active_turn_state.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(server_turn.clone());
                            let _ = reply.send(Ok(server_turn));
                        }
                        continue;
                    }
                    if let Some((method, reply_opt)) = pending_rpcs.remove(id_str) {
                        if let Some(err) = frame.get("error") {
                            let msg = format!("octos `{method}` error: {err}");
                            if let Some(reply) = reply_opt {
                                let _ = reply.send(Err(AgentError::Protocol(msg.clone())));
                            } else if let Some(a) = active.as_ref() {
                                let _ = a.event_tx.send(BridgeEvent::Notice(msg));
                                (a.on_signal)();
                            }
                        } else if let Some(reply) = reply_opt {
                            let _ = reply.send(Ok(()));
                        }
                        continue;
                    }
                }

                // Deduplicate redelivered OUP projection envelopes by event_id / seq (Hagency invariant).
                if let Some(dedup_key) = frame
                    .get("params")
                    .and_then(|p| {
                        p.get("event_id")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .or_else(|| {
                                p.get("seq")
                                    .and_then(Value::as_u64)
                                    .map(|s| format!("seq:{s}"))
                            })
                    })
                {
                    if !seen_envelopes.insert(dedup_key.clone()) {
                        continue;
                    }
                    seen_order.push_back(dedup_key);
                    if seen_order.len() > MAX_SEEN_ENVELOPES {
                        if let Some(old) = seen_order.pop_front() {
                            seen_envelopes.remove(&old);
                        }
                    }
                }

                // Notification frame -> parse and forward to the active turn listener.
                let events = parse_octos_frames(&frame);
                if !events.is_empty() {
                    let mut finished_turn = false;
                    if let Some(a) = active.as_mut() {
                        a.last_activity = Instant::now();
                        for ev in events {
                            match &ev {
                                BridgeEvent::ApprovalRequested { .. }
                                | BridgeEvent::QuestionRequested { .. } => {
                                    a.waiting_on_operator = true;
                                }
                                BridgeEvent::ApprovalResolved { .. } => {
                                    a.waiting_on_operator = false;
                                }
                                BridgeEvent::TurnCompleted { .. } => {
                                    finished_turn = true;
                                }
                                _ => {}
                            }
                            if a.event_tx.send(ev).is_err() {
                                finished_turn = true;
                                break;
                            }
                            (a.on_signal)();
                        }
                    }
                    if finished_turn {
                        clear_active(&mut active);
                    }
                }
            }
            Ok(None) => {
                // Child exited cleanly or crashed.
                let stderr = session.stderr_snapshot();
                let tail = stderr
                    .lines()
                    .rev()
                    .take(8)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join(" | ");
                let err_msg = if tail.is_empty() {
                    "Octos OUP process exited unexpectedly.".to_owned()
                } else {
                    format!("Octos OUP process exited: {tail}")
                };
                for (_, (_, reply)) in pending_turn_start.drain() {
                    let _ = reply.send(Err(AgentError::ProcessFailed(err_msg.clone())));
                }
                for (_, (_, reply_opt)) in pending_rpcs.drain() {
                    if let Some(reply) = reply_opt {
                        let _ = reply.send(Err(AgentError::ProcessFailed(err_msg.clone())));
                    }
                }
                if let Some(a) = active.take() {
                    let _ = a.event_tx.send(BridgeEvent::Notice(err_msg));
                    let _ = a.event_tx.send(BridgeEvent::TurnCompleted {
                        turn_id: a.turn_id,
                        outcome: TurnOutcome::Errored,
                    });
                    (a.on_signal)();
                }
                clear_active(&mut active);
                break;
            }
            Err(AgentError::Timeout(_)) => {
                // Normal poll slice timeout — check active turn liveness / interrupt grace.
                if let Some(a) = active.as_ref() {
                    if let Some(sent) = a.interrupt_sent_at {
                        if sent.elapsed() >= INTERRUPT_GRACE {
                            // Server didn't settle the interrupt in time; recycle process cleanly.
                            let _ = a.event_tx.send(BridgeEvent::TurnCompleted {
                                turn_id: a.turn_id.clone(),
                                outcome: TurnOutcome::Interrupted,
                            });
                            (a.on_signal)();
                            clear_active(&mut active);
                            break;
                        }
                    } else if !a.waiting_on_operator
                        && a.last_activity.elapsed() >= ACTIVE_IDLE_TIMEOUT
                    {
                        let _ = a.event_tx.send(BridgeEvent::Notice(format!(
                            "Octos turn timed out after {}s of inactivity.",
                            ACTIVE_IDLE_TIMEOUT.as_secs()
                        )));
                        let _ = a.event_tx.send(BridgeEvent::TurnCompleted {
                            turn_id: a.turn_id.clone(),
                            outcome: TurnOutcome::Errored,
                        });
                        (a.on_signal)();
                        clear_active(&mut active);
                        break;
                    }
                }
            }
            Err(err) => {
                if let Some(a) = active.take() {
                    let _ = a
                        .event_tx
                        .send(BridgeEvent::Notice(format!("Octos OUP error: {err}")));
                    let _ = a.event_tx.send(BridgeEvent::TurnCompleted {
                        turn_id: a.turn_id,
                        outcome: TurnOutcome::Errored,
                    });
                    (a.on_signal)();
                }
                clear_active(&mut active);
                break;
            }
        }
    }

    alive.store(false, Ordering::Release);
    clear_active(&mut active);
    session.interrupt_and_kill();
}

/// Parses both OUP notifications (`projection/envelope`, `approval/requested`, `approval/decided`,
/// `approval/cancelled`, `user_question/requested`, `plan/updated`) and ACP `session/update`
/// frames into normalized `BridgeEvent`s.
pub fn parse_octos_frame(frame: &Value) -> Option<BridgeEvent> {
    parse_octos_frames(frame).into_iter().next()
}

/// Full multi-event OUP/ACP frame parser (e.g. a failed `turn_terminal` with an error message
/// emits both a readable `Notice` and `TurnCompleted`).
pub fn parse_octos_frames(frame: &Value) -> Vec<BridgeEvent> {
    let Some(method) = frame.get("method").and_then(Value::as_str) else {
        return Vec::new();
    };
    let params = frame.get("params").unwrap_or(&Value::Null);
    match method {
        "projection/envelope" => {
            let turn_id = params
                .get("turn_id")
                .and_then(Value::as_str)
                .unwrap_or("turn")
                .to_owned();
            // OUP v2 canonical envelope (`payload.type` + `payload.data`)
            if let Some(payload) = params.get("payload") {
                let ptype = payload.get("type").and_then(Value::as_str).unwrap_or("");
                let data = payload.get("data").unwrap_or(&Value::Null);
                match ptype {
                    "assistant_persisted" => {
                        if let Some(text) = data.get("text").and_then(Value::as_str) {
                            return vec![BridgeEvent::AssistantMessage {
                                turn_id,
                                text: text.to_owned(),
                            }];
                        }
                    }
                    "assistant_delta" | "text_delta" => {
                        if let Some(text) = data
                            .get("text")
                            .or_else(|| data.get("delta"))
                            .and_then(Value::as_str)
                        {
                            return vec![BridgeEvent::AssistantDelta {
                                turn_id,
                                text: text.to_owned(),
                            }];
                        }
                    }
                    "reasoning_delta" => {
                        if let Some(text) = data.get("text").and_then(Value::as_str) {
                            return vec![BridgeEvent::ReasoningDelta {
                                turn_id,
                                text: text.to_owned(),
                            }];
                        }
                    }
                    "tool_start" => {
                        let detail = data
                            .get("arguments_preview")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| truncate_preview(s, 96))
                            .unwrap_or_else(|| "running".into());
                        return vec![BridgeEvent::ToolStarted {
                            call_id: data
                                .get("tool_call_id")
                                .and_then(Value::as_str)
                                .unwrap_or("call")
                                .to_owned(),
                            name: data
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("tool")
                                .to_owned(),
                            detail,
                        }];
                    }
                    "tool_progress" => {
                        if let Some(msg) = data
                            .get("message")
                            .or_else(|| data.get("detail"))
                            .and_then(Value::as_str)
                        {
                            return vec![BridgeEvent::ToolProgress {
                                call_id: data
                                    .get("tool_call_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("call")
                                    .to_owned(),
                                detail: truncate_preview(msg.trim(), 96),
                            }];
                        }
                    }
                    "tool_end" => {
                        let status = data
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("ok");
                        let ok = matches!(
                            status.to_ascii_lowercase().as_str(),
                            "ok" | "completed" | "succeeded" | "success"
                        );
                        let detail = if !ok {
                            data.get("error")
                                .or_else(|| data.get("reason"))
                                .and_then(Value::as_str)
                                .map(|s| truncate_preview(s.trim(), 120))
                                .unwrap_or_else(|| status.to_owned())
                        } else if let Some(preview) = data
                            .get("output_preview")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            truncate_preview(preview, 96)
                        } else if let Some(ms) = data.get("duration_ms").and_then(Value::as_u64) {
                            format!("ok ({ms} ms)")
                        } else {
                            "ok".into()
                        };
                        return vec![BridgeEvent::ToolCompleted {
                            call_id: data
                                .get("tool_call_id")
                                .and_then(Value::as_str)
                                .unwrap_or("call")
                                .to_owned(),
                            name: data
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("tool")
                                .to_owned(),
                            ok,
                            detail,
                        }];
                    }
                    "file_attached" => {
                        if let Some(path) = data.get("path").and_then(Value::as_str) {
                            return vec![BridgeEvent::ToolCompleted {
                                call_id: "file".into(),
                                name: "file_attached".into(),
                                ok: true,
                                detail: path.to_owned(),
                            }];
                        }
                    }
                    "background/spawn_complete" => {
                        let task_id = data
                            .get("task_id")
                            .and_then(Value::as_str)
                            .unwrap_or("task")
                            .to_owned();
                        let source = data
                            .get("source")
                            .and_then(Value::as_str)
                            .unwrap_or("subagent")
                            .to_owned();
                        let content = data
                            .get("content")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        return vec![BridgeEvent::BackgroundCompleted {
                            task_id,
                            source,
                            content,
                        }];
                    }
                    "turn_terminal" => {
                        let outcome_str = data
                            .get("outcome")
                            .or_else(|| data.get("status"))
                            .and_then(Value::as_str);
                        let outcome = match outcome_str {
                            Some("completed") => TurnOutcome::Completed,
                            Some("interrupted") | Some("cancelled") => TurnOutcome::Interrupted,
                            _ => TurnOutcome::Errored,
                        };
                        let mut out = Vec::new();
                        if outcome == TurnOutcome::Errored {
                            if let Some(msg) = data
                                .get("error")
                                .and_then(|e| {
                                    e.get("message")
                                        .and_then(Value::as_str)
                                        .or_else(|| e.as_str())
                                })
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                out.push(BridgeEvent::Notice(format!("Octos turn error: {msg}")));
                            }
                        }
                        out.push(BridgeEvent::TurnCompleted { turn_id, outcome });
                        return out;
                    }
                    _ => {}
                }
            }
            // Legacy flat envelope (`params.kind`)
            let kind = params.get("kind").and_then(Value::as_str).unwrap_or("");
            match kind {
                "assistant_delta" => params
                    .get("text")
                    .and_then(Value::as_str)
                    .map(|text| {
                        vec![BridgeEvent::AssistantDelta {
                            turn_id,
                            text: text.to_owned(),
                        }]
                    })
                    .unwrap_or_default(),
                "tool_start" => vec![BridgeEvent::ToolStarted {
                    call_id: params
                        .get("call_id")
                        .and_then(Value::as_str)
                        .unwrap_or("call")
                        .to_owned(),
                    name: params
                        .get("tool")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_owned(),
                    detail: "running".into(),
                }],
                "tool_end" => vec![BridgeEvent::ToolCompleted {
                    call_id: params
                        .get("call_id")
                        .and_then(Value::as_str)
                        .unwrap_or("call")
                        .to_owned(),
                    name: params
                        .get("tool")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_owned(),
                    ok: params.get("ok").and_then(Value::as_bool).unwrap_or(true),
                    detail: params
                        .get("detail")
                        .and_then(Value::as_str)
                        .unwrap_or("ok")
                        .to_owned(),
                }],
                "turn_complete" => vec![BridgeEvent::TurnCompleted {
                    turn_id,
                    outcome: TurnOutcome::Completed,
                }],
                _ => Vec::new(),
            }
        }
        "approval/requested" => {
            let tool = params
                .get("tool_name")
                .or_else(|| params.get("tool"))
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_owned();
            let title = params
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Approval required")
                .to_owned();
            let args_summary = params
                .get("body")
                .or_else(|| params.get("summary"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    params
                        .get("typed_details")
                        .and_then(|d| d.get("command").or_else(|| d.get("path")))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            vec![BridgeEvent::ApprovalRequested {
                id: params
                    .get("approval_id")
                    .and_then(Value::as_str)
                    .unwrap_or("appr")
                    .to_owned(),
                tool,
                title,
                args_summary,
            }]
        }
        "approval/decided" | "approval/auto_resolved" => {
            let id = params
                .get("approval_id")
                .and_then(Value::as_str)
                .unwrap_or("appr")
                .to_owned();
            let decision = params
                .get("decision")
                .and_then(Value::as_str)
                .unwrap_or("decided")
                .to_owned();
            vec![BridgeEvent::ApprovalResolved { id, decision }]
        }
        "approval/cancelled" => {
            let id = params
                .get("approval_id")
                .and_then(Value::as_str)
                .unwrap_or("appr")
                .to_owned();
            let reason = params
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("cancelled");
            vec![BridgeEvent::ApprovalResolved {
                id,
                decision: format!("cancelled:{reason}"),
            }]
        }
        "user_question/requested" => {
            // Support UPCR-2026-023 structured `questions: [{ header, question, options: [{ label, description }] }]`
            // as well as flat legacy `{ title, options: [{ id, label }] }`.
            let first_q = params
                .get("questions")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first());
            let title = first_q
                .and_then(|q| q.get("question").and_then(Value::as_str))
                .or_else(|| params.get("title").and_then(Value::as_str))
                .or_else(|| params.get("body").and_then(Value::as_str))
                .unwrap_or("Clarification needed")
                .to_owned();
            let opts = if let Some(q_opts) = first_q
                .and_then(|q| q.get("options"))
                .and_then(Value::as_array)
            {
                q_opts
                    .iter()
                    .filter_map(|o| {
                        let label = o.get("label")?.as_str()?.to_owned();
                        let id = o
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .unwrap_or_else(|| label.clone());
                        Some(QuestionOption { id, label })
                    })
                    .collect()
            } else {
                params
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|o| {
                                Some(QuestionOption {
                                    id: o.get("id")?.as_str()?.to_owned(),
                                    label: o.get("label")?.as_str()?.to_owned(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            vec![BridgeEvent::QuestionRequested {
                id: params
                    .get("question_id")
                    .and_then(Value::as_str)
                    .unwrap_or("q")
                    .to_owned(),
                turn_id: params
                    .get("turn_id")
                    .and_then(Value::as_str)
                    .unwrap_or("turn")
                    .to_owned(),
                title,
                options: opts,
            }]
        }
        "plan/updated" => {
            if let Some(summary) = summarize_plan(params.get("plan").unwrap_or(params)) {
                vec![BridgeEvent::PlanUpdated { summary }]
            } else {
                Vec::new()
            }
        }
        "session/update" => params
            .get("update")
            .and_then(|u| u.get("content"))
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
            .map(|text| {
                vec![BridgeEvent::AssistantDelta {
                    turn_id: "acp".into(),
                    text: text.to_owned(),
                }]
            })
            .unwrap_or_default(),
        _ => {
            let _ = RuntimeKind::Octos;
            Vec::new()
        }
    }
}

fn summarize_plan(plan: &Value) -> Option<String> {
    let steps = plan
        .get("steps")
        .or_else(|| plan.get("items"))
        .and_then(Value::as_array)?;
    if steps.is_empty() {
        return None;
    }
    let done = steps
        .iter()
        .filter(|s| {
            matches!(
                s.get("status").and_then(Value::as_str),
                Some("completed" | "done")
            )
        })
        .count();
    let current = steps
        .iter()
        .find(|s| {
            matches!(
                s.get("status").and_then(Value::as_str),
                Some("in_progress" | "active" | "pending")
            )
        })
        .and_then(|s| {
            s.get("step")
                .or_else(|| s.get("title"))
                .or_else(|| s.get("content"))
                .and_then(Value::as_str)
        });
    Some(match current {
        Some(step) => format!("{done}/{} · {}", steps.len(), truncate_preview(step, 80)),
        None => format!("{done}/{} completed", steps.len()),
    })
}

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let single_line = s.replace('\n', " ");
    let mut out: String = single_line.chars().take(max_chars).collect();
    if single_line.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// Ask the same OUP runtime used for turns which provider each profile selects.
/// Uses an ephemeral `--instance-data-dir` so qualification never collides with a running
/// Octos daemon's `~/.octos` redb lock.
pub(super) fn profiles_with_credentials(
    binary: &Path,
    cwd: &Path,
    profiles: &[String],
) -> Result<Vec<String>, AgentError> {
    if profiles.is_empty() {
        return Ok(Vec::new());
    }
    let auth_summary = |args: &[&str]| {
        let mut cmd = Command::new(binary);
        cmd.args(args).current_dir(cwd);
        apply_sanitized_env(&mut cmd, None);
        cmd.output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default()
    };
    let oauth = auth_summary(&["auth", "status"]);
    let temp_inst = short_runtime_dir("octos-qualify").ok();
    let cfg = OctosLaunchConfig {
        binary: binary.to_owned(),
        mode: OctosMode::OupStdio,
        solo_full_access: false,
        cwd: cwd.to_owned(),
        instance_data_dir: temp_inst.clone(),
        provider: None,
        model: None,
        ack_timeout_ms: 15_000,
    };
    let result = (|| {
        let mut session = OctosStdioSession::spawn(&cfg, None)?;
        session.handshake()?;
        let mut ready = Vec::new();
        for id in profiles {
            let status =
                match session.rpc_call_str_id("profile/llm/list", json!({ "profile_id": id })) {
                    Ok(status) if status["profile_id"].as_str() == Some(id.as_str()) => status,
                    Ok(_) | Err(AgentError::Protocol(_)) => continue,
                    Err(err) => return Err(err),
                };
            let primary = &status["primary"];
            if primary["model_id"].as_str().unwrap_or_default().is_empty() {
                continue;
            }
            let key_name = primary["api_key_env"].as_str().unwrap_or_default();
            let keys = if key_name.is_empty() {
                String::new()
            } else {
                auth_summary(&["auth", "keys", "--profile", id])
            };
            if has_profile_credential(primary, &keys, &oauth) {
                ready.push(id.clone());
            }
        }
        session.interrupt_and_kill();
        Ok(ready)
    })();
    if let Some(dir) = temp_inst {
        let _ = std::fs::remove_dir_all(dir);
    }
    result
}

fn has_profile_credential(primary: &Value, keys: &str, oauth: &str) -> bool {
    let key = primary["api_key_env"].as_str();
    let has_key = keys
        .lines()
        .filter_map(|line| line.trim().rsplit_once(": "))
        .any(|(name, status)| {
            key.is_some()
                && name.split_whitespace().next() == key
                && matches!(status, "available" | "plaintext")
        });
    has_key
        || oauth
            .lines()
            .filter_map(|line| line.trim().split_once(": "))
            .any(|(name, status)| {
                status.starts_with("active [")
                    && [primary["family_id"].as_str(), primary["route_id"].as_str()]
                        .contains(&Some(name))
            })
}

/// Discovers local Octos profile IDs from `$OCTOS_HOME/profiles` or `~/.octos/profiles`
/// without reading any secret credentials (`hagency-runtime/src/octos/profile_binding.rs` pattern).
pub fn discover_local_profiles() -> Vec<String> {
    let base = std::env::var_os("OCTOS_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".octos")));
    let Some(root) = base else {
        return Vec::new();
    };
    list_profiles(&root.join("profiles"))
}

fn list_profiles(profiles_dir: &Path) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct ProfileHeader {
        id: Option<String>,
        enabled: Option<bool>,
    }
    let mut enabled_ids = Vec::new();
    let mut fallback_ids = Vec::new();
    let mut saw_manifest = false;
    if let Ok(entries) = std::fs::read_dir(profiles_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_stem().and_then(|n| n.to_str()) else {
                continue;
            };
            if !is_valid_profile_id(name) || name == "skill-output" {
                continue;
            }
            if path.is_dir() && path.extension().is_none() {
                fallback_ids.push(name.to_owned());
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("json")
                && path.is_file()
            {
                let header = std::fs::File::open(&path).ok().and_then(|file| {
                    serde_json::from_reader::<_, ProfileHeader>(BufReader::new(file)).ok()
                });
                let Some(header) = header else { continue };
                if header.id.as_deref() != Some(name)
                    && !(header.id.is_none() && profiles_dir.join(name).is_dir())
                {
                    continue;
                }
                saw_manifest = true;
                if header.enabled.unwrap_or(true) {
                    enabled_ids.push(name.to_owned());
                }
            }
        }
    }
    let mut ids = if saw_manifest {
        enabled_ids
    } else {
        fallback_ids
    };
    ids.sort_by(|a, b| {
        let rank = |s: &str| match s {
            "dev" => 0,
            "default" => 1,
            _ => 2,
        };
        rank(a).cmp(&rank(b)).then_with(|| a.cmp(b))
    });
    ids
}

pub fn is_valid_profile_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn fresh_lowercase_uuid() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id() as u128;
    let hi = ((nanos >> 64) ^ (pid << 32)) as u64;
    let lo = (nanos as u64) ^ 0x4a15_1e00_0000_0000;
    format!(
        "{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}",
        (lo >> 32) as u32,
        ((lo >> 16) & 0xffff) as u16,
        (lo & 0x0fff) as u16,
        ((hi >> 48) & 0x0fff) as u16,
        hi & 0x0000_ffff_ffff_ffff
    )
}

#[cfg(test)]
mod account_tests {
    use super::*;

    #[test]
    fn profile_credentials_must_match_the_selected_provider() {
        let primary = json!({"api_key_env": "TEST_API_KEY", "family_id": "test-provider"});
        assert!(has_profile_credential(
            &primary,
            "  TEST_API_KEY (work): available",
            ""
        ));
        assert!(has_profile_credential(
            &primary,
            "  TEST_API_KEY: plaintext",
            ""
        ));
        assert!(has_profile_credential(
            &primary,
            "",
            "  test-provider: active [oauth]"
        ));
        assert!(!has_profile_credential(
            &primary,
            "backend: keychain (available)\n  OTHER_KEY: available\n  TEST_API_KEY: missing from keychain!",
            "  other: active [oauth]\n  test-provider: expired [oauth]"
        ));
    }

    #[test]
    fn profile_discovery_handles_manifests_without_directories_and_disabled_profiles() {
        let dir = crate::security::short_runtime_dir("octos-profiles").unwrap();
        std::fs::create_dir(dir.join("disabled")).unwrap();
        std::fs::create_dir(dir.join("legacy")).unwrap();
        std::fs::write(
            dir.join("disabled.json"),
            r#"{"id":"disabled","enabled":false}"#,
        )
        .unwrap();
        assert!(list_profiles(&dir).is_empty());
        std::fs::write(dir.join("new.json"), r#"{"id":"new","enabled":true}"#).unwrap();
        assert_eq!(list_profiles(&dir), vec!["new"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parse_octos_frames_decodes_real_oup_v2_approvals_questions_tools_and_errors() {
        // Real Octos `approval/requested` wire shape (`tool_name` + `body`)
        let appr = json!({
            "method": "approval/requested",
            "params": {
                "approval_id": "appr-42",
                "tool_name": "shell_exec",
                "title": "Run cargo test",
                "body": "cargo test -p dorobot-studio-core"
            }
        });
        assert_eq!(
            parse_octos_frames(&appr),
            vec![BridgeEvent::ApprovalRequested {
                id: "appr-42".into(),
                tool: "shell_exec".into(),
                title: "Run cargo test".into(),
                args_summary: "cargo test -p dorobot-studio-core".into(),
            }]
        );

        // Real UPCR-2026-023 `user_question/requested` structured `questions` shape
        let q = json!({
            "method": "user_question/requested",
            "params": {
                "question_id": "q-7",
                "turn_id": "t-1",
                "title": "Pick robot",
                "body": "Choose target",
                "questions": [{
                    "header": "Robot",
                    "question": "Which robot should run the simulation?",
                    "options": [
                        { "label": "Adora Nano", "description": "Mobile manipulator" },
                        { "label": "Unitree G1", "description": "Humanoid" }
                    ]
                }]
            }
        });
        assert_eq!(
            parse_octos_frames(&q),
            vec![BridgeEvent::QuestionRequested {
                id: "q-7".into(),
                turn_id: "t-1".into(),
                title: "Which robot should run the simulation?".into(),
                options: vec![
                    QuestionOption {
                        id: "Adora Nano".into(),
                        label: "Adora Nano".into(),
                    },
                    QuestionOption {
                        id: "Unitree G1".into(),
                        label: "Unitree G1".into(),
                    },
                ],
            }]
        );

        // Real `tool_end` failure preserves error & ok=false
        let tool_err = json!({
            "method": "projection/envelope",
            "params": {
                "turn_id": "t-1",
                "payload": {
                    "type": "tool_end",
                    "data": {
                        "tool_call_id": "tc-9",
                        "name": "scene.add_object",
                        "status": "failed",
                        "error": "stale expected_state_rev"
                    }
                }
            }
        });
        assert_eq!(
            parse_octos_frames(&tool_err),
            vec![BridgeEvent::ToolCompleted {
                call_id: "tc-9".into(),
                name: "scene.add_object".into(),
                ok: false,
                detail: "stale expected_state_rev".into(),
            }]
        );

        // Failed `turn_terminal` emits Notice + TurnCompleted(Errored)
        let term = json!({
            "method": "projection/envelope",
            "params": {
                "turn_id": "t-2",
                "payload": {
                    "type": "turn_terminal",
                    "data": {
                        "outcome": "failed",
                        "error": { "message": "provider quota exceeded" }
                    }
                }
            }
        });
        assert_eq!(
            parse_octos_frames(&term),
            vec![
                BridgeEvent::Notice("Octos turn error: provider quota exceeded".into()),
                BridgeEvent::TurnCompleted {
                    turn_id: "t-2".into(),
                    outcome: TurnOutcome::Errored,
                },
            ]
        );
    }

    #[test]
    fn write_aisle_mcp_skill_stores_only_env_var_names_not_secrets() {
        let dir = crate::security::short_runtime_dir("octos-skill").unwrap();
        let manifest_path =
            write_aisle_mcp_skill(&dir, Path::new("/Applications/AISLE Studio.app/Contents/MacOS/aisle-studio"))
                .unwrap();
        let raw = std::fs::read_to_string(&manifest_path).unwrap();
        let val: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(val["id"], "aisle-studio-mcp");
        assert_eq!(val["mcp_servers"][0]["args"], json!(["--mcp-bridge"]));
        assert_eq!(
            val["mcp_servers"][0]["env"],
            json!([
                ENV_CONTROL_SOCK,
                ENV_AGENT_CAPABILITY,
                ENV_SESSION_ID,
                ENV_FENCE_GEN
            ])
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn persistent_harness_reuses_session_and_handles_approval_question_and_interrupt() {
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::security::short_runtime_dir("octos-harness").unwrap();
        let mock = dir.join("mock-octos");
        let script = r#"#!/usr/bin/env python3
import json, os, sys

assert "serve" in sys.argv and "--stdio" in sys.argv and "--instance-data-dir" in sys.argv
assert "OCTOS_SKILLS_PATH" in os.environ
assert os.environ.get("AISLE_AGENT_CAPABILITY") == "tok-secret"

pid = os.getpid()
turn_count = 0
active_turn = None
pending_prompt = None

def emit(msg):
    print(json.dumps(msg), flush=True)

for line in sys.stdin:
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method")
    params = msg.get("params", {})
    if method == "client_hello":
        emit({"jsonrpc":"2.0","id":req_id,"result":{"type":"server_hello","capabilities":{"version":{"protocol":"octos-ui/v1alpha1"}}}})
    elif method == "permission/profile/set":
        emit({"jsonrpc":"2.0","id":req_id,"result":{"current":params["update"]}})
    elif method == "session/open":
        emit({"jsonrpc":"2.0","id":req_id,"result":{"session_id":params["session_id"]}})
    elif method == "tool/status/list":
        emit({"jsonrpc":"2.0","id":req_id,"result":{"tools":[{"name":"scene.get_state"},{"name":"robot.inspect_urdf"}]}})
    elif method == "turn/start":
        turn_count += 1
        active_turn = params["turn_id"]
        text = params["input"][0]["text"]
        emit({"jsonrpc":"2.0","id":req_id,"result":{"turn_id":active_turn}})
        if text == "need-approval":
            emit({"jsonrpc":"2.0","method":"approval/requested","params":{
                "approval_id":"appr-1","turn_id":active_turn,"tool_name":"shell_exec","title":"Run test","body":"cargo test"
            }})
        elif text == "need-question":
            emit({"jsonrpc":"2.0","method":"user_question/requested","params":{
                "question_id":"q-1","turn_id":active_turn,"title":"Robot","body":"Pick one",
                "questions":[{"header":"Robot","question":"Nano or G1?","options":[{"label":"Nano","description":"small"},{"label":"G1","description":"humanoid"}]}]
            }})
        elif text == "hang-until-interrupt":
            emit({"jsonrpc":"2.0","method":"projection/envelope","params":{"turn_id":active_turn,"payload":{"type":"assistant_delta","data":{"text":"working..."}}}})
        else:
            emit({"jsonrpc":"2.0","method":"projection/envelope","params":{"turn_id":active_turn,"payload":{"type":"assistant_persisted","data":{"text":f"pid={pid} turn={turn_count} echo={text}"}}}})
            emit({"jsonrpc":"2.0","method":"projection/envelope","params":{"turn_id":active_turn,"payload":{"type":"turn_terminal","data":{"outcome":"completed"}}}})
    elif method == "approval/respond":
        emit({"jsonrpc":"2.0","id":req_id,"result":{"accepted":True}})
        dec = params["decision"]
        emit({"jsonrpc":"2.0","method":"approval/decided","params":{"approval_id":params["approval_id"],"decision":dec}})
        emit({"jsonrpc":"2.0","method":"projection/envelope","params":{"turn_id":active_turn,"payload":{"type":"assistant_persisted","data":{"text":f"approval={dec} pid={pid}"}}}})
        emit({"jsonrpc":"2.0","method":"projection/envelope","params":{"turn_id":active_turn,"payload":{"type":"turn_terminal","data":{"outcome":"completed"}}}})
    elif method == "user_question/respond":
        emit({"jsonrpc":"2.0","id":req_id,"result":{"accepted":True}})
        ans = params["answers"][0]
        emit({"jsonrpc":"2.0","method":"projection/envelope","params":{"turn_id":active_turn,"payload":{"type":"assistant_persisted","data":{"text":f"answer={ans.get('selected_labels')} pid={pid}"}}}})
        emit({"jsonrpc":"2.0","method":"projection/envelope","params":{"turn_id":active_turn,"payload":{"type":"turn_terminal","data":{"outcome":"completed"}}}})
    elif method == "turn/interrupt":
        emit({"jsonrpc":"2.0","id":req_id,"result":{"interrupted":True}})
        emit({"jsonrpc":"2.0","method":"projection/envelope","params":{"turn_id":active_turn,"payload":{"type":"turn_terminal","data":{"outcome":"interrupted"}}}})
"#;
        std::fs::write(&mock, script).unwrap();
        std::fs::set_permissions(&mock, std::fs::Permissions::from_mode(0o700)).unwrap();

        let creds = BridgeCredentials {
            socket_path: dir.join("ctl.sock"),
            capability_token: "tok-secret".into(),
            session_id: "studio-default".into(),
            fence_generation: 1,
        };
        let cfg = OctosHarnessConfig {
            binary: mock,
            profile_id: "dev".into(),
            cwd: dir.clone(),
            permission: OctosPermissionProfile::WorkspaceWrite,
            instance_data_dir: dir.join("inst"),
            session_id: OctosHarnessConfig::stable_session_id("dev", &dir),
            creds: Some(creds),
            mcp_bridge_exe: Some(PathBuf::from("/bin/echo")),
            ack_timeout_ms: 10_000,
        };
        let client = OctosHarnessClient::connect(cfg).unwrap();
        assert_eq!(client.mcp_tool_count(), 2);

        // Turn 1: approval round-trip
        let (tx1, rx1) = mpsc::channel();
        client.start_turn("need-approval".into(), tx1, Arc::new(|| {})).unwrap();
        let ev = rx1.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(ev, BridgeEvent::ApprovalRequested { ref id, .. } if id == "appr-1"));
        client
            .respond_approval("appr-1".into(), true, None, None)
            .unwrap();
        let mut msg1 = String::new();
        loop {
            match rx1.recv_timeout(Duration::from_secs(5)).unwrap() {
                BridgeEvent::AssistantMessage { text, .. } => msg1 = text,
                BridgeEvent::TurnCompleted { outcome, .. } => {
                    assert_eq!(outcome, TurnOutcome::Completed);
                    break;
                }
                _ => {}
            }
        }
        assert!(msg1.starts_with("approval=approve pid="), "{msg1}");
        let pid1 = msg1.split("pid=").nth(1).unwrap().to_owned();

        // Turn 2: question round-trip on the SAME persistent process!
        let (tx2, rx2) = mpsc::channel();
        client.start_turn("need-question".into(), tx2, Arc::new(|| {})).unwrap();
        let ev2 = rx2.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(ev2, BridgeEvent::QuestionRequested { ref id, .. } if id == "q-1"));
        client
            .respond_question("q-1".into(), vec!["Nano".into()], None)
            .unwrap();
        let mut msg2 = String::new();
        loop {
            match rx2.recv_timeout(Duration::from_secs(5)).unwrap() {
                BridgeEvent::AssistantMessage { text, .. } => msg2 = text,
                BridgeEvent::TurnCompleted { outcome, .. } => {
                    assert_eq!(outcome, TurnOutcome::Completed);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(msg2, format!("answer=['Nano'] pid={pid1}"));

        // Turn 3: graceful turn/interrupt preserves live session
        let (tx3, rx3) = mpsc::channel();
        client
            .start_turn("hang-until-interrupt".into(), tx3, Arc::new(|| {}))
            .unwrap();
        let _ = rx3.recv_timeout(Duration::from_secs(5)).unwrap();
        client.interrupt_turn().unwrap();
        let end3 = rx3.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(
            end3,
            BridgeEvent::TurnCompleted {
                outcome: TurnOutcome::Interrupted,
                ..
            }
        ));
        assert!(client.is_alive());

        // Turn 4: still same PID and turn_count=4!
        let (tx4, rx4) = mpsc::channel();
        client.start_turn("after-interrupt".into(), tx4, Arc::new(|| {})).unwrap();
        let mut msg4 = String::new();
        loop {
            match rx4.recv_timeout(Duration::from_secs(5)).unwrap() {
                BridgeEvent::AssistantMessage { text, .. } => msg4 = text,
                BridgeEvent::TurnCompleted { outcome, .. } => {
                    assert_eq!(outcome, TurnOutcome::Completed);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(msg4, format!("pid={pid1} turn=4 echo=after-interrupt"));

        client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
