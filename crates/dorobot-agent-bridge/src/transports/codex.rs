//! Codex native stdio transport (`codex app-server`) modeled on Hagency Desktop
//! (`crates/hagency-client/native/hagency-runtime/src/codex/`).
//!
//! Mandatory invariants:
//! - Never uses `codex exec --json` (which skips permission hooks).
//! - Injects `aisle_studio` MCP server via `-c mcp_servers.aisle_studio.*` with env_vars allowlist.
//! - Preserves exact dual-level sandbox casing: kebab-case in `thread/start`, camelCase in `turn/start`.
//! - Read-only sandbox, no network and default-deny approvals unless the operator has chosen the
//!   opt-in Full access policy: only then is the thread started with `danger-full-access` and
//!   approval policy `never` (`CodexSandbox::DangerFullAccess`). No other code path lifts the sandbox.
//! - Uses `60_000 ms` startup acknowledgement timeout (`ACKNOWLEDGEMENT_MS`).

use crate::security::{
    apply_sanitized_env, BridgeCredentials, ProcessGroupChild, ENV_AGENT_CAPABILITY,
    ENV_CONTROL_SOCK, ENV_FENCE_GEN, ENV_SESSION_ID,
};
use crate::types::{
    AgentError, AgentPolicy, BridgeEvent, QuestionOption, RuntimeKind, TurnOutcome,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// Hagency-verified acknowledgement timeout for startup RPCs carrying a required MCP server.
pub const CODEX_ACKNOWLEDGEMENT_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodexSandbox {
    ReadOnly,
    WorkspaceWrite,
    /// No sandbox and no approval prompts: Codex may run any command, change any file the
    /// operator's account can change, and use the network. Used for the opt-in Full access policy
    /// or saved Codex YOLO runtime permissions.
    DangerFullAccess,
}

impl CodexSandbox {
    /// The sandbox a turn runs in under the operator's safety policy.
    pub fn for_policy(policy: AgentPolicy) -> Self {
        if policy.unrestricted_runtime() {
            Self::DangerFullAccess
        } else {
            Self::ReadOnly
        }
    }

    /// Kebab-case for `thread/start` (`read-only` / `workspace-write` / `danger-full-access`).
    pub fn thread_start_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::DangerFullAccess => "danger-full-access",
        }
    }

    /// Camel-case tagged policy for `turn/start` (`readOnly` / `workspaceWrite` / `dangerFullAccess`).
    pub fn turn_start_policy(self) -> Value {
        match self {
            Self::ReadOnly => json!({ "type": "readOnly", "networkAccess": false }),
            Self::WorkspaceWrite => json!({ "type": "workspaceWrite", "networkAccess": false }),
            Self::DangerFullAccess => json!({ "type": "dangerFullAccess" }),
        }
    }

    /// Codex's own approval policy: it asks before acting (`on-request`, and the host declines)
    /// in every sandbox except the unrestricted one, where it does not ask (`never`).
    pub fn approval_policy(self) -> &'static str {
        match self {
            Self::DangerFullAccess => "never",
            Self::ReadOnly | Self::WorkspaceWrite => "on-request",
        }
    }

    /// Whether the host answers `accept` to an approval request Codex still sends.
    pub fn accepts_runtime_approvals(self) -> bool {
        self == Self::DangerFullAccess
    }
}

#[derive(Clone, Debug)]
pub struct CodexLaunchConfig {
    pub binary: PathBuf,
    pub cwd: PathBuf,
    pub mcp_bridge_binary: PathBuf,
    pub mcp_bridge_args: Vec<String>,
    pub model: Option<String>,
    pub sandbox: CodexSandbox,
    pub ack_timeout_ms: u64,
}

impl CodexLaunchConfig {
    /// Pure-native Hagency-style Codex launch (`codex app-server --listen stdio://`) without MCP.
    pub fn native(
        binary: PathBuf,
        cwd: PathBuf,
        model: Option<String>,
        sandbox: CodexSandbox,
    ) -> Self {
        Self {
            binary,
            cwd,
            mcp_bridge_binary: PathBuf::new(),
            mcp_bridge_args: Vec::new(),
            model,
            sandbox,
            ack_timeout_ms: CODEX_ACKNOWLEDGEMENT_MS,
        }
    }

    /// Builds `codex app-server` CLI args. Always passes `--listen stdio://` and
    /// `cli_auth_credentials_store="auto"`, and injects `aisle_studio` MCP config when
    /// an explicit bridge binary path is supplied.
    pub fn build_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.sandbox == CodexSandbox::DangerFullAccess {
            args.push("--dangerously-bypass-approvals-and-sandbox".into());
        }
        args.push("app-server".to_owned());
        args.push("--listen".into());
        args.push("stdio://".into());
        args.push("-c".into());
        args.push("cli_auth_credentials_store=\"auto\"".into());
        if !self.mcp_bridge_binary.as_os_str().is_empty() {
            let bridge_cmd = toml_string(&self.mcp_bridge_binary.to_string_lossy());
            let bridge_args = toml_string_array(&self.mcp_bridge_args);
            let env_vars = toml_string_array(&[
                ENV_CONTROL_SOCK.to_owned(),
                ENV_AGENT_CAPABILITY.to_owned(),
                ENV_SESSION_ID.to_owned(),
                ENV_FENCE_GEN.to_owned(),
            ]);
            args.push("-c".into());
            args.push(format!("mcp_servers.aisle_studio.command={bridge_cmd}"));
            args.push("-c".into());
            args.push(format!("mcp_servers.aisle_studio.args={bridge_args}"));
            args.push("-c".into());
            args.push(format!("mcp_servers.aisle_studio.env_vars={env_vars}"));
            args.push("-c".into());
            args.push("mcp_servers.aisle_studio.required=true".into());
            args.push("-c".into());
            args.push("mcp_servers.aisle_studio.startup_timeout_sec=15".into());
        }
        if let Some(model) = &self.model {
            args.push("-c".into());
            args.push(format!("model={}", toml_string(model)));
        }
        args
    }
}

/// Configuration for the full persistent Codex `app-server` harness (`CodexHarnessClient`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexHarnessConfig {
    pub binary: PathBuf,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub sandbox: CodexSandbox,
    pub policy: AgentPolicy,
    /// Optional persisted Codex thread ID to resume (`thread/resume`) across restarts.
    pub resume_thread_id: Option<String>,
    pub creds: Option<BridgeCredentials>,
    pub mcp_bridge_exe: Option<PathBuf>,
    pub mcp_bridge_args: Vec<String>,
    pub ack_timeout_ms: u64,
}

impl CodexHarnessConfig {
    pub fn to_launch_config(&self) -> CodexLaunchConfig {
        let (mcp_bridge_binary, mcp_bridge_args) =
            if self.creds.is_some() && self.mcp_bridge_exe.is_some() {
                (
                    self.mcp_bridge_exe.clone().unwrap_or_default(),
                    self.mcp_bridge_args.clone(),
                )
            } else {
                (PathBuf::new(), Vec::new())
            };
        CodexLaunchConfig {
            binary: self.binary.clone(),
            cwd: self.cwd.clone(),
            mcp_bridge_binary,
            mcp_bridge_args,
            model: self.model.clone(),
            sandbox: self.sandbox,
            ack_timeout_ms: self.ack_timeout_ms,
        }
    }
}

/// Active `codex app-server` JSON-RPC 2.0 session over stdin/stdout.
pub struct CodexAppServerSession {
    child: ProcessGroupChild,
    stdin: std::process::ChildStdin,
    rx: mpsc::Receiver<Result<String, String>>,
    stderr_tail: Arc<Mutex<String>>,
    next_id: u64,
    ack_timeout: Duration,
}

impl CodexAppServerSession {
    pub fn spawn(
        cfg: &CodexLaunchConfig,
        creds: Option<&BridgeCredentials>,
    ) -> Result<Self, AgentError> {
        let mut cmd = Command::new(&cfg.binary);
        cmd.args(cfg.build_args());
        cmd.current_dir(&cfg.cwd);
        apply_sanitized_env(&mut cmd, creds);

        let mut child = ProcessGroupChild::spawn(cmd)
            .map_err(|e| AgentError::ProcessFailed(format!("spawn codex app-server: {e}")))?;
        let stdin = child
            .inner_mut()
            .stdin
            .take()
            .ok_or_else(|| AgentError::ProcessFailed("codex stdin unavailable".into()))?;
        let stdout = child
            .inner_mut()
            .stdout
            .take()
            .ok_or_else(|| AgentError::ProcessFailed("codex stdout unavailable".into()))?;
        let stderr = child.inner_mut().stderr.take();

        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(stderr) = stderr {
            let tail_ref = Arc::clone(&stderr_tail);
            let _ = std::thread::Builder::new()
                .name("aisle-codex-stderr".into())
                .spawn(move || {
                    let reader = BufReader::new(stderr);
                    for line in reader.lines().map_while(Result::ok) {
                        if let Ok(mut buf) = tail_ref.lock() {
                            if !buf.is_empty() {
                                buf.push('\n');
                            }
                            buf.push_str(&line);
                            if buf.len() > 8192 {
                                let trim_at = buf.len() - 4096;
                                let cut = buf
                                    .char_indices()
                                    .find(|(idx, _)| *idx >= trim_at)
                                    .map(|(idx, _)| idx)
                                    .unwrap_or(0);
                                buf.drain(..cut);
                            }
                        }
                    }
                });
        }

        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("aisle-codex-stdout".into())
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
            child,
            stdin,
            rx,
            stderr_tail,
            next_id: 0,
            ack_timeout: Duration::from_millis(cfg.ack_timeout_ms),
        })
    }

    pub fn stderr_snapshot(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn initialize(&mut self) -> Result<Value, AgentError> {
        let result = self.rpc_call(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "aisle-studio",
                    "title": "AISLE Studio",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "capabilities": { "experimentalApi": true }
            }),
        )?;
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        }))?;
        Ok(result)
    }

    /// Hagency-style native qualification read (`account/read` without reading credential secrets).
    pub fn account_read(&mut self) -> Result<Value, AgentError> {
        self.rpc_call("account/read", json!({ "refreshToken": false }))
    }

    /// Hagency-style live model discovery (`model/list`) directly from the native Codex session.
    pub fn model_list(&mut self) -> Result<Value, AgentError> {
        self.rpc_call("model/list", json!({}))
    }

    /// Initiates Codex provider login (`account/login/start`), returning the auth URL if provided.
    pub fn account_login_start(&mut self) -> Result<Option<String>, AgentError> {
        let res = self.rpc_call("account/login/start", json!({ "type": "chatgpt" }))?;
        Ok(res
            .get("authUrl")
            .or_else(|| res.get("url"))
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    pub fn thread_start(&mut self, cwd: &Path, sandbox: CodexSandbox) -> Result<String, AgentError> {
        self.thread_start_with_options(cwd, sandbox, None)
    }

    pub fn thread_start_with_options(
        &mut self,
        cwd: &Path,
        sandbox: CodexSandbox,
        model: Option<&str>,
    ) -> Result<String, AgentError> {
        let mut params = json!({
            "cwd": cwd.to_string_lossy(),
            "sandbox": sandbox.thread_start_str(),
            "approvalPolicy": sandbox.approval_policy(),
            "ephemeral": false
        });
        if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
            params["model"] = Value::String(m.to_owned());
        }
        let res = self.rpc_call("thread/start", params)?;
        extract_thread_id(&res)
            .ok_or_else(|| AgentError::Protocol(format!("thread/start missing thread id: {res}")))
    }

    pub fn thread_resume(
        &mut self,
        thread_id: &str,
        cwd: &Path,
        sandbox: CodexSandbox,
        model: Option<&str>,
    ) -> Result<String, AgentError> {
        let mut params = json!({
            "threadId": thread_id,
            "cwd": cwd.to_string_lossy(),
            "sandbox": sandbox.thread_start_str(),
            "approvalPolicy": sandbox.approval_policy()
        });
        if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
            params["model"] = Value::String(m.to_owned());
        }
        let res = self.rpc_call("thread/resume", params)?;
        Ok(extract_thread_id(&res).unwrap_or_else(|| thread_id.to_owned()))
    }

    pub fn mcp_server_status_list(&mut self) -> Result<Value, AgentError> {
        self.rpc_call("mcpServerStatus/list", json!({ "detail": "toolsAndAuthOnly" }))
    }

    fn send_rpc_async(&mut self, method: &str, params: Value) -> Result<u64, AgentError> {
        self.next_id += 1;
        let id = self.next_id;
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))?;
        Ok(id)
    }

    fn send_server_response(&mut self, req_id: &Value, result: Value) -> Result<(), AgentError> {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": result
        }))
    }

    fn try_recv_raw(&self, timeout: Duration) -> Result<Option<String>, AgentError> {
        match self.rx.recv_timeout(timeout) {
            Ok(Ok(line)) => Ok(Some(line)),
            Ok(Err(e)) => Err(AgentError::Protocol(format!("codex stdout read error: {e}"))),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let tail = self.stderr_snapshot();
                let snippet: String = tail
                    .lines()
                    .rev()
                    .take(12)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join(" | ");
                Err(AgentError::ProcessFailed(if snippet.is_empty() {
                    "codex app-server stdout closed".into()
                } else {
                    format!("codex app-server exited: {snippet}")
                }))
            }
        }
    }

    pub fn turn_start(
        &mut self,
        thread_id: &str,
        prompt: &str,
        sandbox: CodexSandbox,
    ) -> Result<Value, AgentError> {
        self.turn_start_with_options(thread_id, prompt, sandbox, None, None)
    }

    pub fn turn_start_with_options(
        &mut self,
        thread_id: &str,
        prompt: &str,
        sandbox: CodexSandbox,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Value, AgentError> {
        self.turn_start_with_images(thread_id, prompt, &[], sandbox, model, effort)
    }

    pub fn turn_start_with_images(
        &mut self,
        thread_id: &str,
        prompt: &str,
        images: &[PathBuf],
        sandbox: CodexSandbox,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Value, AgentError> {
        let mut input = vec![json!({ "type": "text", "text": prompt })];
        for img in images {
            if img.is_file() {
                let abs = std::fs::canonicalize(img).unwrap_or_else(|_| img.clone());
                input.push(json!({
                    "type": "localImage",
                    "path": abs.to_string_lossy(),
                }));
            }
        }
        let mut params = json!({
            "threadId": thread_id,
            "input": input,
            "sandboxPolicy": sandbox.turn_start_policy()
        });
        if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
            params["model"] = Value::String(m.to_owned());
        }
        if let Some(e) = effort.filter(|s| !s.trim().is_empty()) {
            params["effort"] = Value::String(e.to_owned());
        }
        self.rpc_call("turn/start", params)
    }

    /// Best-effort asynchronous `turn/steer` (used for graceful pre-timeout wrap-up notices).
    pub fn turn_steer_async(
        &mut self,
        thread_id: &str,
        expected_turn_id: Option<&str>,
        text: &str,
    ) -> Result<u64, AgentError> {
        let mut params = json!({
            "threadId": thread_id,
            "input": [{ "type": "text", "text": text }]
        });
        if let Some(tid) = expected_turn_id.filter(|s| !s.is_empty()) {
            params["expectedTurnId"] = Value::String(tid.to_owned());
        }
        self.send_rpc_async("turn/steer", params)
    }

    /// Reads JSON-RPC lines with deadline enforcement until a normalized `BridgeEvent` is produced
    /// or stdout closes (`Ok(None)`). Skips unmapped informational notifications (e.g. `thread/started`,
    /// `turn/started`, rate-limit updates). Server approval requests default-deny when `approve_cb` returns false.
    pub fn next_event<F>(
        &mut self,
        timeout: Duration,
        mut approve_cb: F,
    ) -> Result<Option<BridgeEvent>, AgentError>
    where
        F: FnMut(&str, &Value) -> bool,
    {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                return Err(AgentError::Timeout(timeout.as_millis() as u64));
            }
            let raw = match self.rx.recv_timeout(rem) {
                Ok(Ok(line)) => line,
                Ok(Err(e)) => return Err(AgentError::Protocol(format!("stdout read error: {e}"))),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(AgentError::Timeout(timeout.as_millis() as u64))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            };
            if raw.trim().is_empty() {
                continue;
            }
            let frame: Value = serde_json::from_str(&raw)
                .map_err(|e| AgentError::Protocol(format!("malformed Codex JSONL: {e}")))?;

            // Server-initiated approval request (has both `id` and `method`).
            if let (Some(req_id), Some(method)) =
                (frame.get("id"), frame.get("method").and_then(Value::as_str))
            {
                if is_codex_approval_method(method) {
                    let params = frame.get("params").cloned().unwrap_or_else(|| json!({}));
                    let allow = approve_cb(method, &params);
                    let decision = if allow { "accept" } else { "decline" };
                    self.send_json(&json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": { "decision": decision }
                    }))?;
                    return Ok(Some(BridgeEvent::ApprovalRequested {
                        id: req_id.to_string(),
                        tool: method.to_owned(),
                        title: format!("Codex approval ({decision})"),
                        args_summary: params.to_string(),
                    }));
                }
            }

            if let Some(ev) = parse_codex_notification(&frame) {
                return Ok(Some(ev));
            }
        }
    }

    /// Hard-cancels the entire Codex process group cleanly.
    pub fn interrupt_and_kill(&mut self) {
        self.child.kill_group();
    }

    fn rpc_call(&mut self, method: &str, params: Value) -> Result<Value, AgentError> {
        self.next_id += 1;
        let id = self.next_id;
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))?;
        let deadline = std::time::Instant::now() + self.ack_timeout;
        loop {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                return Err(AgentError::Timeout(self.ack_timeout.as_millis() as u64));
            }
            let raw = match self.rx.recv_timeout(rem) {
                Ok(Ok(line)) => line,
                Ok(Err(e)) => return Err(AgentError::Protocol(format!("codex read error: {e}"))),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(AgentError::Timeout(self.ack_timeout.as_millis() as u64))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(Duration::from_millis(40));
                    let tail = self.stderr_snapshot();
                    let snippet = tail
                        .lines()
                        .rev()
                        .take(12)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect::<Vec<_>>()
                        .join(" | ");
                    return Err(AgentError::ProcessFailed(if snippet.is_empty() {
                        format!("codex exited before answering `{method}`")
                    } else {
                        format!("codex exited before answering `{method}`; stderr: {snippet}")
                    }));
                }
            };
            if raw.trim().is_empty() {
                continue;
            }
            let frame: Value = serde_json::from_str(&raw)
                .map_err(|e| AgentError::Protocol(format!("malformed Codex JSONL: {e}")))?;
            if frame.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(err) = frame.get("error") {
                    return Err(AgentError::Protocol(format!("codex RPC `{method}` error: {err}")));
                }
                return Ok(frame.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    fn send_json(&mut self, value: &Value) -> Result<(), AgentError> {
        let encoded = serde_json::to_string(value).map_err(|e| AgentError::Protocol(e.to_string()))?;
        writeln!(self.stdin, "{encoded}")
            .and_then(|_| self.stdin.flush())
            .map_err(|e| AgentError::ProcessFailed(format!("codex stdin write failed: {e}")))
    }
}

pub fn is_codex_approval_method(method: &str) -> bool {
    matches!(
        method,
        "mcpServer/elicitation/request"
            | "item/commandExecution/requestApproval"
            | "item/fileChange/requestApproval"
            | "item/permissions/requestApproval"
            | "execCommandApproval"
            | "applyPatchApproval"
    )
}

fn extract_thread_id(res: &Value) -> Option<String> {
    res.get("thread")
        .and_then(|t| t.get("id"))
        .or_else(|| res.get("threadId"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

fn extract_turn_id(res: &Value) -> Option<String> {
    res.get("turn")
        .and_then(|t| t.get("id"))
        .or_else(|| res.get("turnId"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

fn request_id_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

pub fn codex_approval_response(method: &str, params: &Value, approve: bool) -> Value {
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            json!({ "decision": if approve { "accept" } else { "decline" } })
        }
        "execCommandApproval" | "applyPatchApproval" => {
            json!({ "decision": if approve { "approved" } else { "denied" } })
        }
        "mcpServer/elicitation/request" => {
            json!({ "action": if approve { "accept" } else { "decline" } })
        }
        "item/permissions/requestApproval" => {
            if approve {
                json!({
                    "permissions": params
                        .get("permissions")
                        .cloned()
                        .unwrap_or_else(|| json!({}))
                })
            } else {
                json!({ "permissions": {} })
            }
        }
        _ => json!({ "decision": if approve { "accept" } else { "decline" } }),
    }
}

fn format_codex_approval_request(method: &str, params: &Value) -> (String, String, String) {
    let reason = params
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match method {
        "item/commandExecution/requestApproval" | "execCommandApproval" => {
            let cmd = match params.get("command") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => params.to_string(),
            };
            let detail = match reason {
                Some(r) => format!("{cmd}\nReason: {r}"),
                None => cmd,
            };
            (
                "codex.commandExecution".into(),
                "Allow Codex to run command".into(),
                detail,
            )
        }
        "item/fileChange/requestApproval" | "applyPatchApproval" => {
            let detail = reason
                .map(str::to_owned)
                .unwrap_or_else(|| params.to_string());
            (
                "codex.fileChange".into(),
                "Allow Codex to modify files".into(),
                detail,
            )
        }
        "item/permissions/requestApproval" => {
            let detail = reason
                .map(|r| format!("{r}\n{}", params.get("permissions").unwrap_or(params)))
                .unwrap_or_else(|| params.to_string());
            (
                "codex.permissions".into(),
                "Allow Codex additional permissions".into(),
                detail,
            )
        }
        "mcpServer/elicitation/request" => {
            let title = params
                .get("message")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("MCP server confirmation")
                .to_owned();
            ("codex.mcp_elicitation".into(), title, params.to_string())
        }
        other => (other.to_owned(), format!("Codex approval: {other}"), params.to_string()),
    }
}

pub fn count_codex_aisle_mcp_tools(val: &Value) -> usize {
    let Some(servers) = val.get("data").and_then(Value::as_array) else {
        return 0;
    };
    for srv in servers {
        let name = srv.get("name").and_then(Value::as_str).unwrap_or("");
        if name == "aisle_studio" || name.contains("aisle") {
            if let Some(obj) = srv.get("tools").and_then(Value::as_object) {
                return obj.len();
            }
            if let Some(arr) = srv.get("tools").and_then(Value::as_array) {
                return arr.len();
            }
        }
    }
    0
}

/// Long-lived persistent Codex `app-server` harness client.
///
/// Owns a single background `codex app-server --listen stdio://` process and a persistent
/// Codex thread (`thread/start` or `thread/resume`) across multiple Studio Agent turns so Codex
/// keeps full native thread history, tool outputs, server-side compaction, and live AISLE Studio
/// MCP tools (`aisle_studio`) while supporting graceful `turn/interrupt`, `turn/steer`,
/// `thread/compact/start`, and interactive operator approvals.
pub struct CodexHarnessClient {
    config: CodexHarnessConfig,
    thread_id: String,
    resumed: bool,
    mcp_tool_count: usize,
    cmd_tx: mpsc::Sender<CodexHarnessCmd>,
    alive: Arc<AtomicBool>,
    active_turn: Arc<Mutex<Option<String>>>,
}

enum CodexHarnessCmd {
    StartTurn {
        prompt: String,
        model: Option<String>,
        effort: Option<String>,
        sandbox: CodexSandbox,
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
        request_id: String,
        approve: bool,
        reply: mpsc::Sender<Result<(), AgentError>>,
    },
    RespondQuestion {
        question_id: String,
        selected_labels: Vec<String>,
        free_text: Option<String>,
        reply: mpsc::Sender<Result<(), AgentError>>,
    },
    Compact {
        reply: mpsc::Sender<Result<(), AgentError>>,
    },
    Shutdown,
}

impl CodexHarnessClient {
    /// Connects, initializes, and attaches/resumes a persistent Codex `app-server` thread.
    pub fn connect(config: CodexHarnessConfig) -> Result<Self, AgentError> {
        let launch = config.to_launch_config();
        let mut session = CodexAppServerSession::spawn(&launch, config.creds.as_ref())?;
        if let Err(err) = session.initialize() {
            session.interrupt_and_kill();
            return Err(err);
        }

        let (thread_id, resumed) = match config.resume_thread_id.as_deref() {
            Some(prev_id) if !prev_id.trim().is_empty() => {
                match session.thread_resume(
                    prev_id,
                    &config.cwd,
                    config.sandbox,
                    config.model.as_deref(),
                ) {
                    Ok(tid) => (tid, true),
                    Err(_) => {
                        let tid = match session.thread_start_with_options(
                            &config.cwd,
                            config.sandbox,
                            config.model.as_deref(),
                        ) {
                            Ok(t) => t,
                            Err(err) => {
                                session.interrupt_and_kill();
                                return Err(err);
                            }
                        };
                        (tid, false)
                    }
                }
            }
            _ => {
                let tid = match session.thread_start_with_options(
                    &config.cwd,
                    config.sandbox,
                    config.model.as_deref(),
                ) {
                    Ok(t) => t,
                    Err(err) => {
                        session.interrupt_and_kill();
                        return Err(err);
                    }
                };
                (tid, false)
            }
        };

        let mcp_tool_count = if config.creds.is_some() && config.mcp_bridge_exe.is_some() {
            match session.mcp_server_status_list() {
                Ok(val) => count_codex_aisle_mcp_tools(&val),
                Err(_) => 0,
            }
        } else {
            0
        };

        let (cmd_tx, cmd_rx) = mpsc::channel();
        let alive = Arc::new(AtomicBool::new(true));
        let active_turn = Arc::new(Mutex::new(None));
        let actor_alive = Arc::clone(&alive);
        let actor_turn = Arc::clone(&active_turn);
        let actor_thread_id = thread_id.clone();
        let actor_sandbox = config.sandbox;
        let actor_policy = config.policy;

        std::thread::Builder::new()
            .name("aisle-codex-harness".into())
            .spawn(move || {
                run_codex_harness_actor(
                    session,
                    actor_thread_id,
                    actor_sandbox,
                    actor_policy,
                    cmd_rx,
                    actor_alive,
                    actor_turn,
                );
            })
            .map_err(|e| AgentError::ProcessFailed(format!("spawn codex harness actor: {e}")))?;

        Ok(Self {
            config,
            thread_id,
            resumed,
            mcp_tool_count,
            cmd_tx,
            alive,
            active_turn,
        })
    }

    pub fn config(&self) -> &CodexHarnessConfig {
        &self.config
    }

    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }

    pub fn was_resumed(&self) -> bool {
        self.resumed
    }

    pub fn mcp_tool_count(&self) -> usize {
        self.mcp_tool_count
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

    /// True if this persistent `codex app-server` + thread can be reused for `desired`.
    /// Model and reasoning effort can change per turn without restarting the thread.
    pub fn compatible_with(&self, desired: &CodexHarnessConfig) -> bool {
        self.is_alive()
            && self.config.binary == desired.binary
            && self.config.cwd == desired.cwd
            && self.config.sandbox == desired.sandbox
            && self.config.policy == desired.policy
            && self.config.creds == desired.creds
            && self.config.mcp_bridge_exe == desired.mcp_bridge_exe
            && self.config.mcp_bridge_args == desired.mcp_bridge_args
    }

    pub fn start_turn(
        &self,
        prompt: String,
        model: Option<String>,
        effort: Option<String>,
        sandbox: CodexSandbox,
        event_tx: mpsc::Sender<BridgeEvent>,
        on_signal: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<String, AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(CodexHarnessCmd::StartTurn {
                prompt,
                model,
                effort,
                sandbox,
                event_tx,
                on_signal,
                reply: reply_tx,
            })
            .map_err(|_| AgentError::ProcessFailed("Codex harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| AgentError::Timeout(30_000))?
    }

    pub fn steer_turn(&self, text: String) -> Result<(), AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(CodexHarnessCmd::SteerTurn {
                text,
                reply: reply_tx,
            })
            .map_err(|_| AgentError::ProcessFailed("Codex harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| AgentError::Timeout(10_000))?
    }

    /// Gracefully interrupts the active Codex turn (`turn/interrupt`) without killing the
    /// persistent `codex app-server` process or losing thread history.
    pub fn interrupt_turn(&self) -> Result<(), AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(CodexHarnessCmd::InterruptTurn { reply: reply_tx })
            .map_err(|_| AgentError::ProcessFailed("Codex harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| AgentError::Timeout(10_000))?
    }

    pub fn respond_approval(&self, request_id: String, approve: bool) -> Result<(), AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(CodexHarnessCmd::RespondApproval {
                request_id,
                approve,
                reply: reply_tx,
            })
            .map_err(|_| AgentError::ProcessFailed("Codex harness disconnected".into()))?;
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
            .send(CodexHarnessCmd::RespondQuestion {
                question_id,
                selected_labels,
                free_text,
                reply: reply_tx,
            })
            .map_err(|_| AgentError::ProcessFailed("Codex harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| AgentError::Timeout(10_000))?
    }

    pub fn compact_thread(&self) -> Result<(), AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(CodexHarnessCmd::Compact { reply: reply_tx })
            .map_err(|_| AgentError::ProcessFailed("Codex harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(15))
            .map_err(|_| AgentError::Timeout(15_000))?
    }

    pub fn shutdown(&self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.cmd_tx.send(CodexHarnessCmd::Shutdown);
    }
}

impl Drop for CodexHarnessClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct CodexActiveTurnSink {
    turn_id: String,
    event_tx: mpsc::Sender<BridgeEvent>,
    on_signal: Arc<dyn Fn() + Send + Sync>,
    last_activity: Instant,
    waiting_on_operator: bool,
    interrupt_sent_at: Option<Instant>,
}

struct PendingCodexApproval {
    raw_id: Value,
    method: String,
    params: Value,
}

struct PendingCodexQuestion {
    raw_id: Value,
    question_ids: Vec<String>,
}

fn parse_codex_user_input_request(params: &Value) -> (String, Vec<QuestionOption>, Vec<String>) {
    let mut titles = Vec::new();
    let mut options = Vec::new();
    let mut qids = Vec::new();
    if let Some(arr) = params.get("questions").and_then(Value::as_array) {
        for q in arr {
            if let Some(id) = q.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                qids.push(id.to_owned());
            }
            let header = q.get("header").and_then(Value::as_str).unwrap_or("").trim();
            let text = q.get("question").and_then(Value::as_str).unwrap_or("").trim();
            match (header.is_empty(), text.is_empty()) {
                (false, false) => titles.push(format!("{header}: {text}")),
                (false, true) => titles.push(header.to_owned()),
                (true, false) => titles.push(text.to_owned()),
                (true, true) => {}
            }
            if options.is_empty() {
                if let Some(opts) = q.get("options").and_then(Value::as_array) {
                    for (idx, opt) in opts.iter().enumerate() {
                        if let Some(label) = opt.get("label").and_then(Value::as_str) {
                            options.push(QuestionOption {
                                id: format!("{}", idx + 1),
                                label: label.to_owned(),
                            });
                        }
                    }
                }
            }
        }
    }
    let title = if titles.is_empty() {
        "Codex needs your input".to_owned()
    } else {
        titles.join("\n")
    };
    (title, options, qids)
}

fn run_codex_harness_actor(
    mut session: CodexAppServerSession,
    thread_id: String,
    sandbox: CodexSandbox,
    policy: AgentPolicy,
    cmd_rx: mpsc::Receiver<CodexHarnessCmd>,
    alive: Arc<AtomicBool>,
    active_turn_state: Arc<Mutex<Option<String>>>,
) {
    const POLL_SLICE: Duration = Duration::from_millis(25);
    const ACTIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(900);
    const INTERRUPT_GRACE: Duration = Duration::from_secs(5);

    let mut active: Option<CodexActiveTurnSink> = None;
    let mut pending_rpcs: HashMap<u64, (String, Option<mpsc::Sender<Result<(), AgentError>>>)> =
        HashMap::new();
    let mut pending_turn_start: HashMap<u64, mpsc::Sender<Result<String, AgentError>>> =
        HashMap::new();
    let mut pending_approvals: HashMap<String, PendingCodexApproval> = HashMap::new();
    let mut pending_questions: HashMap<String, PendingCodexQuestion> = HashMap::new();

    let clear_active = |active: &mut Option<CodexActiveTurnSink>| {
        *active = None;
        *active_turn_state.lock().unwrap_or_else(|e| e.into_inner()) = None;
    };

    loop {
        let mut should_exit = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                CodexHarnessCmd::Shutdown => {
                    should_exit = true;
                    break;
                }
                CodexHarnessCmd::StartTurn {
                    prompt,
                    model,
                    effort,
                    sandbox: turn_sandbox,
                    event_tx,
                    on_signal,
                    reply,
                } => {
                    let mut params = json!({
                        "threadId": thread_id,
                        "input": [{ "type": "text", "text": prompt }],
                        "sandboxPolicy": turn_sandbox.turn_start_policy()
                    });
                    if let Some(m) = model.as_deref().filter(|s| !s.trim().is_empty()) {
                        params["model"] = Value::String(m.to_owned());
                    }
                    if let Some(e) = effort.as_deref().filter(|s| !s.trim().is_empty()) {
                        params["effort"] = Value::String(e.to_owned());
                    }
                    match session.send_rpc_async("turn/start", params) {
                        Ok(rpc_id) => {
                            let placeholder_id = format!("codex-rpc-{rpc_id}");
                            *active_turn_state.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(placeholder_id.clone());
                            active = Some(CodexActiveTurnSink {
                                turn_id: placeholder_id,
                                event_tx,
                                on_signal,
                                last_activity: Instant::now(),
                                waiting_on_operator: false,
                                interrupt_sent_at: None,
                            });
                            pending_turn_start.insert(rpc_id, reply);
                        }
                        Err(err) => {
                            let _ = reply.send(Err(err));
                            should_exit = true;
                            break;
                        }
                    }
                }
                CodexHarnessCmd::SteerTurn { text, reply } => {
                    if let Some(a) = active.as_mut() {
                        match session.send_rpc_async(
                            "turn/steer",
                            json!({
                                "threadId": thread_id,
                                "expectedTurnId": a.turn_id,
                                "input": [{ "type": "text", "text": text }]
                            }),
                        ) {
                            Ok(rpc_id) => {
                                a.last_activity = Instant::now();
                                pending_rpcs.insert(rpc_id, ("turn/steer".into(), Some(reply)));
                            }
                            Err(err) => {
                                let _ = reply.send(Err(err));
                                should_exit = true;
                                break;
                            }
                        }
                    } else {
                        let _ = reply.send(Err(AgentError::InvalidArgs(
                            "no active Codex turn to steer".into(),
                        )));
                    }
                }
                CodexHarnessCmd::InterruptTurn { reply } => {
                    // Decline any pending approvals/questions so the turn can interrupt immediately.
                    for (_, pending) in pending_approvals.drain() {
                        let resp =
                            codex_approval_response(&pending.method, &pending.params, false);
                        let _ = session.send_server_response(&pending.raw_id, resp);
                    }
                    for (_, pending) in pending_questions.drain() {
                        let _ = session
                            .send_server_response(&pending.raw_id, json!({ "answers": {} }));
                    }
                    if let Some(a) = active.as_mut() {
                        a.waiting_on_operator = false;
                        a.interrupt_sent_at = Some(Instant::now());
                        match session.send_rpc_async(
                            "turn/interrupt",
                            json!({
                                "threadId": thread_id,
                                "turnId": a.turn_id
                            }),
                        ) {
                            Ok(rpc_id) => {
                                pending_rpcs
                                    .insert(rpc_id, ("turn/interrupt".into(), Some(reply)));
                            }
                            Err(err) => {
                                let _ = reply.send(Err(err));
                                should_exit = true;
                                break;
                            }
                        }
                    } else {
                        let _ = reply.send(Ok(()));
                    }
                }
                CodexHarnessCmd::RespondApproval {
                    request_id,
                    approve,
                    reply,
                } => {
                    if let Some(pending) = pending_approvals.remove(&request_id) {
                        let resp =
                            codex_approval_response(&pending.method, &pending.params, approve);
                        let res = session.send_server_response(&pending.raw_id, resp);
                        if let Some(a) = active.as_mut() {
                            a.waiting_on_operator =
                                !pending_approvals.is_empty() || !pending_questions.is_empty();
                            a.last_activity = Instant::now();
                            let _ = a.event_tx.send(BridgeEvent::ApprovalResolved {
                                id: request_id,
                                decision: if approve {
                                    "approved".into()
                                } else {
                                    "denied".into()
                                },
                            });
                            (a.on_signal)();
                        }
                        let _ = reply.send(res);
                    } else {
                        let _ = reply.send(Ok(()));
                    }
                }
                CodexHarnessCmd::RespondQuestion {
                    question_id,
                    selected_labels,
                    free_text,
                    reply,
                } => {
                    if let Some(pending) = pending_questions.remove(&question_id) {
                        let mut answer_list = selected_labels;
                        if let Some(text) = free_text.filter(|s| !s.trim().is_empty()) {
                            answer_list.push(text);
                        }
                        let mut answers = serde_json::Map::new();
                        for qid in pending.question_ids {
                            answers.insert(qid, json!({ "answers": answer_list }));
                        }
                        let res = session.send_server_response(
                            &pending.raw_id,
                            json!({ "answers": answers }),
                        );
                        if let Some(a) = active.as_mut() {
                            a.waiting_on_operator =
                                !pending_approvals.is_empty() || !pending_questions.is_empty();
                            a.last_activity = Instant::now();
                        }
                        let _ = reply.send(res);
                    } else {
                        let _ = reply.send(Ok(()));
                    }
                }
                CodexHarnessCmd::Compact { reply } => {
                    match session.send_rpc_async(
                        "thread/compact/start",
                        json!({ "threadId": thread_id }),
                    ) {
                        Ok(rpc_id) => {
                            pending_rpcs
                                .insert(rpc_id, ("thread/compact/start".into(), Some(reply)));
                        }
                        Err(err) => {
                            let _ = reply.send(Err(err));
                            should_exit = true;
                            break;
                        }
                    }
                }
            }
        }
        if should_exit {
            break;
        }

        // Enforce active turn idle timeout & interrupt grace period.
        if let Some(a) = active.as_ref() {
            if let Some(sent_at) = a.interrupt_sent_at {
                if sent_at.elapsed() >= INTERRUPT_GRACE {
                    let _ = a.event_tx.send(BridgeEvent::TurnCompleted {
                        turn_id: a.turn_id.clone(),
                        outcome: TurnOutcome::Interrupted,
                    });
                    (a.on_signal)();
                    clear_active(&mut active);
                }
            } else if !a.waiting_on_operator && a.last_activity.elapsed() >= ACTIVE_IDLE_TIMEOUT {
                let _ = a.event_tx.send(BridgeEvent::Notice(
                    "Codex turn timed out waiting for activity.".into(),
                ));
                let _ = a.event_tx.send(BridgeEvent::TurnCompleted {
                    turn_id: a.turn_id.clone(),
                    outcome: TurnOutcome::Errored,
                });
                (a.on_signal)();
                clear_active(&mut active);
            }
        }

        // Poll stdout for RPC responses, server-initiated requests, and streaming notifications.
        match session.try_recv_raw(POLL_SLICE) {
            Ok(Some(raw)) => {
                if raw.trim().is_empty() {
                    continue;
                }
                let Ok(frame) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };

                // 1. Server-initiated JSON-RPC request (has both `id` and `method`).
                if let (Some(req_id), Some(method)) = (
                    frame.get("id"),
                    frame.get("method").and_then(Value::as_str),
                ) {
                    let params = frame.get("params").cloned().unwrap_or_else(|| json!({}));
                    if is_codex_approval_method(method) {
                        let req_key = request_id_key(req_id);
                        if sandbox.accepts_runtime_approvals() {
                            let resp = codex_approval_response(method, &params, true);
                            let _ = session.send_server_response(req_id, resp);
                            if let Some(a) = active.as_mut() {
                                a.last_activity = Instant::now();
                                let _ = a.event_tx.send(BridgeEvent::ApprovalRequested {
                                    id: req_key,
                                    tool: method.to_owned(),
                                    title: "Codex approval (accept)".into(),
                                    args_summary: params.to_string(),
                                });
                                (a.on_signal)();
                            }
                        } else if policy == AgentPolicy::ReadOnlyAdvisor {
                            let resp = codex_approval_response(method, &params, false);
                            let _ = session.send_server_response(req_id, resp);
                            if let Some(a) = active.as_mut() {
                                a.last_activity = Instant::now();
                                let _ = a.event_tx.send(BridgeEvent::ApprovalRequested {
                                    id: req_key,
                                    tool: method.to_owned(),
                                    title: "Codex approval (decline)".into(),
                                    args_summary: params.to_string(),
                                });
                                (a.on_signal)();
                            }
                        } else if let Some(a) = active.as_mut() {
                            // Interactive operator approval via AISLE Studio Approval Modal.
                            let (tool, title, args_summary) =
                                format_codex_approval_request(method, &params);
                            pending_approvals.insert(
                                req_key.clone(),
                                PendingCodexApproval {
                                    raw_id: req_id.clone(),
                                    method: method.to_owned(),
                                    params,
                                },
                            );
                            a.waiting_on_operator = true;
                            a.last_activity = Instant::now();
                            let _ = a.event_tx.send(BridgeEvent::ApprovalRequested {
                                id: req_key,
                                tool,
                                title,
                                args_summary,
                            });
                            (a.on_signal)();
                        } else {
                            let resp = codex_approval_response(method, &params, false);
                            let _ = session.send_server_response(req_id, resp);
                        }
                    } else if method == "item/tool/requestUserInput" {
                        let req_key = request_id_key(req_id);
                        if let Some(a) = active.as_mut() {
                            let (title, options, question_ids) =
                                parse_codex_user_input_request(&params);
                            pending_questions.insert(
                                req_key.clone(),
                                PendingCodexQuestion {
                                    raw_id: req_id.clone(),
                                    question_ids,
                                },
                            );
                            a.waiting_on_operator = true;
                            a.last_activity = Instant::now();
                            let _ = a.event_tx.send(BridgeEvent::QuestionRequested {
                                id: req_key,
                                turn_id: a.turn_id.clone(),
                                title,
                                options,
                            });
                            (a.on_signal)();
                        } else {
                            let _ = session.send_server_response(req_id, json!({ "answers": {} }));
                        }
                    }
                    continue;
                }

                // 2. Response to one of our async RPC requests (has `id`, no `method`).
                if let Some(rpc_id) = frame.get("id").and_then(Value::as_u64) {
                    if let Some(reply) = pending_turn_start.remove(&rpc_id) {
                        if let Some(err) = frame.get("error") {
                            clear_active(&mut active);
                            let _ = reply.send(Err(AgentError::Protocol(format!(
                                "codex `turn/start` error: {err}"
                            ))));
                        } else {
                            let result = frame.get("result").unwrap_or(&Value::Null);
                            let tid = extract_turn_id(result)
                                .unwrap_or_else(|| format!("codex-rpc-{rpc_id}"));
                            if let Some(a) = active.as_mut() {
                                a.turn_id = tid.clone();
                                a.last_activity = Instant::now();
                            }
                            *active_turn_state.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(tid.clone());
                            let _ = reply.send(Ok(tid));
                        }
                        continue;
                    }
                    if let Some((method, reply_opt)) = pending_rpcs.remove(&rpc_id) {
                        if let Some(reply) = reply_opt {
                            if let Some(err) = frame.get("error") {
                                let _ = reply.send(Err(AgentError::Protocol(format!(
                                    "codex `{method}` error: {err}"
                                ))));
                            } else {
                                let _ = reply.send(Ok(()));
                            }
                        }
                        continue;
                    }
                    continue;
                }

                // 3. Server notifications (`method`, no `id`).
                let method = frame.get("method").and_then(Value::as_str).unwrap_or("");
                if method == "turn/started" {
                    if let Some(tid) = frame
                        .get("params")
                        .and_then(|p| extract_turn_id(p))
                    {
                        if let Some(a) = active.as_mut() {
                            a.turn_id = tid.clone();
                            a.last_activity = Instant::now();
                        }
                        *active_turn_state.lock().unwrap_or_else(|e| e.into_inner()) = Some(tid);
                    }
                    continue;
                }
                if method == "serverRequest/resolved" {
                    if let Some(rid) = frame
                        .get("params")
                        .and_then(|p| p.get("requestId"))
                        .map(request_id_key)
                    {
                        let was_approval = pending_approvals.remove(&rid).is_some();
                        pending_questions.remove(&rid);
                        if let Some(a) = active.as_mut() {
                            a.waiting_on_operator =
                                !pending_approvals.is_empty() || !pending_questions.is_empty();
                            if was_approval {
                                let _ = a.event_tx.send(BridgeEvent::ApprovalResolved {
                                    id: rid,
                                    decision: "cancelled".into(),
                                });
                                (a.on_signal)();
                            }
                        }
                    }
                    continue;
                }

                if let Some(ev) = parse_codex_notification(&frame) {
                    let is_done = matches!(ev, BridgeEvent::TurnCompleted { .. });
                    if let Some(a) = active.as_mut() {
                        a.last_activity = Instant::now();
                        let _ = a.event_tx.send(ev);
                        (a.on_signal)();
                    }
                    if is_done {
                        pending_approvals.clear();
                        pending_questions.clear();
                        clear_active(&mut active);
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                for (_, reply) in pending_turn_start.drain() {
                    let _ = reply.send(Err(err.clone()));
                }
                for (_, (_, reply_opt)) in pending_rpcs.drain() {
                    if let Some(reply) = reply_opt {
                        let _ = reply.send(Err(err.clone()));
                    }
                }
                if let Some(a) = active.as_ref() {
                    let _ = a.event_tx.send(BridgeEvent::Notice(format!(
                        "Codex harness disconnected: {err}"
                    )));
                    let _ = a.event_tx.send(BridgeEvent::TurnCompleted {
                        turn_id: a.turn_id.clone(),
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

/// What a runtime-side item did, in the operator's terms: the command line Codex runs or the
/// files it changes. `None` for Studio tool calls, which the feed already names.
fn runtime_item_detail(kind: &str, item: &Value) -> Option<String> {
    let text = match kind {
        "commandExecution" => match item.get("command")? {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" "),
            _ => return None,
        },
        "fileChange" => item
            .get("changes")?
            .as_array()?
            .iter()
            .filter_map(|c| c.get("path").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(", "),
        "mcpToolCall" => {
            let args = item.get("arguments")?;
            if args.is_null() {
                return None;
            }
            args.to_string()
        }
        _ => return None,
    };
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut short: String = text.chars().take(160).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    Some(short)
}

pub fn parse_codex_notification(frame: &Value) -> Option<BridgeEvent> {
    let method = frame.get("method").and_then(Value::as_str)?;
    let params = frame.get("params").unwrap_or(&Value::Null);
    match method {
        "item/started" => {
            let item = params.get("item").unwrap_or(params);
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
            if kind == "mcpToolCall" || kind == "commandExecution" || kind == "fileChange" {
                let call_id = item.get("id").and_then(Value::as_str).unwrap_or("call").to_owned();
                let name = item
                    .get("tool")
                    .or_else(|| item.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(kind)
                    .to_owned();
                return Some(BridgeEvent::ToolStarted {
                    call_id,
                    name,
                    detail: runtime_item_detail(kind, item).unwrap_or_else(|| "running".into()),
                });
            }
            None
        }
        "item/completed" => {
            let item = params.get("item").unwrap_or(params);
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
            match kind {
                "agentMessage" => {
                    let text = item
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let turn_id = params
                        .get("turnId")
                        .and_then(Value::as_str)
                        .unwrap_or("turn")
                        .to_owned();
                    Some(BridgeEvent::AssistantMessage { turn_id, text })
                }
                "mcpToolCall" | "commandExecution" | "fileChange" => {
                    let call_id = item.get("id").and_then(Value::as_str).unwrap_or("call").to_owned();
                    let name = item
                        .get("tool")
                        .or_else(|| item.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or(kind)
                        .to_owned();
                    // How it ended, in the runtime's own word: completed, failed or declined.
                    let status = item.get("status").and_then(Value::as_str);
                    let ok = !matches!(status, Some("failed" | "declined"));
                    Some(BridgeEvent::ToolCompleted {
                        call_id,
                        name,
                        ok,
                        detail: match status {
                            Some(s) if !ok => s.to_owned(),
                            _ => "ok".into(),
                        },
                    })
                }
                _ => None,
            }
        }
        "item/agentMessage/delta" => {
            let delta = params.get("delta").and_then(Value::as_str)?.to_owned();
            let turn_id = params
                .get("turnId")
                .and_then(Value::as_str)
                .unwrap_or("turn")
                .to_owned();
            Some(BridgeEvent::AssistantDelta { turn_id, text: delta })
        }
        "turn/completed" => {
            let turn_id = params
                .get("turn")
                .and_then(|t| t.get("id"))
                .or_else(|| params.get("turnId"))
                .and_then(Value::as_str)
                .unwrap_or("turn")
                .to_owned();
            let status = params
                .get("turn")
                .and_then(|t| t.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("completed");
            let outcome = match status {
                "completed" => TurnOutcome::Completed,
                "interrupted" => TurnOutcome::Interrupted,
                _ => TurnOutcome::Errored,
            };
            Some(BridgeEvent::TurnCompleted { turn_id, outcome })
        }
        "error" => Some(BridgeEvent::Notice(format!(
            "Codex runtime notice: {}",
            params
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
        ))),
        _ => {
            let _ = RuntimeKind::Codex;
            None
        }
    }
}

fn toml_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn toml_string_array(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|s| toml_string(s)).collect();
    format!("[{}]", inner.join(","))
}

/// Runs Hagency-style native qualification against `codex app-server --listen stdio://`:
/// `initialize` -> `account/read` -> `model/list`, returning `(auth_verified, account_label, auth_detail, live_models)`.
pub fn qualify_codex_native(
    binary: &Path,
    cwd: &Path,
) -> Result<(bool, Option<String>, Option<String>, Vec<(String, String)>), AgentError> {
    let mut cfg = CodexLaunchConfig::native(
        binary.to_path_buf(),
        cwd.to_path_buf(),
        None,
        CodexSandbox::ReadOnly,
    );
    cfg.ack_timeout_ms = 12_000;
    let mut session = CodexAppServerSession::spawn(&cfg, None)?;
    let init_res = session.initialize();
    if let Err(err) = init_res {
        session.interrupt_and_kill();
        return Err(err);
    }

    let acct = session.account_read();
    let models_res = session.model_list();
    session.interrupt_and_kill();

    let (auth_verified, account_label, auth_detail) = match acct {
        Ok(val) => {
            let account_obj = val.get("account").and_then(Value::as_object);
            let requires_auth = val.get("requiresOpenaiAuth").and_then(Value::as_bool);
            if let Some(acc) = account_obj {
                let kind = acc
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("account");
                let email = acc
                    .get("email")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let plan = acc
                    .get("planType")
                    .or_else(|| acc.get("plan"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let label = match (email, plan) {
                    (Some(e), Some(p)) => format!("{e} ({p})"),
                    (Some(e), None) => e.to_owned(),
                    (None, Some(p)) => format!("ChatGPT · {p}"),
                    (None, None) => format!("Signed in ({kind})"),
                };
                (
                    true,
                    Some(label),
                    Some("Verified via native codex app-server account/read".into()),
                )
            } else if requires_auth == Some(false) {
                (
                    true,
                    Some("Custom provider".into()),
                    Some("Verified via native codex app-server (no OpenAI auth required)".into()),
                )
            } else {
                (
                    false,
                    None,
                    Some("Not signed in — click Sign in on provider's page to authenticate Codex.".into()),
                )
            }
        }
        Err(err) => (
            false,
            None,
            Some(format!("Native account/read did not verify login: {err}")),
        ),
    };

    let mut live_models: Vec<(String, String, bool)> = Vec::new();
    if let Ok(val) = models_res {
        let arr = val
            .get("data")
            .or_else(|| val.get("models"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for item in arr {
            let id = item
                .get("id")
                .or_else(|| item.get("model"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(id) = id {
                let is_default = item
                    .get("isDefault")
                    .or_else(|| item.get("is_default"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let display = item
                    .get("displayName")
                    .or_else(|| item.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id);
                let label = if is_default {
                    format!("{display} (Default)")
                } else if display == id {
                    id.to_owned()
                } else {
                    format!("{display} ({id})")
                };
                if !live_models.iter().any(|(m, _, _)| m == id) {
                    live_models.push((id.to_owned(), label, is_default));
                }
            }
        }
    }
    // Put the account's default general-purpose model first (matching Hagency Desktop).
    live_models.sort_by_key(|(_, _, is_default)| !*is_default);
    let live_models: Vec<(String, String)> = live_models
        .into_iter()
        .map(|(id, label, _)| (id, label))
        .collect();

    Ok((auth_verified, account_label, auth_detail, live_models))
}
