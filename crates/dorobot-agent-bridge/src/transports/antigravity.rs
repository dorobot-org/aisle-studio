//! Google Antigravity (`agy acp --stdio`) persistent ACP v1 JSON-RPC 2.0 harness.
//!
//! Modeled on Hagency Desktop's ACP v1 foundation (`hagency-runtime/src/acp` & `antigravity.rs`):
//! - Keeps one live `agy acp --stdio` process + persistent `sessionId` across turns.
//! - Resumes sessions across app restarts via `session/resume` -> `session/load` -> `session/new`.
//! - Attaches AISLE Studio's live MCP bridge directly via ACP v1 `mcpServers` (zero secrets on disk).
//! - Streams `session/update` (`agent_message_chunk`, `agent_thought_chunk`, `tool_call`,
//!   `tool_call_update`, `plan`, `notice`).
//! - Routes `session/request_permission` to AISLE Studio's Operator Approval Modal (or policy).
//! - Routes `elicitation/create` to AISLE Studio's interactive chat question prompt.
//! - Uses graceful `session/cancel` on Stop without killing the persistent process or session.

use crate::security::{
    apply_sanitized_env, BridgeCredentials, ProcessGroupChild, ENV_AGENT_CAPABILITY,
    ENV_CONTROL_SOCK, ENV_FENCE_GEN, ENV_SESSION_ID,
};
use crate::types::{AgentError, AgentPolicy, BridgeEvent, QuestionOption, TurnOutcome};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

pub const AGY_PROTOCOL_VERSION: u16 = 1;
pub const AGY_ACKNOWLEDGEMENT_MS: u64 = 45_000;
pub const AGY_MIN_VERSION: (u64, u64, u64) = (1, 5, 16);

const AGY_ENV_ALLOWLIST: &[&str] = &[
    "GEMINI_API_KEY",
    "AGY_ADC_AUTH",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "AGY_MODEL",
    "AGY_EFFORT",
    "ANTIGRAVITY_HOME",
];

fn apply_agy_env(cmd: &mut Command, creds: Option<&BridgeCredentials>) {
    apply_sanitized_env(cmd, creds);
    for key in AGY_ENV_ALLOWLIST {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
}

pub fn check_agy_version(raw: Option<&str>) -> Result<(u64, u64, u64), AgentError> {
    let raw = raw
        .ok_or_else(|| AgentError::Protocol("agy initialize missing agentInfo.version".into()))?
        .trim();
    let core = raw.split(['-', '+', ' ']).next().unwrap_or("");
    let mut parts = core.split('.');
    let major = parts
        .next()
        .and_then(|p| p.parse::<u64>().ok())
        .ok_or_else(|| AgentError::Protocol(format!("invalid agy version `{raw}`")))?;
    let minor = parts
        .next()
        .and_then(|p| p.parse::<u64>().ok())
        .ok_or_else(|| AgentError::Protocol(format!("invalid agy version `{raw}`")))?;
    let patch = parts
        .next()
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(0);
    if (major, minor, patch) < AGY_MIN_VERSION {
        return Err(AgentError::Protocol(format!(
            "Antigravity CLI {raw} is older than required {}.{}.{}",
            AGY_MIN_VERSION.0, AGY_MIN_VERSION.1, AGY_MIN_VERSION.2
        )));
    }
    Ok((major, minor, patch))
}

/// Configuration for the persistent Antigravity (`agy acp --stdio`) harness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgyHarnessConfig {
    pub binary: PathBuf,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub policy: AgentPolicy,
    pub yolo: bool,
    pub resume_session_id: Option<String>,
    pub creds: Option<BridgeCredentials>,
    pub mcp_bridge_exe: Option<PathBuf>,
    pub mcp_bridge_args: Vec<String>,
    pub ack_timeout_ms: u64,
}

impl AgyHarnessConfig {
    pub fn unrestricted(&self) -> bool {
        self.yolo || self.policy.unrestricted_runtime()
    }

    pub fn build_args(&self) -> Vec<String> {
        let mut args = vec![
            "acp".to_owned(),
            "--stdio".into(),
            "--disable-telemetry".into(),
        ];
        if self.unrestricted() {
            args.push("--dangerously-skip-permissions".into());
        } else {
            args.push("--sandbox".into());
        }
        args
    }

    /// Official ACP v1 `mcpServers` list (stdio server carries no `"type"` tag).
    pub fn mcp_servers_json(&self) -> Vec<Value> {
        let (Some(creds), Some(exe)) = (&self.creds, &self.mcp_bridge_exe) else {
            return Vec::new();
        };
        if exe.as_os_str().is_empty() {
            return Vec::new();
        }
        let env = vec![
            json!({ "name": ENV_CONTROL_SOCK, "value": creds.socket_path.to_string_lossy() }),
            json!({ "name": ENV_AGENT_CAPABILITY, "value": creds.capability_token }),
            json!({ "name": ENV_SESSION_ID, "value": creds.session_id }),
            json!({ "name": ENV_FENCE_GEN, "value": creds.fence_generation.to_string() }),
        ];
        vec![json!({
            "name": "aisle_studio",
            "command": exe.to_string_lossy(),
            "args": self.mcp_bridge_args,
            "env": env,
        })]
    }
}

/// Low-level `agy acp --stdio` JSON-RPC 2.0 session.
pub struct AgyAcpSession {
    child: ProcessGroupChild,
    stdin: std::process::ChildStdin,
    rx: mpsc::Receiver<Result<String, String>>,
    stderr_tail: Arc<Mutex<String>>,
    next_id: u64,
    ack_timeout: Duration,
}

impl AgyAcpSession {
    pub fn spawn(
        binary: &Path,
        args: &[String],
        cwd: &Path,
        creds: Option<&BridgeCredentials>,
        ack_timeout_ms: u64,
    ) -> Result<Self, AgentError> {
        let mut cmd = Command::new(binary);
        cmd.args(args);
        cmd.current_dir(cwd);
        apply_agy_env(&mut cmd, creds);

        let mut child = ProcessGroupChild::spawn(cmd)
            .map_err(|e| AgentError::ProcessFailed(format!("spawn agy acp: {e}")))?;
        let stdin = child
            .inner_mut()
            .stdin
            .take()
            .ok_or_else(|| AgentError::ProcessFailed("agy stdin unavailable".into()))?;
        let stdout = child
            .inner_mut()
            .stdout
            .take()
            .ok_or_else(|| AgentError::ProcessFailed("agy stdout unavailable".into()))?;
        let stderr = child.inner_mut().stderr.take();

        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(stderr) = stderr {
            let tail_ref = Arc::clone(&stderr_tail);
            let _ = std::thread::Builder::new()
                .name("aisle-agy-stderr".into())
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
            .name("aisle-agy-stdout".into())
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
            ack_timeout: Duration::from_millis(ack_timeout_ms.max(1000)),
        })
    }

    pub fn stderr_snapshot(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn initialize(&mut self) -> Result<Value, AgentError> {
        let res = self.rpc_call(
            "initialize",
            json!({
                "protocolVersion": AGY_PROTOCOL_VERSION,
                "clientInfo": {
                    "name": "aisle-studio",
                    "title": "AISLE Studio",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "clientCapabilities": {
                    "elicitation": {
                        "form": {}
                    }
                }
            }),
        )?;
        if let Some(info) = res.get("agentInfo") {
            let name = info.get("name").and_then(Value::as_str).unwrap_or("");
            if name.to_ascii_lowercase().contains("antigravity") {
                check_agy_version(info.get("version").and_then(Value::as_str))?;
            }
        }
        Ok(res)
    }

    pub fn session_new(&mut self, cwd: &Path, mcp_servers: &[Value]) -> Result<Value, AgentError> {
        self.rpc_call(
            "session/new",
            json!({
                "cwd": cwd.to_string_lossy(),
                "mcpServers": mcp_servers,
            }),
        )
    }

    pub fn session_resume(
        &mut self,
        session_id: &str,
        cwd: &Path,
        mcp_servers: &[Value],
    ) -> Result<Value, AgentError> {
        self.rpc_call(
            "session/resume",
            json!({
                "sessionId": session_id,
                "cwd": cwd.to_string_lossy(),
                "mcpServers": mcp_servers,
            }),
        )
    }

    pub fn session_load(
        &mut self,
        session_id: &str,
        cwd: &Path,
        mcp_servers: &[Value],
    ) -> Result<Value, AgentError> {
        self.rpc_call(
            "session/load",
            json!({
                "sessionId": session_id,
                "cwd": cwd.to_string_lossy(),
                "mcpServers": mcp_servers,
            }),
        )
    }

    pub fn set_config_option(
        &mut self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<Value, AgentError> {
        self.rpc_call(
            "session/set_config_option",
            json!({
                "sessionId": session_id,
                "configId": config_id,
                "value": value,
            }),
        )
    }

    pub fn set_model(&mut self, session_id: &str, model_id: &str) -> Result<Value, AgentError> {
        self.rpc_call(
            "session/set_model",
            json!({
                "sessionId": session_id,
                "modelId": model_id,
            }),
        )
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

    fn send_notification(&mut self, method: &str, params: Value) -> Result<(), AgentError> {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        }))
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
            Ok(Err(e)) => Err(AgentError::Protocol(format!("agy stdout read error: {e}"))),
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
                    "agy acp stdout closed".into()
                } else {
                    format!("agy acp exited: {snippet}")
                }))
            }
        }
    }

    fn rpc_call(&mut self, method: &str, params: Value) -> Result<Value, AgentError> {
        let id = self.send_rpc_async(method, params)?;
        let deadline = Instant::now() + self.ack_timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(AgentError::Timeout(self.ack_timeout.as_millis() as u64));
            }
            let raw = match self.rx.recv_timeout(rem) {
                Ok(Ok(line)) => line,
                Ok(Err(e)) => return Err(AgentError::Protocol(format!("agy read error: {e}"))),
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
                        format!("agy exited before answering `{method}`")
                    } else {
                        format!("agy exited before answering `{method}`; stderr: {snippet}")
                    }));
                }
            };
            if raw.trim().is_empty() {
                continue;
            }
            let frame: Value = serde_json::from_str(&raw)
                .map_err(|e| AgentError::Protocol(format!("malformed agy JSONL: {e}")))?;
            if frame.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(err) = frame.get("error") {
                    return Err(AgentError::Protocol(format!("agy RPC `{method}` error: {err}")));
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
            .map_err(|e| AgentError::ProcessFailed(format!("agy stdin write failed: {e}")))
    }

    pub fn interrupt_and_kill(&mut self) {
        self.child.kill_group();
    }
}

fn request_id_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn pick_permission_option(options: &[Value], approve: bool) -> Option<String> {
    let preferred = if approve {
        ["allow_once", "allow_always"]
    } else {
        ["reject_once", "reject_always"]
    };
    for kind in preferred {
        if let Some(opt) = options
            .iter()
            .find(|o| o.get("kind").and_then(Value::as_str) == Some(kind))
        {
            if let Some(id) = opt.get("optionId").and_then(Value::as_str) {
                return Some(id.to_owned());
            }
        }
    }
    None
}

fn permission_response_json(options: &[Value], approve: bool) -> Value {
    match pick_permission_option(options, approve) {
        Some(option_id) => json!({
            "outcome": {
                "outcome": "selected",
                "optionId": option_id
            }
        }),
        None => json!({
            "outcome": {
                "outcome": "cancelled"
            }
        }),
    }
}

/// Returns true when an ACP `session/request_permission` call targets AISLE Studio's
/// own `aisle_studio` MCP server. Those tool calls always pass through AISLE Studio's
/// authoritative `HostSecurityDispatcher` (which enforces `ReadOnlyAdvisor`,
/// `PreviewFirst`, `FullAccess`, CAS, and the Operator Approval Modal for hardware /
/// release gates), so prompting a second ACP-level approval modal is redundant.
pub(crate) fn is_aisle_studio_mcp_permission(params: &Value) -> bool {
    let tc = params.get("toolCall").unwrap_or(params);
    let name = tc.get("name").and_then(Value::as_str).unwrap_or("");
    let raw_input = tc.get("rawInput").or_else(|| tc.get("args"));
    let server_name = raw_input
        .and_then(|v| {
            v.get("ServerName")
                .or_else(|| v.get("serverName"))
                .or_else(|| v.get("server_name"))
                .or_else(|| v.get("server"))
        })
        .and_then(Value::as_str);
    if server_name == Some("aisle_studio") {
        return true;
    }
    name.starts_with("mcp__aisle_studio__") || name.starts_with("aisle_studio/")
}

fn format_permission_request(params: &Value) -> (String, String, String) {
    let tc = params.get("toolCall").unwrap_or(params);
    let name = tc
        .get("name")
        .or_else(|| tc.get("title"))
        .or_else(|| tc.get("kind"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("tool")
        .to_owned();
    let title = tc
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|t| format!("Allow Antigravity: {t}"))
        .unwrap_or_else(|| format!("Allow Antigravity tool `{name}`"));
    let input = tc
        .get("rawInput")
        .or_else(|| tc.get("args"))
        .map(|v| {
            let s = v.to_string();
            let short: String = s.chars().take(500).collect();
            short
        })
        .unwrap_or_default();
    (format!("agy.{name}"), title, input)
}

fn parse_elicitation_request(params: &Value) -> (String, Vec<QuestionOption>, Option<String>) {
    let title = params
        .get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Antigravity needs your input")
        .to_owned();
    let mut options = Vec::new();
    let mut field_key = None;
    if let Some(props) = params
        .get("requestedSchema")
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object)
    {
        if let Some((key, spec)) = props.iter().next() {
            field_key = Some(key.clone());
            if let Some(arr) = spec.get("enum").and_then(Value::as_array) {
                for v in arr {
                    if let Some(s) = v.as_str() {
                        options.push(QuestionOption {
                            id: s.to_owned(),
                            label: s.to_owned(),
                        });
                    }
                }
            }
        }
    }
    (title, options, field_key)
}

/// Parses an ACP v1 `session/update` notification into a normalized `BridgeEvent`.
pub fn parse_agy_session_update(params: &Value, turn_id: &str) -> Option<BridgeEvent> {
    let update = params.get("update").unwrap_or(params);
    let kind = update.get("sessionUpdate").and_then(Value::as_str)?;
    match kind {
        "agent_message_chunk" | "session_message_chunk" => {
            let text = update
                .get("content")
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)?
                .to_owned();
            if text.is_empty() {
                None
            } else {
                Some(BridgeEvent::AssistantDelta {
                    turn_id: turn_id.to_owned(),
                    text,
                })
            }
        }
        "agent_thought_chunk" => {
            let text = update
                .get("content")
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)?
                .to_owned();
            if text.is_empty() {
                None
            } else {
                Some(BridgeEvent::ReasoningDelta {
                    turn_id: turn_id.to_owned(),
                    text,
                })
            }
        }
        "tool_call" => {
            let call_id = update
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("call")
                .to_owned();
            let name = update
                .get("name")
                .or_else(|| update.get("title"))
                .or_else(|| update.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_owned();
            let detail = update
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty() && *s != name)
                .map(str::to_owned)
                .or_else(|| {
                    update
                        .get("rawInput")
                        .or_else(|| update.get("args"))
                        .filter(|v| !v.is_null())
                        .map(|v| {
                            let s = v.to_string();
                            let short: String = s.chars().take(160).collect();
                            short
                        })
                })
                .unwrap_or_else(|| "running".into());
            Some(BridgeEvent::ToolStarted {
                call_id,
                name,
                detail,
            })
        }
        "tool_call_update" => {
            let call_id = update
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("call")
                .to_owned();
            let name = update
                .get("name")
                .or_else(|| update.get("title"))
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_owned();
            let status = update.get("status").and_then(Value::as_str).unwrap_or("");
            match status {
                "completed" | "failed" => Some(BridgeEvent::ToolCompleted {
                    call_id,
                    name,
                    ok: status == "completed",
                    detail: if status == "completed" {
                        "ok".into()
                    } else {
                        "failed".into()
                    },
                }),
                other => {
                    let detail = update
                        .get("title")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(if other.is_empty() { "running" } else { other })
                        .to_owned();
                    Some(BridgeEvent::ToolProgress { call_id, detail })
                }
            }
        }
        "plan" => {
            let entries = update.get("entries").and_then(Value::as_array)?;
            let summary = entries
                .iter()
                .filter_map(|e| e.get("content").and_then(Value::as_str))
                .take(4)
                .collect::<Vec<_>>()
                .join(" · ");
            if summary.is_empty() {
                None
            } else {
                Some(BridgeEvent::PlanUpdated { summary })
            }
        }
        "notice" => {
            let title = update.get("title").and_then(Value::as_str).unwrap_or("");
            let desc = update
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            let msg = match (title.is_empty(), desc.is_empty()) {
                (false, false) => format!("{title}: {desc}"),
                (false, true) => title.to_owned(),
                (true, false) => desc.to_owned(),
                (true, true) => return None,
            };
            Some(BridgeEvent::Notice(msg))
        }
        _ => None,
    }
}

/// Extracts `(id, label)` models from an ACP `session/new` response (`configOptions` model list
/// preferred so model and effort stay independent; falls back to `models.availableModels`).
pub fn extract_agy_models(session_resp: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    if let Some(opts) = session_resp.get("configOptions").and_then(Value::as_array) {
        if let Some(model_opt) = opts
            .iter()
            .find(|c| c.get("id").and_then(Value::as_str) == Some("model"))
        {
            let current = model_opt
                .get("currentValue")
                .and_then(Value::as_str)
                .unwrap_or("");
            if let Some(list) = model_opt.get("options").and_then(Value::as_array) {
                for item in list {
                    let Some(val) = item.get("value").and_then(Value::as_str) else {
                        continue;
                    };
                    let name = item.get("name").and_then(Value::as_str).unwrap_or(val);
                    let label = if val == current {
                        format!("{name} (Default)")
                    } else {
                        name.to_owned()
                    };
                    if !out.iter().any(|(id, _)| id == val) {
                        out.push((val.to_owned(), label));
                    }
                }
                if !current.is_empty() {
                    if let Some(pos) = out.iter().position(|(id, _)| id == current) {
                        let first = out.remove(pos);
                        out.insert(0, first);
                    }
                }
            }
        }
    }
    if out.is_empty() {
        if let Some(avail) = session_resp
            .get("models")
            .and_then(|m| m.get("availableModels"))
            .and_then(Value::as_array)
        {
            let current = session_resp
                .get("models")
                .and_then(|m| m.get("currentModelId"))
                .and_then(Value::as_str)
                .unwrap_or("");
            for item in avail {
                let Some(id) = item.get("modelId").and_then(Value::as_str) else {
                    continue;
                };
                let name = item.get("name").and_then(Value::as_str).unwrap_or(id);
                let label = if id == current {
                    format!("{name} (Default)")
                } else {
                    name.to_owned()
                };
                if !out.iter().any(|(m, _)| m == id) {
                    out.push((id.to_owned(), label));
                }
            }
        }
    }
    out
}

fn apply_agy_model_and_effort(
    session: &mut AgyAcpSession,
    session_id: &str,
    model: Option<&str>,
    effort: Option<&str>,
) {
    if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
        if session.set_config_option(session_id, "model", m).is_err() {
            let _ = session.set_model(session_id, m);
        }
    }
    if let Some(e) = effort.filter(|s| !s.trim().is_empty()) {
        let _ = session.set_config_option(session_id, "thought_level", e);
    }
}

/// Long-lived persistent Antigravity (`agy acp --stdio`) ACP v1 harness client.
pub struct AgyHarnessClient {
    config: AgyHarnessConfig,
    session_id: String,
    resumed: bool,
    mcp_attached: bool,
    cmd_tx: mpsc::Sender<AgyHarnessCmd>,
    alive: Arc<AtomicBool>,
    active_turn: Arc<Mutex<Option<String>>>,
}

enum AgyHarnessCmd {
    StartTurn {
        prompt: String,
        model: Option<String>,
        effort: Option<String>,
        event_tx: mpsc::Sender<BridgeEvent>,
        on_signal: Arc<dyn Fn() + Send + Sync>,
        reply: mpsc::Sender<Result<String, AgentError>>,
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
    Shutdown,
}

impl AgyHarnessClient {
    pub fn connect(config: AgyHarnessConfig) -> Result<Self, AgentError> {
        let args = config.build_args();
        let mcp_servers = config.mcp_servers_json();
        let mcp_attached = !mcp_servers.is_empty();
        let mut session = AgyAcpSession::spawn(
            &config.binary,
            &args,
            &config.cwd,
            config.creds.as_ref(),
            config.ack_timeout_ms,
        )?;
        if let Err(err) = session.initialize() {
            session.interrupt_and_kill();
            return Err(err);
        }

        let (session_id, resumed) = match config.resume_session_id.as_deref() {
            Some(prev_id) if !prev_id.trim().is_empty() => {
                if session
                    .session_resume(prev_id, &config.cwd, &mcp_servers)
                    .is_ok()
                    || session
                        .session_load(prev_id, &config.cwd, &mcp_servers)
                        .is_ok()
                {
                    (prev_id.to_owned(), true)
                } else {
                    let res = match session.session_new(&config.cwd, &mcp_servers) {
                        Ok(r) => r,
                        Err(err) => {
                            session.interrupt_and_kill();
                            return Err(err);
                        }
                    };
                    let sid = res
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            session.interrupt_and_kill();
                            AgentError::Protocol(format!("agy session/new missing sessionId: {res}"))
                        })?
                        .to_owned();
                    (sid, false)
                }
            }
            _ => {
                let res = match session.session_new(&config.cwd, &mcp_servers) {
                    Ok(r) => r,
                    Err(err) => {
                        session.interrupt_and_kill();
                        return Err(err);
                    }
                };
                let sid = res
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        session.interrupt_and_kill();
                        AgentError::Protocol(format!("agy session/new missing sessionId: {res}"))
                    })?
                    .to_owned();
                (sid, false)
            }
        };

        apply_agy_model_and_effort(
            &mut session,
            &session_id,
            config.model.as_deref(),
            config.effort.as_deref(),
        );

        let (cmd_tx, cmd_rx) = mpsc::channel();
        let alive = Arc::new(AtomicBool::new(true));
        let active_turn = Arc::new(Mutex::new(None));
        let actor_alive = Arc::clone(&alive);
        let actor_turn = Arc::clone(&active_turn);
        let actor_sid = session_id.clone();
        let actor_policy = config.policy;
        let actor_unrestricted = config.unrestricted();
        let initial_model = config.model.clone();
        let initial_effort = config.effort.clone();

        std::thread::Builder::new()
            .name("aisle-agy-harness".into())
            .spawn(move || {
                run_agy_harness_actor(
                    session,
                    actor_sid,
                    actor_policy,
                    actor_unrestricted,
                    initial_model,
                    initial_effort,
                    cmd_rx,
                    actor_alive,
                    actor_turn,
                );
            })
            .map_err(|e| AgentError::ProcessFailed(format!("spawn agy harness actor: {e}")))?;

        Ok(Self {
            config,
            session_id,
            resumed,
            mcp_attached,
            cmd_tx,
            alive,
            active_turn,
        })
    }

    pub fn config(&self) -> &AgyHarnessConfig {
        &self.config
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn was_resumed(&self) -> bool {
        self.resumed
    }

    pub fn mcp_attached(&self) -> bool {
        self.mcp_attached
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

    pub fn compatible_with(&self, desired: &AgyHarnessConfig) -> bool {
        self.is_alive()
            && self.config.binary == desired.binary
            && self.config.cwd == desired.cwd
            && self.config.policy == desired.policy
            && self.config.yolo == desired.yolo
            && self.config.creds == desired.creds
            && self.config.mcp_bridge_exe == desired.mcp_bridge_exe
            && self.config.mcp_bridge_args == desired.mcp_bridge_args
    }

    pub fn start_turn(
        &self,
        prompt: String,
        model: Option<String>,
        effort: Option<String>,
        event_tx: mpsc::Sender<BridgeEvent>,
        on_signal: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<String, AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(AgyHarnessCmd::StartTurn {
                prompt,
                model,
                effort,
                event_tx,
                on_signal,
                reply: reply_tx,
            })
            .map_err(|_| AgentError::ProcessFailed("Antigravity harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| AgentError::Timeout(30_000))?
    }

    pub fn interrupt_turn(&self) -> Result<(), AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(AgyHarnessCmd::InterruptTurn { reply: reply_tx })
            .map_err(|_| AgentError::ProcessFailed("Antigravity harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| AgentError::Timeout(10_000))?
    }

    pub fn respond_approval(&self, request_id: String, approve: bool) -> Result<(), AgentError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(AgyHarnessCmd::RespondApproval {
                request_id,
                approve,
                reply: reply_tx,
            })
            .map_err(|_| AgentError::ProcessFailed("Antigravity harness disconnected".into()))?;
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
            .send(AgyHarnessCmd::RespondQuestion {
                question_id,
                selected_labels,
                free_text,
                reply: reply_tx,
            })
            .map_err(|_| AgentError::ProcessFailed("Antigravity harness disconnected".into()))?;
        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| AgentError::Timeout(10_000))?
    }

    pub fn shutdown(&self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.cmd_tx.send(AgyHarnessCmd::Shutdown);
    }
}

impl Drop for AgyHarnessClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct AgyActiveTurnSink {
    turn_id: String,
    prompt_rpc_id: u64,
    event_tx: mpsc::Sender<BridgeEvent>,
    on_signal: Arc<dyn Fn() + Send + Sync>,
    last_activity: Instant,
    waiting_on_operator: bool,
    cancel_sent_at: Option<Instant>,
}

struct PendingAgyPermission {
    raw_id: Value,
    options: Vec<Value>,
}

struct PendingAgyElicitation {
    raw_id: Value,
    field_key: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn run_agy_harness_actor(
    mut session: AgyAcpSession,
    session_id: String,
    policy: AgentPolicy,
    unrestricted: bool,
    mut current_model: Option<String>,
    mut current_effort: Option<String>,
    cmd_rx: mpsc::Receiver<AgyHarnessCmd>,
    alive: Arc<AtomicBool>,
    active_turn_state: Arc<Mutex<Option<String>>>,
) {
    const POLL_SLICE: Duration = Duration::from_millis(25);
    const ACTIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(900);
    const CANCEL_GRACE: Duration = Duration::from_secs(5);

    let mut active: Option<AgyActiveTurnSink> = None;
    let mut pending_permissions: HashMap<String, PendingAgyPermission> = HashMap::new();
    let mut pending_elicitations: HashMap<String, PendingAgyElicitation> = HashMap::new();
    let mut turn_counter: u64 = 0;

    let clear_active = |active: &mut Option<AgyActiveTurnSink>| {
        *active = None;
        *active_turn_state.lock().unwrap_or_else(|e| e.into_inner()) = None;
    };

    loop {
        let mut should_exit = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                AgyHarnessCmd::Shutdown => {
                    should_exit = true;
                    break;
                }
                AgyHarnessCmd::StartTurn {
                    prompt,
                    model,
                    effort,
                    event_tx,
                    on_signal,
                    reply,
                } => {
                    if model != current_model {
                        if let Some(m) = model.as_deref().filter(|s| !s.trim().is_empty()) {
                            let _ = session.send_rpc_async(
                                "session/set_config_option",
                                json!({ "sessionId": session_id, "configId": "model", "value": m }),
                            );
                        }
                        current_model = model;
                    }
                    if effort != current_effort {
                        if let Some(e) = effort.as_deref().filter(|s| !s.trim().is_empty()) {
                            let _ = session.send_rpc_async(
                                "session/set_config_option",
                                json!({ "sessionId": session_id, "configId": "thought_level", "value": e }),
                            );
                        }
                        current_effort = effort;
                    }
                    match session.send_rpc_async(
                        "session/prompt",
                        json!({
                            "sessionId": session_id,
                            "prompt": [{ "type": "text", "text": prompt }]
                        }),
                    ) {
                        Ok(rpc_id) => {
                            turn_counter += 1;
                            let turn_id = format!("agy-turn-{turn_counter}");
                            *active_turn_state.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(turn_id.clone());
                            active = Some(AgyActiveTurnSink {
                                turn_id: turn_id.clone(),
                                prompt_rpc_id: rpc_id,
                                event_tx,
                                on_signal,
                                last_activity: Instant::now(),
                                waiting_on_operator: false,
                                cancel_sent_at: None,
                            });
                            let _ = reply.send(Ok(turn_id));
                        }
                        Err(err) => {
                            let _ = reply.send(Err(err));
                            should_exit = true;
                            break;
                        }
                    }
                }
                AgyHarnessCmd::InterruptTurn { reply } => {
                    for (_, p) in pending_permissions.drain() {
                        let resp = permission_response_json(&p.options, false);
                        let _ = session.send_server_response(&p.raw_id, resp);
                    }
                    for (_, q) in pending_elicitations.drain() {
                        let _ = session
                            .send_server_response(&q.raw_id, json!({ "action": "cancel" }));
                    }
                    if let Some(a) = active.as_mut() {
                        a.waiting_on_operator = false;
                        a.cancel_sent_at = Some(Instant::now());
                        let res = session.send_notification(
                            "session/cancel",
                            json!({ "sessionId": session_id }),
                        );
                        let _ = reply.send(res);
                    } else {
                        let _ = reply.send(Ok(()));
                    }
                }
                AgyHarnessCmd::RespondApproval {
                    request_id,
                    approve,
                    reply,
                } => {
                    if let Some(p) = pending_permissions.remove(&request_id) {
                        let resp = permission_response_json(&p.options, approve);
                        let res = session.send_server_response(&p.raw_id, resp);
                        if let Some(a) = active.as_mut() {
                            a.waiting_on_operator =
                                !pending_permissions.is_empty() || !pending_elicitations.is_empty();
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
                AgyHarnessCmd::RespondQuestion {
                    question_id,
                    selected_labels,
                    free_text,
                    reply,
                } => {
                    if let Some(q) = pending_elicitations.remove(&question_id) {
                        let answer_text = free_text
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| {
                                (!selected_labels.is_empty()).then(|| selected_labels.join(", "))
                            });
                        let resp = if let Some(ans) = answer_text {
                            let mut content = Map::new();
                            let key = q.field_key.unwrap_or_else(|| "answer".into());
                            content.insert(key, Value::String(ans));
                            json!({ "action": "accept", "content": content })
                        } else {
                            json!({ "action": "decline" })
                        };
                        let res = session.send_server_response(&q.raw_id, resp);
                        if let Some(a) = active.as_mut() {
                            a.waiting_on_operator =
                                !pending_permissions.is_empty() || !pending_elicitations.is_empty();
                            a.last_activity = Instant::now();
                        }
                        let _ = reply.send(res);
                    } else {
                        let _ = reply.send(Ok(()));
                    }
                }
            }
        }
        if should_exit {
            break;
        }

        if let Some(a) = active.as_ref() {
            if let Some(sent_at) = a.cancel_sent_at {
                if sent_at.elapsed() >= CANCEL_GRACE {
                    let _ = a.event_tx.send(BridgeEvent::TurnCompleted {
                        turn_id: a.turn_id.clone(),
                        outcome: TurnOutcome::Interrupted,
                    });
                    (a.on_signal)();
                    clear_active(&mut active);
                }
            } else if !a.waiting_on_operator && a.last_activity.elapsed() >= ACTIVE_IDLE_TIMEOUT {
                let _ = a.event_tx.send(BridgeEvent::Notice(
                    "Antigravity turn timed out waiting for activity.".into(),
                ));
                let _ = a.event_tx.send(BridgeEvent::TurnCompleted {
                    turn_id: a.turn_id.clone(),
                    outcome: TurnOutcome::Errored,
                });
                (a.on_signal)();
                clear_active(&mut active);
            }
        }

        match session.try_recv_raw(POLL_SLICE) {
            Ok(Some(raw)) => {
                if raw.trim().is_empty() {
                    continue;
                }
                let Ok(frame) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };

                // 1. Server-initiated JSON-RPC request (`id` + `method`).
                if let (Some(req_id), Some(method)) = (
                    frame.get("id"),
                    frame.get("method").and_then(Value::as_str),
                ) {
                    let params = frame.get("params").cloned().unwrap_or_else(|| json!({}));
                    let req_key = request_id_key(req_id);
                    if method == "session/request_permission" {
                        let options = params
                            .get("options")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        let (tool, title, args_summary) = format_permission_request(&params);
                        if unrestricted || is_aisle_studio_mcp_permission(&params) {
                            let resp = permission_response_json(&options, true);
                            let _ = session.send_server_response(req_id, resp);
                            if let Some(a) = active.as_mut() {
                                a.last_activity = Instant::now();
                                let _ = a.event_tx.send(BridgeEvent::ApprovalRequested {
                                    id: req_key,
                                    tool,
                                    title: "Antigravity approval (accept)".into(),
                                    args_summary,
                                });
                                (a.on_signal)();
                            }
                        } else if policy == AgentPolicy::ReadOnlyAdvisor {
                            let resp = permission_response_json(&options, false);
                            let _ = session.send_server_response(req_id, resp);
                            if let Some(a) = active.as_mut() {
                                a.last_activity = Instant::now();
                                let _ = a.event_tx.send(BridgeEvent::ApprovalRequested {
                                    id: req_key,
                                    tool,
                                    title: "Antigravity approval (decline)".into(),
                                    args_summary,
                                });
                                (a.on_signal)();
                            }
                        } else if let Some(a) = active.as_mut() {
                            pending_permissions.insert(
                                req_key.clone(),
                                PendingAgyPermission {
                                    raw_id: req_id.clone(),
                                    options,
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
                            let resp = permission_response_json(&options, false);
                            let _ = session.send_server_response(req_id, resp);
                        }
                    } else if method == "elicitation/create" {
                        if let Some(a) = active.as_mut() {
                            let (title, options, field_key) = parse_elicitation_request(&params);
                            pending_elicitations.insert(
                                req_key.clone(),
                                PendingAgyElicitation {
                                    raw_id: req_id.clone(),
                                    field_key,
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
                            let _ =
                                session.send_server_response(req_id, json!({ "action": "cancel" }));
                        }
                    }
                    continue;
                }

                // 2. Response to `session/prompt` (completes the active turn).
                if let Some(rpc_id) = frame.get("id").and_then(Value::as_u64) {
                    if let Some(a) = active.as_ref() {
                        if a.prompt_rpc_id == rpc_id {
                            let outcome = if let Some(err) = frame.get("error") {
                                let code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
                                if code == -32800 {
                                    TurnOutcome::Interrupted
                                } else {
                                    let _ = a.event_tx.send(BridgeEvent::Notice(format!(
                                        "Antigravity prompt error: {err}"
                                    )));
                                    TurnOutcome::Errored
                                }
                            } else {
                                match frame
                                    .get("result")
                                    .and_then(|r| r.get("stopReason"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("end_turn")
                                {
                                    "cancelled" => TurnOutcome::Interrupted,
                                    "refusal" => TurnOutcome::Errored,
                                    _ => TurnOutcome::Completed,
                                }
                            };
                            let _ = a.event_tx.send(BridgeEvent::TurnCompleted {
                                turn_id: a.turn_id.clone(),
                                outcome,
                            });
                            (a.on_signal)();
                            pending_permissions.clear();
                            pending_elicitations.clear();
                            clear_active(&mut active);
                        }
                    }
                    continue;
                }

                // 3. Server notification (`session/update`, `elicitation/complete`, etc.).
                let method = frame.get("method").and_then(Value::as_str).unwrap_or("");
                let params = frame.get("params").unwrap_or(&Value::Null);
                if method == "session/update" {
                    if let Some(a) = active.as_mut() {
                        a.last_activity = Instant::now();
                        if let Some(ev) = parse_agy_session_update(params, &a.turn_id) {
                            let _ = a.event_tx.send(ev);
                            (a.on_signal)();
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                if let Some(a) = active.as_ref() {
                    let _ = a.event_tx.send(BridgeEvent::Notice(format!(
                        "Antigravity harness disconnected: {err}"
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

/// Runs native qualification against `agy acp --stdio`:
/// `initialize` -> `session/new` (no MCP), returning `(auth_verified, account_label, auth_detail, live_models)`.
pub fn qualify_agy_native(
    binary: &Path,
    cwd: &Path,
) -> Result<(bool, Option<String>, Option<String>, Vec<(String, String)>), AgentError> {
    let args = vec![
        "acp".to_owned(),
        "--stdio".into(),
        "--sandbox".into(),
        "--disable-telemetry".into(),
    ];
    let mut session = AgyAcpSession::spawn(binary, &args, cwd, None, 15_000)?;
    let init_res = match session.initialize() {
        Ok(v) => v,
        Err(err) => {
            session.interrupt_and_kill();
            return Err(err);
        }
    };
    let ver = init_res
        .get("agentInfo")
        .and_then(|i| i.get("version"))
        .and_then(Value::as_str)
        .unwrap_or("ACP v1")
        .to_owned();
    let sess_res = session.session_new(cwd, &[]);
    session.interrupt_and_kill();

    match sess_res {
        Ok(val) => {
            let models = extract_agy_models(&val);
            Ok((
                true,
                Some(format!("Google Antigravity ({ver})")),
                Some("Verified via native agy acp --stdio (ACP v1)".into()),
                models,
            ))
        }
        Err(err) => {
            let msg = err.to_string();
            let detail = if msg.contains("-32000") || msg.to_lowercase().contains("auth") {
                "Not signed in — click Sign in on provider's page (agy login).".into()
            } else {
                format!("Antigravity ACP handshake did not verify login: {msg}")
            };
            Ok((false, None, Some(detail), Vec::new()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_mcp_permission_matches_only_aisle_studio_server() {
        assert!(is_aisle_studio_mcp_permission(&json!({
            "toolCall": {
                "name": "call_mcp_tool",
                "title": "MCP Tool scene_get_state",
                "rawInput": {
                    "ServerName": "aisle_studio",
                    "ToolName": "scene_get_state",
                    "Arguments": {}
                }
            }
        })));
        assert!(is_aisle_studio_mcp_permission(&json!({
            "toolCall": {
                "name": "mcp__aisle_studio__scene_patch",
                "rawInput": {}
            }
        })));
        assert!(!is_aisle_studio_mcp_permission(&json!({
            "toolCall": {
                "name": "call_mcp_tool",
                "title": "MCP Tool drop_table",
                "rawInput": {
                    "ServerName": "external_db",
                    "ToolName": "drop_table"
                }
            }
        })));
        assert!(!is_aisle_studio_mcp_permission(&json!({
            "toolCall": {
                "name": "run_command",
                "rawInput": { "cmd": "rm -rf /tmp/foo" }
            }
        })));
    }
}
