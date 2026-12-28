//! 100% Pure-Rust LeRobot v2.1 / FastWAM (ImageWAM) Bimanual Dataset Writer & Shard Merger.
//!
//! Writes datasets directly readable by BOTH:
//!   - AISLE Studio's native `dorobot_studio_core::data::LeRobotDataset` player
//!   - FastWAM / ImageWAM (`FLUX.2-klein-base-4B` + Action DiT) PyTorch training on Ascend 910B1 / GPUs
//!
//! Zero Python scripts are required anywhere in the pipeline: raw RGB24 camera streams from
//! `nano_sim_server` (`cam_high`, `cam_left_wrist`, `cam_right_wrist`) are encoded in parallel
//! via `ffmpeg` to H.264 MP4 and IMMEDIATELY deleted so peak SSD footprint stays tiny (<500 MB)
//! even during distributed multi-worker collection on `ms002`–`ms004`.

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

/// Encodes a raw packed RGB24 file directly into a browser/PyTorch-compatible H.264 MP4 (`yuv420p`).
pub fn encode_rgb24_to_mp4(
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
    let fps_arg = format!("{fps:.3}");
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
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "20",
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
    let glob_idx: Vec<i64> = (0..n).map(|i| (global_start_index + i as u64) as i64).collect();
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

fn read_fixed_f32_col<const D: usize>(batch: &RecordBatch, col_name: &str) -> Result<Vec<[f32; D]>, String> {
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
    if timestamps.len() != states.len() {
        timestamps = (0..states.len()).map(|i| i as f64 / 20.0).collect();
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
            .map(|j| ((self.sum_sq[j] / n - mean[j] * mean[j]).max(0.0)).sqrt().max(1e-4))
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

/// Resumable, atomic pure-Rust LeRobot v2.1 + FastWAM dataset writer.
pub struct FastWamDatasetWriter {
    root: PathBuf,
    fps: f64,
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
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(root.join("meta")).map_err(|e| e.to_string())?;
        let mut cam_dims = BTreeMap::new();
        cam_dims.insert("observation.images.cam_high".to_owned(), [320, 240]);
        cam_dims.insert("observation.images.cam_left_wrist".to_owned(), [240, 180]);
        cam_dims.insert("observation.images.cam_right_wrist".to_owned(), [240, 180]);

        let mut writer = Self {
            root: root.clone(),
            fps: fps.max(1.0),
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

        // Resume existing metadata if present.
        let tasks_path = root.join("meta/tasks.jsonl");
        if tasks_path.is_file() {
            if let Ok(text) = fs::read_to_string(&tasks_path) {
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    if let Ok(v) = serde_json::from_str::<Value>(line) {
                        if let Some(t) = v["task"].as_str() {
                            writer.tasks.push(t.to_owned());
                        }
                    }
                }
            }
        }
        let eps_path = root.join("meta/episodes.jsonl");
        if eps_path.is_file() {
            if let Ok(text) = fs::read_to_string(&eps_path) {
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    if let Ok(e) = serde_json::from_str::<EpisodeMetaEntry>(line) {
                        writer.episodes.push(e);
                    }
                }
            }
        }
        let ep_stats_path = root.join("meta/episodes_stats.jsonl");
        if ep_stats_path.is_file() {
            if let Ok(text) = fs::read_to_string(&ep_stats_path) {
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    if let Ok(v) = serde_json::from_str::<Value>(line) {
                        writer.episode_stats_lines.push(v);
                    }
                }
            }
        }
        let ni_path = root.join("meta/nonidle_ranges.json");
        if ni_path.is_file() {
            if let Ok(text) = fs::read_to_string(&ni_path) {
                if let Ok(map) = serde_json::from_str::<BTreeMap<String, Vec<[usize; 2]>>>(&text) {
                    writer.nonidle_ranges = map;
                }
            }
        }
        // Rebuild running stats from existing Parquets on resume so dataset_stats.json stays exact.
        for ep in &writer.episodes {
            let pq = root
                .join("data")
                .join(chunk_dir(ep.episode_index))
                .join(format!("{}.parquet", episode_stem(ep.episode_index)));
            if let Ok(arr) = read_episode_parquet(&pq) {
                writer.state_stats.update(&arr.states);
                writer.action_stats.update(&arr.actions);
                writer.odom_stats.update(&arr.odoms);
                writer.vel_stats.update(&arr.base_vels);
            }
        }
        if writer.episodes.is_empty() {
            writer.write_meta()?;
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

    /// Converts one passing `recording.json` + 3 raw `.rgb24` onboard camera streams into a
    /// committed LeRobot v2.1 / FastWAM episode, encoding H.264 in parallel and immediately
    /// deleting raw `.rgb24` files to keep SSD usage minimal.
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
        let rec_text = fs::read_to_string(recording_json_path)
            .map_err(|e| format!("Read {} failed: {e}", recording_json_path.display()))?;
        let rec: Value = serde_json::from_str(&rec_text)
            .map_err(|e| format!("Parse {} failed: {e}", recording_json_path.display()))?;

        let rec_fps = rec["fps"].as_f64().unwrap_or(self.fps).max(1.0);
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
            let dt = (timestamps[t + 1] - timestamps[t]).max(1.0 / rec_fps);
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
        let raw_dir_str = onboard["raw_dir"]
            .as_str()
            .ok_or_else(|| "recording.json missing onboard_cameras.raw_dir (enable capture_onboard_cameras)".to_owned())?;
        let raw_dir = PathBuf::from(raw_dir_str);
        let cams_obj = onboard["cameras"]
            .as_object()
            .ok_or_else(|| "recording.json missing onboard_cameras.cameras".to_owned())?;

        let ep_idx = self.episodes.iter().map(|e| e.episode_index + 1).max().unwrap_or(0);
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
            let w = cinfo["width"].as_u64().unwrap_or(240) as u32;
            let h = cinfo["height"].as_u64().unwrap_or(180) as u32;
            let raw_path = raw_dir.join(fname);
            let expected_bytes = (n as u64) * (w as u64) * (h as u64) * 3;
            let actual_bytes = fs::metadata(&raw_path)
                .map_err(|e| format!("Stat {} failed: {e}", raw_path.display()))?
                .len();
            if actual_bytes < expected_bytes {
                return Err(format!(
                    "Truncated raw video {}: got {actual_bytes}B, expected >= {expected_bytes}B ({n} frames @ {w}x{h})",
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

        // Encode all 3 onboard cameras in parallel (3x faster) using ffmpeg H.264.
        let mut video_paths = BTreeMap::new();
        std::thread::scope(|scope| -> Result<(), String> {
            let mut handles = Vec::new();
            for (key, raw_path, w, h, dst_mp4) in &encode_jobs {
                handles.push((
                    key.clone(),
                    dst_mp4.clone(),
                    scope.spawn(move || {
                        encode_rgb24_to_mp4(ffmpeg_bin, raw_path, *w, *h, rec_fps, dst_mp4)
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

        // IMMEDIATELY reclaim raw .rgb24 disk space (~150-300 MB/ep) once MP4s succeed!
        if delete_raw_after_encode && raw_dir.is_dir() {
            let _ = fs::remove_dir_all(&raw_dir);
        }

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
                "timestamp": {
                    "min": [timestamps.first().copied().unwrap_or(0.0)],
                    "max": [timestamps.last().copied().unwrap_or(0.0)],
                    "count": [n],
                },
            }
        });
        self.episode_stats_lines.push(ep_stat_entry);
        self.nonidle_ranges.insert(stem.clone(), ranges.clone());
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

        Ok(AppendedEpisodeSummary {
            episode_index: ep_idx,
            length: n as u64,
            active_frames,
            nonidle_ranges: ranges,
            parquet_path,
            video_paths,
        })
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
                            "video.codec": "h264",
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

        let global_stats = json!({
            "schema": "fastwam.dataset_stats/1",
            "robot_type": "adora_nano_bimanual",
            "fps": self.fps,
            "total_episodes": total_episodes,
            "total_frames": total_frames,
            "total_active_frames": total_active_frames,
            "observation.state": self.state_stats.to_json(),
            "action": self.action_stats.to_json(),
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
pub fn merge_fastwam_datasets(dst_root: &Path, src_roots: &[PathBuf]) -> Result<MergeSummary, String> {
    if src_roots.is_empty() {
        return Err("merge_fastwam_datasets requires at least one source shard".to_owned());
    }
    if dst_root.exists() {
        let _ = fs::remove_dir_all(dst_root);
    }
    fs::create_dir_all(dst_root.join("meta")).map_err(|e| e.to_string())?;

    let mut writer = FastWamDatasetWriter::open_or_create(dst_root, 20.0)?;
    let mut all_states: Vec<[f32; 14]> = Vec::new();
    let mut all_actions: Vec<[f32; 14]> = Vec::new();
    let mut all_odoms: Vec<[f32; 3]> = Vec::new();
    let mut all_vels: Vec<[f32; 3]> = Vec::new();

    for src in src_roots {
        let info_path = src.join("meta/info.json");
        if !info_path.is_file() {
            continue;
        }
        if let Ok(text) = fs::read_to_string(&info_path) {
            if let Ok(info) = serde_json::from_str::<Value>(&text) {
                if let Some(f) = info["fps"].as_f64().filter(|&v| v > 0.0) {
                    writer.fps = f;
                }
                for &cam_key in &ONBOARD_CAMERA_KEYS {
                    if let (Some(h), Some(w)) = (
                        info["features"][cam_key]["shape"][0].as_u64(),
                        info["features"][cam_key]["shape"][1].as_u64(),
                    ) {
                        writer.cam_dims.insert(cam_key.to_owned(), [w as u32, h as u32]);
                    }
                }
            }
        }
        let eps_text = fs::read_to_string(src.join("meta/episodes.jsonl"))
            .map_err(|e| format!("Read {}/meta/episodes.jsonl failed: {e}", src.display()))?;
        let src_nonidle: BTreeMap<String, Vec<[usize; 2]>> =
            fs::read_to_string(src.join("meta/nonidle_ranges.json"))
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();

        for line in eps_text.lines().filter(|l| !l.trim().is_empty()) {
            let src_ep: EpisodeMetaEntry = serde_json::from_str(line)
                .map_err(|e| format!("Parse episodes.jsonl in {} failed: {e}", src.display()))?;
            let src_chunk = chunk_dir(src_ep.episode_index);
            let src_stem = episode_stem(src_ep.episode_index);
            let src_pq = src
                .join("data")
                .join(&src_chunk)
                .join(format!("{src_stem}.parquet"));
            let arr = read_episode_parquet(&src_pq)?;

            // Verify all 3 MP4s exist before allocating destination index.
            let mut src_mp4s = Vec::new();
            for &cam_key in &ONBOARD_CAMERA_KEYS {
                let p = src
                    .join("videos")
                    .join(&src_chunk)
                    .join(cam_key)
                    .join(format!("{src_stem}.mp4"));
                if !p.is_file() {
                    return Err(format!("Missing video during merge: {}", p.display()));
                }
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
                .get(&src_stem)
                .cloned()
                .unwrap_or_else(|| compute_nonidle_ranges(&arr.states, &arr.odoms));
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
                }
            }));
            writer.nonidle_ranges.insert(dst_stem, ranges);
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
    // Upgrade merged `dataset_stats.json` with exact global `q01`/`q99` quantiles!
    let exact_stats = json!({
        "schema": "fastwam.dataset_stats/1",
        "robot_type": "adora_nano_bimanual",
        "fps": writer.fps,
        "total_episodes": writer.episodes.len(),
        "total_frames": writer.total_frames(),
        "total_active_frames": writer.total_active_frames(),
        "observation.state": vec_stats_json(&all_states, true),
        "action": vec_stats_json(&all_actions, true),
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

    #[test]
    fn parquet_write_read_and_shard_merge_roundtrip() {
        let root = std::env::temp_dir().join(format!(
            "test_fastwam_dataset_merge_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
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
                let mp4 = shard.join("videos/chunk-000").join(cam).join("episode_000000.mp4");
                fs::create_dir_all(mp4.parent().unwrap()).unwrap();
                fs::write(&mp4, b"FAKE_MP4_BYTES").unwrap();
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
            w.nonidle_ranges.insert("episode_000000".to_owned(), vec![[0, 25]]);
            w.state_stats.update(&states);
            w.action_stats.update(&actions);
            w.odom_stats.update(&odoms);
            w.vel_stats.update(&vels);
            w.write_meta().unwrap();
        }

        let summary = merge_fastwam_datasets(&merged, &[shard_a, shard_b]).unwrap();
        assert_eq!(summary.total_episodes, 2);
        assert_eq!(summary.total_frames, 50);
        assert_eq!(summary.total_tasks, 2);
        assert!(merged.join("data/chunk-000/episode_000001.parquet").is_file());
        assert!(merged
            .join("videos/chunk-000/observation.images.cam_right_wrist/episode_000001.mp4")
            .is_file());
        let stats: Value = serde_json::from_str(
            &fs::read_to_string(merged.join("meta/dataset_stats.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(stats["observation.state"]["q01"].as_array().unwrap().len(), 14);
        assert_eq!(stats["observation.state"]["q99"].as_array().unwrap().len(), 14);

        let _ = fs::remove_dir_all(&root);
    }
}
