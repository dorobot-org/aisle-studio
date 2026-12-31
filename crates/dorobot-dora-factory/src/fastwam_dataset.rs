//! 100% Pure-Rust LeRobot v2.1 / FastWAM (ImageWAM) Bimanual Dataset Writer & Shard Merger.
//!
//! Writes datasets directly readable by BOTH:
//!   - AISLE Studio's native `dorobot_studio_core::data::LeRobotDataset` player
//!   - FastWAM / ImageWAM (`FLUX.2-klein-base-4B` + Action DiT) PyTorch training on Ascend 910B1 / GPUs
//!
//! Zero Python scripts are required anywhere in the pipeline: raw RGB24 camera streams from
//! `nano_sim_server` (`cam_high`, `cam_left_wrist`, `cam_right_wrist`) are encoded in parallel
//! via ffmpeg to MP4. Source cleanup is deferred until the whole episode is published.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use arrow_array::builder::{FixedSizeListBuilder, Float32Builder};
use arrow_array::{Array, FixedSizeListArray, Float32Array, Float64Array, Int64Array, RecordBatch};
use arrow_schema::{DataType, Field, Schema};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ArrowWriter;
use parquet::file::properties::WriterProperties;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const CHUNK_SIZE: u64 = 1000;

/// Canonical 14-DoF bimanual Adora Nano joint ordering matching FastWAM / RoboTwin dual-arm heads:
/// `[left_j1..j6 (6), right_j1..j6 (6), head_pan, head_tilt (2)]`.
pub const CANONICAL_BIMANUAL_JOINTS: [&str; 14] = [
    "left_j1_yaw",
    "left_j2_pitch",
    "left_j3_pitch",
    "left_j4_pitch",
    "left_j5_roll",
    "left_j6_gripper",
    "right_j1_yaw",
    "right_j2_pitch",
    "right_j3_pitch",
    "right_j4_pitch",
    "right_j5_roll",
    "right_j6_gripper",
    "head_pan_joint",
    "head_tilt_joint",
];

pub const BASE_ODOM_NAMES: [&str; 3] = ["base_x_m", "base_y_m", "base_yaw_rad"];
pub const BASE_VEL_NAMES: [&str; 3] = ["base_vx_m_s", "base_vy_m_s", "base_omega_rad_s"];

pub const ONBOARD_CAMERA_KEYS: [&str; 3] = [
    "observation.images.cam_high",
    "observation.images.cam_left_wrist",
    "observation.images.cam_right_wrist",
];

fn chunk_dir(episode_index: u64) -> String {
    format!("chunk-{:03}", episode_index / CHUNK_SIZE)
}

fn episode_stem(episode_index: u64) -> String {
    format!("episode_{:06}", episode_index)
}

fn wrap_rad(a: f64) -> f64 {
    let pi = std::f64::consts::PI;
    (a + pi).rem_euclid(2.0 * pi) - pi
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EpisodeMetaEntry {
    pub episode_index: u64,
    pub tasks: Vec<String>,
    pub length: u64,
    #[serde(default)]
    pub active_frames: u64,
    #[serde(default)]
    pub scenario_id: String,
    #[serde(default)]
    pub seed: u64,
    #[serde(default)]
    pub domain_rand: bool,
    #[serde(default)]
    pub task_index: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppendedEpisodeSummary {
    pub episode_index: u64,
    pub length: u64,
    pub active_frames: u64,
    pub nonidle_ranges: Vec<[usize; 2]>,
    pub parquet_path: PathBuf,
    pub video_paths: BTreeMap<String, PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MergeSummary {
    pub total_episodes: u64,
    pub total_frames: u64,
    pub total_active_frames: u64,
    pub total_tasks: usize,
    pub dst_root: PathBuf,
}

/// Computes active (non-idle) frame intervals `[start, end)` for FastWAM / ImageWAM training.
/// Marks frame `t` active whenever any arm/head joint moves `> 2.5 mrad`, the base translates
/// `> 1.2 mm`, or the base rotates `> 3.0 mrad`, then dilates by `±4` frames and bridges gaps `<= 6`.
pub fn compute_nonidle_ranges(states: &[[f32; 14]], odoms: &[[f32; 3]]) -> Vec<[usize; 2]> {
    let n = states.len();
    if n == 0 {
        return Vec::new();
    }
    if n <= 12 {
        return vec![[0, n]];
    }

    let mut active = vec![false; n];
    for t in 0..(n - 1) {
        let mut max_dq = 0.0_f32;
        for j in 0..14 {
            let d = (states[t + 1][j] - states[t][j]).abs();
            if d > max_dq {
                max_dq = d;
            }
        }
        let dxy = if t + 1 < odoms.len() {
            ((odoms[t + 1][0] - odoms[t][0]) as f64).hypot((odoms[t + 1][1] - odoms[t][1]) as f64)
        } else {
            0.0
        };
        let dyaw = if t + 1 < odoms.len() {
            wrap_rad(odoms[t + 1][2] as f64 - odoms[t][2] as f64).abs()
        } else {
            0.0
        };
        if max_dq > 0.0025 || dxy > 0.0012 || dyaw > 0.0030 {
            active[t] = true;
            active[t + 1] = true;
        }
    }

    // Dilate active mask by ±4 frames (~0.2 s context at 20 Hz).
    let mut dilated = vec![false; n];
    for (i, &a) in active.iter().enumerate() {
        if a {
            let lo = i.saturating_sub(4);
            let hi = (i + 4).min(n - 1);
            for slot in &mut dilated[lo..=hi] {
                *slot = true;
            }
        }
    }

    // Extract contiguous intervals and bridge idle gaps <= 6 frames.
    let mut raw: Vec<[usize; 2]> = Vec::new();
    let mut i = 0;
    while i < n {
        if !dilated[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && dilated[i] {
            i += 1;
        }
        let end = i;
        if let Some(last) = raw.last_mut() {
            if start <= last[1] + 6 {
                last[1] = end;
                continue;
            }
        }
        raw.push([start, end]);
    }

    let filtered: Vec<[usize; 2]> = raw.into_iter().filter(|r| r[1] - r[0] >= 8).collect();
    if filtered.is_empty() {
        vec![[0, n]]
    } else {
        filtered
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoEncoder {
    X264,
    Mpeg4,
}

impl VideoEncoder {
    pub fn detect(ffmpeg: &Path) -> Result<Self, String> {
        let output = Command::new(ffmpeg)
            .args(["-hide_banner", "-encoders"])
            .output()
            .map_err(|err| format!("Cannot inspect {}: {err}", ffmpeg.display()))?;
        let list = String::from_utf8_lossy(&output.stdout);
        let has = |codec: &str| {
            output.status.success()
                && list
                    .lines()
                    .any(|line| line.split_whitespace().nth(1) == Some(codec))
        };
        if has("libx264") {
            Ok(Self::X264)
        } else if has("mpeg4") {
            Ok(Self::Mpeg4)
        } else {
            Err(format!(
                "{} needs a libx264 or mpeg4 video encoder",
                ffmpeg.display()
            ))
        }
    }

    fn codec(self) -> &'static str {
        match self {
            Self::X264 => "h264",
            Self::Mpeg4 => "mpeg4",
        }
    }
}

pub fn encode_rgb24_to_mp4(
    ffmpeg_bin: &Path,
    raw_rgb24: &Path,
    width: u32,
    height: u32,
    fps: f64,
    out_mp4: &Path,
) -> Result<(), String> {
    encode_with(
        VideoEncoder::detect(ffmpeg_bin)?,
        ffmpeg_bin,
        raw_rgb24,
        width,
        height,
        fps,
        out_mp4,
    )
}

fn encode_with(
    encoder: VideoEncoder,
    ffmpeg_bin: &Path,
    raw_rgb24: &Path,
    width: u32,
    height: u32,
    fps: f64,
    out_mp4: &Path,
) -> Result<(), String> {
    if !raw_rgb24.is_file() {
        return Err(format!("Missing raw RGB24 stream: {}", raw_rgb24.display()));
    }
    if let Some(parent) = out_mp4.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let size_arg = format!("{width}x{height}");
    let fps_arg = fps.to_string();
    let codec_args: &[&str] = match encoder {
        VideoEncoder::X264 => &["libx264", "-preset", "veryfast", "-crf", "20"],
        VideoEncoder::Mpeg4 => &["mpeg4", "-q:v", "2"],
    };
    let out = Command::new(ffmpeg_bin)
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pixel_format",
            "rgb24",
            "-video_size",
            &size_arg,
            "-framerate",
            &fps_arg,
            "-i",
            &raw_rgb24.to_string_lossy(),
            "-c:v",
        ])
        .args(codec_args)
        .args([
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
            &out_mp4.to_string_lossy(),
        ])
        .output()
        .map_err(|e| format!("Failed to spawn ffmpeg ({}): {e}", ffmpeg_bin.display()))?;
    if !out.status.success() {
        return Err(format!(
            "ffmpeg encode failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let meta = fs::metadata(out_mp4).map_err(|e| e.to_string())?;
    if meta.len() == 0 {
        return Err(format!("ffmpeg produced 0-byte MP4: {}", out_mp4.display()));
    }
    Ok(())
}

/// Read only the sample table, including the offsets into the media payload.
/// Our encoder writes one constant-rate video track in an unfragmented MP4.
fn verify_camera_video(
    path: &Path,
    dimensions: [u32; 2],
    fps: f64,
    codec: &str,
    frames: u64,
) -> Result<(), String> {
    use makepad_mp4_index::{locate_moov, parse_moov, VideoCodec, MAX_MOOV_BYTES};
    use std::io::{Read, Seek, SeekFrom};

    let invalid = |why: &str| format!("Invalid camera video {}: {why}", path.display());
    let mut file = File::open(path).map_err(|e| invalid(&e.to_string()))?;
    let size = file.metadata().map_err(|e| invalid(&e.to_string()))?.len();
    let mut read = |offset: u64, count: usize| {
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| e.to_string())?;
        (&mut file)
            .take(count as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        Ok(bytes)
    };
    let header = locate_moov(size, &mut read).map_err(|e| invalid(&e.to_string()))?;
    let remaining = size - header.offset;
    let length = header.size.unwrap_or(remaining);
    if length > remaining
        || length < header.header_len
        || length - header.header_len > MAX_MOOV_BYTES
    {
        return Err(invalid("invalid sample table extent"));
    }
    let table = read(
        header.offset + header.header_len,
        (length - header.header_len) as usize,
    )
    .map_err(|e| invalid(&e))?;
    let mut track = parse_moov(&table).map_err(|e| invalid(&e.to_string()))?;
    let actual = match &track.codec {
        VideoCodec::H264 { .. } => "h264",
        VideoCodec::Hevc { .. } => "hevc",
        VideoCodec::Other(tag) if tag == "mp4v" => "mpeg4",
        VideoCodec::Other(tag) => tag.as_str(),
    };
    if actual != codec
        || [track.width, track.height] != dimensions
        || track.samples.len() as u64 != frames
    {
        return Err(invalid(&format!(
            "expected {frames} {codec} frames at {}x{}, found {} {actual} frames at {}x{}",
            dimensions[0],
            dimensions[1],
            track.samples.len(),
            track.width,
            track.height
        )));
    }
    // H.264 can store frames in decode order. Compare presentation times and
    // duration with the requested cadence, allowing one tick of the MP4 clock.
    track.samples.sort_unstable_by_key(|s| s.pts_100ns);
    let tolerance = 1.0 / f64::from(track.timescale.max(1)) + 1e-7;
    let on_clock = |n: u64, pts: i64| (pts as f64 / 1e7 - n as f64 / fps).abs() <= tolerance;
    if !on_clock(frames, track.duration_100ns)
        || track.samples.iter().enumerate().any(|(i, s)| {
            s.size == 0
                || s.offset > size
                || u64::from(s.size) > size - s.offset
                || !on_clock(i as u64, s.pts_100ns)
        })
    {
        return Err(invalid(&format!(
            "incomplete samples or timing inconsistent with {fps} fps"
        )));
    }
    Ok(())
}

fn build_fixed_f32_list<const D: usize>(rows: &[[f32; D]]) -> FixedSizeListArray {
    let mut b = FixedSizeListBuilder::new(Float32Builder::new(), D as i32);
    for row in rows {
        for &v in row {
            b.values().append_value(if v.is_finite() { v } else { 0.0 });
        }
        b.append(true);
    }
    b.finish()
}

fn parquet_schema() -> Arc<Schema> {
    let f32_item = Arc::new(Field::new("item", DataType::Float32, true));
    Arc::new(Schema::new(vec![
        Field::new(
            "observation.state",
            DataType::FixedSizeList(f32_item.clone(), 14),
            false,
        ),
        Field::new(
            "action",
            DataType::FixedSizeList(f32_item.clone(), 14),
            false,
        ),
        Field::new(
            "observation.base_odom",
            DataType::FixedSizeList(f32_item.clone(), 3),
            false,
        ),
        Field::new(
            "action.base_vel",
            DataType::FixedSizeList(f32_item, 3),
            false,
        ),
        Field::new("timestamp", DataType::Float64, false),
        Field::new("frame_index", DataType::Int64, false),
        Field::new("episode_index", DataType::Int64, false),
        Field::new("index", DataType::Int64, false),
        Field::new("task_index", DataType::Int64, false),
    ]))
}

#[allow(clippy::too_many_arguments)]
fn write_episode_parquet(
    path: &Path,
    states: &[[f32; 14]],
    actions: &[[f32; 14]],
    odoms: &[[f32; 3]],
    base_vels: &[[f32; 3]],
    timestamps: &[f64],
    episode_index: u64,
    global_start_index: u64,
    task_index: u64,
) -> Result<(), String> {
    let n = states.len();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let schema = parquet_schema();
    let frame_idx: Vec<i64> = (0..n).map(|i| i as i64).collect();
    let ep_idx = vec![episode_index as i64; n];
    let glob_idx: Vec<i64> = (0..n)
        .map(|i| (global_start_index + i as u64) as i64)
        .collect();
    let t_idx = vec![task_index as i64; n];

    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(build_fixed_f32_list(states)),
            Arc::new(build_fixed_f32_list(actions)),
            Arc::new(build_fixed_f32_list(odoms)),
            Arc::new(build_fixed_f32_list(base_vels)),
            Arc::new(Float64Array::from(timestamps.to_vec())),
            Arc::new(Int64Array::from(frame_idx)),
            Arc::new(Int64Array::from(ep_idx)),
            Arc::new(Int64Array::from(glob_idx)),
            Arc::new(Int64Array::from(t_idx)),
        ],
    )
    .map_err(|e| format!("Arrow RecordBatch build failed: {e}"))?;

    let tmp_path = path.with_extension("parquet.tmp");
    let file = File::create(&tmp_path).map_err(|e| e.to_string())?;
    let props = WriterProperties::builder().build();
    let mut writer = ArrowWriter::try_new(file, schema, Some(props))
        .map_err(|e| format!("ArrowWriter::try_new failed: {e}"))?;
    writer
        .write(&batch)
        .map_err(|e| format!("ArrowWriter::write failed: {e}"))?;
    writer
        .close()
        .map_err(|e| format!("ArrowWriter::close failed: {e}"))?;
    fs::rename(&tmp_path, path).map_err(|e| e.to_string())?;
    Ok(())
}

struct ReadEpisodeArrays {
    states: Vec<[f32; 14]>,
    actions: Vec<[f32; 14]>,
    odoms: Vec<[f32; 3]>,
    base_vels: Vec<[f32; 3]>,
    timestamps: Vec<f64>,
}

fn read_fixed_f32_col<const D: usize>(
    batch: &RecordBatch,
    col_name: &str,
) -> Result<Vec<[f32; D]>, String> {
    let col = batch
        .column_by_name(col_name)
        .ok_or_else(|| format!("Parquet missing column '{col_name}'"))?;
    let list = col
        .as_any()
        .downcast_ref::<FixedSizeListArray>()
        .ok_or_else(|| format!("Column '{col_name}' is not FixedSizeListArray"))?;
    let values = list
        .values()
        .as_any()
        .downcast_ref::<Float32Array>()
        .ok_or_else(|| format!("Column '{col_name}' inner values are not Float32Array"))?;
    if list.value_length() != D as i32 || list.null_count() != 0 || values.null_count() != 0 {
        return Err(format!("Invalid width or null data in '{col_name}'"));
    }
    let mut out = Vec::with_capacity(list.len());
    for i in 0..list.len() {
        let mut row = [0.0_f32; D];
        let base = i * D;
        for j in 0..D {
            row[j] = values.value(base + j);
        }
        out.push(row);
    }
    Ok(out)
}

fn read_episode_parquet(path: &Path) -> Result<ReadEpisodeArrays, String> {
    let file = File::open(path).map_err(|e| format!("Open {} failed: {e}", path.display()))?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)
        .map_err(|e| format!("Read parquet metadata {} failed: {e}", path.display()))?;
    let reader = builder.build().map_err(|e| e.to_string())?;

    let mut states = Vec::new();
    let mut actions = Vec::new();
    let mut odoms = Vec::new();
    let mut base_vels = Vec::new();
    let mut timestamps = Vec::new();

    for batch_res in reader {
        let batch = batch_res.map_err(|e| e.to_string())?;
        states.extend(read_fixed_f32_col::<14>(&batch, "observation.state")?);
        actions.extend(read_fixed_f32_col::<14>(&batch, "action")?);
        if batch.column_by_name("observation.base_odom").is_some() {
            odoms.extend(read_fixed_f32_col::<3>(&batch, "observation.base_odom")?);
        } else {
            odoms.extend(std::iter::repeat_n([0.0_f32; 3], batch.num_rows()));
        }
        if batch.column_by_name("action.base_vel").is_some() {
            base_vels.extend(read_fixed_f32_col::<3>(&batch, "action.base_vel")?);
        } else {
            base_vels.extend(std::iter::repeat_n([0.0_f32; 3], batch.num_rows()));
        }
        if let Some(ts_col) = batch
            .column_by_name("timestamp")
            .and_then(|c| c.as_any().downcast_ref::<Float64Array>())
        {
            for i in 0..ts_col.len() {
                timestamps.push(ts_col.value(i));
            }
        }
    }
    if timestamps.len() != states.len()
        || timestamps.iter().any(|v| !v.is_finite())
        || timestamps.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(format!(
            "Invalid or missing timestamps in {}",
            path.display()
        ));
    }
    Ok(ReadEpisodeArrays {
        states,
        actions,
        odoms,
        base_vels,
        timestamps,
    })
}

fn vec_stats_json<const D: usize>(rows: &[[f32; D]], with_quantiles: bool) -> Value {
    let n = rows.len().max(1) as f64;
    let mut min_v = [f64::INFINITY; D];
    let mut max_v = [f64::NEG_INFINITY; D];
    let mut sum = [0.0_f64; D];
    let mut sum_sq = [0.0_f64; D];

    for row in rows {
        for j in 0..D {
            let v = row[j] as f64;
            if v < min_v[j] {
                min_v[j] = v;
            }
            if v > max_v[j] {
                max_v[j] = v;
            }
            sum[j] += v;
            sum_sq[j] += v * v;
        }
    }
    let mut mean = [0.0_f64; D];
    let mut std = [0.0_f64; D];
    for j in 0..D {
        if rows.is_empty() {
            min_v[j] = 0.0;
            max_v[j] = 0.0;
        }
        mean[j] = sum[j] / n;
        let var = (sum_sq[j] / n - mean[j] * mean[j]).max(0.0);
        std[j] = var.sqrt().max(1e-4);
    }

    if with_quantiles && !rows.is_empty() {
        let mut q01 = [0.0_f64; D];
        let mut q99 = [0.0_f64; D];
        let mut buf: Vec<f32> = Vec::with_capacity(rows.len());
        for j in 0..D {
            buf.clear();
            buf.extend(rows.iter().map(|r| r[j]));
            buf.sort_by(|a, b| a.total_cmp(b));
            let i01 = ((buf.len() as f64 - 1.0) * 0.01).round() as usize;
            let i99 = ((buf.len() as f64 - 1.0) * 0.99).round() as usize;
            q01[j] = buf[i01.min(buf.len() - 1)] as f64;
            q99[j] = buf[i99.min(buf.len() - 1)] as f64;
        }
        json!({
            "min": min_v.to_vec(),
            "max": max_v.to_vec(),
            "mean": mean.to_vec(),
            "std": std.to_vec(),
            "q01": q01.to_vec(),
            "q99": q99.to_vec(),
            "count": [rows.len()],
        })
    } else {
        json!({
            "min": min_v.to_vec(),
            "max": max_v.to_vec(),
            "mean": mean.to_vec(),
            "std": std.to_vec(),
            "count": [rows.len()],
        })
    }
}

/// Converts a flat vector stats JSON (`min/max/mean/std[/q01/q99]`) into upstream ImageWAM's
/// `LinearNormalizer` schema (`global_*` + `stepwise_*` repeated over `stepwise_horizon`).
fn imagewam_field_stats_json(flat: &Value, stepwise_horizon: usize) -> Value {
    let min_v = flat["min"].clone();
    let max_v = flat["max"].clone();
    let mean_v = flat["mean"].clone();
    let std_v = flat["std"].clone();
    let q01_v = flat.get("q01").cloned().unwrap_or_else(|| min_v.clone());
    let q99_v = flat.get("q99").cloned().unwrap_or_else(|| max_v.clone());
    let h = stepwise_horizon.max(1);
    json!({
        "global_min": min_v,
        "global_max": max_v,
        "global_mean": mean_v,
        "global_std": std_v,
        "global_q01": q01_v,
        "global_q99": q99_v,
        "stepwise_min": vec![min_v.clone(); h],
        "stepwise_max": vec![max_v.clone(); h],
        "stepwise_mean": vec![mean_v.clone(); h],
        "stepwise_std": vec![std_v.clone(); h],
        "stepwise_q01": vec![q01_v.clone(); h],
        "stepwise_q99": vec![q99_v.clone(); h],
    })
}

fn scalar_stats_json(vals: &[f64]) -> Value {
    if vals.is_empty() {
        return json!({
            "min": [0.0],
            "max": [0.0],
            "mean": [0.0],
            "std": [1.0],
            "count": [0],
        });
    }
    let mut mn = f64::INFINITY;
    let mut mx = f64::NEG_INFINITY;
    let mut sum = 0.0;
    let mut sum_sq = 0.0;
    for &v in vals {
        if v < mn {
            mn = v;
        }
        if v > mx {
            mx = v;
        }
        sum += v;
        sum_sq += v * v;
    }
    let n = vals.len() as f64;
    let mean = sum / n;
    let std = ((sum_sq / n - mean * mean).max(0.0)).sqrt().max(1e-4);
    json!({
        "min": [mn],
        "max": [mx],
        "mean": [mean],
        "std": [std],
        "count": [vals.len()],
    })
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct RunningVectorStats {
    count: u64,
    min: Vec<f64>,
    max: Vec<f64>,
    sum: Vec<f64>,
    sum_sq: Vec<f64>,
}

impl RunningVectorStats {
    fn new(dim: usize) -> Self {
        Self {
            count: 0,
            min: vec![f64::INFINITY; dim],
            max: vec![f64::NEG_INFINITY; dim],
            sum: vec![0.0; dim],
            sum_sq: vec![0.0; dim],
        }
    }

    fn update<const D: usize>(&mut self, rows: &[[f32; D]]) {
        if self.min.len() != D {
            *self = Self::new(D);
        }
        for row in rows {
            self.count += 1;
            for j in 0..D {
                let v = row[j] as f64;
                if v < self.min[j] {
                    self.min[j] = v;
                }
                if v > self.max[j] {
                    self.max[j] = v;
                }
                self.sum[j] += v;
                self.sum_sq[j] += v * v;
            }
        }
    }

    fn to_json(&self) -> Value {
        let d = self.min.len();
        if self.count == 0 {
            return json!({
                "min": vec![0.0; d],
                "max": vec![0.0; d],
                "mean": vec![0.0; d],
                "std": vec![1.0; d],
                "count": [0],
            });
        }
        let n = self.count as f64;
        let mean: Vec<f64> = self.sum.iter().map(|&s| s / n).collect();
        let std: Vec<f64> = (0..d)
            .map(|j| {
                ((self.sum_sq[j] / n - mean[j] * mean[j]).max(0.0))
                    .sqrt()
                    .max(1e-4)
            })
            .collect();
        json!({
            "min": self.min,
            "max": self.max,
            "mean": mean,
            "std": std,
            "count": [self.count],
        })
    }
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

/// The camera schema is global across episodes, including on resume and merge.
#[derive(Debug, Clone, PartialEq)]
struct VideoSchema {
    fps: f64,
    codec: String,
    dimensions: BTreeMap<String, [u32; 2]>,
}

impl VideoSchema {
    fn from_info(info: &Value) -> Result<Self, String> {
        let fps = info["fps"]
            .as_f64()
            .filter(|f| *f > 0.0)
            .ok_or("Missing or invalid dataset fps")?;
        let mut dimensions = BTreeMap::new();
        let mut codec = None;
        for &key in &ONBOARD_CAMERA_KEYS {
            let feature = &info["features"][key];
            let shape = &feature["shape"];
            let dim = |n: usize| {
                shape[n]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|v| *v != 0)
                    .ok_or_else(|| format!("Missing or invalid camera dimensions for {key}"))
            };
            dimensions.insert(key.to_owned(), [dim(1)?, dim(0)?]);
            let video = &feature["video_info"];
            let name = video["video.codec"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("Missing codec for {key}"))?;
            if shape[2] != 3
                || video["video.fps"].as_f64() != Some(fps)
                || codec.replace(name).is_some_and(|old| old != name)
            {
                return Err(format!("Inconsistent video metadata for {key}"));
            }
        }
        Ok(Self {
            fps,
            codec: codec.unwrap().to_owned(),
            dimensions,
        })
    }
}

fn read_info(root: &Path) -> Result<(Value, VideoSchema), String> {
    let path = root.join("meta/info.json");
    let text = fs::read(&path).map_err(|e| format!("Read {}: {e}", path.display()))?;
    let info: Value =
        serde_json::from_slice(&text).map_err(|e| format!("Parse {}: {e}", path.display()))?;
    let schema = VideoSchema::from_info(&info).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((info, schema))
}

fn read_episodes(root: &Path, info: &Value) -> Result<Vec<EpisodeMetaEntry>, String> {
    let file = root.join("meta/episodes.jsonl");
    let lines = fs::read_to_string(&file).map_err(|e| format!("Read {}: {e}", file.display()))?;
    let mut episodes = Vec::new();
    let mut frames = 0u64;
    for line in lines.lines().filter(|s| !s.trim().is_empty()) {
        let ep: EpisodeMetaEntry =
            serde_json::from_str(line).map_err(|e| format!("Parse {}: {e}", file.display()))?;
        if ep.episode_index != episodes.len() as u64
            || ep.length == 0
            || ep.active_frames > ep.length
        {
            return Err(format!(
                "Invalid episode {} in {}",
                ep.episode_index,
                file.display()
            ));
        }
        frames = frames
            .checked_add(ep.length)
            .ok_or("Frame count overflow")?;
        episodes.push(ep);
    }
    if info["total_episodes"].as_u64() != Some(episodes.len() as u64)
        || info["total_frames"].as_u64() != Some(frames)
    {
        return Err(format!("Episode inventory mismatch in {}", root.display()));
    }
    Ok(episodes)
}

// All files are on the same volume. Link new media without clobbering any prior
// episode. Keep the old metadata until every replacement (info.json last) succeeds.
fn publish_episode(stage: &Path, root: &Path, media: &[PathBuf]) -> Result<(), String> {
    let mut installed = Vec::new();
    let mut replaced = Vec::new();
    let publish = (|| -> std::io::Result<()> {
        let previous = stage.join("previous");
        fs::create_dir(&previous)?;
        let names = [
            "tasks.jsonl",
            "episodes_stats.jsonl",
            "nonidle_ranges.json",
            "dataset_stats.json",
            "episodes.jsonl",
            "info.json",
        ];
        for name in names {
            fs::hard_link(root.join("meta").join(name), previous.join(name))?;
        }
        for src in media {
            let dst = root.join(src.strip_prefix(stage).expect("staged episode file"));
            fs::create_dir_all(dst.parent().unwrap())?;
            fs::hard_link(src, &dst)?;
            installed.push(dst);
        }
        for name in names {
            let dst = root.join("meta").join(name);
            fs::rename(stage.join("meta").join(name), &dst)?;
            replaced.push((previous.join(name), dst));
        }
        Ok(())
    })();
    if let Err(err) = publish {
        let mut failures = Vec::new();
        for (backup, dst) in replaced.into_iter().rev() {
            if let Err(e) = fs::rename(&backup, &dst) {
                failures.push(format!("restore {}: {e}", dst.display()));
            }
        }
        for path in installed {
            if let Err(e) = fs::remove_file(&path) {
                failures.push(format!("remove {}: {e}", path.display()));
            }
        }
        let detail = if failures.is_empty() {
            String::new()
        } else {
            format!("; rollback errors: {}", failures.join(", "))
        };
        return Err(format!(
            "Failed to publish episode in {}: {err}{detail}",
            root.display()
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct FastWamDatasetWriter {
    root: PathBuf,
    fps: f64,
    codec: String,
    tasks: Vec<String>,
    episodes: Vec<EpisodeMetaEntry>,
    episode_stats_lines: Vec<Value>,
    nonidle_ranges: BTreeMap<String, Vec<[usize; 2]>>,
    cam_dims: BTreeMap<String, [u32; 2]>,
    state_stats: RunningVectorStats,
    action_stats: RunningVectorStats,
    odom_stats: RunningVectorStats,
    vel_stats: RunningVectorStats,
}

impl FastWamDatasetWriter {
    pub fn open_or_create(root: impl AsRef<Path>, fps: f64) -> Result<Self, String> {
        if !fps.is_finite() || fps < 1.0 {
            return Err("Dataset FPS must be finite and at least 1".into());
        }
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(root.join("meta")).map_err(|e| e.to_string())?;
        let mut cam_dims = BTreeMap::new();
        cam_dims.insert("observation.images.cam_high".to_owned(), [320, 240]);
        cam_dims.insert("observation.images.cam_left_wrist".to_owned(), [240, 180]);
        cam_dims.insert("observation.images.cam_right_wrist".to_owned(), [240, 180]);

        let mut writer = Self {
            root: root.clone(),
            fps,
            codec: "h264".to_owned(),
            tasks: Vec::new(),
            episodes: Vec::new(),
            episode_stats_lines: Vec::new(),
            nonidle_ranges: BTreeMap::new(),
            cam_dims,
            state_stats: RunningVectorStats::new(14),
            action_stats: RunningVectorStats::new(14),
            odom_stats: RunningVectorStats::new(3),
            vel_stats: RunningVectorStats::new(3),
        };

        let meta = root.join("meta");
        let info_path = meta.join("info.json");
        if !info_path.exists() {
            if fs::read_dir(&meta)
                .map_err(|e| e.to_string())?
                .next()
                .is_some()
                || root.join("data").exists()
                || root.join("videos").exists()
            {
                return Err(format!("Incomplete existing dataset at {}", root.display()));
            }
            writer.write_meta()?;
            return Ok(writer);
        }
        let (info, schema) = read_info(&root)?;
        writer.fps = schema.fps;
        writer.cam_dims = schema.dimensions;
        writer.codec = schema.codec;
        let load = |name: &str| {
            fs::read_to_string(meta.join(name)).map_err(|e| format!("Read {name}: {e}"))
        };
        for line in load("tasks.jsonl")?
            .lines()
            .filter(|s| !s.trim().is_empty())
        {
            let row: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
            writer.tasks.push(
                row["task"]
                    .as_str()
                    .ok_or("Invalid task metadata")?
                    .to_owned(),
            );
        }
        writer.episodes = read_episodes(&root, &info)?;
        writer.episode_stats_lines = load("episodes_stats.jsonl")?
            .lines()
            .filter(|s| !s.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        writer.nonidle_ranges =
            serde_json::from_str(&load("nonidle_ranges.json")?).map_err(|e| e.to_string())?;
        for ep in &writer.episodes {
            let pq = root
                .join("data")
                .join(chunk_dir(ep.episode_index))
                .join(format!("{}.parquet", episode_stem(ep.episode_index)));
            let arr = read_episode_parquet(&pq)?;
            if arr.states.len() as u64 != ep.length {
                return Err(format!("Unexpected frame count in {}", pq.display()));
            }
            writer.state_stats.update(&arr.states);
            writer.action_stats.update(&arr.actions);
            writer.odom_stats.update(&arr.odoms);
            writer.vel_stats.update(&arr.base_vels);
        }
        Ok(writer)
    }

    pub fn episode_count(&self) -> usize {
        self.episodes.len()
    }

    pub fn total_frames(&self) -> u64 {
        self.episodes.iter().map(|e| e.length).sum()
    }

    pub fn total_active_frames(&self) -> u64 {
        self.episodes.iter().map(|e| e.active_frames).sum()
    }

    fn task_index(&mut self, task_desc: &str) -> u64 {
        if let Some(pos) = self.tasks.iter().position(|t| t == task_desc) {
            return pos as u64;
        }
        self.tasks.push(task_desc.to_owned());
        (self.tasks.len() - 1) as u64
    }

    /// Encode in a sibling staging area. Publish metadata last and retain
    /// the recording on every failure so the same attempt can be retried.
    #[allow(clippy::too_many_arguments)]
    pub fn append_from_recording(
        &mut self,
        recording_json_path: &Path,
        scenario_id: &str,
        task_instruction: &str,
        seed: u64,
        domain_rand: bool,
        ffmpeg_bin: &Path,
        delete_raw_after_encode: bool,
    ) -> Result<AppendedEpisodeSummary, String> {
        let lock = File::open(&self.root).map_err(|e| e.to_string())?;
        lock.try_lock()
            .map_err(|e| format!("Dataset is in use: {e}"))?;
        let (info, _) = read_info(&self.root)?;
        if info["total_episodes"].as_u64() != Some(self.episode_count() as u64) {
            return Err("Dataset has changed. Reopen before appending.".into());
        }
        let stage = tempfile::Builder::new()
            .prefix(".episode-")
            .tempdir_in(&self.root)
            .map_err(|err| err.to_string())?;
        let mut next = self.clone();
        next.root = stage.path().to_owned();
        let (mut summary, sources) = next.stage_episode(
            recording_json_path,
            scenario_id,
            task_instruction,
            seed,
            domain_rand,
            ffmpeg_bin,
        )?;
        let mut paths = vec![summary.parquet_path.clone()];
        paths.extend(summary.video_paths.values().cloned());
        publish_episode(stage.path(), &self.root, &paths)?;
        for path in
            std::iter::once(&mut summary.parquet_path).chain(summary.video_paths.values_mut())
        {
            *path = self.root.join(
                path.strip_prefix(stage.path())
                    .expect("staged episode file"),
            );
        }
        next.root.clone_from(&self.root);
        *self = next;
        if delete_raw_after_encode {
            // Never recursively delete a directory named by recording metadata.
            let raw = recording_json_path
                .parent()
                .unwrap_or(Path::new("."))
                .join("onboard_raw");
            if raw.is_dir() && !raw.is_symlink() {
                for input in sources {
                    if raw.canonicalize().is_ok_and(|dir| {
                        input.parent().and_then(|p| p.canonicalize().ok()).as_ref() == Some(&dir)
                    }) {
                        let _ = fs::remove_file(input);
                    }
                }
                let _ = fs::remove_dir(raw);
            }
        }
        Ok(summary)
    }

    fn stage_episode(
        &mut self,
        recording_json_path: &Path,
        scenario_id: &str,
        task_instruction: &str,
        seed: u64,
        domain_rand: bool,
        ffmpeg_bin: &Path,
    ) -> Result<(AppendedEpisodeSummary, Vec<PathBuf>), String> {
        let rec_text = fs::read_to_string(recording_json_path)
            .map_err(|e| format!("Read {} failed: {e}", recording_json_path.display()))?;
        let rec: Value = serde_json::from_str(&rec_text)
            .map_err(|e| format!("Parse {} failed: {e}", recording_json_path.display()))?;

        let rec_fps = rec["fps"]
            .as_f64()
            .filter(|v| *v > 0.0)
            .ok_or("Missing or invalid recording fps")?;
        let encoder = VideoEncoder::detect(ffmpeg_bin)?;
        if !self.episodes.is_empty() && (self.fps != rec_fps || self.codec != encoder.codec()) {
            return Err(format!(
                "Recording is {} fps {}, dataset is {} fps {}",
                rec_fps,
                encoder.codec(),
                self.fps,
                self.codec
            ));
        }
        self.codec = encoder.codec().to_owned();
        self.fps = rec_fps;
        let dt_s = rec["dt_s"].as_f64().unwrap_or(0.01);

        let joint_names: Vec<String> = rec["joints"]
            .as_array()
            .ok_or_else(|| "recording.json missing joints array".to_owned())?
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let joint_idx: Vec<Option<usize>> = CANONICAL_BIMANUAL_JOINTS
            .iter()
            .map(|name| joint_names.iter().position(|n| n == name))
            .collect();

        let samples = rec["samples"]
            .as_array()
            .ok_or_else(|| "recording.json missing samples array".to_owned())?;
        if samples.len() < 10 {
            return Err(format!(
                "Refusing degenerate episode with only {} samples",
                samples.len()
            ));
        }

        let n = samples.len();
        let mut states = Vec::with_capacity(n);
        let mut actions = Vec::with_capacity(n);
        let mut odoms = Vec::with_capacity(n);
        let mut timestamps = Vec::with_capacity(n);
        let first_step = samples[0]["step"].as_u64().unwrap_or(0);

        for (i, s) in samples.iter().enumerate() {
            let st_arr = s["state"].as_array();
            let act_arr = s["action"].as_array();
            let mut st14 = [0.0_f32; 14];
            let mut ac14 = [0.0_f32; 14];
            for (k, idx_opt) in joint_idx.iter().enumerate() {
                if let Some(idx) = *idx_opt {
                    let sv = st_arr
                        .and_then(|a| a.get(idx))
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0) as f32;
                    let av = act_arr
                        .and_then(|a| a.get(idx))
                        .and_then(|v| v.as_f64())
                        .unwrap_or(sv as f64) as f32;
                    st14[k] = sv;
                    ac14[k] = av;
                }
            }
            let ox = s["base_odom"][0].as_f64().unwrap_or(0.0) as f32;
            let oy = s["base_odom"][1].as_f64().unwrap_or(0.0) as f32;
            let oyaw = s["base_odom"][2].as_f64().unwrap_or(0.0) as f32;
            states.push(st14);
            actions.push(ac14);
            odoms.push([ox, oy, oyaw]);
            let step_i = s["step"].as_u64().unwrap_or(first_step + i as u64);
            timestamps.push((step_i.saturating_sub(first_step) as f64) * dt_s);
        }

        // Compute body-frame base velocity `[vx, vy, omega]` from consecutive base_odom frames.
        let mut base_vels = vec![[0.0_f32; 3]; n];
        for t in 0..n.saturating_sub(1) {
            let dt = timestamps[t + 1] - timestamps[t];
            if dt <= 0.0 {
                return Err("Non-increasing recording timestamps".into());
            }
            let dx = (odoms[t + 1][0] - odoms[t][0]) as f64;
            let dy = (odoms[t + 1][1] - odoms[t][1]) as f64;
            let yaw = odoms[t][2] as f64;
            let (sy, cy) = yaw.sin_cos();
            let vx = (dx * cy + dy * sy) / dt;
            let vy = (-dx * sy + dy * cy) / dt;
            let omega = wrap_rad(odoms[t + 1][2] as f64 - yaw) / dt;
            base_vels[t] = [vx as f32, vy as f32, omega as f32];
        }

        // Locate & validate all 3 synchronized onboard raw RGB24 camera streams.
        let onboard = &rec["onboard_cameras"];
        let raw_dir_str = onboard["raw_dir"].as_str().ok_or_else(|| {
            "recording.json missing onboard_cameras.raw_dir (enable capture_onboard_cameras)"
                .to_owned()
        })?;
        if onboard["fps"].as_f64().is_some_and(|rate| rate != rec_fps)
            || onboard["frames"]
                .as_u64()
                .is_some_and(|count| count != n as u64)
        {
            return Err("Camera frame count or fps does not match recording".into());
        }
        let raw_dir = PathBuf::from(raw_dir_str);
        let raw_dir = if raw_dir.is_relative() && !raw_dir.exists() {
            recording_json_path
                .parent()
                .unwrap_or(Path::new("."))
                .join(raw_dir)
        } else {
            raw_dir
        };
        let cams_obj = onboard["cameras"]
            .as_object()
            .ok_or_else(|| "recording.json missing onboard_cameras.cameras".to_owned())?;

        let ep_idx = self
            .episodes
            .iter()
            .map(|e| e.episode_index + 1)
            .max()
            .unwrap_or(0);
        let stem = episode_stem(ep_idx);
        let chunk = chunk_dir(ep_idx);

        let mut encode_jobs: Vec<(String, PathBuf, u32, u32, PathBuf)> = Vec::new();
        for &cam_key in &ONBOARD_CAMERA_KEYS {
            let cinfo = cams_obj
                .get(cam_key)
                .ok_or_else(|| format!("recording.json missing onboard camera '{cam_key}'"))?;
            let fname = cinfo["file"]
                .as_str()
                .ok_or_else(|| format!("camera '{cam_key}' missing file"))?;
            if Path::new(fname).file_name().and_then(|n| n.to_str()) != Some(fname) {
                return Err(format!("Invalid camera filename for {cam_key}"));
            }
            let dim = |key: &str| {
                cinfo[key]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|v| *v > 0 && *v <= 16_384 && *v % 2 == 0)
                    .ok_or_else(|| format!("Invalid {key} for camera {cam_key}"))
            };
            let w = dim("width")?;
            let h = dim("height")?;
            if !self.episodes.is_empty() && self.cam_dims.get(cam_key) != Some(&[w, h]) {
                return Err(format!("Camera dimensions changed for {cam_key}"));
            }
            let raw_path = raw_dir.join(fname);
            let expected_bytes = (n as u64) * (w as u64) * (h as u64) * 3;
            let actual_bytes = fs::metadata(&raw_path)
                .map_err(|e| format!("Stat {} failed: {e}", raw_path.display()))?
                .len();
            if actual_bytes != expected_bytes {
                return Err(format!(
                    "Incorrect raw video size {}: got {actual_bytes}B, expected {expected_bytes}B ({n} frames @ {w}x{h})",
                    raw_path.display()
                ));
            }
            self.cam_dims.insert(cam_key.to_owned(), [w, h]);
            let dst_mp4 = self
                .root
                .join("videos")
                .join(&chunk)
                .join(cam_key)
                .join(format!("{stem}.mp4"));
            encode_jobs.push((cam_key.to_owned(), raw_path, w, h, dst_mp4));
        }

        // Encode all cameras with the same codec.
        let mut video_paths = BTreeMap::new();
        std::thread::scope(|scope| -> Result<(), String> {
            let mut handles = Vec::new();
            for (key, raw_path, w, h, dst_mp4) in &encode_jobs {
                handles.push((
                    key.clone(),
                    dst_mp4.clone(),
                    scope.spawn(move || {
                        encode_with(encoder, ffmpeg_bin, raw_path, *w, *h, rec_fps, dst_mp4)?;
                        verify_camera_video(dst_mp4, [*w, *h], rec_fps, encoder.codec(), n as u64)
                    }),
                ));
            }
            for (key, dst_mp4, h) in handles {
                match h.join() {
                    Ok(Ok(())) => {
                        video_paths.insert(key, dst_mp4);
                    }
                    Ok(Err(e)) => return Err(format!("Encode {key} failed: {e}")),
                    Err(_) => return Err(format!("Encode {key} panicked")),
                }
            }
            Ok(())
        })?;

        let task_idx = self.task_index(task_instruction);
        let global_start = self.total_frames();
        let parquet_path = self
            .root
            .join("data")
            .join(&chunk)
            .join(format!("{stem}.parquet"));
        write_episode_parquet(
            &parquet_path,
            &states,
            &actions,
            &odoms,
            &base_vels,
            &timestamps,
            ep_idx,
            global_start,
            task_idx,
        )?;

        let ranges = compute_nonidle_ranges(&states, &odoms);
        let active_frames: u64 = ranges.iter().map(|r| (r[1] - r[0]) as u64).sum();

        self.state_stats.update(&states);
        self.action_stats.update(&actions);
        self.odom_stats.update(&odoms);
        self.vel_stats.update(&base_vels);

        let ep_stat_entry = json!({
            "episode_index": ep_idx,
            "stats": {
                "observation.state": vec_stats_json(&states, false),
                "action": vec_stats_json(&actions, false),
                "observation.base_odom": vec_stats_json(&odoms, false),
                "action.base_vel": vec_stats_json(&base_vels, false),
                "timestamp": scalar_stats_json(&timestamps),
            }
        });
        self.episode_stats_lines.push(ep_stat_entry);
        self.nonidle_ranges.insert(ep_idx.to_string(), ranges.clone());
        self.episodes.push(EpisodeMetaEntry {
            episode_index: ep_idx,
            tasks: vec![task_instruction.to_owned()],
            length: n as u64,
            active_frames,
            scenario_id: scenario_id.to_owned(),
            seed,
            domain_rand,
            task_index: task_idx,
        });

        self.write_meta()?;

        Ok((
            AppendedEpisodeSummary {
                episode_index: ep_idx,
                length: n as u64,
                active_frames,
                nonidle_ranges: ranges,
                parquet_path,
                video_paths,
            },
            encode_jobs
                .into_iter()
                .map(|(_, raw, _, _, _)| raw)
                .collect(),
        ))
    }

    pub fn write_meta(&self) -> Result<(), String> {
        let meta = self.root.join("meta");
        fs::create_dir_all(&meta).map_err(|e| e.to_string())?;

        let total_frames = self.total_frames();
        let total_active_frames = self.total_active_frames();
        let total_episodes = self.episodes.len() as u64;
        let total_chunks = if total_episodes == 0 {
            0
        } else {
            (total_episodes - 1) / CHUNK_SIZE + 1
        };

        let mut features = json!({
            "observation.state": {
                "dtype": "float32",
                "shape": [14],
                "names": CANONICAL_BIMANUAL_JOINTS,
            },
            "action": {
                "dtype": "float32",
                "shape": [14],
                "names": CANONICAL_BIMANUAL_JOINTS,
            },
            "observation.base_odom": {
                "dtype": "float32",
                "shape": [3],
                "names": BASE_ODOM_NAMES,
            },
            "action.base_vel": {
                "dtype": "float32",
                "shape": [3],
                "names": BASE_VEL_NAMES,
            },
            "timestamp": { "dtype": "float64", "shape": [1], "names": null },
            "frame_index": { "dtype": "int64", "shape": [1], "names": null },
            "episode_index": { "dtype": "int64", "shape": [1], "names": null },
            "index": { "dtype": "int64", "shape": [1], "names": null },
            "task_index": { "dtype": "int64", "shape": [1], "names": null },
        });
        if let Some(fmap) = features.as_object_mut() {
            for &cam_key in &ONBOARD_CAMERA_KEYS {
                let [w, h] = self.cam_dims.get(cam_key).copied().unwrap_or([240, 180]);
                fmap.insert(
                    cam_key.to_owned(),
                    json!({
                        "dtype": "video",
                        "shape": [h, w, 3],
                        "names": ["height", "width", "channels"],
                        "video_info": {
                            "video.fps": self.fps,
                            "video.codec": self.codec,
                            "video.pix_fmt": "yuv420p",
                            "video.is_depth_map": false,
                            "has_audio": false
                        }
                    }),
                );
            }
        }

        let info = json!({
            "codebase_version": "v2.1",
            "robot_type": "adora_nano_bimanual",
            "total_episodes": total_episodes,
            "total_frames": total_frames,
            "total_active_frames": total_active_frames,
            "total_tasks": self.tasks.len(),
            "total_videos": total_episodes * (ONBOARD_CAMERA_KEYS.len() as u64),
            "total_chunks": total_chunks,
            "chunks_size": CHUNK_SIZE,
            "fps": self.fps,
            "splits": { "train": format!("0:{total_episodes}") },
            "data_path": "data/chunk-{episode_chunk:03d}/episode_{episode_index:06d}.parquet",
            "video_path": "videos/chunk-{episode_chunk:03d}/{video_key}/episode_{episode_index:06d}.mp4",
            "features": features,
        });
        atomic_write_bytes(
            &meta.join("info.json"),
            &serde_json::to_vec_pretty(&info).map_err(|e| e.to_string())?,
        )?;

        let mut ep_buf = String::new();
        for e in &self.episodes {
            ep_buf.push_str(&serde_json::to_string(e).map_err(|err| err.to_string())?);
            ep_buf.push('\n');
        }
        atomic_write_bytes(&meta.join("episodes.jsonl"), ep_buf.as_bytes())?;

        let mut task_buf = String::new();
        for (idx, t) in self.tasks.iter().enumerate() {
            task_buf.push_str(
                &serde_json::to_string(&json!({ "task_index": idx, "task": t }))
                    .map_err(|err| err.to_string())?,
            );
            task_buf.push('\n');
        }
        atomic_write_bytes(&meta.join("tasks.jsonl"), task_buf.as_bytes())?;

        let mut st_buf = String::new();
        for line in &self.episode_stats_lines {
            st_buf.push_str(&serde_json::to_string(line).map_err(|err| err.to_string())?);
            st_buf.push('\n');
        }
        atomic_write_bytes(&meta.join("episodes_stats.jsonl"), st_buf.as_bytes())?;

        atomic_write_bytes(
            &meta.join("nonidle_ranges.json"),
            &serde_json::to_vec_pretty(&self.nonidle_ranges).map_err(|e| e.to_string())?,
        )?;

        let state_flat = self.state_stats.to_json();
        let action_flat = self.action_stats.to_json();
        let global_stats = json!({
            "schema": "fastwam.dataset_stats/1",
            "robot_type": "adora_nano_bimanual",
            "fps": self.fps,
            "num_episodes": total_episodes,
            "total_episodes": total_episodes,
            "total_frames": total_frames,
            "total_active_frames": total_active_frames,
            "state": {
                "default": imagewam_field_stats_json(&state_flat, 1),
            },
            "action": {
                "default": imagewam_field_stats_json(&action_flat, 32),
            },
            "observation.state": state_flat,
            "action.flat": action_flat,
            "observation.base_odom": self.odom_stats.to_json(),
            "action.base_vel": self.vel_stats.to_json(),
        });
        atomic_write_bytes(
            &meta.join("dataset_stats.json"),
            &serde_json::to_vec_pretty(&global_stats).map_err(|e| e.to_string())?,
        )?;
        Ok(())
    }
}

/// Pure-Rust shard merger for distributed collection (`ms002`, `ms003`, `ms004`).
/// Merges multiple LeRobot v2.1 / FastWAM shards into one unified dataset with contiguous
/// `episode_index`, global `index`, unified `tasks.jsonl`, `nonidle_ranges.json`, and exact
/// global `dataset_stats.json` (including exact `q01`/`q99` quantiles!).
pub fn merge_fastwam_datasets(
    dst_root: &Path,
    src_roots: &[PathBuf],
) -> Result<MergeSummary, String> {
    if src_roots.is_empty() {
        return Err("merge_fastwam_datasets requires at least one source shard".to_owned());
    }
    if dst_root.is_symlink()
        || (dst_root.exists()
            && fs::read_dir(dst_root)
                .map_err(|e| format!("Invalid destination: {e}"))?
                .next()
                .is_some())
    {
        return Err(format!(
            "Destination must be new or empty: {}",
            dst_root.display()
        ));
    }
    let parent = dst_root
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut shards = Vec::new();
    let mut schema = None;
    let mut features = None;
    let mut inventory = 0;
    for input in src_roots {
        let src = input
            .canonicalize()
            .map_err(|e| format!("Invalid shard {}: {e}", input.display()))?;
        if shards
            .iter()
            .any(|(root, _): &(PathBuf, _)| src.starts_with(root) || root.starts_with(&src))
        {
            return Err(format!(
                "Duplicate or overlapping shards: {}",
                src.display()
            ));
        }
        let (info, video) = read_info(&src)?;
        if schema.as_ref().is_some_and(|expected| expected != &video)
            || features
                .as_ref()
                .is_some_and(|expected| expected != &info["features"])
        {
            return Err(format!(
                "Incompatible shard FPS, camera dimensions, codec or features: {}",
                src.display()
            ));
        }
        features = Some(info["features"].clone());
        schema = Some(video);
        let episodes = read_episodes(&src, &info)?;
        if episodes.is_empty() {
            return Err(format!("Empty dataset shard: {}", src.display()));
        }
        inventory += episodes.len();
        shards.push((src, episodes));
    }

    // Resolve aliases before creating a staging directory, including when only
    // an ancestor of a nested destination exists.
    let absolute = std::path::absolute(dst_root).map_err(|e| e.to_string())?;
    let ancestor = absolute
        .ancestors()
        .find(|p| p.exists())
        .ok_or("Invalid destination")?;
    let suffix = absolute.strip_prefix(ancestor).unwrap();
    if suffix
        .components()
        .any(|part| part == std::path::Component::ParentDir)
    {
        return Err("Ambiguous destination path".into());
    }
    let destination = ancestor
        .canonicalize()
        .map_err(|e| e.to_string())?
        .join(suffix);
    if shards
        .iter()
        .any(|(src, _)| destination.starts_with(src) || src.starts_with(&destination))
    {
        return Err("Merge destination must not overlap a source".into());
    }
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let stage = tempfile::Builder::new()
        .prefix(".merge-")
        .tempdir_in(parent)
        .map_err(|e| e.to_string())?;
    let mut summary = merge_into(stage.path(), shards, schema.unwrap())?;
    let (info, _) = read_info(stage.path())?;
    if read_episodes(stage.path(), &info)?.len() != inventory {
        return Err("Merged episode count mismatch".into());
    }
    fs::rename(stage.path(), dst_root)
        .map_err(|e| format!("Publish {}: {e}", dst_root.display()))?;
    summary.dst_root = dst_root.to_owned();
    Ok(summary)
}

fn merge_into(
    dst_root: &Path,
    shards: Vec<(PathBuf, Vec<EpisodeMetaEntry>)>,
    schema: VideoSchema,
) -> Result<MergeSummary, String> {
    let mut writer = FastWamDatasetWriter::open_or_create(dst_root, schema.fps)?;
    writer.cam_dims = schema.dimensions;
    writer.codec = schema.codec;
    let mut all_states: Vec<[f32; 14]> = Vec::new();
    let mut all_actions: Vec<[f32; 14]> = Vec::new();
    let mut all_odoms: Vec<[f32; 3]> = Vec::new();
    let mut all_vels: Vec<[f32; 3]> = Vec::new();

    for (src, episodes) in shards {
        let ranges_path = src.join("meta/nonidle_ranges.json");
        let src_nonidle: BTreeMap<String, Vec<[usize; 2]>> = match fs::read(&ranges_path) {
            Ok(data) => serde_json::from_slice(&data)
                .map_err(|e| format!("{}: {e}", ranges_path.display()))?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(err) => return Err(format!("{}: {err}", ranges_path.display())),
        };

        for src_ep in episodes {
            let src_chunk = chunk_dir(src_ep.episode_index);
            let src_stem = episode_stem(src_ep.episode_index);
            let src_pq = src
                .join("data")
                .join(&src_chunk)
                .join(format!("{src_stem}.parquet"));
            let arr = read_episode_parquet(&src_pq)?;
            if arr.states.len() as u64 != src_ep.length {
                return Err(format!("Unexpected frame count in {}", src_pq.display()));
            }

            // Check the media itself as well as the shard's declared video schema.
            let mut src_mp4s = Vec::new();
            for &cam_key in &ONBOARD_CAMERA_KEYS {
                let p = src
                    .join("videos")
                    .join(&src_chunk)
                    .join(cam_key)
                    .join(format!("{src_stem}.mp4"));
                verify_camera_video(
                    &p,
                    writer.cam_dims[cam_key],
                    writer.fps,
                    &writer.codec,
                    src_ep.length,
                )?;
                src_mp4s.push((cam_key, p));
            }

            let dst_idx = writer.episodes.len() as u64;
            let dst_chunk = chunk_dir(dst_idx);
            let dst_stem = episode_stem(dst_idx);
            let task_desc = src_ep
                .tasks
                .first()
                .cloned()
                .unwrap_or_else(|| src_ep.scenario_id.clone());
            let task_idx = writer.task_index(&task_desc);
            let global_start = writer.total_frames();

            let dst_pq = dst_root
                .join("data")
                .join(&dst_chunk)
                .join(format!("{dst_stem}.parquet"));
            write_episode_parquet(
                &dst_pq,
                &arr.states,
                &arr.actions,
                &arr.odoms,
                &arr.base_vels,
                &arr.timestamps,
                dst_idx,
                global_start,
                task_idx,
            )?;

            for (cam_key, src_mp4) in src_mp4s {
                let dst_mp4 = dst_root
                    .join("videos")
                    .join(&dst_chunk)
                    .join(cam_key)
                    .join(format!("{dst_stem}.mp4"));
                if let Some(p) = dst_mp4.parent() {
                    fs::create_dir_all(p).map_err(|e| e.to_string())?;
                }
                fs::copy(&src_mp4, &dst_mp4).map_err(|e| {
                    format!(
                        "Copy {} -> {} failed: {e}",
                        src_mp4.display(),
                        dst_mp4.display()
                    )
                })?;
            }

            let ranges = src_nonidle
                .get(&src_ep.episode_index.to_string())
                .or_else(|| src_nonidle.get(&src_stem))
                .cloned()
                .unwrap_or_else(|| compute_nonidle_ranges(&arr.states, &arr.odoms));
            if ranges
                .iter()
                .any(|r| r[0] >= r[1] || r[1] > arr.states.len())
                || ranges.windows(2).any(|w| w[0][1] > w[1][0])
            {
                return Err(format!(
                    "Invalid nonidle ranges in {}",
                    ranges_path.display()
                ));
            }
            let active_frames: u64 = ranges.iter().map(|r| (r[1] - r[0]) as u64).sum();

            writer.state_stats.update(&arr.states);
            writer.action_stats.update(&arr.actions);
            writer.odom_stats.update(&arr.odoms);
            writer.vel_stats.update(&arr.base_vels);
            writer.episode_stats_lines.push(json!({
                "episode_index": dst_idx,
                "stats": {
                    "observation.state": vec_stats_json(&arr.states, false),
                    "action": vec_stats_json(&arr.actions, false),
                    "observation.base_odom": vec_stats_json(&arr.odoms, false),
                    "action.base_vel": vec_stats_json(&arr.base_vels, false),
                    "timestamp": scalar_stats_json(&arr.timestamps),
                }
            }));
            writer.nonidle_ranges.insert(dst_idx.to_string(), ranges);
            writer.episodes.push(EpisodeMetaEntry {
                episode_index: dst_idx,
                tasks: vec![task_desc],
                length: arr.states.len() as u64,
                active_frames,
                scenario_id: src_ep.scenario_id,
                seed: src_ep.seed,
                domain_rand: src_ep.domain_rand,
                task_index: task_idx,
            });

            all_states.extend_from_slice(&arr.states);
            all_actions.extend_from_slice(&arr.actions);
            all_odoms.extend_from_slice(&arr.odoms);
            all_vels.extend_from_slice(&arr.base_vels);
        }
    }

    writer.write_meta()?;
    // Upgrade merged `dataset_stats.json` with exact global `q01`/`q99` quantiles in BOTH
    // ImageWAM `LinearNormalizer` (`state.default` / `action.default`) and FastWAM flat format!
    let exact_state = vec_stats_json(&all_states, true);
    let exact_action = vec_stats_json(&all_actions, true);
    let exact_stats = json!({
        "schema": "fastwam.dataset_stats/1",
        "robot_type": "adora_nano_bimanual",
        "fps": writer.fps,
        "num_episodes": writer.episodes.len(),
        "total_episodes": writer.episodes.len(),
        "total_frames": writer.total_frames(),
        "total_active_frames": writer.total_active_frames(),
        "state": {
            "default": imagewam_field_stats_json(&exact_state, 1),
        },
        "action": {
            "default": imagewam_field_stats_json(&exact_action, 32),
        },
        "observation.state": exact_state,
        "action.flat": exact_action,
        "observation.base_odom": vec_stats_json(&all_odoms, true),
        "action.base_vel": vec_stats_json(&all_vels, true),
    });
    atomic_write_bytes(
        &dst_root.join("meta/dataset_stats.json"),
        &serde_json::to_vec_pretty(&exact_stats).map_err(|e| e.to_string())?,
    )?;

    Ok(MergeSummary {
        total_episodes: writer.episodes.len() as u64,
        total_frames: writer.total_frames(),
        total_active_frames: writer.total_active_frames(),
        total_tasks: writer.tasks.len(),
        dst_root: dst_root.to_path_buf(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonidle_ranges_filters_static_prefix_and_suffix() {
        let mut states = vec![[0.0_f32; 14]; 60];
        let odoms = vec![[0.0_f32; 3]; 60];
        for t in 15..45 {
            states[t][0] = (t - 15) as f32 * 0.02;
        }
        for t in 45..60 {
            states[t][0] = states[44][0];
        }
        let ranges = compute_nonidle_ranges(&states, &odoms);
        assert_eq!(ranges.len(), 1);
        assert!(ranges[0][0] <= 15 && ranges[0][0] >= 10);
        assert!(ranges[0][1] >= 45 && ranges[0][1] <= 50);
    }

    // 25 black RGB24 frames, encoded by the packaged MPEG-4 encoder at 20 fps.
    const BLACK_VIDEO: &[u8] = include_bytes!("../tests/fixtures/black-20fps.mp4");

    #[test]
    fn verify_actual_camera_samples_before_publishing() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("camera.mp4");
        fs::write(&file, BLACK_VIDEO).unwrap();
        verify_camera_video(&file, [32, 32], 20., "mpeg4", 25).unwrap();
        for (size, fps, codec, count) in [
            ([32, 32], 30., "mpeg4", 25),
            ([64, 32], 20., "mpeg4", 25),
            ([32, 32], 20., "h264", 25),
            ([32, 32], 20., "mpeg4", 24),
        ] {
            assert!(verify_camera_video(&file, size, fps, codec, count).is_err());
        }
        for end in [0, 16, BLACK_VIDEO.len() - 1] {
            fs::write(&file, &BLACK_VIDEO[..end]).unwrap();
            assert!(verify_camera_video(&file, [32, 32], 20., "mpeg4", 25).is_err());
        }
    }

    #[test]
    fn parquet_write_read_and_shard_merge_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let shard_a = root.join("shard_a");
        let shard_b = root.join("shard_b");
        let merged = root.join("merged");

        for (shard, ep_seed, task) in [
            (&shard_a, 101u64, "Open drawer and sort cubes"),
            (&shard_b, 202u64, "Sort toys onto coffee table"),
        ] {
            let mut w = FastWamDatasetWriter::open_or_create(shard, 20.0).unwrap();
            let states: Vec<[f32; 14]> = (0..25).map(|i| [i as f32 * 0.01; 14]).collect();
            let actions: Vec<[f32; 14]> = (0..25).map(|i| [(i + 1) as f32 * 0.01; 14]).collect();
            let odoms: Vec<[f32; 3]> = (0..25).map(|i| [i as f32 * 0.005, 0.0, 0.0]).collect();
            let vels = vec![[0.1_f32, 0.0, 0.0]; 25];
            let ts: Vec<f64> = (0..25).map(|i| i as f64 * 0.05).collect();

            let pq = shard.join("data/chunk-000/episode_000000.parquet");
            write_episode_parquet(&pq, &states, &actions, &odoms, &vels, &ts, 0, 0, 0).unwrap();
            for &cam in &ONBOARD_CAMERA_KEYS {
                let mp4 = shard
                    .join("videos/chunk-000")
                    .join(cam)
                    .join("episode_000000.mp4");
                fs::create_dir_all(mp4.parent().unwrap()).unwrap();
                w.cam_dims.insert(cam.to_owned(), [32, 32]);
                w.codec = "mpeg4".into();
                fs::write(&mp4, BLACK_VIDEO).unwrap();
            }
            let tid = w.task_index(task);
            w.episodes.push(EpisodeMetaEntry {
                episode_index: 0,
                tasks: vec![task.to_owned()],
                length: 25,
                active_frames: 25,
                scenario_id: format!("sc_{ep_seed}"),
                seed: ep_seed,
                domain_rand: true,
                task_index: tid,
            });
            w.nonidle_ranges
                .insert("episode_000000".to_owned(), vec![[0, 25]]);
            w.state_stats.update(&states);
            w.action_stats.update(&actions);
            w.odom_stats.update(&odoms);
            w.vel_stats.update(&vels);
            w.write_meta().unwrap();
        }

        let shards = [shard_a.clone(), shard_b.clone()];
        let summary = merge_fastwam_datasets(&merged, &shards).unwrap();
        assert_eq!(summary.total_episodes, 2);
        assert_eq!(summary.total_frames, 50);
        assert_eq!(summary.total_tasks, 2);
        assert!(merged
            .join("data/chunk-000/episode_000001.parquet")
            .is_file());
        assert!(merged
            .join("videos/chunk-000/observation.images.cam_right_wrist/episode_000001.mp4")
            .is_file());
        let stats: Value = serde_json::from_str(
            &fs::read_to_string(merged.join("meta/dataset_stats.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            stats["observation.state"]["q01"].as_array().unwrap().len(),
            14
        );
        assert_eq!(
            stats["observation.state"]["q99"].as_array().unwrap().len(),
            14
        );
        assert_eq!(
            stats["state"]["default"]["global_q01"].as_array().unwrap().len(),
            14
        );
        assert_eq!(
            stats["action"]["default"]["stepwise_mean"].as_array().unwrap().len(),
            32
        );
        assert_eq!(stats["num_episodes"].as_u64(), Some(2));
        let nonidle: Value = serde_json::from_str(
            &fs::read_to_string(merged.join("meta/nonidle_ranges.json")).unwrap(),
        )
        .unwrap();
        assert!(nonidle.get("0").is_some() && nonidle.get("1").is_some());
        let ep_stats_text =
            fs::read_to_string(merged.join("meta/episodes_stats.jsonl")).unwrap();
        let first_ep_stat: Value =
            serde_json::from_str(ep_stats_text.lines().next().unwrap()).unwrap();
        assert!(first_ep_stat["stats"]["timestamp"]["mean"].is_array());
        assert!(first_ep_stat["stats"]["timestamp"]["std"].is_array());

        let marker = merged.join("keep.txt");
        fs::write(&marker, "existing").unwrap();
        let original = fs::read(merged.join("meta/info.json")).unwrap();
        let missing = root.join("missing");
        let bad_dst = root.join("rejected");
        let empty = root.join("empty");
        FastWamDatasetWriter::open_or_create(&empty, 20.).unwrap();
        for bad in [
            vec![missing.clone()],
            vec![empty],
            vec![shard_a.clone(), missing],
            vec![shard_a.clone(), shard_a.clone()],
        ] {
            assert!(merge_fastwam_datasets(&merged, &bad).is_err());
            assert!(merge_fastwam_datasets(&bad_dst, &bad).is_err());
            assert!(!bad_dst.exists());
        }
        assert!(merge_fastwam_datasets(&merged, &shards).is_err());
        assert_eq!(fs::read(&marker).unwrap(), b"existing");
        assert_eq!(fs::read(merged.join("meta/info.json")).unwrap(), original);
        assert!(merge_fastwam_datasets(&shard_a, &shards).is_err());
        assert!(merge_fastwam_datasets(&shard_a.join("nested/out"), &shards).is_err());
        assert!(!shard_a.join("nested").exists());

        let mut modified = FastWamDatasetWriter::open_or_create(&shard_b, 20.).unwrap();
        modified.fps = 30.;
        modified.write_meta().unwrap();
        assert!(merge_fastwam_datasets(&bad_dst, &shards).is_err());
        assert!(merge_fastwam_datasets(&bad_dst, &[shard_b.clone(), shard_a.clone()]).is_err());
        modified.fps = 20.;
        modified
            .cam_dims
            .insert(ONBOARD_CAMERA_KEYS[0].to_owned(), [128, 96]);
        modified.write_meta().unwrap();
        assert!(merge_fastwam_datasets(&bad_dst, &shards).is_err());
        modified
            .cam_dims
            .insert(ONBOARD_CAMERA_KEYS[0].to_owned(), [32, 32]);
        modified.write_meta().unwrap();
        let video = shard_b
            .join("videos/chunk-000")
            .join(ONBOARD_CAMERA_KEYS[2])
            .join("episode_000000.mp4");
        fs::write(&video, &BLACK_VIDEO[..BLACK_VIDEO.len() - 8]).unwrap();
        assert!(merge_fastwam_datasets(&bad_dst, &shards).is_err());
        assert!(!bad_dst.exists());
        fs::remove_file(video).unwrap();
        assert!(merge_fastwam_datasets(&bad_dst, &shards).is_err());
        assert!(!bad_dst.exists());
        fs::remove_file(shard_b.join("meta/episodes.jsonl")).unwrap();
        assert!(merge_fastwam_datasets(&bad_dst, &shards).is_err());
        assert!(!bad_dst.exists());
    }

    #[test]
    #[ignore = "requires ffmpeg capable of encoding raw RGB24"]
    fn failed_export_is_retryable_and_commits_once() {
        let ffmpeg =
            PathBuf::from(std::env::var_os("FFMPEG_BIN").unwrap_or_else(|| "ffmpeg".into()));
        let encoder = VideoEncoder::detect(&ffmpeg).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("dataset");
        let recording = tmp.path().join("recording.json");
        let raw = tmp.path().join("onboard_raw");
        fs::create_dir(&raw).unwrap();
        let mut cameras = json!({});
        for name in ONBOARD_CAMERA_KEYS {
            let file = format!("{name}.rgb24");
            fs::write(raw.join(&file), vec![131u8; 11 * 32 * 32 * 3]).unwrap();
            cameras[name] = json!({"file":file,"width":32,"height":32});
        }
        let samples = (0..11)
            .map(|i| json!({"step":i*5,"state":vec![0.;14]}))
            .collect::<Vec<_>>();
        let rec = json!({"fps":20,"dt_s":0.01,"joints":CANONICAL_BIMANUAL_JOINTS,"samples":samples,
            "onboard_cameras":{"raw_dir":raw,"frames":11,"fps":20,"cameras":cameras}});
        fs::write(&recording, rec.to_string()).unwrap();
        let mut writer = FastWamDatasetWriter::open_or_create(&root, 20.).unwrap();
        let mut stale = FastWamDatasetWriter::open_or_create(&root, 20.).unwrap();
        let append = |writer: &mut FastWamDatasetWriter| {
            writer.append_from_recording(&recording, "demo", "move", 42, false, &ffmpeg, true)
        };
        let conflict = root.join("data/chunk-000");
        fs::create_dir(root.join("data")).unwrap();
        fs::write(&conflict, b"do not overwrite").unwrap();
        let before = fs::read(root.join("meta/info.json")).unwrap();
        assert!(append(&mut writer).is_err());
        assert_eq!(writer.episode_count(), 0);
        assert_eq!(fs::read_dir(&raw).unwrap().count(), 3);
        assert_eq!(fs::read(root.join("meta/info.json")).unwrap(), before);
        assert_eq!(fs::read(&conflict).unwrap(), b"do not overwrite");
        assert!(!root.join("videos").exists());
        fs::remove_file(conflict).unwrap();
        let late = root.join("videos/chunk-000").join(ONBOARD_CAMERA_KEYS[2]);
        fs::create_dir_all(late.parent().unwrap()).unwrap();
        fs::write(&late, b"conflict").unwrap();
        assert!(append(&mut writer).is_err());
        assert!(!root.join("data/chunk-000/episode_000000.parquet").exists());
        assert_eq!(fs::read_dir(&raw).unwrap().count(), 3);
        fs::remove_file(late).unwrap();
        let done = append(&mut writer).unwrap();
        assert!(done.parquet_path.is_file());
        assert!(done.video_paths.values().all(|p| p.is_file()));
        assert_eq!(done.episode_index, 0);
        assert_eq!(writer.episode_count(), 1);
        assert!(!raw.exists());
        let (info, schema) = read_info(&root).unwrap();
        assert_eq!(schema.codec, encoder.codec());
        assert_eq!(read_episodes(&root, &info).unwrap().len(), 1);
        assert!(append(&mut stale)
            .unwrap_err()
            .contains("Dataset has changed"));
    }
}
