//! System-2 Embodied Vision-Language Brain (`PAT-orchestrator` 27B / OpenAI-compatible VLM).
//!
//! Uses ONLY real onboard camera PNGs (`/camera/head.png`, `/camera/left_wrist.png`,
//! `/camera/right_wrist.png`) — ZERO `/debug/*` access — and speaks the exact native
//! `VoLoAgent` / `PAT-orchestrator` prompt contract (`DECOMPOSE_SHARED_PROMPT_VLABENCH` and
//! `CHECK_DONE_SHARED_PROMPT_VLABENCH`, BEFORE vs NOW image comparison with JSON-only output).

use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::http::{http_request, parse_host_port};
use crate::imagewam_client::base64_encode;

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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PatBrainCallLog {
    pub stage: String,
    pub query_kind: String,
    pub goal: String,
    pub model: String,
    pub latency_ms: f64,
    pub raw_reply: String,
    pub parsed_done: Option<bool>,
    pub parsed_subgoals: Option<Vec<String>>,
    pub error: Option<String>,
}

pub struct PatBrainClient {
    base_url: String,
    chat_path: String,
    model: String,
    bearer_token: Option<String>,
    pub calls: Vec<PatBrainCallLog>,
}

impl PatBrainClient {
    pub fn new(endpoint: &str, model: &str, bearer_token: Option<String>) -> Self {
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
            base_url,
            chat_path,
            model: model.trim().to_owned(),
            bearer_token,
            calls: Vec::new(),
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn endpoint_summary(&self) -> String {
        format!("{}{}", self.base_url, self.chat_path)
    }

    fn post_chat_json(&self, body: &Value, timeout_s: u64) -> Result<Value, String> {
        let payload = serde_json::to_vec(body).map_err(|e| format!("encode PAT req: {e}"))?;
        let mut last_err = String::new();
        for attempt in 0..2 {
            let res = if let Some(tok) = &self.bearer_token {
                post_json_with_bearer(&self.base_url, &self.chat_path, &payload, tok, timeout_s)
            } else {
                http_request(&self.base_url, "POST", &self.chat_path, Some(&payload), timeout_s)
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
                std::thread::sleep(std::time::Duration::from_millis(400));
            }
        }
        Err(last_err)
    }

    fn chat_completion(
        &self,
        system_prompt: &str,
        user_content: Value,
        max_tokens: u32,
    ) -> Result<(String, f64), String> {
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
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let text = resp["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_owned();
        if text.is_empty() {
            return Err(format!("PAT returned empty content: {}", resp));
        }
        Ok((text, ms))
    }

    /// Initial visual task decomposition on the starting head-camera frame.
    pub fn decompose_task(&mut self, head_png: &[u8], instruction: &str) -> Result<Vec<String>, String> {
        let img_url = format!("data:image/png;base64,{}", base64_encode(head_png));
        let content = json!([
            { "type": "image_url", "image_url": { "url": img_url } },
            { "type": "text", "text": format!("Task instruction: {instruction}") }
        ]);
        match self.chat_completion(PAT_DECOMPOSE_SYSTEM_PROMPT, content, 320) {
            Ok((raw, latency_ms)) => {
                let parsed = parse_pat_subgoals(&raw);
                self.calls.push(PatBrainCallLog {
                    stage: "episode_init".to_owned(),
                    query_kind: "decompose".to_owned(),
                    goal: instruction.chars().take(180).collect(),
                    model: self.model.clone(),
                    latency_ms,
                    raw_reply: raw.clone(),
                    parsed_done: None,
                    parsed_subgoals: parsed.clone(),
                    error: if parsed.is_none() {
                        Some("Could not parse subgoals JSON".to_owned())
                    } else {
                        None
                    },
                });
                parsed.ok_or_else(|| format!("PAT decompose JSON parse failed: {raw}"))
            }
            Err(e) => {
                self.calls.push(PatBrainCallLog {
                    stage: "episode_init".to_owned(),
                    query_kind: "decompose".to_owned(),
                    goal: instruction.chars().take(180).collect(),
                    model: self.model.clone(),
                    latency_ms: 0.0,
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
            Ok((raw, latency_ms)) => {
                let parsed = parse_pat_done(&raw);
                self.calls.push(PatBrainCallLog {
                    stage: stage.to_owned(),
                    query_kind: "verify_before_now".to_owned(),
                    goal: step_goal.to_owned(),
                    model: self.model.clone(),
                    latency_ms,
                    raw_reply: raw.clone(),
                    parsed_done: parsed,
                    parsed_subgoals: None,
                    error: if parsed.is_none() {
                        Some("Could not parse done JSON".to_owned())
                    } else {
                        None
                    },
                });
                parsed.ok_or_else(|| format!("PAT verify JSON parse failed: {raw}"))
            }
            Err(e) => {
                self.calls.push(PatBrainCallLog {
                    stage: stage.to_owned(),
                    query_kind: "verify_before_now".to_owned(),
                    goal: step_goal.to_owned(),
                    model: self.model.clone(),
                    latency_ms: 0.0,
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
            Ok((raw, latency_ms)) => {
                let parsed = parse_pat_done(&raw);
                self.calls.push(PatBrainCallLog {
                    stage: stage.to_owned(),
                    query_kind: "verify_held".to_owned(),
                    goal,
                    model: self.model.clone(),
                    latency_ms,
                    raw_reply: raw.clone(),
                    parsed_done: parsed,
                    parsed_subgoals: None,
                    error: if parsed.is_none() {
                        Some("Could not parse done JSON".to_owned())
                    } else {
                        None
                    },
                });
                parsed.ok_or_else(|| format!("PAT verify_held JSON parse failed: {raw}"))
            }
            Err(e) => {
                self.calls.push(PatBrainCallLog {
                    stage: stage.to_owned(),
                    query_kind: "verify_held".to_owned(),
                    goal,
                    model: self.model.clone(),
                    latency_ms: 0.0,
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
    use std::io::Write;
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Duration;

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
    // Strip optional `<think>...</think>` blocks if a model emits chain-of-thought.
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
}
