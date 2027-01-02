//! System-2 Embodied Vision-Language Brain (`PAT-orchestrator` 27B / `DeepSeek-V4.1-Flash` / `Qwen4-35B`).
//!
//! Supports two wire transports transparently:
//! 1. **OASP/1.0-draft WebSocket Streaming API (`ws://.../v1/oasp/ws`)** — persistent multiplexed
//!    RFC 6455 WebSocket speaking `oasp/hello` -> `task.submit` (with `oasp.sched.v1` `control`
//!    priority scheduling) -> streaming `task/event` (`task.delta`, `task.completed`, `task.failed`,
//!    `task.cancelled`, `task.deadline_missed`) + best-effort `task.cancel` on timeout.
//!    Activated automatically whenever the endpoint uses `ws://`, `oasp://`, or `/v1/oasp/ws`.
//! 2. **OpenAI-compatible REST HTTP (`/v1/chat/completions`)** — fallback for local `llama-server`
//!    endpoints (e.g. M3 Max `PAT-orchestrator` on `:8028`).
//!
//! Uses ONLY real onboard camera PNGs (`/camera/head.png`, `/camera/left_wrist.png`,
//! `/camera/right_wrist.png`) — ZERO `/debug/*` access — and speaks the native
//! `VoLoAgent` / `PAT-orchestrator` prompt contract (`DECOMPOSE_SHARED_PROMPT_VLABENCH` and
//! `CHECK_DONE_SHARED_PROMPT_VLABENCH`, BEFORE vs NOW image comparison with JSON-only output).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::http::{http_request, parse_host_port};
use crate::imagewam_client::base64_encode;

static OASP_NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Native PAT-orchestrator task decomposition prompt (from `LukeLIN-web/VoLoAgent`).
pub const PAT_DECOMPOSE_SYSTEM_PROMPT: &str = "\
You are a vision-language assistant helping a robot arm plan tabletop \
manipulation tasks. You will see the robot's camera view and a task \
instruction. Produce an ordered list of subgoals the robot should \
execute one at a time.

Planning principles:
- **Atomic actions.** Each subgoal is one pick-and-place / push / \
  reorient / open / close action.
- **Implicit prerequisites.** Add steps the instruction omits when \
  physics requires them (clear an obstacle, open a drawer before placing inside, etc.).
- **Avoid unnecessary re-handling.** Where physics permit, place each \
  object directly in its final pose on the first lift.
- **Naming.** Use the original instruction's object names by default.
- **Ordering.** Mark `ordered: true` when a later step depends on an \
  earlier one; mark `false` when steps are independent.

Output ONLY valid JSON (no markdown, no explanation):
{\"subgoals\": [\"first subgoal\", \"second subgoal\", ...], \"ordered\": true}";

/// Native PAT-orchestrator BEFORE-vs-NOW completion verifier prompt (from `LukeLIN-web/VoLoAgent`).
pub const PAT_CHECK_DONE_SYSTEM_PROMPT: &str = "\
Robot progress checker. Decide if the current step is done by comparing \
BEFORE and NOW images.

Rules:
- \"Object in container\" = the object's region overlaps with or is inside \
  the container's region. Overlap is enough.
- \"Object moved\" = the object is in a clearly different position than in \
  BEFORE.
- If the object is no longer visible at its BEFORE position and the \
  target area looks different, the object likely moved there.

Answer {\"done\": true} if the step's goal has been reached.
Answer {\"done\": false} if the step is still in progress (object still at \
original location, in the gripper, or target state not yet achieved).

Do NOT explain. Output ONLY the JSON.";

/// PAT-orchestrator wrist/head grasp verification prompt (same JSON schema `{"done": true|false}`).
pub const PAT_CHECK_HELD_SYSTEM_PROMPT: &str = "\
Robot grasp checker. You see the robot's wrist camera (close-up of the \
parallel gripper jaws) and head camera.

Decide if the target object is currently securely grasped between the \
gripper jaws (NOT fallen on the floor and NOT empty jaws).

Answer {\"done\": true} if the target object is visibly held in the gripper jaws.
Answer {\"done\": false} if the gripper is empty or the object slipped away.

Do NOT explain. Output ONLY the JSON.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatTransport {
    OaspWs,
    OpenAiHttp,
}

impl PatTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OaspWs => "oasp_ws",
            Self::OpenAiHttp => "openai_http",
        }
    }
}

/// Returns true if an endpoint string should use the OASP/1.0-draft WebSocket streaming API.
pub fn is_oasp_ws_endpoint(endpoint: &str) -> bool {
    let low = endpoint.trim().to_ascii_lowercase();
    low.starts_with("ws://")
        || low.starts_with("oasp://")
        || low.contains("/v1/oasp/ws")
        || low.contains("/oasp/ws")
}

/// Normalize an OASP endpoint into `(host_port, ws_path)` (defaulting path to `/v1/oasp/ws`).
pub fn parse_oasp_ws_target(endpoint: &str) -> (String, String) {
    let trimmed = endpoint.trim().trim_end_matches('/');
    let rest = trimmed
        .strip_prefix("ws://")
        .or_else(|| trimmed.strip_prefix("oasp://"))
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let (host_port, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let host_port = if host_port.contains(':') {
        host_port.to_owned()
    } else {
        format!("{host_port}:8000")
    };
    let ws_path = if raw_path.is_empty() || raw_path == "/v1" {
        "/v1/oasp/ws".to_owned()
    } else {
        raw_path.to_owned()
    };
    (host_port, ws_path)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PatBrainCallLog {
    pub stage: String,
    pub query_kind: String,
    pub goal: String,
    pub model: String,
    pub transport: String,
    pub latency_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_deltas: Option<usize>,
    pub raw_reply: String,
    pub parsed_done: Option<bool>,
    pub parsed_subgoals: Option<Vec<String>>,
    pub error: Option<String>,
}

struct CompletionMetrics {
    text: String,
    latency_ms: f64,
    ttft_ms: Option<f64>,
    stream_deltas: Option<usize>,
}

struct OaspWsConn {
    reader: BufReader<TcpStream>,
    next_id: u64,
    engine_epoch_id: Option<String>,
    accepted_profiles: Vec<String>,
}

impl OaspWsConn {
    fn connect(
        host_port: &str,
        ws_path: &str,
        bearer_token: Option<&str>,
        timeout_s: u64,
    ) -> Result<Self, String> {
        let addr = host_port
            .to_socket_addrs()
            .map_err(|e| format!("OASP WS resolve {host_port}: {e}"))?
            .next()
            .ok_or_else(|| format!("OASP WS resolve {host_port}: no addresses"))?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(timeout_s.clamp(1, 15)))
            .map_err(|e| format!("OASP WS connect {host_port}: {e}"))?;
        let _ = stream.set_nodelay(true);
        let dur = Some(Duration::from_secs(timeout_s.max(5)));
        let _ = stream.set_read_timeout(dur);
        let _ = stream.set_write_timeout(dur);

        let ws_key = base64_encode(&pseudo_random_bytes::<16>());
        let mut req = format!(
            "GET {ws_path} HTTP/1.1\r\n\
             Host: {host_port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {ws_key}\r\n\
             Sec-WebSocket-Version: 13\r\n"
        );
        if let Some(tok) = bearer_token {
            if !tok.trim().is_empty() {
                req.push_str(&format!("Authorization: Bearer {}\r\n", tok.trim()));
            }
        }
        req.push_str("\r\n");

        let mut reader = BufReader::new(stream);
        reader
            .get_mut()
            .write_all(req.as_bytes())
            .map_err(|e| format!("OASP WS upgrade write: {e}"))?;
        reader
            .get_mut()
            .flush()
            .map_err(|e| format!("OASP WS upgrade flush: {e}"))?;

        let mut status_line = String::new();
        reader
            .read_line(&mut status_line)
            .map_err(|e| format!("OASP WS upgrade status: {e}"))?;
        if !status_line.contains(" 101 ") {
            return Err(format!(
                "OASP WS upgrade rejected: {}",
                status_line.trim()
            ));
        }
        loop {
            let mut line = String::new();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| format!("OASP WS upgrade header: {e}"))?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
        }

        let mut conn = Self {
            reader,
            next_id: 1,
            engine_epoch_id: None,
            accepted_profiles: Vec::new(),
        };
        conn.hello()?;
        Ok(conn)
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn hello(&mut self) -> Result<(), String> {
        let id = self.alloc_id();
        let hello_req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "oasp/hello",
            "params": {
                "protocol_version": "oasp/1.0-draft",
                "client": {
                    "name": "dorobot-sys2",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "profiles": ["oasp.core.v1", "oasp.sched.v1"]
            }
        });
        self.send_json(&hello_req)?;
        for _ in 0..32 {
            let msg = self.recv_json()?;
            if msg.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(err) = msg.get("error") {
                    return Err(format!("OASP oasp/hello error: {err}"));
                }
                let res = &msg["result"];
                self.engine_epoch_id = res["engine_epoch_id"].as_str().map(str::to_owned);
                if let Some(arr) = res["accepted_profiles"].as_array() {
                    self.accepted_profiles = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                }
                return Ok(());
            }
        }
        Err("OASP oasp/hello: no matching response".to_owned())
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        let mask = pseudo_random_bytes::<4>();
        let mut header = Vec::with_capacity(14);
        header.push(0x80 | (opcode & 0x0f));
        let len = payload.len();
        if len < 126 {
            header.push(0x80 | (len as u8));
        } else if len <= u16::MAX as usize {
            header.push(0x80 | 126);
            header.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            header.push(0x80 | 127);
            header.extend_from_slice(&(len as u64).to_be_bytes());
        }
        header.extend_from_slice(&mask);

        let mut masked = Vec::with_capacity(len);
        for (i, &b) in payload.iter().enumerate() {
            masked.push(b ^ mask[i & 3]);
        }
        let s = self.reader.get_mut();
        s.write_all(&header)
            .map_err(|e| format!("OASP WS write header: {e}"))?;
        s.write_all(&masked)
            .map_err(|e| format!("OASP WS write payload: {e}"))?;
        s.flush().map_err(|e| format!("OASP WS flush: {e}"))?;
        Ok(())
    }

    fn send_json(&mut self, value: &Value) -> Result<(), String> {
        let bytes = serde_json::to_vec(value).map_err(|e| format!("OASP WS encode: {e}"))?;
        self.send_frame(0x1, &bytes)
    }

    fn recv_text(&mut self) -> Result<String, String> {
        let mut message = Vec::new();
        loop {
            let mut h = [0u8; 2];
            self.reader
                .read_exact(&mut h)
                .map_err(|e| format!("OASP WS read header: {e}"))?;
            let fin = (h[0] & 0x80) != 0;
            let opcode = h[0] & 0x0f;
            let masked = (h[1] & 0x80) != 0;
            let mut len = (h[1] & 0x7f) as u64;
            if len == 126 {
                let mut ext = [0u8; 2];
                self.reader
                    .read_exact(&mut ext)
                    .map_err(|e| format!("OASP WS read len16: {e}"))?;
                len = u16::from_be_bytes(ext) as u64;
            } else if len == 127 {
                let mut ext = [0u8; 8];
                self.reader
                    .read_exact(&mut ext)
                    .map_err(|e| format!("OASP WS read len64: {e}"))?;
                len = u64::from_be_bytes(ext);
            }
            if len > 32 * 1024 * 1024 {
                return Err(format!("OASP WS frame too large: {len} bytes"));
            }
            let mask_key = if masked {
                let mut mk = [0u8; 4];
                self.reader
                    .read_exact(&mut mk)
                    .map_err(|e| format!("OASP WS read mask: {e}"))?;
                Some(mk)
            } else {
                None
            };
            let mut payload = vec![0u8; len as usize];
            if len > 0 {
                self.reader
                    .read_exact(&mut payload)
                    .map_err(|e| format!("OASP WS read payload: {e}"))?;
            }
            if let Some(mk) = mask_key {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mk[i & 3];
                }
            }
            match opcode {
                0x9 => {
                    // Ping -> Pong immediately.
                    let _ = self.send_frame(0xA, &payload);
                    continue;
                }
                0xA => continue, // Pong
                0x8 => return Err("OASP WS closed by server".to_owned()),
                0x0 | 0x1 | 0x2 => {
                    message.extend_from_slice(&payload);
                    if fin {
                        return String::from_utf8(message)
                            .map_err(|e| format!("OASP WS invalid UTF-8: {e}"));
                    }
                }
                other => return Err(format!("OASP WS unexpected opcode 0x{other:x}")),
            }
        }
    }

    fn recv_json(&mut self) -> Result<Value, String> {
        let text = self.recv_text()?;
        serde_json::from_str(&text)
            .map_err(|e| format!("OASP WS JSON parse: {e} (raw={})", &text[..text.len().min(200)]))
    }

    fn cancel_best_effort(&mut self, task_id: &str) {
        let id = self.alloc_id();
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "task.cancel",
            "params": {
                "task_id": task_id,
                "reason": "client_timeout"
            }
        });
        let _ = self.send_json(&req);
    }

    fn submit_streaming(
        &mut self,
        model: &str,
        system_prompt: &str,
        oasp_content: Value,
        max_tokens: u32,
        timeout_s: u64,
    ) -> Result<CompletionMetrics, String> {
        let dur = Some(Duration::from_secs(timeout_s.max(5)));
        let _ = self.reader.get_ref().set_read_timeout(dur);
        let _ = self.reader.get_ref().set_write_timeout(dur);

        let id = self.alloc_id();
        let idem = format!(
            "dorobot-{}-{}",
            std::process::id(),
            OASP_NONCE_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "task.submit",
            "params": {
                "idempotency_key": idem,
                "modality": "llm",
                "model": model,
                "instructions": system_prompt,
                "delta": [
                    {
                        "role": "user",
                        "content": oasp_content
                    }
                ],
                "schedule": {
                    "class": "control",
                    "preemptible": false
                },
                "cache": {
                    "read": true,
                    "write": false
                },
                "generation": {
                    "max_output_tokens": max_tokens,
                    "temperature": 0.0,
                    "reasoning_effort": "none"
                }
            }
        });

        let t0 = Instant::now();
        self.send_json(&req)?;

        let mut task_id: Option<String> = None;
        let mut streamed_text = String::new();
        let mut ttft_ms: Option<f64> = None;
        let mut stream_deltas: usize = 0;

        loop {
            if t0.elapsed() > Duration::from_secs(timeout_s.max(5)) {
                if let Some(tid) = task_id.as_deref() {
                    self.cancel_best_effort(tid);
                }
                return Err(format!("OASP WS task timed out after {timeout_s}s"));
            }
            let msg = match self.recv_json() {
                Ok(v) => v,
                Err(e) => {
                    if let Some(tid) = task_id.as_deref() {
                        self.cancel_best_effort(tid);
                    }
                    return Err(e);
                }
            };

            if msg.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(err) = msg.get("error") {
                    return Err(format!("OASP task.submit error: {err}"));
                }
                if let Some(tid) = msg["result"]["task_id"].as_str() {
                    task_id = Some(tid.to_owned());
                }
                continue;
            }

            if msg.get("method").and_then(Value::as_str) != Some("task/event") {
                continue;
            }
            let p = &msg["params"];
            if let (Some(expected), Some(got)) = (task_id.as_deref(), p["task_id"].as_str()) {
                if expected != got {
                    continue;
                }
            } else if task_id.is_none() {
                if let Some(got) = p["task_id"].as_str() {
                    task_id = Some(got.to_owned());
                }
            }

            let ev_type = p["type"]
                .as_str()
                .or_else(|| p["event"].as_str())
                .unwrap_or("");
            match ev_type {
                "task.delta" => {
                    let kind = p["kind"].as_str().unwrap_or("text");
                    if kind == "text" {
                        if let Some(piece) = p["delta"].as_str() {
                            if !piece.is_empty() {
                                if ttft_ms.is_none() {
                                    ttft_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                                }
                                streamed_text.push_str(piece);
                                stream_deltas += 1;
                            }
                        }
                    }
                }
                "task.completed" => {
                    let latency_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    let completed_text = extract_oasp_output_text(p);
                    let final_text = if !completed_text.trim().is_empty() {
                        completed_text.trim().to_owned()
                    } else {
                        streamed_text.trim().to_owned()
                    };
                    if final_text.is_empty() {
                        return Err(format!("OASP task.completed returned empty text: {p}"));
                    }
                    return Ok(CompletionMetrics {
                        text: final_text,
                        latency_ms,
                        ttft_ms,
                        stream_deltas: Some(stream_deltas),
                    });
                }
                "task.failed" | "task.cancelled" | "task.deadline_missed" => {
                    return Err(format!("OASP {ev_type}: {p}"));
                }
                _ => {}
            }
        }
    }
}

fn extract_oasp_output_text(params: &Value) -> String {
    let mut out = String::new();
    if let Some(items) = params["output"].as_array() {
        for item in items {
            if let Some(parts) = item["content"].as_array() {
                for part in parts {
                    let ptype = part["type"].as_str().unwrap_or("");
                    if matches!(ptype, "output_text" | "text" | "") {
                        if let Some(t) = part["text"].as_str() {
                            out.push_str(t);
                        }
                    }
                }
            } else if let Some(t) = item["text"].as_str() {
                out.push_str(t);
            }
        }
    }
    out
}

/// Convert OpenAI chat content array (`image_url` / `text`) into OASP `delta` content parts
/// (`input_image` / `input_text`).
fn openai_content_to_oasp(content: &Value) -> Value {
    let Some(arr) = content.as_array() else {
        return content.clone();
    };
    let mut out = Vec::with_capacity(arr.len());
    for part in arr {
        match part["type"].as_str() {
            Some("image_url") => {
                if let Some(url) = part["image_url"]["url"].as_str() {
                    out.push(json!({
                        "type": "input_image",
                        "image_url": url
                    }));
                }
            }
            Some("text") => {
                if let Some(text) = part["text"].as_str() {
                    out.push(json!({
                        "type": "input_text",
                        "text": text
                    }));
                }
            }
            _ => out.push(part.clone()),
        }
    }
    Value::Array(out)
}

fn pseudo_random_bytes<const N: usize>() -> [u8; N] {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15);
    let seq = OASP_NONCE_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut state = nanos
        ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ ((std::process::id() as u64) << 32);
    let mut out = [0u8; N];
    for b in &mut out {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *b = (state & 0xff) as u8;
    }
    out
}

pub struct PatBrainClient {
    transport: PatTransport,
    base_url: String,
    path: String,
    model: String,
    bearer_token: Option<String>,
    oasp_ws: Option<OaspWsConn>,
    pub calls: Vec<PatBrainCallLog>,
}

impl PatBrainClient {
    pub fn new(endpoint: &str, model: &str, bearer_token: Option<String>) -> Self {
        let resolved_token = bearer_token.or_else(|| {
            std::env::var("OMINIX_API_KEY")
                .ok()
                .or_else(|| std::env::var("OASP_API_KEY").ok())
                .filter(|s| !s.trim().is_empty())
        });
        if is_oasp_ws_endpoint(endpoint) {
            let (host_port, ws_path) = parse_oasp_ws_target(endpoint);
            return Self {
                transport: PatTransport::OaspWs,
                base_url: format!("ws://{host_port}"),
                path: ws_path,
                model: model.trim().to_owned(),
                bearer_token: resolved_token,
                oasp_ws: None,
                calls: Vec::new(),
            };
        }

        let trimmed = endpoint.trim().trim_end_matches('/');
        let (base_url, chat_path) = if let Some(idx) = trimmed.find("/v1/") {
            let base = trimmed[..idx].to_owned();
            let path = trimmed[idx..].to_owned();
            let path = if path == "/v1" {
                "/v1/chat/completions".to_owned()
            } else {
                path
            };
            (base, path)
        } else {
            (trimmed.to_owned(), "/v1/chat/completions".to_owned())
        };
        Self {
            transport: PatTransport::OpenAiHttp,
            base_url,
            path: chat_path,
            model: model.trim().to_owned(),
            bearer_token: resolved_token,
            oasp_ws: None,
            calls: Vec::new(),
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn transport(&self) -> PatTransport {
        self.transport
    }

    pub fn transport_name(&self) -> &'static str {
        self.transport.as_str()
    }

    pub fn endpoint_summary(&self) -> String {
        format!("{}{}", self.base_url, self.path)
    }

    pub fn oasp_engine_epoch(&self) -> Option<&str> {
        self.oasp_ws
            .as_ref()
            .and_then(|c| c.engine_epoch_id.as_deref())
    }

    fn post_chat_json(&self, body: &Value, timeout_s: u64) -> Result<Value, String> {
        let payload = serde_json::to_vec(body).map_err(|e| format!("encode PAT req: {e}"))?;
        let mut last_err = String::new();
        for attempt in 0..2 {
            let res = if let Some(tok) = &self.bearer_token {
                post_json_with_bearer(&self.base_url, &self.path, &payload, tok, timeout_s)
            } else {
                http_request(&self.base_url, "POST", &self.path, Some(&payload), timeout_s)
                    .map_err(|e| e.to_string())
            };
            match res {
                Ok((status, bytes)) if (200..300).contains(&status) => {
                    return serde_json::from_slice(&bytes).map_err(|e| {
                        format!(
                            "parse PAT JSON: {e} (body={})",
                            String::from_utf8_lossy(&bytes[..bytes.len().min(300)])
                        )
                    });
                }
                Ok((status, bytes)) => {
                    last_err = format!(
                        "PAT HTTP {status}: {}",
                        String::from_utf8_lossy(&bytes[..bytes.len().min(300)])
                    );
                }
                Err(e) => {
                    last_err = format!("PAT request failed (attempt {}): {e}", attempt + 1);
                }
            }
            if attempt == 0 {
                std::thread::sleep(Duration::from_millis(400));
            }
        }
        Err(last_err)
    }

    fn complete_oasp_ws(
        &mut self,
        system_prompt: &str,
        user_content: &Value,
        max_tokens: u32,
    ) -> Result<CompletionMetrics, String> {
        let oasp_content = openai_content_to_oasp(user_content);
        let host_port = self
            .base_url
            .strip_prefix("ws://")
            .unwrap_or(&self.base_url)
            .to_owned();
        let mut last_err = String::new();

        for attempt in 0..2 {
            if self.oasp_ws.is_none() {
                match OaspWsConn::connect(
                    &host_port,
                    &self.path,
                    self.bearer_token.as_deref(),
                    90,
                ) {
                    Ok(conn) => self.oasp_ws = Some(conn),
                    Err(e) => {
                        last_err = format!("OASP WS connect (attempt {}): {e}", attempt + 1);
                        if attempt == 0 {
                            std::thread::sleep(Duration::from_millis(300));
                        }
                        continue;
                    }
                }
            }
            if let Some(conn) = self.oasp_ws.as_mut() {
                match conn.submit_streaming(
                    &self.model,
                    system_prompt,
                    oasp_content.clone(),
                    max_tokens,
                    90,
                ) {
                    Ok(metrics) => return Ok(metrics),
                    Err(e) => {
                        last_err = format!("OASP WS submit (attempt {}): {e}", attempt + 1);
                        // Drop broken connection so next attempt reconnects cleanly.
                        self.oasp_ws = None;
                        if attempt == 0 {
                            std::thread::sleep(Duration::from_millis(300));
                        }
                    }
                }
            }
        }
        Err(last_err)
    }

    fn chat_completion(
        &mut self,
        system_prompt: &str,
        user_content: Value,
        max_tokens: u32,
    ) -> Result<CompletionMetrics, String> {
        if self.transport == PatTransport::OaspWs {
            return self.complete_oasp_ws(system_prompt, &user_content, max_tokens);
        }

        let t0 = Instant::now();
        let req = json!({
            "model": self.model,
            "temperature": 0.0,
            "max_tokens": max_tokens,
            "chat_template_kwargs": { "enable_thinking": false },
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_content }
            ]
        });
        let resp = self.post_chat_json(&req, 90)?;
        let latency_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let text = resp["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_owned();
        if text.is_empty() {
            return Err(format!("PAT returned empty content: {}", resp));
        }
        Ok(CompletionMetrics {
            text,
            latency_ms,
            ttft_ms: None,
            stream_deltas: None,
        })
    }

    /// Initial visual task decomposition on the starting head-camera frame.
    pub fn decompose_task(&mut self, head_png: &[u8], instruction: &str) -> Result<Vec<String>, String> {
        let img_url = format!("data:image/png;base64,{}", base64_encode(head_png));
        let content = json!([
            { "type": "image_url", "image_url": { "url": img_url } },
            { "type": "text", "text": format!("Task instruction: {instruction}") }
        ]);
        match self.chat_completion(PAT_DECOMPOSE_SYSTEM_PROMPT, content, 320) {
            Ok(m) => {
                let parsed = parse_pat_subgoals(&m.text);
                self.calls.push(PatBrainCallLog {
                    stage: "episode_init".to_owned(),
                    query_kind: "decompose".to_owned(),
                    goal: instruction.chars().take(180).collect(),
                    model: self.model.clone(),
                    transport: self.transport.as_str().to_owned(),
                    latency_ms: m.latency_ms,
                    ttft_ms: m.ttft_ms,
                    stream_deltas: m.stream_deltas,
                    raw_reply: m.text.clone(),
                    parsed_done: None,
                    parsed_subgoals: parsed.clone(),
                    error: if parsed.is_none() {
                        Some("Could not parse subgoals JSON".to_owned())
                    } else {
                        None
                    },
                });
                parsed.ok_or_else(|| format!("PAT decompose JSON parse failed: {}", m.text))
            }
            Err(e) => {
                self.calls.push(PatBrainCallLog {
                    stage: "episode_init".to_owned(),
                    query_kind: "decompose".to_owned(),
                    goal: instruction.chars().take(180).collect(),
                    model: self.model.clone(),
                    transport: self.transport.as_str().to_owned(),
                    latency_ms: 0.0,
                    ttft_ms: None,
                    stream_deltas: None,
                    raw_reply: String::new(),
                    parsed_done: None,
                    parsed_subgoals: None,
                    error: Some(e.clone()),
                });
                Err(e)
            }
        }
    }

    /// PAT-orchestrator native BEFORE-vs-NOW visual completion check (`{"done": true|false}`).
    pub fn verify_step_done_before_now(
        &mut self,
        stage: &str,
        before_png: &[u8],
        now_png: &[u8],
        step_goal: &str,
    ) -> Result<bool, String> {
        let before_url = format!("data:image/png;base64,{}", base64_encode(before_png));
        let now_url = format!("data:image/png;base64,{}", base64_encode(now_png));
        let content = json!([
            { "type": "text", "text": "BEFORE image (before executing this step):" },
            { "type": "image_url", "image_url": { "url": before_url } },
            { "type": "text", "text": "NOW image (after executing this step):" },
            { "type": "image_url", "image_url": { "url": now_url } },
            { "type": "text", "text": format!("Current step goal: {step_goal}\nIs this step done?") }
        ]);
        match self.chat_completion(PAT_CHECK_DONE_SYSTEM_PROMPT, content, 64) {
            Ok(m) => {
                let parsed = parse_pat_done(&m.text);
                self.calls.push(PatBrainCallLog {
                    stage: stage.to_owned(),
                    query_kind: "verify_before_now".to_owned(),
                    goal: step_goal.to_owned(),
                    model: self.model.clone(),
                    transport: self.transport.as_str().to_owned(),
                    latency_ms: m.latency_ms,
                    ttft_ms: m.ttft_ms,
                    stream_deltas: m.stream_deltas,
                    raw_reply: m.text.clone(),
                    parsed_done: parsed,
                    parsed_subgoals: None,
                    error: if parsed.is_none() {
                        Some("Could not parse done JSON".to_owned())
                    } else {
                        None
                    },
                });
                parsed.ok_or_else(|| format!("PAT verify JSON parse failed: {}", m.text))
            }
            Err(e) => {
                self.calls.push(PatBrainCallLog {
                    stage: stage.to_owned(),
                    query_kind: "verify_before_now".to_owned(),
                    goal: step_goal.to_owned(),
                    model: self.model.clone(),
                    transport: self.transport.as_str().to_owned(),
                    latency_ms: 0.0,
                    ttft_ms: None,
                    stream_deltas: None,
                    raw_reply: String::new(),
                    parsed_done: None,
                    parsed_subgoals: None,
                    error: Some(e.clone()),
                });
                Err(e)
            }
        }
    }

    /// PAT-orchestrator visual grasp check using active wrist camera + head camera.
    pub fn verify_object_held(
        &mut self,
        stage: &str,
        wrist_png: &[u8],
        head_png: &[u8],
        obj_label: &str,
        color: &str,
    ) -> Result<bool, String> {
        let wrist_url = format!("data:image/png;base64,{}", base64_encode(wrist_png));
        let head_url = format!("data:image/png;base64,{}", base64_encode(head_png));
        let goal = format!("Confirm '{obj_label}' (color: {color}) is held in the gripper.");
        let content = json!([
            { "type": "text", "text": "Active wrist camera (gripper view):" },
            { "type": "image_url", "image_url": { "url": wrist_url } },
            { "type": "text", "text": "Head camera:" },
            { "type": "image_url", "image_url": { "url": head_url } },
            { "type": "text", "text": format!("Is the {color} {obj_label} securely held between the gripper jaws right now?") }
        ]);
        match self.chat_completion(PAT_CHECK_HELD_SYSTEM_PROMPT, content, 64) {
            Ok(m) => {
                let parsed = parse_pat_done(&m.text);
                self.calls.push(PatBrainCallLog {
                    stage: stage.to_owned(),
                    query_kind: "verify_held".to_owned(),
                    goal,
                    model: self.model.clone(),
                    transport: self.transport.as_str().to_owned(),
                    latency_ms: m.latency_ms,
                    ttft_ms: m.ttft_ms,
                    stream_deltas: m.stream_deltas,
                    raw_reply: m.text.clone(),
                    parsed_done: parsed,
                    parsed_subgoals: None,
                    error: if parsed.is_none() {
                        Some("Could not parse done JSON".to_owned())
                    } else {
                        None
                    },
                });
                parsed.ok_or_else(|| format!("PAT verify_held JSON parse failed: {}", m.text))
            }
            Err(e) => {
                self.calls.push(PatBrainCallLog {
                    stage: stage.to_owned(),
                    query_kind: "verify_held".to_owned(),
                    goal,
                    model: self.model.clone(),
                    transport: self.transport.as_str().to_owned(),
                    latency_ms: 0.0,
                    ttft_ms: None,
                    stream_deltas: None,
                    raw_reply: String::new(),
                    parsed_done: None,
                    parsed_subgoals: None,
                    error: Some(e.clone()),
                });
                Err(e)
            }
        }
    }
}

fn post_json_with_bearer(
    base_url: &str,
    path: &str,
    body: &[u8],
    token: &str,
    timeout_s: u64,
) -> Result<(u16, Vec<u8>), String> {
    let host_port = parse_host_port(base_url);
    let addr = host_port
        .to_socket_addrs()
        .map_err(|e| format!("resolve {host_port}: {e}"))?
        .next()
        .ok_or_else(|| format!("resolve {host_port}: no addresses"))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(timeout_s.clamp(1, 10)))
        .map_err(|e| format!("connect {host_port}: {e}"))?;
    let dur = Some(Duration::from_secs(timeout_s.max(1)));
    let _ = stream.set_read_timeout(dur);
    let _ = stream.set_write_timeout(dur);

    let header = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).map_err(|e| e.to_string())?;
    stream.write_all(body).map_err(|e| e.to_string())?;
    let resp = crate::http::read_http_response(stream).map_err(|e| e.to_string())?;
    Ok((resp.status, resp.body))
}

fn extract_json_object(raw: &str) -> Option<Value> {
    let cleaned = if let Some(end) = raw.rfind("</think>") {
        &raw[end + "</think>".len()..]
    } else {
        raw
    };
    let s = cleaned.trim();
    if let Ok(v) = serde_json::from_str::<Value>(s) {
        if v.is_object() {
            return Some(v);
        }
    }
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    if end > start {
        if let Ok(v) = serde_json::from_str::<Value>(&s[start..=end]) {
            if v.is_object() {
                return Some(v);
            }
        }
    }
    None
}

pub fn parse_pat_done(raw: &str) -> Option<bool> {
    if let Some(v) = extract_json_object(raw) {
        if let Some(b) = v["done"].as_bool() {
            return Some(b);
        }
        if let Some(act) = v["action"].as_str() {
            return Some(act.eq_ignore_ascii_case("next") || act.eq_ignore_ascii_case("done"));
        }
    }
    let low = raw.to_ascii_lowercase();
    if low.contains("\"done\": true") || low.contains("\"done\":true") {
        return Some(true);
    }
    if low.contains("\"done\": false") || low.contains("\"done\":false") {
        return Some(false);
    }
    None
}

pub fn parse_pat_subgoals(raw: &str) -> Option<Vec<String>> {
    let v = extract_json_object(raw)?;
    let arr = v["subgoals"].as_array()?;
    let mut out = Vec::new();
    for item in arr {
        if let Some(s) = item.as_str() {
            let t = s.trim();
            if !t.is_empty() {
                out.push(t.to_owned());
            }
        } else if let Some(s) = item["instruction"].as_str() {
            let t = s.trim();
            if !t.is_empty() {
                out.push(t.to_owned());
            }
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn server_read_client_frame(reader: &mut BufReader<TcpStream>) -> String {
        let mut h = [0u8; 2];
        reader.read_exact(&mut h).unwrap();
        let masked = (h[1] & 0x80) != 0;
        let mut len = (h[1] & 0x7f) as u64;
        if len == 126 {
            let mut ext = [0u8; 2];
            reader.read_exact(&mut ext).unwrap();
            len = u16::from_be_bytes(ext) as u64;
        } else if len == 127 {
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext).unwrap();
            len = u64::from_be_bytes(ext);
        }
        let mut mask = [0u8; 4];
        if masked {
            reader.read_exact(&mut mask).unwrap();
        }
        let mut data = vec![0u8; len as usize];
        reader.read_exact(&mut data).unwrap();
        if masked {
            for (i, b) in data.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }
        }
        String::from_utf8(data).unwrap()
    }

    fn server_send_text(stream: &mut TcpStream, text: &str) {
        let payload = text.as_bytes();
        let mut frame = Vec::with_capacity(payload.len() + 10);
        frame.push(0x81);
        if payload.len() < 126 {
            frame.push(payload.len() as u8);
        } else if payload.len() <= u16::MAX as usize {
            frame.push(126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(payload);
        stream.write_all(&frame).unwrap();
        stream.flush().unwrap();
    }

    #[test]
    fn parses_pat_done_json_and_think_wrapped_replies() {
        assert_eq!(parse_pat_done(r#"{"done": true}"#), Some(true));
        assert_eq!(parse_pat_done(r#"{"done": false}"#), Some(false));
        assert_eq!(
            parse_pat_done("<think>checking</think>\n```json\n{\"done\": true}\n```"),
            Some(true)
        );
        assert_eq!(parse_pat_done(r#"{"action": "next"}"#), Some(true));
        assert_eq!(parse_pat_done(r#"{"action": "continue"}"#), Some(false));
    }

    #[test]
    fn parses_pat_subgoals_strings_and_dicts() {
        let s = r#"{"subgoals": ["Open drawer", {"instruction": "Place red cube"}], "ordered": true}"#;
        assert_eq!(
            parse_pat_subgoals(s),
            Some(vec!["Open drawer".to_owned(), "Place red cube".to_owned()])
        );
    }

    #[test]
    fn detects_and_normalizes_oasp_ws_endpoints() {
        assert!(is_oasp_ws_endpoint("ws://10.145.202.18:8000/v1/oasp/ws"));
        assert!(is_oasp_ws_endpoint("http://127.0.0.1:8001/v1/oasp/ws"));
        assert!(is_oasp_ws_endpoint("oasp://127.0.0.1:8001"));
        assert!(!is_oasp_ws_endpoint("http://10.145.202.56:8028"));

        assert_eq!(
            parse_oasp_ws_target("ws://127.0.0.1:8001"),
            ("127.0.0.1:8001".to_owned(), "/v1/oasp/ws".to_owned())
        );
        assert_eq!(
            parse_oasp_ws_target("http://10.145.202.18:8000/v1/oasp/ws"),
            ("10.145.202.18:8000".to_owned(), "/v1/oasp/ws".to_owned())
        );
    }

    #[test]
    fn oasp_ws_streaming_handshake_multimodal_deltas_and_reuse() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut req_line = String::new();
            reader.read_line(&mut req_line).unwrap();
            assert!(req_line.starts_with("GET /v1/oasp/ws HTTP/1.1"));
            let mut saw_auth = false;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.to_ascii_lowercase().starts_with("authorization: bearer test-tok") {
                    saw_auth = true;
                }
                if line == "\r\n" || line == "\n" {
                    break;
                }
            }
            assert!(saw_auth, "expected Bearer auth header on WS upgrade");
            reader
                .get_mut()
                .write_all(
                    b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: dummy\r\n\r\n",
                )
                .unwrap();
            reader.get_mut().flush().unwrap();

            // 1. oasp/hello
            let hello: Value = serde_json::from_str(&server_read_client_frame(&mut reader)).unwrap();
            assert_eq!(hello["method"], "oasp/hello");
            server_send_text(
                reader.get_mut(),
                &json!({
                    "jsonrpc": "2.0",
                    "id": hello["id"],
                    "result": {
                        "engine_epoch_id": "ep_mock_1",
                        "accepted_profiles": ["oasp.core.v1", "oasp.sched.v1"]
                    }
                })
                .to_string(),
            );

            // 2. First streaming task.submit (verify_before_now)
            let sub1: Value = serde_json::from_str(&server_read_client_frame(&mut reader)).unwrap();
            assert_eq!(sub1["method"], "task.submit");
            assert_eq!(sub1["params"]["schedule"]["class"], "control");
            let content = sub1["params"]["delta"][0]["content"].as_array().unwrap();
            assert!(content.iter().any(|p| p["type"] == "input_image"));
            server_send_text(
                reader.get_mut(),
                &json!({"jsonrpc": "2.0", "id": sub1["id"], "result": {"task_id": "tsk_1", "state": "queued"}}).to_string(),
            );
            for (seq, tok) in ["{\"done\":", " true}"].iter().enumerate() {
                server_send_text(
                    reader.get_mut(),
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "task/event",
                        "params": {"type": "task.delta", "kind": "text", "task_id": "tsk_1", "seq": seq + 1, "delta": tok}
                    })
                    .to_string(),
                );
            }
            server_send_text(
                reader.get_mut(),
                &json!({
                    "jsonrpc": "2.0",
                    "method": "task/event",
                    "params": {
                        "type": "task.completed",
                        "task_id": "tsk_1",
                        "seq": 3,
                        "output": [{"role": "assistant", "content": [{"type": "output_text", "text": "{\"done\": true}"}]}]
                    }
                })
                .to_string(),
            );

            // 3. Second call reuses the SAME persistent WebSocket connection (no second handshake!)
            let sub2: Value = serde_json::from_str(&server_read_client_frame(&mut reader)).unwrap();
            assert_eq!(sub2["method"], "task.submit");
            server_send_text(
                reader.get_mut(),
                &json!({"jsonrpc": "2.0", "id": sub2["id"], "result": {"task_id": "tsk_2", "state": "queued"}}).to_string(),
            );
            server_send_text(
                reader.get_mut(),
                &json!({
                    "jsonrpc": "2.0",
                    "method": "task/event",
                    "params": {"type": "task.delta", "kind": "text", "task_id": "tsk_2", "seq": 1, "delta": "{\"done\": false}"}
                })
                .to_string(),
            );
            server_send_text(
                reader.get_mut(),
                &json!({
                    "jsonrpc": "2.0",
                    "method": "task/event",
                    "params": {"type": "task.completed", "task_id": "tsk_2", "seq": 2}
                })
                .to_string(),
            );
        });

        let mut client = PatBrainClient::new(
            &format!("ws://{addr}/v1/oasp/ws"),
            "DeepSeek-V4.1-Flash-1214-oQ4e-ngram-mtp",
            Some("test-tok".to_owned()),
        );
        assert_eq!(client.transport(), PatTransport::OaspWs);
        assert_eq!(
            client
                .verify_step_done_before_now("place_red_r1", b"pngA", b"pngB", "Place red cube")
                .unwrap(),
            true
        );
        assert_eq!(client.oasp_engine_epoch(), Some("ep_mock_1"));
        assert_eq!(client.calls[0].transport, "oasp_ws");
        assert!(client.calls[0].ttft_ms.is_some());
        assert_eq!(client.calls[0].stream_deltas, Some(2));

        // Second call reuses the exact same WS connection and falls back to concatenated deltas.
        assert_eq!(
            client
                .verify_object_held("pick_red", b"wpng", b"hpng", "Red Cube", "red")
                .unwrap(),
            false
        );
        assert_eq!(client.calls[1].stream_deltas, Some(1));
        server.join().unwrap();
    }
}
