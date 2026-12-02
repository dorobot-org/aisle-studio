//! Host-owned MCP stdio bridge (`aisle-mcp-bridge`) and authenticated owner-only (`0600`)
//! local Unix control socket server (ADR 0003 D3.2, D4.2, D5).

use crate::security::{
    constant_time_eq, set_owner_only_dir, set_owner_only_file, ApprovalGate, BridgeCredentials,
    ComputeGuard, ToolRegistry, APPROVAL_DEFAULT_DENY_SECS,
};
use crate::types::{AgentError, AgentPolicy, SafetyTier, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Envelope sent from `aisle-mcp-bridge` to the running Studio host over the local socket.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SocketRequest {
    pub capability_token: String,
    pub session_id: String,
    pub fence_generation: u64,
    pub kind: SocketRequestKind,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SocketRequestKind {
    ListTools,
    CallTool {
        tool: String,
        arguments: Value,
        expected_state_rev: Option<u64>,
        approval_id: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SocketResponse {
    pub ok: bool,
    pub result: Option<Value>,
    pub error: Option<AgentError>,
    pub state_rev: Option<u64>,
}

/// Callback implemented by Studio's `StudioControlBus` (or a Phase 0 test harness).
pub trait ToolHandler: Send + Sync {
    fn execute(
        &self,
        spec: &ToolSpec,
        arguments: &Value,
        expected_state_rev: Option<u64>,
    ) -> Result<(Value, u64), AgentError>;
    fn current_state_rev(&self, target_page: &str) -> u64;
}

/// Single enforcement point for all Studio MCP tool calls (ADR 0003 D3.2 & D5).
pub struct HostSecurityDispatcher {
    pub registry: ToolRegistry,
    pub policy: Mutex<AgentPolicy>,
    pub compute_guard: Mutex<ComputeGuard>,
    pub approval_gate: Mutex<ApprovalGate>,
    pub handler: Arc<dyn ToolHandler>,
}

impl HostSecurityDispatcher {
    pub fn new(registry: ToolRegistry, policy: AgentPolicy, handler: Arc<dyn ToolHandler>) -> Self {
        Self {
            registry,
            policy: Mutex::new(policy),
            compute_guard: Mutex::new(ComputeGuard::default()),
            approval_gate: Mutex::new(ApprovalGate::default()),
            handler,
        }
    }

    pub fn list_tools_json(&self) -> Value {
        let tools: Vec<Value> = self
            .registry
            .list()
            .into_iter()
            .map(|spec| {
                json!({
                    "name": spec.name,
                    "description": spec.description,
                    "inputSchema": spec.input_schema,
                })
            })
            .collect();
        json!({ "tools": tools })
    }

    /// Authoritative single-enforcement-point call path:
    /// 1. Host-side `ToolRegistry::authorize_call` (strictly rejects `safety_tier` in arguments).
    /// 2. Mandatory `expected_state_rev` CAS check on all mutating (`DraftMutation`) calls.
    /// 3. `ComputeGuard` per-call & per-turn cumulative trial cap on `ComputeJob` calls.
    /// 4. `ApprovalGate` default-deny block on `RequiresHumanApproval` (or escalated compute).
    pub fn dispatch_tool(
        &self,
        tool: &str,
        arguments: &Value,
        expected_state_rev: Option<u64>,
        approval_id: Option<&str>,
    ) -> Result<(Value, u64), AgentError> {
        let policy = *self.policy.lock().unwrap_or_else(|e| e.into_inner());
        let spec = self.registry.authorize_call(tool, arguments, policy)?;
        let current_rev = self.handler.current_state_rev(&spec.target_page);

        // Enforce mandatory CAS expected_state_rev for all mutating commands (ADR 0003 Rev 4).
        if spec.safety_tier == SafetyTier::DraftMutation {
            let supplied = expected_state_rev.or_else(|| {
                arguments
                    .get("expected_state_rev")
                    .and_then(Value::as_u64)
            });
            if supplied != Some(current_rev) {
                return Err(AgentError::ConflictStaleRevision {
                    expected: supplied,
                    current: current_rev,
                });
            }
        }

        // Enforce ComputeJob blast-radius limits (per-call <= 8, per-turn <= 16, remote fleet escalation).
        if spec.safety_tier == SafetyTier::ComputeJob {
            let trials = arguments
                .get("trial_count")
                .or_else(|| arguments.get("repeats"))
                .and_then(Value::as_u64)
                .unwrap_or(1) as usize;
            let remote_fleet = arguments
                .get("remote_fleet")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Err(err) = self
                .compute_guard
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .try_consume(trials, remote_fleet)
            {
                // Escalate over-budget compute calls to human approval if not already approved.
                if !self.is_approved(approval_id) {
                    return Err(err);
                }
            }
        }

        // Hard safety boundary: `RequiresHumanApproval` ALWAYS blocks until explicitly approved.
        if spec.safety_tier == SafetyTier::RequiresHumanApproval && !self.is_approved(approval_id) {
            let mut gate = self.approval_gate.lock().unwrap_or_else(|e| e.into_inner());
            let id = gate.request(
                spec.name.clone(),
                arguments.clone(),
                Duration::from_secs(APPROVAL_DEFAULT_DENY_SECS),
            );
            return Err(AgentError::ApprovalRequired {
                tool: spec.name.clone(),
                approval_id: id,
            });
        }

        self.handler.execute(spec, arguments, expected_state_rev)
    }

    fn is_approved(&self, approval_id: Option<&str>) -> bool {
        let Some(id) = approval_id else {
            return false;
        };
        let mut gate = self.approval_gate.lock().unwrap_or_else(|e| e.into_inner());
        matches!(gate.check(id, Instant::now()), Some(true))
    }

    pub fn stop_all(&self) {
        self.approval_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .withdraw_all();
        self.compute_guard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset_turn();
    }
}

/// Phase 0 minimal echo + workflow-state store for standalone spike & automated integration tests.
pub struct EchoTestHandler {
    revs: Mutex<HashMap<String, u64>>,
    notes: Mutex<Vec<String>>,
}

impl Default for EchoTestHandler {
    fn default() -> Self {
        let mut revs = HashMap::new();
        revs.insert("shell".into(), 1);
        revs.insert("scene".into(), 1);
        revs.insert("run".into(), 1);
        revs.insert("robot".into(), 1);
        Self {
            revs: Mutex::new(revs),
            notes: Mutex::new(Vec::new()),
        }
    }
}

impl EchoTestHandler {
    pub fn default_registry() -> ToolRegistry {
        let mut reg = ToolRegistry::default();
        reg.register(ToolSpec {
            name: "studio.echo".into(),
            target_page: "shell".into(),
            description: "Echo structured payload to verify AISLE Studio MCP bridge round-trip.".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "message": { "type": "string" } },
                "required": ["message"]
            }),
            safety_tier: SafetyTier::ReadOnly,
            impact_summary: None,
        });
        reg.register(ToolSpec {
            name: "scene.append_note".into(),
            target_page: "scene".into(),
            description: "Reversible draft mutation guarded by expected_state_rev CAS.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note": { "type": "string" },
                    "expected_state_rev": { "type": "integer" }
                },
                "required": ["note", "expected_state_rev"]
            }),
            safety_tier: SafetyTier::DraftMutation,
            impact_summary: None,
        });
        reg.register(ToolSpec {
            name: "run.start_batch".into(),
            target_page: "run".into(),
            description: "Launch a seeded Nexus batch sweep (subject to ComputeJob limits).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "trial_count": { "type": "integer" },
                    "remote_fleet": { "type": "boolean" }
                }
            }),
            safety_tier: SafetyTier::ComputeJob,
            impact_summary: Some("Launches simulation trials".into()),
        });
        reg.register(ToolSpec {
            name: "robot.run_hardware_preflight".into(),
            target_page: "robot".into(),
            description: "Read-only DDS preflight against physical robot network (human approval required).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "endpoint": { "type": "string" },
                    "robot": { "type": "string" }
                },
                "required": ["endpoint", "robot"]
            }),
            safety_tier: SafetyTier::RequiresHumanApproval,
            impact_summary: Some("Connects read-only DDS observer to physical robot network".into()),
        });
        reg
    }

    pub fn bump_manual_edit(&self, page: &str) -> u64 {
        let mut revs = self.revs.lock().unwrap_or_else(|e| e.into_inner());
        let e = revs.entry(page.to_owned()).or_insert(1);
        *e += 1;
        *e
    }
}

impl ToolHandler for EchoTestHandler {
    fn execute(
        &self,
        spec: &ToolSpec,
        arguments: &Value,
        _expected_state_rev: Option<u64>,
    ) -> Result<(Value, u64), AgentError> {
        let mut revs = self.revs.lock().unwrap_or_else(|e| e.into_inner());
        let rev = revs.entry(spec.target_page.clone()).or_insert(1);
        match spec.name.as_str() {
            "studio.echo" => {
                let msg = arguments
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                Ok((json!({ "echo": msg, "bridge": "aisle_studio" }), *rev))
            }
            "scene.append_note" => {
                let note = arguments
                    .get("note")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AgentError::InvalidArgs("missing `note`".into()))?;
                self.notes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(note.to_owned());
                *rev += 1;
                Ok((json!({ "stored": note, "state_rev": *rev }), *rev))
            }
            "run.start_batch" => {
                let n = arguments
                    .get("trial_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(1);
                *rev += 1;
                Ok((json!({ "launched_trials": n, "state_rev": *rev }), *rev))
            }
            "robot.run_hardware_preflight" => {
                let ep = arguments
                    .get("endpoint")
                    .and_then(Value::as_str)
                    .unwrap_or("en0@0");
                Ok((json!({ "dds_preflight": "ok", "endpoint": ep }), *rev))
            }
            other => Err(AgentError::UnknownTool(other.to_owned())),
        }
    }

    fn current_state_rev(&self, target_page: &str) -> u64 {
        *self
            .revs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(target_page)
            .unwrap_or(&1)
    }
}

/// Owner-only (`0600`) local Unix domain socket server running inside the AISLE Studio host.
#[cfg(unix)]
pub struct ControlSocketServer {
    socket_path: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl ControlSocketServer {
    pub fn start(
        creds: BridgeCredentials,
        dispatcher: Arc<HostSecurityDispatcher>,
    ) -> std::io::Result<Self> {
        if let Some(parent) = creds.socket_path.parent() {
            std::fs::create_dir_all(parent)?;
            set_owner_only_dir(parent)?;
        }
        let _ = std::fs::remove_file(&creds.socket_path);
        let listener = UnixListener::bind(&creds.socket_path)?;
        set_owner_only_file(&creds.socket_path)?;
        listener.set_nonblocking(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let socket_path = creds.socket_path.clone();

        let handle = std::thread::Builder::new()
            .name("aisle-control-sock".into())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = handle_socket_client(stream, &creds, &dispatcher);
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self {
            socket_path,
            stop,
            handle: Some(handle),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

#[cfg(unix)]
impl Drop for ControlSocketServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

#[cfg(unix)]
fn handle_socket_client(
    stream: UnixStream,
    expected: &BridgeCredentials,
    dispatcher: &HostSecurityDispatcher,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        let resp = match serde_json::from_str::<SocketRequest>(&line) {
            Err(err) => SocketResponse {
                ok: false,
                result: None,
                error: Some(AgentError::Protocol(format!("invalid socket frame: {err}"))),
                state_rev: None,
            },
            Ok(req) => {
                if !constant_time_eq(&req.capability_token, &expected.capability_token)
                    || req.session_id != expected.session_id
                {
                    SocketResponse {
                        ok: false,
                        result: None,
                        error: Some(AgentError::Unauthorized),
                        state_rev: None,
                    }
                } else if req.fence_generation != expected.fence_generation {
                    SocketResponse {
                        ok: false,
                        result: None,
                        error: Some(AgentError::StaleFenceGeneration {
                            received: req.fence_generation,
                            current: expected.fence_generation,
                        }),
                        state_rev: None,
                    }
                } else {
                    match req.kind {
                        SocketRequestKind::ListTools => SocketResponse {
                            ok: true,
                            result: Some(dispatcher.list_tools_json()),
                            error: None,
                            state_rev: None,
                        },
                        SocketRequestKind::CallTool {
                            tool,
                            arguments,
                            expected_state_rev,
                            approval_id,
                        } => match dispatcher.dispatch_tool(
                            &tool,
                            &arguments,
                            expected_state_rev,
                            approval_id.as_deref(),
                        ) {
                            Ok((val, rev)) => SocketResponse {
                                ok: true,
                                result: Some(val),
                                error: None,
                                state_rev: Some(rev),
                            },
                            Err(err) => SocketResponse {
                                ok: false,
                                result: None,
                                error: Some(err),
                                state_rev: None,
                            },
                        },
                    }
                }
            }
        };
        let encoded = serde_json::to_string(&resp).map_err(std::io::Error::other)?;
        writeln!(writer, "{encoded}")?;
        writer.flush()?;
        line.clear();
    }
    Ok(())
}

/// Client helper used by `aisle-mcp-bridge` to forward an MCP call to the Studio host socket.
#[cfg(unix)]
pub fn call_host_socket(
    creds: &BridgeCredentials,
    kind: SocketRequestKind,
) -> Result<SocketResponse, AgentError> {
    let mut stream = UnixStream::connect(&creds.socket_path)
        .map_err(|e| AgentError::Protocol(format!("connect control socket failed: {e}")))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|e| AgentError::Protocol(e.to_string()))?;
    let req = SocketRequest {
        capability_token: creds.capability_token.clone(),
        session_id: creds.session_id.clone(),
        fence_generation: creds.fence_generation,
        kind,
    };
    let line = serde_json::to_string(&req).map_err(|e| AgentError::Protocol(e.to_string()))?;
    writeln!(stream, "{line}").map_err(|e| AgentError::Protocol(e.to_string()))?;
    stream
        .flush()
        .map_err(|e| AgentError::Protocol(e.to_string()))?;
    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    reader
        .read_line(&mut reply)
        .map_err(|e| AgentError::Protocol(format!("read socket reply failed: {e}")))?;
    serde_json::from_str(&reply)
        .map_err(|e| AgentError::Protocol(format!("malformed socket reply: {e}")))
}

/// Runs the newline-delimited MCP JSON-RPC 2.0 server over arbitrary `BufRead` / `Write` streams.
/// Used directly by `aisle-mcp-bridge` (stdin/stdout) and by in-process tests.
pub fn serve_mcp_stdio<R: BufRead, W: Write, F>(
    reader: R,
    mut writer: W,
    mut dispatch: F,
) -> std::io::Result<()>
where
    F: FnMut(SocketRequestKind) -> SocketResponse,
{
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {err}") }
                });
                writeln!(writer, "{err_resp}")?;
                writer.flush()?;
                continue;
            }
        };
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        // Notifications (no `id`) receive no response per JSON-RPC 2.0.
        let Some(req_id) = id else {
            continue;
        };

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": {
                        "name": "aisle_studio",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": req_id, "result": {} }),
            "tools/list" => {
                let res = dispatch(SocketRequestKind::ListTools);
                if res.ok {
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": res.result.unwrap_or_else(|| json!({"tools": []}))
                    })
                } else {
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {
                            "code": -32001,
                            "message": res.error.map_or_else(|| "list_tools failed".into(), |e| e.to_string())
                        }
                    })
                }
            }
            "tools/call" => {
                let tool = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let expected_state_rev = arguments
                    .get("expected_state_rev")
                    .and_then(Value::as_u64);
                let approval_id = params
                    .get("_meta")
                    .and_then(|m| m.get("approval_id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let res = dispatch(SocketRequestKind::CallTool {
                    tool,
                    arguments,
                    expected_state_rev,
                    approval_id,
                });
                if res.ok {
                    let text = serde_json::to_string(&res.result.unwrap_or_else(|| json!({})))
                        .unwrap_or_else(|_| "{}".into());
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }
                    })
                } else {
                    let msg_text = res
                        .error
                        .map_or_else(|| "tool execution rejected".into(), |e| e.to_string());
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": msg_text }],
                            "isError": true
                        }
                    })
                }
            }
            other => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("method not found: {other}") }
            }),
        };
        writeln!(writer, "{response}")?;
        writer.flush()?;
    }
    Ok(())
}
