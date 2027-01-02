//! Native pure-Rust `OASP/1.0-draft` WebSocket & HTTP client for `ImageWAM` World Action Models
//! (`ImageWAM-Qwen-Image-2.1-RoboTwin` and `ImageWAM-FLUX.2-9B-RoboTwin` served on `ms001` via
//! `OminiX-MLX` + `OminiX-API`), plus calibrated Aloha-AgileX 14-DoF <-> Adora Nano 5-DoF
//! kinematic retargeting and closed-loop inner-loop episode execution.

mod navigation;

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::eval_panel::{extract_subgoal_metrics, SubgoalMetrics};
use crate::fastwam_dataset::CANONICAL_BIMANUAL_JOINTS;
use crate::http::{http_bytes, http_json_timeout, parse_host_port};

/// Action-space contract for ImageWAM closed-loop rollouts (ADR 0004 §1.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageWamActionSpace {
    /// Legacy upstream RoboTwin Aloha-AgileX 14-DoF retargeted through FK + Nano IK.
    AlohaRetarget,
    /// Native Adora Nano 14-DoF (`left_j1..6`, `right_j1..6`, `head_pan`, `head_tilt`) passthrough.
    Native14,
    /// Native Adora Nano 17-DoF whole-body (`14 joints + 3 base velocities`, 17-DoF proprio).
    Native17,
    /// Native Adora Nano 17-DoF whole-body actions with 14-DoF joint proprio (`W-17v2`).
    Native17P14,
}

impl Default for ImageWamActionSpace {
    fn default() -> Self {
        Self::AlohaRetarget
    }
}

impl ImageWamActionSpace {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "aloha" | "aloha_retarget" | "retarget" => Ok(Self::AlohaRetarget),
            "native14" | "native_14" | "nano14" | "direct" => Ok(Self::Native14),
            "native17" | "native_17" | "nano17" | "wb17" | "whole_body" => Ok(Self::Native17),
            "native17_p14" | "wb17_p14" | "nano17_p14" => Ok(Self::Native17P14),
            other => Err(format!(
                "Invalid --action-space '{other}' (expected 'native17_p14', 'native17', 'native14', or 'aloha')"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AlohaRetarget => "aloha_retarget",
            Self::Native14 => "native14",
            Self::Native17 => "native17",
            Self::Native17P14 => "native17_p14",
        }
    }

    pub fn expected_dim(self) -> usize {
        match self {
            Self::AlohaRetarget | Self::Native14 => 14,
            Self::Native17 | Self::Native17P14 => 17,
        }
    }

    pub fn expected_proprio_dim(self) -> usize {
        match self {
            Self::AlohaRetarget | Self::Native14 | Self::Native17P14 => 14,
            Self::Native17 => 17,
        }
    }

    pub fn is_whole_body(self) -> bool {
        matches!(self, Self::Native17 | Self::Native17P14)
    }
}

/// URDF joint limits in radians with an inward margin for boundary noise.
pub const NATIVE14_JOINT_LIMITS: [(f64, f64); 14] = [
    (-2.61, 2.61),  // left_j1_yaw
    (-2.61, 2.61),  // left_j2_pitch
    (-2.61, 2.61),  // left_j3_pitch
    (-2.61, 2.61),  // left_j4_pitch
    (-2.61, 2.61),  // left_j5_roll
    (-0.299, 0.87), // left_j6_gripper
    (-2.61, 2.61),  // right_j1_yaw
    (-2.61, 2.61),  // right_j2_pitch
    (-2.61, 2.61),  // right_j3_pitch
    (-2.61, 2.61),  // right_j4_pitch
    (-2.61, 2.61),  // right_j5_roll
    (-0.299, 0.87), // right_j6_gripper
    (-2.61, 2.61),  // head_pan_joint
    (-0.69, 2.09),  // head_tilt_joint
];

/// Safe base-velocity limits for whole-body 17-DoF execution `[vx, vy, omega]`.
pub const NATIVE17_BASE_VEL_LIMITS: [(f64, f64); 3] = [
    (-0.28, 0.28), // speed_m_s
    (-0.22, 0.22), // strafe_m_s
    (-0.85, 0.85), // turn_rad_s
];

pub fn clamp_native14_action(raw: &[f64]) -> [f64; 14] {
    let mut out = [0.0; 14];
    for i in 0..14 {
        let (lo, hi) = NATIVE14_JOINT_LIMITS[i];
        let v = raw.get(i).copied().unwrap_or(0.0);
        let v = if v.is_finite() { v } else { 0.0 };
        out[i] = v.clamp(lo, hi);
    }
    out
}

pub fn clamp_native17_action(raw: &[f64]) -> [f64; 17] {
    let mut out = [0.0; 17];
    let j14 = clamp_native14_action(raw);
    out[..14].copy_from_slice(&j14);
    for k in 0..3 {
        let (lo, hi) = NATIVE17_BASE_VEL_LIMITS[k];
        let v = raw.get(14 + k).copied().unwrap_or(0.0);
        let v = if v.is_finite() { v } else { 0.0 };
        out[14 + k] = v.clamp(lo, hi);
    }
    out
}

pub fn read_native14_proprio_from_sense(sense: &Value, fallback: &[f64]) -> [f64; 14] {
    let mut out = [0.0; 14];
    for i in 0..14 {
        out[i] = fallback.get(i).copied().unwrap_or(0.0);
    }
    let enc = &sense["encoders_by_name"];
    for (i, name) in CANONICAL_BIMANUAL_JOINTS.iter().enumerate() {
        if let Some(v) = enc[name].as_f64().filter(|x| x.is_finite()) {
            out[i] = v;
        }
    }
    out
}

/// Deterministic kinematic safety & smoothness cost (lower is better) for ADR 0004 Stage-2A
/// Frozen-Weight Test-Time Compute (`--best-of-k K`). Works for both 14-DoF and 17-DoF chunks.
pub fn score_native_chunk_safety(current_proprio: &[f64], chunk: &[Vec<f64>]) -> f64 {
    if chunk.is_empty() {
        return f64::INFINITY;
    }
    let is_wb17 = chunk[0].len() >= 17;
    let mut cost = 0.0;
    let mut prev14 = clamp_native14_action(current_proprio);
    let mut prev_vel = if current_proprio.len() >= 17 {
        [
            current_proprio[14],
            current_proprio[15],
            current_proprio[16],
        ]
    } else if is_wb17 {
        [chunk[0][14], chunk[0][15], chunk[0][16]]
    } else {
        [0.0; 3]
    };
    for (t, step) in chunk.iter().enumerate() {
        if step.len() < 14 {
            return f64::INFINITY;
        }
        let mut max_jump = 0.0_f64;
        let step_w = if t == 0 { 2.0 } else { 1.0 };
        for j in 0..14 {
            let v = step[j];
            if !v.is_finite() {
                return f64::INFINITY;
            }
            let (lo, hi) = NATIVE14_JOINT_LIMITS[j];
            if v < lo {
                cost += 100.0 * (lo - v);
            } else if v > hi {
                cost += 100.0 * (v - hi);
            }
            let dq = (v - prev14[j]).abs();
            if dq > max_jump {
                max_jump = dq;
            }
            cost += step_w * dq * dq;
        }
        if max_jump > 0.35 {
            cost += 25.0 * (max_jump - 0.35);
        }
        prev14 = clamp_native14_action(step);

        if is_wb17 {
            for k in 0..3 {
                let v = step[14 + k];
                if !v.is_finite() {
                    return f64::INFINITY;
                }
                let (lo, hi) = NATIVE17_BASE_VEL_LIMITS[k];
                if v < lo {
                    cost += 50.0 * (lo - v);
                } else if v > hi {
                    cost += 50.0 * (v - hi);
                }
                let dv = (v - prev_vel[k]).abs();
                cost += step_w * 0.5 * dv * dv;
                prev_vel[k] = v.clamp(lo, hi);
            }
        }
    }
    cost / (chunk.len() as f64)
}

pub fn score_native14_chunk_safety(current_proprio: &[f64; 14], chunk: &[[f64; 14]]) -> f64 {
    let vec_chunk: Vec<Vec<f64>> = chunk.iter().map(|r| r.to_vec()).collect();
    score_native_chunk_safety(current_proprio, &vec_chunk)
}

/// RoboTwin 2.0 `aloha-agilex` `dataset_stats.json` global mean state (ready tabletop pose).
pub const ALOHA_MEAN_STATE: [f64; 14] = [
    -0.225, 1.087, 0.778, -0.320, 0.060, -0.059, 0.800,
    0.218, 1.104, 0.804, -0.347, -0.024, 0.062, 0.800,
];

/// Adora Nano gripper angles (radians): `-0.29` fully open, `+0.68` firm pinch.
pub const NANO_GRIP_OPEN: f64 = -0.29;
pub const NANO_GRIP_PINCH: f64 = 0.68;

/// Standard base64 encoder (RFC 4648) with zero external crate dependencies.
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Request payload for a single 16-step ImageWAM action-chunk prediction (14-DoF or 17-DoF).
#[derive(Clone, Debug)]
pub struct PredictActionRequest {
    pub model: String,
    pub checkpoint_sha256: Option<String>,
    pub prompt: String,
    pub proprio: Vec<f64>,
    pub head_png: Vec<u8>,
    pub left_wrist_png: Vec<u8>,
    pub right_wrist_png: Vec<u8>,
    pub steps: usize,
    pub seed: u64,
}

/// Decoded response from `ImageWAM` (via either `OASP/1.0-draft` or HTTP REST).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PredictActionResponse {
    pub transport: String,
    pub model: String,
    pub checkpoint_sha256: Option<String>,
    pub backbone: String,
    pub quant: String,
    pub actions: Vec<Vec<f64>>,
    pub infer_ms: f64,
    pub prompt_ms: f64,
    pub roundtrip_ms: f64,
    pub oasp_task_id: Option<String>,
}

/// Transport-agnostic client supporting BOTH `OASP/1.0-draft` WebSocket (`ws://.../v1/oasp/ws`)
/// and HTTP REST (`http://.../v1/robotics/predict_action`).
pub enum ImageWamClient {
    OaspWs(OaspWebSocketClient),
    Http {
        base_url: String,
        bearer_token: Option<String>,
    },
}

impl ImageWamClient {
    /// Connect to `endpoint`:
    /// - `ws://host:port/v1/oasp/ws` -> persistent `OASP/1.0-draft` WebSocket session (`oasp/hello`)
    /// - `http://host:port` -> HTTP REST (`/v1/robotics/predict_action`)
    pub fn connect(endpoint: &str, bearer_token: Option<String>) -> Result<Self, String> {
        let trimmed = endpoint.trim();
        if trimmed.starts_with("ws://") {
            let ws = OaspWebSocketClient::connect(trimmed, bearer_token.as_deref())?;
            Ok(Self::OaspWs(ws))
        } else {
            Ok(Self::Http {
                base_url: trimmed.trim_end_matches('/').to_owned(),
                bearer_token,
            })
        }
    }

    pub fn advertised_models(&self) -> Vec<String> {
        match self {
            Self::OaspWs(ws) => ws.advertised_wam_models.clone(),
            Self::Http { .. } => Vec::new(),
        }
    }

    pub fn predict_action(&mut self, req: &PredictActionRequest) -> Result<PredictActionResponse, String> {
        match self {
            Self::OaspWs(ws) => ws.predict_action(req),
            Self::Http {
                base_url,
                bearer_token,
            } => http_predict_action(base_url, bearer_token.as_deref(), req),
        }
    }
}

/// Pure-Rust RFC 6455 WebSocket client speaking `OASP/1.0-draft` JSON-RPC 2.0 over TCP.
pub struct OaspWebSocketClient {
    stream: TcpStream,
    read_buf: Vec<u8>,
    next_rpc_id: u64,
    mask_state: u64,
    pub protocol: String,
    pub engine_epoch_id: String,
    pub advertised_wam_models: Vec<String>,
}

impl OaspWebSocketClient {
    pub fn connect(ws_url: &str, bearer_token: Option<&str>) -> Result<Self, String> {
        let without_scheme = ws_url
            .trim()
            .strip_prefix("ws://")
            .ok_or_else(|| format!("Expected ws:// URL, got '{ws_url}'"))?;
        let (host_port, path) = match without_scheme.find('/') {
            Some(i) => (&without_scheme[..i], &without_scheme[i..]),
            None => (without_scheme, "/v1/oasp/ws"),
        };
        let addr = host_port
            .to_socket_addrs()
            .map_err(|e| format!("Resolve OASP host {host_port} failed: {e}"))?
            .next()
            .ok_or_else(|| format!("Resolve OASP host {host_port} returned no addresses"))?;
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
            .map_err(|e| format!("Connect OASP {host_port} failed: {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_nodelay(true);

        let key_raw = b"aisle-oasp-wam01";
        let ws_key = base64_encode(key_raw);
        let auth_hdr = match bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
            Some(tok) => format!("Authorization: Bearer {tok}\r\n"),
            None => String::new(),
        };
        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host_port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {ws_key}\r\n\
             Sec-WebSocket-Version: 13\r\n\
             {auth_hdr}\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .map_err(|e| format!("OASP WS handshake write failed: {e}"))?;

        let mut hdr_buf = Vec::with_capacity(1024);
        let mut byte = [0u8; 1];
        let hdr_end = loop {
            stream
                .read_exact(&mut byte)
                .map_err(|e| format!("OASP WS handshake read failed: {e}"))?;
            hdr_buf.push(byte[0]);
            if hdr_buf.len() >= 4 && &hdr_buf[hdr_buf.len() - 4..] == b"\r\n\r\n" {
                break hdr_buf.len();
            }
            if hdr_buf.len() > 16384 {
                return Err("OASP WS handshake header exceeded 16 KiB".to_owned());
            }
        };
        let hdr_text = String::from_utf8_lossy(&hdr_buf[..hdr_end]);
        let status_line = hdr_text.lines().next().unwrap_or("");
        if !status_line.contains(" 101 ") {
            return Err(format!(
                "OASP WS upgrade rejected: {status_line} (headers: {})",
                hdr_text.trim()
            ));
        }

        let mut client = Self {
            stream,
            read_buf: Vec::new(),
            next_rpc_id: 1,
            mask_state: 0x9e37_79b9_7f4a_7c15,
            protocol: String::new(),
            engine_epoch_id: String::new(),
            advertised_wam_models: Vec::new(),
        };
        client.hello()?;
        Ok(client)
    }

    fn next_mask(&mut self) -> [u8; 4] {
        self.mask_state = self
            .mask_state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.mask_state >> 32) as u32).to_be_bytes()
    }

    fn send_ws_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | (opcode & 0x0f)); // FIN=1
        let len = payload.len();
        if len <= 125 {
            frame.push(0x80 | (len as u8)); // MASK=1
        } else if len <= 65535 {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mask = self.next_mask();
        frame.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i & 3]);
        }
        self.stream
            .write_all(&frame)
            .map_err(|e| format!("OASP WS write failed: {e}"))?;
        self.stream
            .flush()
            .map_err(|e| format!("OASP WS flush failed: {e}"))
    }

    fn read_exact_buffered(&mut self, n: usize) -> Result<Vec<u8>, String> {
        while self.read_buf.len() < n {
            let mut tmp = [0u8; 8192];
            let got = self
                .stream
                .read(&mut tmp)
                .map_err(|e| format!("OASP WS read failed: {e}"))?;
            if got == 0 {
                return Err("OASP WS connection closed by server".to_owned());
            }
            self.read_buf.extend_from_slice(&tmp[..got]);
        }
        let tail = self.read_buf.split_off(n);
        let head = std::mem::replace(&mut self.read_buf, tail);
        Ok(head)
    }

    fn read_text_message(&mut self) -> Result<String, String> {
        let mut assembled = Vec::new();
        loop {
            let hdr = self.read_exact_buffered(2)?;
            let fin = (hdr[0] & 0x80) != 0;
            let opcode = hdr[0] & 0x0f;
            let masked = (hdr[1] & 0x80) != 0;
            let len7 = (hdr[1] & 0x7f) as u64;
            let payload_len = match len7 {
                0..=125 => len7 as usize,
                126 => {
                    let b = self.read_exact_buffered(2)?;
                    u16::from_be_bytes([b[0], b[1]]) as usize
                }
                _ => {
                    let b = self.read_exact_buffered(8)?;
                    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as usize
                }
            };
            let mask_key = if masked {
                let m = self.read_exact_buffered(4)?;
                Some([m[0], m[1], m[2], m[3]])
            } else {
                None
            };
            let mut payload = self.read_exact_buffered(payload_len)?;
            if let Some(mk) = mask_key {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mk[i & 3];
                }
            }
            match opcode {
                0x8 => return Err("OASP WS server sent Close frame".to_owned()),
                0x9 => {
                    // Ping -> Pong
                    let _ = self.send_ws_frame(0xA, &payload);
                    continue;
                }
                0xA => continue, // Pong
                0x1 | 0x0 => {
                    assembled.extend_from_slice(&payload);
                    if fin {
                        return String::from_utf8(assembled)
                            .map_err(|e| format!("OASP WS invalid UTF-8 frame: {e}"));
                    }
                }
                other => {
                    return Err(format!("OASP WS unexpected opcode {other}"));
                }
            }
        }
    }

    fn hello(&mut self) -> Result<(), String> {
        let id = self.next_rpc_id;
        self.next_rpc_id += 1;
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "oasp/hello",
            "params": {
                "client": { "name": "aisle-studio-inner-loop", "version": "0.1.0" },
                "telemetry": { "engine_state_interval_ms": 0 }
            }
        });
        self.send_ws_frame(0x1, frame.to_string().as_bytes())?;
        loop {
            let txt = self.read_text_message()?;
            let val: Value = serde_json::from_str(&txt)
                .map_err(|e| format!("OASP hello invalid JSON: {e}"))?;
            if val.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(err) = val.get("error") {
                return Err(format!("OASP hello error: {err}"));
            }
            let res = &val["result"];
            self.protocol = res["protocol"].as_str().unwrap_or("oasp/1.0-draft").to_owned();
            self.engine_epoch_id = res["engine_epoch_id"].as_str().unwrap_or("").to_owned();
            self.advertised_wam_models = res["models"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter(|m| m["modality"].as_str() == Some("wam"))
                        .filter_map(|m| m["id"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            return Ok(());
        }
    }

    pub fn predict_action(
        &mut self,
        req: &PredictActionRequest,
    ) -> Result<PredictActionResponse, String> {
        let t0 = Instant::now();
        let rpc_id = self.next_rpc_id;
        self.next_rpc_id += 1;
        let mut submit = json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "method": "task.submit",
            "params": {
                "modality": "wam",
                "model": req.model,
                "schedule": { "class": "control" },
                "input": {
                    "prompt": req.prompt,
                    "proprio": req.proprio,
                    "head_b64": base64_encode(&req.head_png),
                    "left_wrist_b64": base64_encode(&req.left_wrist_png),
                    "right_wrist_b64": base64_encode(&req.right_wrist_png),
                    "steps": req.steps,
                    "seed": req.seed
                }
            }
        });
        if let Some(hash) = &req.checkpoint_sha256 {
            submit["params"]["input"]["checkpoint_sha256"] = json!(hash);
        }
        self.send_ws_frame(0x1, submit.to_string().as_bytes())?;

        let mut task_id: Option<String> = None;
        let mut buffered_events: Vec<Value> = Vec::new();
        loop {
            let txt = self.read_text_message()?;
            let val: Value = serde_json::from_str(&txt)
                .map_err(|e| format!("OASP frame invalid JSON: {e}"))?;

            if val.get("id").and_then(Value::as_u64) == Some(rpc_id) {
                if let Some(err) = val.get("error") {
                    return Err(format!("OASP task.submit error: {err}"));
                }
                task_id = val["result"]["task_id"].as_str().map(str::to_owned);
                // Check if any already-buffered event matches this task_id
                if let Some(ref tid) = task_id {
                    for ev in buffered_events.drain(..) {
                        if let Some(done) = try_parse_oasp_wam_event(&ev, tid, req, t0)? {
                            return Ok(done);
                        }
                    }
                }
                continue;
            }

            if val.get("method").and_then(Value::as_str) == Some("task/event") {
                if let Some(ref tid) = task_id {
                    if let Some(done) = try_parse_oasp_wam_event(&val, tid, req, t0)? {
                        return Ok(done);
                    }
                } else {
                    buffered_events.push(val);
                }
            }
        }
    }
}

pub fn checkpoint_digest(value: &str) -> Result<String, String> {
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Expected a 64-digit checkpoint SHA-256".into());
    }
    Ok(value.to_ascii_lowercase())
}

fn chunk_latency_ms(elapsed: Duration, candidate_ms: &[f64]) -> f64 {
    // Calls run sequentially. Charge transport and selection time even if
    // the server omits timing, and include all discarded predictions.
    (elapsed.as_secs_f64() * 1000.0).max(candidate_ms.iter().sum())
}

pub fn positive_count(option: &str, value: String) -> usize {
    value
        .parse::<usize>()
        .ok()
        .filter(|n| *n > 0 && (option != "--exec-horizon" || *n <= 16))
        .unwrap_or_else(|| {
            if option == "--exec-horizon" {
                eprintln!("--exec-horizon must be between 1 and 16");
            } else {
                eprintln!("{option} must be a positive integer");
            }
            std::process::exit(2);
        })
}

/// A label in a request is not evidence of which model served it.
fn served_identity(
    response: &Value,
    expected: &str,
    pinned: Option<&str>,
) -> Result<(String, Option<String>), String> {
    let model = response["model"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("Missing model identity in prediction")?;
    if model != expected {
        return Err(format!("Requested model {expected}, got {model}"));
    }
    let digest = response
        .get("checkpoint_sha256")
        .map(|v| checkpoint_digest(v.as_str().unwrap_or("")))
        .transpose()?;
    if pinned.is_some() && digest.as_deref() != pinned {
        return Err("Policy did not confirm the pinned checkpoint".into());
    }
    Ok((model.to_owned(), digest))
}

pub fn discover_checkpoint(url: &str, model: &str) -> Result<String, String> {
    if !url.starts_with("http://") {
        return Err("Supply --checkpoint-sha256 for a WebSocket policy".into());
    }
    let reply = http_json_timeout(url, "GET", "/health", None, 15)
        .map_err(|e| format!("Cannot verify policy checkpoint via /health: {e}"))?;
    if reply["ok"] != true {
        return Err("Policy is unavailable".into());
    }
    served_identity(&reply, model, None)?
        .1
        .ok_or("No checkpoint digest in policy health".into())
}

fn try_parse_oasp_wam_event(
    frame: &Value,
    expected_task_id: &str,
    req: &PredictActionRequest,
    t0: Instant,
) -> Result<Option<PredictActionResponse>, String> {
    let params = &frame["params"];
    let ev_tid = params["task_id"].as_str().unwrap_or("");
    if !ev_tid.is_empty() && ev_tid != expected_task_id {
        return Ok(None);
    }
    let event = params.get("event").unwrap_or(params);
    let kind = event["type"].as_str().unwrap_or("");
    if kind == "task.failed" || kind == "task.cancelled" {
        return Err(format!("OASP WAM task {expected_task_id} {kind}: {event}"));
    }
    if kind != "task.completed" {
        return Ok(None);
    }
    let (model, checkpoint_sha256) =
        served_identity(event, &req.model, req.checkpoint_sha256.as_deref())?;
    let actions = parse_action_matrix(&event["action"])?;
    Ok(Some(PredictActionResponse {
        transport: "oasp/1.0-draft".to_owned(),
        model,
        checkpoint_sha256,
        backbone: event["backbone"].as_str().unwrap_or("").to_owned(),
        quant: event["quant"].as_str().unwrap_or("q8").to_owned(),
        actions,
        infer_ms: event["infer_ms"].as_f64().unwrap_or(0.0),
        prompt_ms: event["prompt_ms"].as_f64().unwrap_or(0.0),
        roundtrip_ms: t0.elapsed().as_secs_f64() * 1000.0,
        oasp_task_id: Some(expected_task_id.to_owned()),
    }))
}

fn http_predict_action(
    base_url: &str,
    bearer_token: Option<&str>,
    req: &PredictActionRequest,
) -> Result<PredictActionResponse, String> {
    let mut last_err = String::new();
    const MAX_ATTEMPTS: u32 = 10;
    for attempt in 0..MAX_ATTEMPTS {
        match http_predict_action_once(base_url, bearer_token, req) {
            Ok(resp) => return Ok(resp),
            Err(err) => {
                let transient = err.contains("Connect ")
                    || err.contains("Connection reset")
                    || err.contains("Broken pipe")
                    || err.contains("unexpected end of file")
                    || err.contains("UnexpectedEof")
                    || err.contains("timed out");
                last_err = err;
                if !transient || attempt + 1 == MAX_ATTEMPTS {
                    return Err(last_err);
                }
                let backoff_ms = (1500u64 * (attempt as u64 + 1)).min(5000);
                eprintln!(
                    "[imagewam_client] transient HTTP error (attempt {}/{MAX_ATTEMPTS}, retrying in {}ms): {}",
                    attempt + 1,
                    backoff_ms,
                    last_err
                );
                std::thread::sleep(Duration::from_millis(backoff_ms));
            }
        }
    }
    Err(last_err)
}

fn http_predict_action_once(
    base_url: &str,
    bearer_token: Option<&str>,
    req: &PredictActionRequest,
) -> Result<PredictActionResponse, String> {
    let t0 = Instant::now();
    let host_port = parse_host_port(base_url);
    let addr = host_port
        .to_socket_addrs()
        .map_err(|e| format!("Resolve {host_port} failed: {e}"))?
        .next()
        .ok_or_else(|| format!("Resolve {host_port} returned no addresses"))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
        .map_err(|e| format!("Connect {host_port} failed: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let mut payload = json!({
        "model": req.model,
        "prompt": req.prompt,
        "proprio": req.proprio,
        "head_b64": base64_encode(&req.head_png),
        "left_wrist_b64": base64_encode(&req.left_wrist_png),
        "right_wrist_b64": base64_encode(&req.right_wrist_png),
        "steps": req.steps,
        "seed": req.seed
    });
    if let Some(hash) = &req.checkpoint_sha256 {
        payload["checkpoint_sha256"] = json!(hash);
    }
    let body = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    let auth = match bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => format!("Authorization: Bearer {t}\r\n"),
        None => String::new(),
    };
    let hdr = format!(
        "POST /v1/robotics/predict_action HTTP/1.1\r\n\
         Host: {host_port}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         {auth}\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(hdr.as_bytes()).map_err(|e| e.to_string())?;
    stream.write_all(&body).map_err(|e| e.to_string())?;
    let response = crate::http::read_http_response(stream)
        .map_err(|err| format!("ImageWAM HTTP read failed: {err}"))?;
    let status = response.status;
    let resp_bytes = &response.body;
    if !(200..300).contains(&status) {
        return Err(format!(
            "ImageWAM HTTP {status}: {}",
            String::from_utf8_lossy(resp_bytes)
        ));
    }
    let val: Value =
        serde_json::from_slice(resp_bytes).map_err(|e| format!("Invalid ImageWAM JSON: {e}"))?;
    let (model, checkpoint_sha256) =
        served_identity(&val, &req.model, req.checkpoint_sha256.as_deref())?;
    let actions = parse_action_matrix(&val["action"])?;
    Ok(PredictActionResponse {
        transport: "http".to_owned(),
        model,
        checkpoint_sha256,
        backbone: val["backbone"].as_str().unwrap_or("").to_owned(),
        quant: val["quant"].as_str().unwrap_or("q8").to_owned(),
        actions,
        infer_ms: val["infer_ms"].as_f64().unwrap_or(0.0),
        prompt_ms: val["prompt_ms"].as_f64().unwrap_or(0.0),
        roundtrip_ms: t0.elapsed().as_secs_f64() * 1000.0,
        oasp_task_id: None,
    })
}

fn parse_action_matrix(v: &Value) -> Result<Vec<Vec<f64>>, String> {
    let rows = v
        .as_array()
        .ok_or_else(|| "Missing 'action' array in ImageWAM response".to_owned())?;
    let mut out = Vec::with_capacity(rows.len());
    let mut expected_cols: Option<usize> = None;
    for (r_idx, row) in rows.iter().enumerate() {
        let cols = row
            .as_array()
            .filter(|c| c.len() == 14 || c.len() == 17)
            .ok_or_else(|| format!("Action row {r_idx} is not a 14- or 17-element array"))?;
        if let Some(exp) = expected_cols {
            if cols.len() != exp {
                return Err(format!(
                    "Action row {r_idx} has {} cols, expected {exp}",
                    cols.len()
                ));
            }
        } else {
            expected_cols = Some(cols.len());
        }
        let mut a = Vec::with_capacity(cols.len());
        for (j, item) in cols.iter().enumerate() {
            let val = item
                .as_f64()
                .filter(|x| x.is_finite())
                .ok_or_else(|| format!("Non-finite action at [{r_idx}][{j}]"))?;
            a.push(val);
        }
        out.push(a);
    }
    if out.is_empty() {
        return Err("ImageWAM returned empty action chunk".to_owned());
    }
    Ok(out)
}

/// Analytical AgileX Piper 6-DoF forward kinematics matching RoboTwin 2.0 `aloha-agilex`.
/// Returns end-effector position `[x, y, z]` (metres) in robot tabletop frame:
/// `+X` forward across table, `+Y` left, `+Z` up.
pub fn piper_arm_fk(joints6: &[f64], is_left: bool) -> [f64; 3] {
    const L1: f64 = 0.285;
    const L2: f64 = 0.250;
    const L3: f64 = 0.135;
    const Y_SHOULDER: f64 = 0.260;
    const Z_SHOULDER: f64 = 0.300;

    let j0 = joints6[0];
    let j1 = joints6[1];
    let j2 = joints6[2];
    let j4 = joints6[4];

    let th1 = j1;
    let th2 = j1 + j2;
    let th3 = th2 + j4;

    let r = L1 * th1.sin() + L2 * th2.sin() + L3 * th3.sin();
    let z = Z_SHOULDER + L1 * th1.cos() + L2 * th2.cos() + L3 * th3.cos();
    let y0 = if is_left { Y_SHOULDER } else { -Y_SHOULDER };
    [r * j0.cos(), y0 + r * j0.sin(), z]
}

/// Workspace-calibrated retargeting parameters from Aloha-AgileX (Piper 6-DoF dual-arm)
/// into Adora Nano's dual 5-DoF reachable workspace.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlohaNanoWorkspace {
    /// Nano anchor EE position `[x, y, z]` (world or base frame matching `/kinematics/ik`)
    /// corresponding to Aloha's reference ready state.
    pub left_anchor_xyz: [f64; 3],
    pub right_anchor_xyz: [f64; 3],
    /// Workspace delta scale `[sx, sy, sz]` (Nano reach / Piper reach).
    pub scale_xyz: [f64; 3],
    /// Safe workspace AABB `[x_min, x_max]`, `[y_min, y_max]`, `[z_min, z_max]`.
    pub x_bounds: [f64; 2],
    pub y_bounds: [f64; 2],
    pub z_bounds: [f64; 2],
    /// Whether `/kinematics/ik` accepts dual `{"left": ..., "right": ...}` (MuJoCo) or single-arm (Nexus).
    pub dual_arm_ik: bool,
    /// Reference Aloha state used to anchor workspace deltas.
    pub aloha_ref_state: [f64; 14],
}

impl AlohaNanoWorkspace {
    /// Calibrated workbench envelope for `tidybot_10_bimanual_tshirt_fold` (MuJoCo 3.11):
    /// workbench mat at `x in [0.27, 0.63]`, `z_mat = 0.260`, robot at `x = 0.035, y = target_y`.
    pub fn bimanual_workbench(center_y: f64, mat_top_z: f64) -> Self {
        Self {
            left_anchor_xyz: [0.405, center_y + 0.135, mat_top_z + 0.145],
            right_anchor_xyz: [0.405, center_y - 0.135, mat_top_z + 0.145],
            scale_xyz: [0.55, 0.65, 0.62],
            x_bounds: [0.275, 0.560],
            y_bounds: [center_y - 0.30, center_y + 0.30],
            z_bounds: [mat_top_z + 0.008, mat_top_z + 0.280],
            dual_arm_ik: true,
            aloha_ref_state: ALOHA_MEAN_STATE,
        }
    }

    /// Calibrated tabletop/floor envelope for Adora Nano rigid manipulation (`nano_sim_server`),
    /// expressed in `base_link` coordinates (`+X` forward, `+Y` left, `+Z` up).
    pub fn nano_base_tabletop(min_z: f64, max_z: f64) -> Self {
        Self {
            left_anchor_xyz: [0.34, 0.17, (min_z + max_z) * 0.5],
            right_anchor_xyz: [0.34, -0.17, (min_z + max_z) * 0.5],
            scale_xyz: [0.48, 0.55, 0.55],
            x_bounds: [0.24, 0.45],
            y_bounds: [-0.28, 0.28],
            z_bounds: [min_z, max_z],
            dual_arm_ik: false,
            aloha_ref_state: ALOHA_MEAN_STATE,
        }
    }

    /// Retarget a single 14-DoF Aloha action step to Nano `(left_xyz, right_xyz, left_grip, right_grip, left_roll, right_roll)`.
    pub fn retarget_step(&self, aloha_act: &[f64; 14]) -> RetargetedNanoCmd {
        let ref_l = piper_arm_fk(&self.aloha_ref_state[0..6], true);
        let ref_r = piper_arm_fk(&self.aloha_ref_state[7..13], false);
        let act_l = piper_arm_fk(&aloha_act[0..6], true);
        let act_r = piper_arm_fk(&aloha_act[7..13], false);

        let clamp3 = |p: [f64; 3]| -> [f64; 3] {
            [
                p[0].clamp(self.x_bounds[0], self.x_bounds[1]),
                p[1].clamp(self.y_bounds[0], self.y_bounds[1]),
                p[2].clamp(self.z_bounds[0], self.z_bounds[1]),
            ]
        };

        let left_xyz = clamp3([
            self.left_anchor_xyz[0] + (act_l[0] - ref_l[0]) * self.scale_xyz[0],
            self.left_anchor_xyz[1] + (act_l[1] - ref_l[1]) * self.scale_xyz[1],
            self.left_anchor_xyz[2] + (act_l[2] - ref_l[2]) * self.scale_xyz[2],
        ]);
        let right_xyz = clamp3([
            self.right_anchor_xyz[0] + (act_r[0] - ref_r[0]) * self.scale_xyz[0],
            self.right_anchor_xyz[1] + (act_r[1] - ref_r[1]) * self.scale_xyz[1],
            self.right_anchor_xyz[2] + (act_r[2] - ref_r[2]) * self.scale_xyz[2],
        ]);

        // Aloha gripper: 0.0 = closed, 1.0 = open -> Nano: +0.68 = closed, -0.29 = open
        let map_grip = |g_aloha: f64| -> f64 {
            let g = g_aloha.clamp(0.0, 1.0);
            NANO_GRIP_PINCH + g * (NANO_GRIP_OPEN - NANO_GRIP_PINCH)
        };
        let left_grip = map_grip(aloha_act[6]);
        let right_grip = map_grip(aloha_act[13]);
        let left_roll = (aloha_act[5] - self.aloha_ref_state[5]).clamp(-1.45, 1.45);
        let right_roll = (aloha_act[12] - self.aloha_ref_state[12]).clamp(-1.45, 1.45);

        RetargetedNanoCmd {
            left_xyz,
            right_xyz,
            left_grip,
            right_grip,
            left_roll,
            right_roll,
        }
    }

    /// Map live Nano gripper readings back into Aloha's `[0.0=closed, 1.0=open]` scale
    /// while updating the tracked Aloha proprio state after executing a chunk.
    pub fn update_aloha_proprio_from_sense(
        &self,
        last_executed_aloha: &[f64; 14],
        sense_json: &Value,
    ) -> [f64; 14] {
        let mut next = *last_executed_aloha;
        let enc = &sense_json["encoders_by_name"];
        if let Some(lg) = enc["left_j6_gripper"].as_f64() {
            next[6] = ((lg - NANO_GRIP_PINCH) / (NANO_GRIP_OPEN - NANO_GRIP_PINCH)).clamp(0.0, 1.0);
        }
        if let Some(rg) = enc["right_j6_gripper"].as_f64() {
            next[13] = ((rg - NANO_GRIP_PINCH) / (NANO_GRIP_OPEN - NANO_GRIP_PINCH)).clamp(0.0, 1.0);
        }
        next
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RetargetedNanoCmd {
    pub left_xyz: [f64; 3],
    pub right_xyz: [f64; 3],
    pub left_grip: f64,
    pub right_grip: f64,
    pub left_roll: f64,
    pub right_roll: f64,
}

/// Configuration for running a live closed-loop ImageWAM rollout in AISLE Studio.
#[derive(Clone, Debug)]
pub struct ImageWamRolloutConfig {
    pub arena_url: String,
    pub imagewam_endpoint: String,
    pub bearer_token: Option<String>,
    pub model: String,
    pub checkpoint_sha256: Option<String>,
    pub prompt: String,
    pub scenario_path: PathBuf,
    pub publish_dir: Option<PathBuf>,
    pub replan_cycles: usize,
    pub exec_horizon: usize,
    pub sim_steps_per_action: usize,
    pub flow_steps: usize,
    pub seed: u64,
    pub head_tilt_rad: f64,
    /// Optional initial base pose `[x_m, y_m, yaw_deg]` (for workbench alignment in MuJoCo or hybrid nav).
    pub approach_base_pose: Option<[f64; 3]>,
    pub hybrid_nav: bool,
    /// Pure-Rust System-2 Outer-Loop (onboard-RGB station align + carry lift + dock) × System-1 ImageWAM.
    pub system2: bool,
    /// Switch to canonical 12-stage sub-task prompts per stage in System-2 mode.
    pub use_stage_prompts: bool,
    /// Zero out lateral base strafe velocity during whole-body execution (differential-drive clean).
    pub zero_strafe: bool,
    /// Linear base velocity gain for whole-body 17-DoF execution (1.48x compensates rigid-wheel slip).
    pub base_vel_gain: f64,
    pub workspace: AlohaNanoWorkspace,
    /// Action-space contract (`Native14` direct Adora Nano joints vs legacy `AlohaRetarget`).
    pub action_space: ImageWamActionSpace,
    /// Stage-2A Test-Time Compute candidate count (`1` = standard single sample; `>1` = Best-of-K safety filter).
    pub best_of_k: usize,
    /// Optional pre-built deterministic `/reset` payload from `eval_panel::build_panel_reset_payload`.
    pub custom_reset_payload: Option<Value>,
    /// Optional System-2 Vision-Language Brain endpoint (e.g. `http://10.145.202.56:8028` running `PAT-orchestrator` 27B on M3 Max).
    pub system2_vlm_endpoint: Option<String>,
    /// Optional System-2 VLM model ID (default: `"PAT-orchestrator"` when endpoint is set).
    pub system2_vlm_model: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImageWamChunkLog {
    pub cycle: usize,
    pub model: String,
    pub checkpoint_sha256: Option<String>,
    pub prompt: String,
    pub candidate_infer_ms: Vec<f64>,
    pub candidate_roundtrip_ms: Vec<f64>,
    pub transport: String,
    pub oasp_task_id: Option<String>,
    pub infer_ms: f64,
    pub roundtrip_ms: f64,
    pub first_action_aloha: [f64; 14],
    pub last_exec_aloha: [f64; 14],
    pub target_left_xyz: [f64; 3],
    pub target_right_xyz: [f64; 3],
    pub target_left_grip: f64,
    pub target_right_grip: f64,
    #[serde(default)]
    pub last_base_vel: Option<[f64; 3]>,
    pub ik_errors: BTreeMap<String, f64>,
    #[serde(default)]
    pub best_of_k_candidates: usize,
    #[serde(default)]
    pub selected_safety_cost: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImageWamRolloutSummary {
    pub model: String,
    pub checkpoint_sha256: Option<String>,
    pub backbone: String,
    pub transport: String,
    pub action_space: String,
    pub scenario_id: String,
    pub prompt: String,
    pub cycles_executed: usize,
    pub actions_executed: usize,
    pub avg_infer_ms: f64,
    pub avg_roundtrip_ms: f64,
    pub min_infer_ms: f64,
    pub max_infer_ms: f64,
    pub wall_time_s: f64,
    pub sim_ticks: u64,
    pub judge_passed: Option<bool>,
    pub subgoals: SubgoalMetrics,
    pub judge: Value,
    pub published_run_dir: Option<String>,
    pub chunks: Vec<ImageWamChunkLog>,
}

pub(crate) fn arena_post(url: &str, path: &str, body: &Value, timeout: u64) -> Result<Value, String> {
    let reply =
        http_json_timeout(url, "POST", path, Some(body), timeout).map_err(|e| e.to_string())?;
    if !reply.is_object() || reply["ok"] == false || !reply["error"].is_null() {
        return Err(format!("{path} rejected: {reply}"));
    }
    Ok(reply)
}

pub(crate) fn command_tick(url: &str, path: &str, body: &Value, previous: u64) -> Result<u64, String> {
    let reply = arena_post(url, path, body, 30)?;
    confirmed_tick(path, &reply, previous)
}

pub(crate) fn confirmed_tick(path: &str, reply: &Value, previous: u64) -> Result<u64, String> {
    if reply["ok"] != true {
        return Err(format!("No acknowledgement for {path}: {reply}"));
    }
    reply["tick"]
        .as_u64()
        .filter(|tick| *tick > previous)
        .ok_or_else(|| format!("{path} did not advance the simulator past tick {previous}"))
}

fn solve_joints(url: &str, request: &Value, dual: bool) -> Result<Value, String> {
    let reply = arena_post(url, "/kinematics/ik", request, 20)?;
    validate_solution(&reply, dual)?;
    Ok(reply)
}

fn validate_solution(reply: &Value, dual: bool) -> Result<(), String> {
    let sides: &[&str] = if dual { &["left", "right"] } else { &["left"] };
    for side in sides {
        for joint in ["j1_yaw", "j2_pitch", "j3_pitch", "j4_pitch", "j5_roll"] {
            let name = format!("{side}_{joint}");
            if !reply["values"][&name].as_f64().is_some_and(f64::is_finite) {
                return Err(format!("Incomplete IK solution for {name}"));
            }
        }
    }
    Ok(())
}

// Keep this check aligned with the mandatory RecordedGpuFrame fields. The
// recorder can return HTTP 200 even when the archive is truncated or empty.
pub(crate) fn usable_frames(replay: &Value, recording: &Value) -> bool {
    let Some(frames) = replay["frames"].as_array() else {
        return false;
    };
    let Some(samples) = recording["samples"].as_array() else {
        return false;
    };
    let vector = |v: &Value, n: usize| {
        v.as_array().is_some_and(|xs| {
            xs.len() == n
                && xs
                    .iter()
                    .all(|x| x.as_f64().is_some_and(|v| (v as f32).is_finite()))
        })
    };
    let mut last = None;
    replay["robot"]
        .as_str()
        .is_some_and(|name| !name.is_empty())
        && !frames.is_empty()
        && samples.len() == frames.len()
        && frames.iter().zip(samples).all(|(frame, sample)| {
            let Some(tick) = frame["tick"].as_u64() else {
                return false;
            };
            let increasing = last.replace(tick).is_none_or(|prev| prev < tick);
            increasing
                && frame["step"].is_u64()
                && sample["step"] == frame["step"]
                && vector(&frame["base_pos"], 3)
                && vector(&frame["base_quat"], 4)
                && frame["link_poses"].as_array().is_some_and(|links| {
                    !links.is_empty()
                        && links.iter().all(|link| {
                            link.as_array().is_some_and(|v| v.len() == 3)
                                && link[0].is_string()
                                && vector(&link[1], 3)
                                && vector(&link[2], 4)
                        })
                })
        })
}

pub(crate) struct RolloutRecorder<'a> {
    url: &'a str,
    stop: &'static str,
    dir: &'a Path,
    active: bool,
}

impl<'a> RolloutRecorder<'a> {
    pub(crate) fn start(url: &'a str, dir: &'a Path, mujoco: bool) -> Result<Self, String> {
        let (start, stop, payload) = if mujoco {
            (
                "/record/start",
                "/record/stop",
                json!({"fps":10,"stride":10}),
            )
        } else {
            (
                "/video/start",
                "/video/stop",
                json!({"out_dir":dir,"fps":10,"robot":"Adora Nano"}),
            )
        };
        let reply = arena_post(url, start, &payload, 15)?;
        if reply["ok"] != true || reply["recording"] == false {
            return Err(format!("Recorder did not start: {reply}"));
        }
        Ok(Self {
            url,
            stop,
            dir,
            active: true,
        })
    }

    pub(crate) fn finish(mut self) -> Result<(usize, u64), String> {
        let reply = arena_post(self.url, self.stop, &json!({"out_dir":self.dir}), 60)?;
        if reply["ok"] != true || reply["recording"] == true {
            return Err(format!("Recorder did not stop: {reply}"));
        }
        self.active = false;
        let read = |name: &str| -> Result<Value, String> {
            let data = fs::read(self.dir.join(name)).map_err(|e| format!("Missing {name}: {e}"))?;
            serde_json::from_slice(&data).map_err(|e| format!("Invalid {name}: {e}"))
        };
        let rec = read("recording.json")?;
        let replay = read("gpu_frames.json")?;
        let count = reply["gpu_frames"]
            .as_u64()
            .or_else(|| reply["frames"].as_u64())
            .filter(|n| *n > 0)
            .ok_or("Recorder produced no GPU frames")?;
        let fps = reply["fps"]
            .as_u64()
            .filter(|fps| *fps > 0)
            .ok_or("Missing recording FPS")?;
        let frames = replay["frames"].as_array().ok_or("Missing replay frames")?;
        if replay["schema"] != "dorobot.gpu_replay/1"
            || frames.len() as u64 != count
            || !usable_frames(&replay, &rec)
            || rec["gpu_frames"] != count
            || rec["fps"] != fps
            || replay["fps"] != fps
        {
            return Err("Incomplete or inconsistent GPU recording".into());
        }
        Ok((frames.len(), fps))
    }
}

impl Drop for RolloutRecorder<'_> {
    fn drop(&mut self) {
        if self.active {
            if let Err(err) = arena_post(self.url, self.stop, &json!({}), 15) {
                eprintln!("[imagewam] Failed to stop recorder: {err}");
            }
        }
    }
}

/// Executes a genuine closed-loop ImageWAM rollout against a live AISLE Studio simulator
/// (`mujoco_sim_server.py` or `nano_sim_server`), communicating with `ms001` over `OASP/1.0-draft`
/// (or HTTP) and optionally publishing full 3D Evidence Replay artifacts (`gpu_frames.json`,
/// `recording.json`, `result.json`, `imagewam_trace.json`) for AISLE Studio's 2x2 replay view.
pub fn run_imagewam_inner_loop_episode(
    cfg: &ImageWamRolloutConfig,
) -> Result<ImageWamRolloutSummary, String> {
    let sc_text = fs::read_to_string(&cfg.scenario_path)
        .map_err(|e| format!("Read scenario {}: {e}", cfg.scenario_path.display()))?;
    let sc_doc: Value = serde_json::from_str(&sc_text)
        .map_err(|e| format!("Parse scenario {}: {e}", cfg.scenario_path.display()))?;
    if cfg.system2 {
        return crate::system2_orchestrator::run_system2_episode(cfg, &sc_doc, false);
    }
    run_episode(cfg, &sc_doc, false)
}

/// Run exactly the in-memory scenario whose digest is in the run manifest.
/// A long-running shard must not pick up edits to the scenario midway through.
pub fn run_imagewam_panel_episode(
    cfg: &ImageWamRolloutConfig,
    scenario: &Value,
) -> Result<ImageWamRolloutSummary, String> {
    if cfg.custom_reset_payload.is_none()
        || cfg.checkpoint_sha256.is_none()
        || cfg.publish_dir.is_none()
    {
        return Err("Panel evaluation requires a pinned checkpoint, reset and replay".into());
    }
    if cfg.system2 {
        return crate::system2_orchestrator::run_system2_episode(cfg, scenario, true);
    }
    run_episode(cfg, scenario, true)
}

fn run_episode(
    cfg: &ImageWamRolloutConfig,
    sc_doc: &Value,
    panel: bool,
) -> Result<ImageWamRolloutSummary, String> {
    if !(1..=16).contains(&cfg.exec_horizon)
        || cfg.best_of_k == 0
        || cfg.replan_cycles == 0
        || cfg.sim_steps_per_action == 0
        || cfg.flow_steps == 0
    {
        return Err(
            "Expected a 1–16 action horizon and positive counts for cycles, simulation and flow steps".into(),
        );
    }
    let t_ep = Instant::now();
    let scenario_id = sc_doc["id"].as_str().unwrap_or("unknown").to_owned();
    let scenario_title = sc_doc["title"].as_str().unwrap_or(&scenario_id).to_owned();
    let is_mujoco = sc_doc["physics_engine"].as_str() == Some("mujoco")
        || (cfg.action_space == ImageWamActionSpace::AlohaRetarget && cfg.workspace.dual_arm_ik);

    // 1. Connect to ImageWAM server over OASP/1.0-draft WebSocket (or HTTP)
    let mut wam = ImageWamClient::connect(&cfg.imagewam_endpoint, cfg.bearer_token.clone())?;
    let advertised = wam.advertised_models();
    if !advertised.is_empty() {
        println!(
            "[imagewam-oasp] Connected via OASP/1.0-draft; advertised WAM models: {:?}",
            advertised
        );
    }

    // 2. Reset simulator to the target scenario (uses locked ADR 0004 panel reset if provided)
    let reset_payload = if let Some(custom) = &cfg.custom_reset_payload {
        let mut cloned = custom.clone();
        if let Some(obj) = cloned.as_object_mut() {
            if !obj.contains_key("judge_checks") {
                if let Some(jc) = sc_doc
                    .get("judge_checks")
                    .or_else(|| sc_doc.get("judge_predicates"))
                {
                    obj.insert("judge_checks".to_owned(), jc.clone());
                }
            }
            obj.insert(
                "run_source".to_owned(),
                json!(format!(
                    "ImageWAM-{} ({})",
                    cfg.action_space.as_str(),
                    cfg.model
                )),
            );
        }
        cloned
    } else {
        let mut reset_obj = serde_json::Map::new();
        reset_obj.insert(
            "scene_path".to_owned(),
            json!(cfg.scenario_path.to_string_lossy()),
        );
        if let Some(scene) = sc_doc.get("scene").filter(|v| v.is_object()) {
            reset_obj.insert("scene".to_owned(), scene.clone());
        }
        if let Some(dyn_objs) = sc_doc.get("dynamic_objects") {
            reset_obj.insert("dynamic_objects".to_owned(), dyn_objs.clone());
        }
        if let Some(rstart) = sc_doc.get("robot_start") {
            reset_obj.insert("robot_start".to_owned(), rstart.clone());
        }
        if let Some(jc) = sc_doc
            .get("judge_checks")
            .or_else(|| sc_doc.get("judge_predicates"))
        {
            reset_obj.insert("judge_checks".to_owned(), jc.clone());
        }
        reset_obj.insert("scenario_id".to_owned(), json!(scenario_id));
        reset_obj.insert(
            "scenario_title".to_owned(),
            json!(format!("{scenario_title} · ImageWAM ({})", cfg.model)),
        );
        reset_obj.insert("task_summary".to_owned(), json!(cfg.prompt));
        reset_obj.insert(
            "run_source".to_owned(),
            json!(format!(
                "ImageWAM-{} ({})",
                cfg.action_space.as_str(),
                cfg.model
            )),
        );
        Value::Object(reset_obj)
    };
    let reset = arena_post(&cfg.arena_url, "/reset", &reset_payload, 60)?;
    let mut tick = reset["tick"].as_u64().unwrap_or(0);

    // 3. Prepare published Evidence Replay directory and start recording
    let destination = if let Some(pub_root) = &cfg.publish_dir {
        let ts_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let slug = cfg
            .model
            .to_ascii_lowercase()
            .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
        let sc_slug = scenario_id.replace(|c: char| !c.is_ascii_alphanumeric(), "-");
        let dir = pub_root.join(format!("{ts_ns}-Nano-imagewam-{slug}-{sc_slug}-run"));
        fs::create_dir_all(pub_root).map_err(|e| e.to_string())?;
        Some(dir)
    } else {
        None
    };

    // Cancellation, bad predictions and simulator errors all unwind through Drop.
    let stage = cfg
        .publish_dir
        .as_ref()
        .map(|root| {
            tempfile::Builder::new()
                .prefix(".imagewam-")
                .tempdir_in(root)
        })
        .transpose()
        .map_err(|e| e.to_string())?;
    let run_dir = stage.as_ref().map(|stage| stage.path());
    let recorder = if let Some(dir) = run_dir {
        fs::create_dir(dir.join("keyframes")).map_err(|e| e.to_string())?;
        Some(RolloutRecorder::start(&cfg.arena_url, dir, is_mujoco)?)
    } else {
        None
    };

    // 4. Optional initial base approach (MuJoCo workbench alignment OR Stage-1 Hybrid outer-nav pose)
    if is_mujoco {
        let _ = http_json_timeout(
            &cfg.arena_url,
            "POST",
            "/hud",
            Some(
                &json!({ "hud_note": format!("ImageWAM OASP 闭环推理 · {} · {}", cfg.model, cfg.prompt) }),
            ),
            10,
        );
    }
    let mut route = if cfg.hybrid_nav {
        if is_mujoco || cfg.approach_base_pose.is_some() {
            return Err(
                "Hybrid mode requires a Nexus scenario without an explicit base pose".into(),
            );
        }
        Some(navigation::Route::compile(sc_doc)?)
    } else if let Some([bx, by, byaw]) = cfg.approach_base_pose {
        if is_mujoco {
            tick = command_tick(
                &cfg.arena_url,
                "/act/base",
                &json!({ "x_m": bx, "y_m": by, "yaw_deg": byaw, "steps": 30, "settle_steps": 6 }),
                tick,
            )?;
            None
        } else {
            Some(navigation::Route::fixed([bx, by, byaw], &cfg.prompt))
        }
    } else {
        None
    };
    // Transit with folded arms in the native policy's training posture.
    // Keep the tabletop ready pose for retargeted bimanual tasks.
    let ready = match cfg.action_space {
        ImageWamActionSpace::Native14
        | ImageWamActionSpace::Native17
        | ImageWamActionSpace::Native17P14 => [
            0.0,
            0.15,
            -1.40,
            -0.65,
            0.0,
            -0.25,
            0.0,
            0.15,
            -1.40,
            -0.65,
            0.0,
            -0.25,
            0.0,
            cfg.head_tilt_rad,
        ],
        ImageWamActionSpace::AlohaRetarget => [
            0.12,
            0.28,
            -1.10,
            0.80,
            0.0,
            NANO_GRIP_OPEN,
            -0.12,
            0.28,
            -1.10,
            0.80,
            0.0,
            NANO_GRIP_OPEN,
            0.0,
            cfg.head_tilt_rad,
        ],
    };
    let values: BTreeMap<_, _> = CANONICAL_BIMANUAL_JOINTS.into_iter().zip(ready).collect();
    let init_joints = json!({"values":values,"steps":24,"settle_steps":6});
    tick = command_tick(&cfg.arena_url, "/act/joint", &init_joints, tick)
        .map_err(|err| format!("Ready pose failed: {err}"))?;

    // 5. Closed-loop ImageWAM replan loop
    let mut proprio: Vec<f64> = match cfg.action_space {
        ImageWamActionSpace::AlohaRetarget => cfg.workspace.aloha_ref_state.to_vec(),
        ImageWamActionSpace::Native14 | ImageWamActionSpace::Native17P14 => {
            if let Ok(sense) = http_json_timeout(&cfg.arena_url, "GET", "/sense", None, 15) {
                read_native14_proprio_from_sense(&sense, &ready).to_vec()
            } else {
                ready.to_vec()
            }
        }
        ImageWamActionSpace::Native17 => {
            let mut p = if let Ok(sense) = http_json_timeout(&cfg.arena_url, "GET", "/sense", None, 15) {
                read_native14_proprio_from_sense(&sense, &ready).to_vec()
            } else {
                ready.to_vec()
            };
            p.extend_from_slice(&[0.0, 0.0, 0.0]);
            p
        }
    };
    let best_of_k = cfg.best_of_k;
    let mut served_checkpoint = cfg.checkpoint_sha256.clone();
    let mut chunks_log = Vec::with_capacity(cfg.replan_cycles);
    let mut total_actions_exec = 0usize;
    let mut backbone = String::new();
    let mut transport = String::new();

    for cycle in 0..cfg.replan_cycles {
        let prompt = if let Some(route) = route.as_mut() {
            let (instruction, sense) =
                route.prepare(&cfg.arena_url, &mut tick, cycle, cfg.replan_cycles)?;
            match cfg.action_space {
                ImageWamActionSpace::Native14 | ImageWamActionSpace::Native17P14 => {
                    proprio = read_native14_proprio_from_sense(&sense, &proprio).to_vec();
                }
                ImageWamActionSpace::Native17 => {
                    let mut p = read_native14_proprio_from_sense(&sense, &proprio).to_vec();
                    p.extend_from_slice(&[0.0, 0.0, 0.0]);
                    proprio = p;
                }
                ImageWamActionSpace::AlohaRetarget => {}
            }
            instruction
        } else {
            cfg.prompt.clone()
        };
        let (head_q, wrist_q) = match cfg.action_space {
            ImageWamActionSpace::Native14
            | ImageWamActionSpace::Native17
            | ImageWamActionSpace::Native17P14 => (
                "/camera/head.png?w=320&h=240",
                (
                    "/camera/left_wrist.png?w=240&h=180",
                    "/camera/right_wrist.png?w=240&h=180",
                ),
            ),
            ImageWamActionSpace::AlohaRetarget => (
                "/camera/head.png?w=256&h=192",
                ("/camera/left_wrist.png?w=256&h=192", "/camera/right_wrist.png?w=256&h=192"),
            ),
        };
        let head_png = http_bytes(&cfg.arena_url, head_q)
            .map_err(|e| format!("Cycle {cycle} head camera failed: {e}"))?;
        let lw_png = http_bytes(&cfg.arena_url, wrist_q.0)
            .map_err(|e| format!("Cycle {cycle} left_wrist camera failed: {e}"))?;
        let rw_png = http_bytes(&cfg.arena_url, wrist_q.1)
            .map_err(|e| format!("Cycle {cycle} right_wrist camera failed: {e}"))?;

        if cycle == 0 {
            if let Some(ref rd) = run_dir {
                fs::write(rd.join("keyframes/head_start.png"), &head_png)
                    .map_err(|e| format!("Save initial head frame: {e}"))?;
            }
        }

        // Call ImageWAM policy (with optional ADR 0004 Stage-2A Best-of-K safety selection)
        let mut best_pred: Option<PredictActionResponse> = None;
        let mut best_cost = f64::INFINITY;
        let chunk_start = Instant::now();
        let mut candidate_infer_ms = Vec::new();
        let mut candidate_roundtrip_ms = Vec::new();
        for cand_idx in 0..best_of_k {
            let cand_seed = cfg
                .seed
                .wrapping_add((cycle as u64).wrapping_mul(100))
                .wrapping_add(cand_idx as u64);
            let cand = wam.predict_action(&PredictActionRequest {
                model: cfg.model.clone(),
                checkpoint_sha256: served_checkpoint.clone(),
                prompt: prompt.clone(),
                proprio: proprio.clone(),
                head_png: head_png.clone(),
                left_wrist_png: lw_png.clone(),
                right_wrist_png: rw_png.clone(),
                steps: cfg.flow_steps,
                seed: cand_seed,
            })?;
            if panel && cand.actions.len() != 16 {
                return Err("Evaluation requires a full 16-action prediction".into());
            }
            if !cand.infer_ms.is_finite() || cand.infer_ms < 0.0 {
                return Err("Invalid inference timing".into());
            }
            if cycle == 0 && cand_idx == 0 {
                served_checkpoint = cand.checkpoint_sha256.clone();
            } else if cand.checkpoint_sha256 != served_checkpoint {
                return Err("Policy checkpoint changed during rollout".into());
            }
            candidate_infer_ms.push(cand.infer_ms);
            candidate_roundtrip_ms.push(cand.roundtrip_ms);
            let cost = if best_of_k > 1 && cfg.action_space != ImageWamActionSpace::AlohaRetarget {
                score_native_chunk_safety(&proprio, &cand.actions)
            } else {
                0.0
            };
            if best_pred.is_none() || cost < best_cost {
                best_cost = cost;
                best_pred = Some(cand);
            }
        }
        let pred = best_pred.ok_or_else(|| format!("Cycle {cycle}: no prediction returned"))?;
        let chunk_ms = chunk_latency_ms(chunk_start.elapsed(), &candidate_infer_ms)
            .max(candidate_roundtrip_ms.iter().sum::<f64>());
        backbone = pred.backbone.clone();
        transport = pred.transport.clone();

        let n_exec = cfg.exec_horizon.min(pred.actions.len());
        let first_act14 = clamp_native14_action(&pred.actions[0]);
        let mut last_aloha = first_act14;
        let mut last_base_vel: Option<[f64; 3]> = None;
        let mut last_ik_err = BTreeMap::new();
        let mut last_cmd = if cfg.action_space == ImageWamActionSpace::AlohaRetarget {
            let mut a0 = [0.0; 14];
            a0.copy_from_slice(&pred.actions[0][..14]);
            cfg.workspace.retarget_step(&a0)
        } else {
            RetargetedNanoCmd {
                left_xyz: [first_act14[0], first_act14[1], first_act14[2]],
                right_xyz: [first_act14[6], first_act14[7], first_act14[8]],
                left_grip: first_act14[5],
                right_grip: first_act14[11],
                left_roll: first_act14[4],
                right_roll: first_act14[10],
            }
        };

        for step_idx in 0..n_exec {
            let a = &pred.actions[step_idx];
            let mut joint_map = serde_json::Map::new();
            match cfg.action_space {
                ImageWamActionSpace::Native17 | ImageWamActionSpace::Native17P14 => {
                    let clamped = clamp_native17_action(a);
                    for (j, name) in CANONICAL_BIMANUAL_JOINTS.iter().enumerate() {
                        joint_map.insert((*name).to_owned(), json!(clamped[j]));
                    }
                    let gain = if cfg.base_vel_gain.is_finite() && cfg.base_vel_gain > 0.0 {
                        cfg.base_vel_gain
                    } else {
                        1.0
                    };
                    let speed_cmd = (clamped[14] * gain)
                        .clamp(NATIVE17_BASE_VEL_LIMITS[0].0, NATIVE17_BASE_VEL_LIMITS[0].1);
                    let strafe_cmd = if cfg.zero_strafe {
                        0.0
                    } else {
                        (clamped[15] * gain)
                            .clamp(NATIVE17_BASE_VEL_LIMITS[1].0, NATIVE17_BASE_VEL_LIMITS[1].1)
                    };
                    let turn_cmd = clamped[16]
                        .clamp(NATIVE17_BASE_VEL_LIMITS[2].0, NATIVE17_BASE_VEL_LIMITS[2].1);
                    last_cmd = RetargetedNanoCmd {
                        left_xyz: [clamped[0], clamped[1], clamped[2]],
                        right_xyz: [clamped[6], clamped[7], clamped[8]],
                        left_grip: clamped[5],
                        right_grip: clamped[11],
                        left_roll: clamped[4],
                        right_roll: clamped[10],
                    };
                    last_aloha.copy_from_slice(&clamped[..14]);
                    last_base_vel = Some([speed_cmd, strafe_cmd, turn_cmd]);
                    let wb_req = json!({
                        "values": Value::Object(joint_map),
                        "speed_m_s": speed_cmd,
                        "strafe_m_s": strafe_cmd,
                        "turn_rad_s": turn_cmd,
                        "steps": cfg.sim_steps_per_action,
                    });
                    tick = command_tick(&cfg.arena_url, "/act/whole_body", &wb_req, tick).map_err(|e| {
                        format!("Cycle {cycle}, action {step_idx}, {total_actions_exec} executed: {e}")
                    })?;
                    total_actions_exec += 1;
                    continue;
                }
                ImageWamActionSpace::Native14 => {
                    let clamped = clamp_native14_action(a);
                    for (j, name) in CANONICAL_BIMANUAL_JOINTS.iter().enumerate() {
                        joint_map.insert((*name).to_owned(), json!(clamped[j]));
                    }
                    last_cmd = RetargetedNanoCmd {
                        left_xyz: [clamped[0], clamped[1], clamped[2]],
                        right_xyz: [clamped[6], clamped[7], clamped[8]],
                        left_grip: clamped[5],
                        right_grip: clamped[11],
                        left_roll: clamped[4],
                        right_roll: clamped[10],
                    };
                    last_aloha = clamped;
                    let act_req = json!({
                        "values": Value::Object(joint_map),
                        "steps": cfg.sim_steps_per_action,
                        "settle_steps": 0
                    });
                    tick = command_tick(&cfg.arena_url, "/act/joint", &act_req, tick).map_err(|e| {
                        format!("Cycle {cycle}, action {step_idx}, {total_actions_exec} executed: {e}")
                    })?;
                    total_actions_exec += 1;
                    continue;
                }
                ImageWamActionSpace::AlohaRetarget => {
                    let mut a14 = [0.0; 14];
                    a14.copy_from_slice(&a[..14]);
                    let cmd = cfg.workspace.retarget_step(&a14);
                    joint_map.insert("head_pan_joint".to_owned(), json!(0.0));
                    joint_map.insert("head_tilt_joint".to_owned(), json!(cfg.head_tilt_rad));
                    let ik_req = if cfg.workspace.dual_arm_ik {
                        json!({
                            "left":  { "target_xyz": cmd.left_xyz,  "mode": "free", "roll_rad": cmd.left_roll },
                            "right": { "target_xyz": cmd.right_xyz, "mode": "free", "roll_rad": cmd.right_roll }
                        })
                    } else {
                        json!({"target_xyz":cmd.left_xyz,"mode":"down"})
                    };
                    let ik = solve_joints(&cfg.arena_url, &ik_req, cfg.workspace.dual_arm_ik)
                        .map_err(|e| {
                            format!(
                                "Cycle {cycle}, action {step_idx}, {total_actions_exec} executed: {e}"
                            )
                        })?;
                    joint_map.extend(ik["values"].as_object().unwrap().clone());
                    last_ik_err.clear();
                    if let Some(errs) = ik["errors_m"].as_object() {
                        for (name, error) in errs {
                            if let Some(metres) = error.as_f64() {
                                last_ik_err.insert(name.clone(), metres);
                            }
                        }
                    }
                    if !cfg.workspace.dual_arm_ik {
                        if let Some(e) = ik["error_m"].as_f64() {
                            last_ik_err.insert("left".to_owned(), e);
                        }
                        let r_j1 =
                            (-(a14[7] - cfg.workspace.aloha_ref_state[7]) * 0.8).clamp(-1.2, 1.2);
                        let r_j2 =
                            (0.28 + (a14[8] - cfg.workspace.aloha_ref_state[8]) * 0.7).clamp(-2.0, 2.0);
                        let r_j3 = (-1.10 - (a14[9] - cfg.workspace.aloha_ref_state[9]) * 0.7)
                            .clamp(-2.2, 2.2);
                        let r_j4 = (0.80 + (a14[11] - cfg.workspace.aloha_ref_state[11]) * 0.7)
                            .clamp(-1.8, 1.8);
                        joint_map.insert("right_j1_yaw".to_owned(), json!(r_j1));
                        joint_map.insert("right_j2_pitch".to_owned(), json!(r_j2));
                        joint_map.insert("right_j3_pitch".to_owned(), json!(r_j3));
                        joint_map.insert("right_j4_pitch".to_owned(), json!(r_j4));
                        joint_map.insert("right_j5_roll".to_owned(), json!(cmd.right_roll));
                    }
                    joint_map.insert("left_j6_gripper".to_owned(), json!(cmd.left_grip));
                    joint_map.insert("right_j6_gripper".to_owned(), json!(cmd.right_grip));
                    last_cmd = cmd;
                    last_aloha = a14;
                    let act_req = json!({
                        "values": Value::Object(joint_map),
                        "steps": cfg.sim_steps_per_action,
                        "settle_steps": 2
                    });
                    tick = command_tick(&cfg.arena_url, "/act/joint", &act_req, tick).map_err(|e| {
                        format!("Cycle {cycle}, action {step_idx}, {total_actions_exec} executed: {e}")
                    })?;
                    total_actions_exec += 1;
                }
            }
        }

        // Closed-loop proprio update from live simulator `/sense`
        if let Ok(sense) = http_json_timeout(&cfg.arena_url, "GET", "/sense", None, 15) {
            proprio = match cfg.action_space {
                ImageWamActionSpace::AlohaRetarget => cfg
                    .workspace
                    .update_aloha_proprio_from_sense(&last_aloha, &sense)
                    .to_vec(),
                ImageWamActionSpace::Native14 | ImageWamActionSpace::Native17P14 => {
                    read_native14_proprio_from_sense(&sense, &last_aloha).to_vec()
                }
                ImageWamActionSpace::Native17 => {
                    let mut p = read_native14_proprio_from_sense(&sense, &last_aloha).to_vec();
                    let bv = last_base_vel.unwrap_or([0.0; 3]);
                    p.extend_from_slice(&bv);
                    p
                }
            };
        } else {
            proprio = last_aloha.to_vec();
            if cfg.action_space == ImageWamActionSpace::Native17 {
                proprio.extend_from_slice(&last_base_vel.unwrap_or([0.0; 3]));
            }
        }

        println!(
            "  [cycle {:02}/{}] {} ({}) infer={:.1}ms rt={:.1}ms L=({:.3},{:.3},{:.3}) g={:.2} R=({:.3},{:.3},{:.3}) g={:.2}",
            cycle + 1,
            cfg.replan_cycles,
            pred.transport,
            cfg.action_space.as_str(),
            pred.infer_ms,
            pred.roundtrip_ms,
            last_cmd.left_xyz[0],
            last_cmd.left_xyz[1],
            last_cmd.left_xyz[2],
            last_cmd.left_grip,
            last_cmd.right_xyz[0],
            last_cmd.right_xyz[1],
            last_cmd.right_xyz[2],
            last_cmd.right_grip,
        );

        chunks_log.push(ImageWamChunkLog {
            cycle,
            model: pred.model,
            checkpoint_sha256: pred.checkpoint_sha256,
            prompt: prompt.clone(),
            roundtrip_ms: candidate_roundtrip_ms.iter().sum(),
            candidate_infer_ms,
            candidate_roundtrip_ms,
            transport: pred.transport,
            oasp_task_id: pred.oasp_task_id,
            infer_ms: chunk_ms,
            first_action_aloha: first_act14,
            last_exec_aloha: last_aloha,
            target_left_xyz: last_cmd.left_xyz,
            target_right_xyz: last_cmd.right_xyz,
            target_left_grip: last_cmd.left_grip,
            target_right_grip: last_cmd.right_grip,
            last_base_vel,
            ik_errors: last_ik_err,
            best_of_k_candidates: best_of_k,
            selected_safety_cost: if best_of_k > 1 { Some(best_cost) } else { None },
        });
    }

    // Standard public and sealed panel tasks share the reference judge.
    // Standalone cloth and custom rollouts keep their own predicate sets.
    let (judge, subgoals, judge_passed) =
        if !is_mujoco && crate::eval_panel::STANDARD_SCENARIOS.contains(&scenario_id.as_str()) {
            let (verdict, metrics) =
                crate::eval_panel::judge::settle_and_judge(&cfg.arena_url, sc_doc, Some(tick))?;
            let passed = metrics.binary_passed;
            (verdict, metrics, Some(passed))
        } else {
            tick = command_tick(&cfg.arena_url, "/act/step", &json!({"steps":50}), tick)?;
            let predicates = sc_doc
                .get("judge_predicates")
                .filter(|v| v.is_array())
                .or_else(|| sc_doc.get("judge_checks"))
                .cloned()
                .unwrap_or(Value::Null);
            let req = json!({"predicates": predicates, "checks":predicates});
            let result = arena_post(&cfg.arena_url, "/debug/judge", &req, 30).and_then(|j| {
                crate::eval_panel::judge::validate_checks(&j, &predicates, tick)?;
                if !j["eval"]["contacts"].is_object()
                    || !j["eval"]["wheel_guard"]["peak_tilt_deg"]
                        .as_f64()
                        .is_some_and(|v| v >= 0.)
                {
                    return Err("Missing measured safety fields".into());
                }
                Ok(j)
            });
            let judge = result.unwrap_or_else(|err| json!({"available":false,"error":err}));
            let metrics = extract_subgoal_metrics(&judge);
            let passed = judge["passed"].as_bool().map(|_| metrics.binary_passed);
            (judge, metrics, passed)
        };
    let sim_ticks = judge["tick"].as_u64().unwrap_or(tick);
    let wall_time_s = t_ep.elapsed().as_secs_f64();

    let n_c = chunks_log.len().max(1) as f64;
    let avg_infer_ms = chunks_log.iter().map(|c| c.infer_ms).sum::<f64>() / n_c;
    let avg_roundtrip_ms = chunks_log.iter().map(|c| c.roundtrip_ms).sum::<f64>() / n_c;
    let min_infer_ms = chunks_log
        .iter()
        .map(|c| c.infer_ms)
        .fold(f64::INFINITY, f64::min);
    let max_infer_ms = chunks_log
        .iter()
        .map(|c| c.infer_ms)
        .fold(0.0f64, f64::max);

    // 7. Stop recording & write Evidence 2x2 replay metadata
    let mut published_str = None;
    if let (Some(recorder), Some(rd), Some(dest)) = (recorder, run_dir, destination) {
        let (n_gpu_frames, video_fps) = recorder.finish()?;

        // Some simulator backends omit optional views. Once captured, a
        // frame must be persisted before the staged directory can be published.
        for camera in ["observer", "head", "topdown"] {
            let path = format!("/camera/{camera}.png?w=256&h=192");
            if let Ok(frame) = http_bytes(&cfg.arena_url, &path) {
                fs::write(rd.join(format!("keyframes/{camera}_final.png")), &frame)
                    .map_err(|e| format!("Save final {camera} frame: {e}"))?;
                if camera == "observer" {
                    fs::write(rd.join("frame.png"), frame)
                        .map_err(|e| format!("Save replay thumbnail: {e}"))?;
                }
            }
        }

        let gate_doc = json!({
            "trials_requested": 1,
            "trials_executed": usize::from(judge_passed.is_some()),
            "passed_count": usize::from(judge_passed==Some(true)),
            "pass_rate": judge_passed.map(|passed| if passed {1.0} else {0.0}),
            "gate_ratio": 0.8,
            "min_required_passes": 1,
            "gate_passed": judge_passed,
            "early_stopped": false
        });
        let save = |name: &str, doc: &Value| -> Result<(), String> {
            let bytes = serde_json::to_vec_pretty(doc).map_err(|err| err.to_string())?;
            fs::write(rd.join(name), bytes).map_err(|err| format!("Save {name}: {err}"))
        };
        save("gate_report.json", &gate_doc)?;
        let result_doc = json!({
            "kind": "dora-gate",
            "robot": "Nano",
            "scenario_id": scenario_id,
            "scenario_title": format!("{scenario_title} · ImageWAM ({})", cfg.model),
            "title": format!("{scenario_title} · ImageWAM ({})", cfg.model),
            "outer_agent": format!("imagewam-oasp:{}", cfg.model),
            "runtime": format!("{} + {} ({})", if is_mujoco { "mujoco-3.11" } else { "nexus-3d" }, cfg.model, transport),
            "task_success": judge_passed,
            "passed": judge_passed,
            "outcome": match judge_passed {Some(true)=>"Gate Passed",Some(false)=>"Gate Failed",None=>"Judge unavailable"},
            "judge_available":judge_passed.is_some(),
            "judge_error":judge["error"],
            "checks":judge["checks"],
            "peak_tilt_deg":judge["eval"]["wheel_guard"]["peak_tilt_deg"],
            "contacts_count":judge["eval"]["contacts"].as_object().map(|c|c.len()),
            "seed":cfg.seed,
            "steps": sim_ticks,
            "physics_ticks": sim_ticks,
            "sim_time_s": judge["sim_time_s"].as_f64().unwrap_or((sim_ticks as f64) * 0.01),
            "wall_time_s": (wall_time_s * 100.0).round() / 100.0,
            "video_trace": n_gpu_frames > 0,
            "gpu_trace": n_gpu_frames > 0,
            "gpu_frames": n_gpu_frames,
            "video_frames": n_gpu_frames,
            "video_fps": video_fps,
            "recording": true,
            "gate": gate_doc,
            "judge": judge,
            "imagewam": {
                "model": chunks_log[0].model,
                "checkpoint_sha256": served_checkpoint,
                "backbone": backbone,
                "transport": transport,
                "action_space": cfg.action_space.as_str(),
                "best_of_k": best_of_k,
                "cycles": chunks_log.len(),
                "actions_executed": total_actions_exec,
                "avg_infer_ms": (avg_infer_ms * 10.0).round() / 10.0,
                "avg_roundtrip_ms": (avg_roundtrip_ms * 10.0).round() / 10.0,
                "flow_steps": cfg.flow_steps,
                "zero_shot_cross_embodiment": cfg.action_space == ImageWamActionSpace::AlohaRetarget
            },
            "subgoals": subgoals
        });
        save(
            "imagewam_trace.json",
            &serde_json::to_value(&chunks_log).map_err(|e| e.to_string())?,
        )?;
        save("result.json", &result_doc)?;
        fs::rename(rd, &dest).map_err(|e| format!("Publish replay: {e}"))?;
        published_str = Some(dest.to_string_lossy().into_owned());
    }

    Ok(ImageWamRolloutSummary {
        model: chunks_log[0].model.clone(),
        checkpoint_sha256: served_checkpoint,
        backbone,
        transport,
        action_space: cfg.action_space.as_str().to_owned(),
        scenario_id,
        prompt: cfg.prompt.clone(),
        cycles_executed: chunks_log.len(),
        actions_executed: total_actions_exec,
        avg_infer_ms,
        avg_roundtrip_ms,
        min_infer_ms: if min_infer_ms.is_finite() { min_infer_ms } else { 0.0 },
        max_infer_ms,
        wall_time_s,
        sim_ticks,
        judge_passed,
        subgoals,
        judge,
        published_run_dir: published_str,
        chunks: chunks_log,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_must_come_from_the_server_and_match_every_prediction() {
        let pin = "a".repeat(64);
        let valid = json!({"model":"loaded","checkpoint_sha256":pin});
        assert_eq!(
            served_identity(&valid, "loaded", Some(&pin)).unwrap().1,
            Some(pin.clone())
        );
        assert!(served_identity(&valid, "requested", None).is_err());
        assert!(served_identity(&json!({}), "requested", None).is_err());
        assert!(served_identity(&json!({"model":"loaded"}), "loaded", Some(&pin)).is_err());
        assert!(served_identity(&valid, "loaded", Some(&"b".repeat(64))).is_err());
    }

    #[test]
    fn latency_accounts_for_transport_and_every_candidate() {
        assert_eq!(
            chunk_latency_ms(Duration::from_millis(42), &[520., 540., 560.]),
            1620.
        );
        assert_eq!(
            chunk_latency_ms(Duration::from_millis(1770), &[520., 540., 560.]),
            1770.
        );
    }

    #[test]
    fn commands_need_complete_ik_and_a_new_acknowledged_tick() {
        let mut ik = json!({"values":{}});
        for side in ["left", "right"] {
            for joint in ["j1_yaw", "j2_pitch", "j3_pitch", "j4_pitch", "j5_roll"] {
                ik["values"][format!("{side}_{joint}")] = json!(0.1);
            }
            assert!(validate_solution(&ik, false).is_ok());
            assert_eq!(validate_solution(&ik, true).is_ok(), side == "right");
        }
        ik["values"]["left_j4_pitch"] = Value::Null;
        assert!(validate_solution(&ik, false).is_err());
        for reply in [
            json!({"tick":12}),
            json!({"ok":false,"tick":12}),
            json!({"ok":true,"tick":10}),
            json!({"ok":true}),
        ] {
            assert!(confirmed_tick("joint", &reply, 10).is_err());
        }
        assert_eq!(
            confirmed_tick("joint", &json!({"ok":true,"tick":12}), 10).unwrap(),
            12
        );
        assert!(parse_action_matrix(&json!([])).is_err());
        assert!(parse_action_matrix(&json!([vec![0.0; 15]])).is_err());
    }

    #[test]
    fn publishing_requires_decodable_poses_and_matching_measurement_clock() {
        let frame = json!({"tick":42,"step":42,"base_pos":[0,0,0],"base_quat":[0,0,0,1],
            "link_poses":[["base_link",[0,0,0],[0,0,0,1]]]});
        let mut replay = json!({"robot":"Nano","frames":[frame]});
        let rec = json!({"samples":[{"step":42}]});
        assert!(usable_frames(&replay, &rec));
        assert!(!usable_frames(&replay, &json!({"samples":[{"step":43}]})));
        replay["frames"][0]["link_poses"] = json!([]);
        assert!(!usable_frames(&replay, &rec));
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn piper_fk_is_symmetric_and_reasonable() {
        let l = piper_arm_fk(&ALOHA_MEAN_STATE[0..6], true);
        let r = piper_arm_fk(&ALOHA_MEAN_STATE[7..13], false);
        assert!(l[0] > 0.45 && l[0] < 0.70, "left x={}", l[0]);
        assert!(r[0] > 0.45 && r[0] < 0.70, "right x={}", r[0]);
        assert!(l[1] > 0.05 && r[1] < -0.05, "left y={}, right y={}", l[1], r[1]);
        assert!((l[2] - r[2]).abs() < 0.05, "z symmetry l={}, r={}", l[2], r[2]);
    }

    #[test]
    fn retargeting_stays_within_workbench_bounds() {
        let ws = AlohaNanoWorkspace::bimanual_workbench(0.0, 0.260);
        let cmd = ws.retarget_step(&ALOHA_MEAN_STATE);
        assert!((cmd.left_xyz[0] - ws.left_anchor_xyz[0]).abs() < 1e-9);
        assert!((cmd.right_xyz[1] - ws.right_anchor_xyz[1]).abs() < 1e-9);
        // Extreme joint excursions stay safely clamped inside Nano workspace
        let extreme = [2.5, 2.8, 2.5, 0.0, 1.0, 3.0, 0.0, -2.5, 0.1, 0.1, 0.0, -1.0, -3.0, 1.0];
        let c2 = ws.retarget_step(&extreme);
        assert!(c2.left_xyz[0] >= ws.x_bounds[0] && c2.left_xyz[0] <= ws.x_bounds[1]);
        assert!(c2.left_xyz[2] >= ws.z_bounds[0] && c2.left_xyz[2] <= ws.z_bounds[1]);
        assert!((c2.left_grip - NANO_GRIP_PINCH).abs() < 1e-6);
        assert!((c2.right_grip - NANO_GRIP_OPEN).abs() < 1e-6);
    }

    #[test]
    fn native14_passthrough_clamps_limits_and_scores_smooth_chunks_better() {
        assert_eq!(
            ImageWamActionSpace::parse("native14").unwrap(),
            ImageWamActionSpace::Native14
        );
        let raw = [
            -5.0,
            0.5,
            -1.0,
            0.8,
            0.0,
            1.5,
            0.1,
            0.2,
            -0.5,
            0.4,
            0.0,
            -1.0,
            4.0,
            f64::NAN,
        ];
        let clamped = clamp_native14_action(&raw);
        assert!((clamped[0] - (-2.61)).abs() < 1e-9);
        assert!((clamped[5] - 0.87).abs() < 1e-9);
        assert!((clamped[11] - (-0.299)).abs() < 1e-9);
        assert!((clamped[12] - 2.61).abs() < 1e-9);
        assert_eq!(clamped[13], 0.0);

        let cur = [0.0; 14];
        let smooth = [[0.02; 14], [0.04; 14], [0.06; 14]];
        let jerky = [[0.9; 14], [-0.9; 14], [3.5; 14]];
        assert!(score_native14_chunk_safety(&cur, &smooth) < score_native14_chunk_safety(&cur, &jerky));

        let sense = json!({
            "encoders_by_name": {
                "left_j1_yaw": -0.45,
                "right_j6_gripper": 0.42,
                "head_tilt_joint": 0.55
            }
        });
        let read = read_native14_proprio_from_sense(&sense, &cur);
        assert!((read[0] - (-0.45)).abs() < 1e-9);
        assert!((read[11] - 0.42).abs() < 1e-9);
        assert!((read[13] - 0.55).abs() < 1e-9);
    }
}
