//! REUSE #2: `dorobot-org/dorobot` VLM/VLA Dora 1.1.0 Node Bridge (`dora_vlm_node.py`).
//!
//! Speaks the exact Dora 1.1.0 Arrow IPC wire contract of `dorobot.nodes.dora_vlm_node`
//! (`dorobot/model_runtime/dora_adapter.py` + `dorobot/dora/vlm_standalone.yml`):
//!   - Outbound `image`: `UInt8Array` flattened H×W×3 RGB8 with metadata
//!     `{camera_name: "head", encoding: "rgb8", height, width, channels: 3, timestamp_ms}`
//!   - Outbound `instruction`: `StringArray` JSON `{"request_id", "instruction"}`
//!   - Outbound `control_cmd`: `StringArray` JSON `{"cmd": "query_status"}`
//!   - Inbound `scene_understanding`: `StringArray` JSON validating `REQUIRED_VLM_FIELDS`
//!     (`summary`, `objects`, `obstacle_detected`, `suggested_action`)
//!   - Inbound `node_status`, `error_event`: tracked fail-closed for diagnostics & evidence.

use std::io::Cursor;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const REQUIRED_VLM_FIELDS: [&str; 4] = [
    "summary",
    "objects",
    "obstacle_detected",
    "suggested_action",
];

pub const DEFAULT_VLM_MANIFEST_REL: &str = "configs/models/vlm_qwen2_vl_2b_v1.json";

/// Decoded RGB8 image buffer ready for `dorobot.nodes.dora_vlm_node` (`image` port).
#[derive(Clone, Debug)]
pub struct Rgb8Frame {
    pub camera_name: String,
    pub width: u32,
    pub height: u32,
    pub channels: u32,
    pub timestamp_ms: f64,
    pub data: Vec<u8>,
}

/// Structured object entry extracted from `dora_vlm_node`'s `scene_understanding.objects`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct VlmObjectDetection {
    pub label: String,
    #[serde(default)]
    pub color_hint: Option<String>,
    #[serde(default)]
    pub confidence: f64,
    /// Optional normalized `[x1, y1, x2, y2]` in `[0.0, 1.0]`.
    #[serde(default)]
    pub bbox_norm: Option<[f64; 4]>,
    /// Optional metric hint in `base_link` if already localized.
    #[serde(default)]
    pub base_xy_m: Option<[f64; 2]>,
}

/// Validated `scene_understanding` output from `dorobot.nodes.dora_vlm_node`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VlmSceneUnderstanding {
    pub summary: String,
    pub objects: Vec<VlmObjectDetection>,
    pub obstacle_detected: bool,
    pub suggested_action: String,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub raw: Value,
}

pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs_f64() * 1000.0 * 1000.0).round() / 1000.0)
        .unwrap_or(0.0)
}

/// Pure-Rust PNG -> HWC RGB8 decoder (supports RGB, RGBA, Grayscale, Grayscale+Alpha)
/// so onboard `/camera/head.png` feeds directly into `dorobot.nodes.dora_vlm_node` with 0 Python.
pub fn decode_png_to_rgb8(png_bytes: &[u8], camera_name: &str) -> Result<Rgb8Frame, String> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG header decode failed: {e}"))?;
    let buf_len = reader
        .output_buffer_size()
        .ok_or_else(|| "PNG output_buffer_size overflow".to_owned())?;
    let mut buf = vec![0u8; buf_len];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("PNG frame decode failed: {e}"))?;
    let raw = &buf[..info.buffer_size()];
    let w = info.width;
    let h = info.height;
    let px_count = (w as usize) * (h as usize);
    let mut rgb = Vec::with_capacity(px_count * 3);

    match info.color_type {
        png::ColorType::Rgb => rgb.extend_from_slice(raw),
        png::ColorType::Rgba => {
            for px in raw.chunks_exact(4) {
                rgb.push(px[0]);
                rgb.push(px[1]);
                rgb.push(px[2]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in raw {
                rgb.push(g);
                rgb.push(g);
                rgb.push(g);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw.chunks_exact(2) {
                rgb.push(px[0]);
                rgb.push(px[0]);
                rgb.push(px[0]);
            }
        }
        other => {
            return Err(format!("Unsupported decoded PNG color type: {other:?}"));
        }
    }

    if rgb.len() != px_count * 3 {
        return Err(format!(
            "RGB8 size mismatch: expected {}, got {}",
            px_count * 3,
            rgb.len()
        ));
    }

    Ok(Rgb8Frame {
        camera_name: camera_name.to_owned(),
        width: w,
        height: h,
        channels: 3,
        timestamp_ms: now_ms(),
        data: rgb,
    })
}

/// Builds the exact `instruction` payload expected by `dorobot.nodes.dora_vlm_node`.
pub fn build_vlm_instruction_payload(request_id: &str, instruction: &str) -> Value {
    json!({
        "request_id": request_id,
        "instruction": instruction,
    })
}

/// Builds the exact `control_cmd` payload expected by `dorobot.nodes.dora_vlm_node`.
pub fn build_vlm_status_cmd() -> Value {
    json!({ "cmd": "query_status" })
}

/// Maps free-form semantic VLM labels (e.g. `"red sock"`, `"dark jeans"`, `"yellow toy box"`)
/// onto canonical color hints used for onboard RGB fusion when available.
pub fn infer_color_hint(label: &str) -> Option<String> {
    let lc = label.to_ascii_lowercase();
    for (kw, color) in [
        ("red", "red"),
        ("crimson", "red"),
        ("maroon", "red"),
        ("pink", "red"),
        ("green", "green"),
        ("lime", "green"),
        ("emerald", "green"),
        ("olive", "green"),
        ("blue", "blue"),
        ("navy", "blue"),
        ("indigo", "blue"),
        ("denim", "blue"),
        ("yellow", "yellow"),
        ("gold", "yellow"),
        ("amber", "yellow"),
        ("banana", "yellow"),
        ("cyan", "cyan"),
        ("teal", "cyan"),
        ("aqua", "cyan"),
        ("turquoise", "cyan"),
        ("purple", "purple"),
        ("violet", "purple"),
        ("magenta", "purple"),
        ("lavender", "purple"),
    ] {
        if lc.contains(kw) {
            return Some(color.to_owned());
        }
    }
    None
}

/// Validates and parses `dorobot.nodes.dora_vlm_node`'s `scene_understanding` JSON payload
/// against `REQUIRED_VLM_FIELDS` (`dorobot/model_runtime/runners.py::validate_vlm_output`).
pub fn parse_vlm_scene_understanding(val: &Value) -> Result<VlmSceneUnderstanding, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "VLM scene_understanding must be a JSON object".to_owned())?;
    for field in REQUIRED_VLM_FIELDS {
        if !obj.contains_key(field) {
            return Err(format!("VLM scene_understanding missing required field '{field}'"));
        }
    }
    let summary = obj["summary"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "VLM 'summary' must be a non-empty string".to_owned())?
        .to_owned();
    let obstacle_detected = obj["obstacle_detected"]
        .as_bool()
        .ok_or_else(|| "VLM 'obstacle_detected' must be a boolean".to_owned())?;
    let suggested_action = obj["suggested_action"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let raw_objs = obj["objects"]
        .as_array()
        .ok_or_else(|| "VLM 'objects' must be a JSON array".to_owned())?;

    let mut objects = Vec::with_capacity(raw_objs.len());
    for item in raw_objs {
        if let Some(s) = item.as_str() {
            objects.push(VlmObjectDetection {
                label: s.to_owned(),
                color_hint: infer_color_hint(s),
                confidence: 0.85,
                bbox_norm: None,
                base_xy_m: None,
            });
        } else if let Some(m) = item.as_object() {
            let label = m
                .get("label")
                .or_else(|| m.get("name"))
                .or_else(|| m.get("class"))
                .and_then(Value::as_str)
                .unwrap_or("object")
                .to_owned();
            let color_hint = m
                .get("color")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| infer_color_hint(&label));
            let confidence = m
                .get("confidence")
                .or_else(|| m.get("score"))
                .and_then(Value::as_f64)
                .unwrap_or(0.85);
            let bbox_norm = m.get("bbox").or_else(|| m.get("bbox_norm")).and_then(|b| {
                let a = b.as_array()?;
                if a.len() == 4 {
                    Some([
                        a[0].as_f64()?,
                        a[1].as_f64()?,
                        a[2].as_f64()?,
                        a[3].as_f64()?,
                    ])
                } else {
                    None
                }
            });
            let base_xy_m = m.get("base_xy_m").and_then(|b| {
                let a = b.as_array()?;
                if a.len() == 2 {
                    Some([a[0].as_f64()?, a[1].as_f64()?])
                } else {
                    None
                }
            });
            objects.push(VlmObjectDetection {
                label,
                color_hint,
                confidence,
                bbox_norm,
                base_xy_m,
            });
        }
    }

    Ok(VlmSceneUnderstanding {
        summary,
        objects,
        obstacle_detected,
        suggested_action,
        model_id: obj.get("model_id").and_then(Value::as_str).map(str::to_owned),
        request_id: obj
            .get("request_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        raw: val.clone(),
    })
}

/// Fuses `dorobot` VLM semantic detections (`scene_understanding`) into an onboard RGB
/// `/vision/detect` response (enriches detected cubes with open-vocabulary `vlm_label` &
/// preserves the full `vlm_scene_understanding` provenance record).
pub fn fuse_vlm_with_rgb_detection(
    rgb_det: &mut Value,
    vlm: &VlmSceneUnderstanding,
) {
    if let Some(m) = rgb_det.as_object_mut() {
        m.insert(
            "vlm_scene_understanding".to_owned(),
            json!({
                "summary": vlm.summary,
                "obstacle_detected": vlm.obstacle_detected,
                "suggested_action": vlm.suggested_action,
                "model_id": vlm.model_id,
                "request_id": vlm.request_id,
                "objects": vlm.objects,
            }),
        );
        if let Some(cubes) = m.get_mut("cubes").and_then(Value::as_object_mut) {
            for det in &vlm.objects {
                if let Some(color) = det.color_hint.as_deref() {
                    if let Some(entry) = cubes.get_mut(color).and_then(Value::as_object_mut) {
                        entry.insert("vlm_label".to_owned(), json!(det.label));
                        entry.insert("vlm_confidence".to_owned(), json!(det.confidence));
                    }
                }
            }
        }
    }
}

/// Offline contract-conformance VLM dry-run synthesizer (used ONLY when `--perception-mode vlm-dryrun`
/// or unit-testing the `dorobot.nodes.dora_vlm_node` wire protocol without a live Python/NPU VLM).
/// Inspects actual RGB8 image color statistics (never touches `/debug/*`!) and emits a schema-valid
/// `scene_understanding` matching `dorobot`'s `REQUIRED_VLM_FIELDS`.
pub fn synthesize_dryrun_vlm_understanding(
    frame: &Rgb8Frame,
    request_id: &str,
    instruction: &str,
) -> Value {
    let mut red_px = 0usize;
    let mut green_px = 0usize;
    let mut blue_px = 0usize;
    let mut yellow_px = 0usize;
    let mut cyan_px = 0usize;
    let mut purple_px = 0usize;

    for px in frame.data.chunks_exact(3) {
        let (r, g, b) = (px[0] as i32, px[1] as i32, px[2] as i32);
        if r > 150 && g < 90 && b < 90 {
            red_px += 1;
        } else if g > 140 && r < 95 && b < 95 {
            green_px += 1;
        } else if b > 145 && r < 95 && g < 110 {
            blue_px += 1;
        } else if r > 170 && g > 150 && b < 90 {
            yellow_px += 1;
        } else if g > 150 && b > 150 && r < 95 {
            cyan_px += 1;
        } else if r > 130 && b > 130 && g < 90 {
            purple_px += 1;
        }
    }

    let mut objects = Vec::new();
    for (name, color, count) in [
        ("red_item", "red", red_px),
        ("green_item", "green", green_px),
        ("blue_item", "blue", blue_px),
        ("yellow_item", "yellow", yellow_px),
        ("cyan_item", "cyan", cyan_px),
        ("purple_item", "purple", purple_px),
    ] {
        if count >= 24 {
            objects.push(json!({
                "label": name,
                "color": color,
                "confidence": 0.90,
                "pixel_count": count,
            }));
        }
    }

    json!({
        "request_id": request_id,
        "model_id": "qwen2_vl_2b_contract_dryrun",
        "backend": "dorobot-vlm-contract-dryrun",
        "summary": format!(
            "Observed {}x{} {} frame ({} salient objects) for instruction: {}",
            frame.width,
            frame.height,
            frame.camera_name,
            objects.len(),
            instruction.chars().take(80).collect::<String>()
        ),
        "objects": objects,
        "obstacle_detected": false,
        "suggested_action": if objects.is_empty() { "scan_workspace" } else { "approach_and_sort" },
    })
}

/// Renders the Dora 1.1.0 YAML node entry for `dorobot-org/dorobot`'s `dora_vlm_node.py`
/// matching `dorobot/dora/vlm_standalone.yml`.
pub fn render_dorobot_vlm_node_yaml(
    python_bin: &str,
    dorobot_repo: &Path,
    manifest_rel_or_abs: &str,
    log_dir: &Path,
    default_instruction: &str,
) -> String {
    let manifest = if Path::new(manifest_rel_or_abs).is_absolute() {
        manifest_rel_or_abs.to_owned()
    } else {
        dorobot_repo.join(manifest_rel_or_abs).display().to_string()
    };
    let escaped_instr = default_instruction.replace('"', "'");
    format!(
        r#"  - id: vlm_node
    path: {python_bin}
    args: -m dorobot.nodes.dora_vlm_node
    inputs:
      image: perception_node/vlm_image
      instruction: perception_node/vlm_instruction
      control_cmd: perception_node/vlm_control_cmd
      status_tick: dora/timer/millis/2000
    outputs:
      - scene_understanding
      - node_status
      - error_event
    env:
      PYTHONPATH: "{repo}"
      MODEL_MANIFEST: "{manifest}"
      LOG_DIR: "{log_dir}"
      DEFAULT_INSTRUCTION: "{escaped_instr}"
"#,
        repo = dorobot_repo.display(),
        log_dir = log_dir.display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            let mut pixels = Vec::with_capacity((w * h * 3) as usize);
            for _ in 0..(w * h) {
                pixels.extend_from_slice(&rgb);
            }
            writer.write_image_data(&pixels).unwrap();
        }
        out
    }

    #[test]
    fn decodes_png_and_validates_dorobot_vlm_contract() {
        let png_bytes = make_solid_png(16, 12, [220, 30, 30]);
        let frame = decode_png_to_rgb8(&png_bytes, "head").unwrap();
        assert_eq!(frame.width, 16);
        assert_eq!(frame.height, 12);
        assert_eq!(frame.channels, 3);
        assert_eq!(frame.data.len(), 16 * 12 * 3);

        let raw = synthesize_dryrun_vlm_understanding(&frame, "req-001", "sort red sock");
        let parsed = parse_vlm_scene_understanding(&raw).unwrap();
        assert!(!parsed.obstacle_detected);
        assert_eq!(parsed.objects.len(), 1);
        assert_eq!(parsed.objects[0].color_hint.as_deref(), Some("red"));

        let mut det = json!({
            "ok": true,
            "cubes": {
                "red": { "fused": { "base_xy_m": [0.31, 0.18] } }
            }
        });
        fuse_vlm_with_rgb_detection(&mut det, &parsed);
        assert_eq!(det["cubes"]["red"]["vlm_label"], "red_item");
        assert!(det["vlm_scene_understanding"]["summary"].is_string());
    }

    #[test]
    fn rejects_invalid_vlm_output_missing_required_fields() {
        let bad = json!({ "summary": "ok" });
        assert!(parse_vlm_scene_understanding(&bad).is_err());
    }
}
