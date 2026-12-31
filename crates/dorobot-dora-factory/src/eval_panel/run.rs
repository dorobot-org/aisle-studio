//! One immutable run manifest, one validated receipt per expected trial.
//! Shards hold only their own trial locks during simulation. A process exit
//! releases its locks. Infrastructure failures can be retried without ever
//! entering the score denominator.
use super::{
    judge, sha256_hex, summarize_panel_decision, EpisodeEvalRecord, EvalPanelEntry,
    EvalPanelManifest, PanelEvalDecision, JUDGE_CONTRACT_VERSION, STANDARD_SCENARIOS,
};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn read<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let bytes = fs::read(path).map_err(|e| format!("Read {}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("Parse {}: {e}", path.display()))
}

pub fn atomic_write(path: &Path, data: &impl Serialize) -> Result<(), String> {
    let write = || -> std::io::Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut temp, data).map_err(std::io::Error::other)?;
        temp.flush()?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|e| e.error)?;
        Ok(())
    };
    write().map_err(|e| format!("Publish {}: {e}", path.display()))
}

pub fn digest(data: &impl Serialize) -> Result<String, String> {
    Ok(sha256_hex(
        &serde_json::to_vec(data).map_err(|e| e.to_string())?,
    ))
}

pub fn file_digest(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("Open {}: {e}", path.display()))?;
    let mut state = Sha256::new();
    std::io::copy(&mut file, &mut state).map_err(|e| format!("Hash {}: {e}", path.display()))?;
    Ok(format!("{:x}", state.finalize()))
}

pub(super) fn source_id(wam: bool) -> String {
    // Keep provenance even when a JIT tree has no .git directory.
    let mut hash = Sha256::new();
    hash.update(include_bytes!("../eval_panel.rs"));
    hash.update(include_bytes!("judge.rs"));
    hash.update(include_bytes!("run.rs"));
    hash.update(include_bytes!("audit.rs"));
    hash.update(include_bytes!("../../../dorobot-types/src/placement.rs"));
    hash.update(include_bytes!("../http.rs"));
    hash.update(include_bytes!("../rsi.rs"));
    if wam {
        hash.update(include_bytes!("promotion.rs"));
        hash.update(include_bytes!("../imagewam_client/navigation.rs"));
        hash.update(include_bytes!("../l2_skills.rs"));
        hash.update(include_bytes!("../l2_graph.rs"));
        hash.update(include_bytes!("../imagewam_client.rs"));
        hash.update(include_bytes!("../system2_orchestrator.rs"));
        hash.update(include_bytes!("../bin/imagewam_eval_suite.rs"));
    } else {
        hash.update(include_bytes!("../l2_graph.rs"));
        hash.update(include_bytes!("../bin/dora_skill_factory.rs"));
    }
    format!("{:x}", hash.finalize())
}

pub(super) fn directory_lock(path: &Path) -> Result<File, String> {
    fs::create_dir_all(path).map_err(|e| format!("Create {}: {e}", path.display()))?;
    let file = File::open(path).map_err(|e| e.to_string())?;
    file.lock()
        .map_err(|e| format!("Lock {}: {e}", path.display()))?;
    Ok(file)
}

fn remove_artifact(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Invalidate {}: {e}", path.display())),
    }
}

fn filename(entry: &EvalPanelEntry) -> String {
    format!(
        "{:03}_{}_seed{}.json",
        entry.index, entry.scenario_id, entry.seed
    )
}

pub struct Run {
    pub root: PathBuf,
    pub panel: EvalPanelManifest,
    pub scenarios: BTreeMap<String, Value>,
    pub fingerprint: String,
    pub settings: Value,
    controller: String,
}

pub struct Trial<'a> {
    run: &'a Run,
    pub entry: &'a EvalPanelEntry,
    _lock: File,
}

impl Run {
    pub fn open(
        root: &Path,
        panel: EvalPanelManifest,
        controller: &str,
        settings: Value,
        resolve: impl Fn(&str) -> PathBuf,
    ) -> Result<Self, String> {
        let mut scenarios = BTreeMap::new();
        let mut hashes = BTreeMap::new();
        for id in STANDARD_SCENARIOS {
            let path = resolve(id);
            let scenario: Value = read(&path)?;
            if scenario["id"] != id
                || !scenario["judge_predicates"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty())
            {
                return Err(format!(
                    "Missing scenario identity or judge contract: {}",
                    path.display()
                ));
            }
            hashes.insert(id, digest(&scenario)?);
            scenarios.insert(id.to_owned(), scenario);
        }
        let manifest_path = root.join("manifest_lock.json");
        let _guard = directory_lock(root)?;
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let entries = root.join("episodes");
        let mut settings = settings;
        settings["scenario_sha256"] = json!(hashes);
        settings["source_sha256"] = json!(source_id(settings["kind"] == "imagewam"));
        let expected = json!({
            "schema":"aisle.eval_manifest_lock/v2",
            "panel_id":panel.panel_id,"panel_sha256":panel.entries_sha256,
            "scenario_sha256":hashes,"controller":controller,"settings":settings,
            "judge_contract_version":JUDGE_CONTRACT_VERSION,
            "source_sha256":settings["source_sha256"],
            "git_revision":std::process::Command::new("git").args(["rev-parse","HEAD"]).output()
                .ok().filter(|o|o.status.success()).map(|o|String::from_utf8_lossy(&o.stdout).trim().to_owned()),
        });
        let manifest: Value = if manifest_path.try_exists().map_err(|e| e.to_string())? {
            let current: Value = read(&manifest_path)?;
            if current["identity"] != expected || !current["instance"].is_string() {
                return Err("Run identity changed. Use a new output directory".into());
            }
            current
        } else {
            if entries.try_exists().map_err(|e| e.to_string())?
                && fs::read_dir(&entries)
                    .map_err(|e| e.to_string())?
                    .next()
                    .is_some()
                || [
                    "decision.json",
                    "gate_verdict.json",
                    "fp_audit_queue.json",
                    "fp_audit.json",
                ]
                .iter()
                .any(|n| root.join(n).exists())
            {
                return Err(
                    "Existing artifacts lack a matching manifest. Use a new output directory"
                        .into(),
                );
            }
            let instance = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_nanos()
                .to_string();
            let value = json!({"identity":expected,"instance":instance});
            atomic_write(&manifest_path, &value)?;
            value
        };
        fs::create_dir_all(&entries).map_err(|e| e.to_string())?;
        // Do this before work starts so a failed rerun cannot advertise a
        // previous verdict. Only touch artifacts from this exact run.
        for name in ["gate_verdict.json", "decision.json", "fp_audit_queue.json"] {
            remove_artifact(&root.join(name))?;
        }
        Ok(Self {
            root,
            panel,
            controller: controller.to_owned(),
            scenarios,
            settings,
            fingerprint: digest(&manifest)?,
        })
    }

    fn path(&self, entry: &EvalPanelEntry) -> PathBuf {
        self.root.join("episodes").join(filename(entry))
    }

    pub fn start<'a>(&'a self, entry: &'a EvalPanelEntry) -> Result<Option<Trial<'a>>, String> {
        let lock = directory_lock(&self.root.join(".trials").join(entry.index.to_string()))?;
        if self.path(entry).try_exists().map_err(|e| e.to_string())? {
            self.load(entry)?;
            return Ok(None);
        }
        Ok(Some(Trial {
            run: self,
            entry,
            _lock: lock,
        }))
    }

    fn load(&self, entry: &EvalPanelEntry) -> Result<EpisodeEvalRecord, String> {
        let receipt = self.path(entry);
        let row: EpisodeEvalRecord = read(&receipt)?;
        let at = || format!("Invalid or inconsistent receipt {}", receipt.display());
        if row.run_sha256 != self.fingerprint {
            return Err(at());
        }
        let evidence = Path::new(row.evidence_dir.as_deref().ok_or_else(at)?);
        if evidence_digest(evidence, self.settings["kind"] == "imagewam")? != row.evidence_sha256 {
            return Err(format!("Replay changed for trial {}", entry.index));
        }
        let seal: Value = read(&evidence.join("trial.json"))?;
        if seal["receipt_sha256"] != digest(&row)? {
            return Err(at());
        }
        let verdict: Value = read(&evidence.join("judge.json"))?;
        self.validate(entry, &row, &verdict, evidence)?;
        Ok(row)
    }

    fn validate(
        &self,
        entry: &EvalPanelEntry,
        row: &EpisodeEvalRecord,
        verdict: &Value,
        dir: &Path,
    ) -> Result<(), String> {
        let scenario = &self.scenarios[&entry.scenario_id];
        let (_, perturbation) =
            super::build_panel_reset_payload(scenario, entry, &self.panel.panel_id);
        let controller_ok = if self.settings["kind"] == "reference" {
            validate_reference(dir, verdict, row.timed_out)?
        } else {
            !row.timed_out
        };
        if row.index != entry.index
            || row.seed != entry.seed
            || row.scenario_id != entry.scenario_id
            || row.error.is_some()
            || row.sim_ticks == 0
            || !row.wall_time_s.is_finite()
            || row.wall_time_s < 0.
            || !row.sim_time_s.is_finite()
            || row.sim_time_s <= 0.
            || row.passed != (row.subgoals.binary_passed && controller_ok)
            || row.perturbation != perturbation
            || verdict["tick"].as_u64() != Some(row.sim_ticks)
            || verdict["sim_time_s"].as_f64() != Some(row.sim_time_s)
            || judge::rescore(verdict, scenario)? != row.subgoals
        {
            return Err(format!("Invalid result for trial {}", entry.index));
        }
        let result: Value = read(&dir.join("result.json"))?;
        if self.settings["kind"] == "imagewam" {
            validate_trace(&self.settings, row, verdict, dir, &result)?;
        } else if result != *verdict || row.avg_infer_ms.is_some() || row.max_chunk_ms.is_some() {
            return Err(format!(
                "Reference result mismatch for trial {}",
                entry.index
            ));
        }
        Ok(())
    }

    pub fn decision(&self) -> Result<PanelEvalDecision, String> {
        let manifest: Value = read(&self.root.join("manifest_lock.json"))?;
        if self.fingerprint != digest(&manifest)? {
            return Err("Manifest changed during execution".into());
        }
        let dir = self.root.join("episodes");
        let files = fs::read_dir(&dir).map_err(|e| e.to_string())?;
        let mut count = 0;
        for file in files {
            let path = file.map_err(|e| e.to_string())?.path();
            if path.extension().is_some_and(|e| e == "json") {
                count += 1;
            }
        }
        if count != self.panel.entries.len() || count == 0 {
            return Err(format!(
                "Incomplete panel: {count} receipts for {} expected trials",
                self.panel.entries.len()
            ));
        }
        let records = self
            .panel
            .entries
            .iter()
            .map(|e| self.load(e))
            .collect::<Result<Vec<_>, _>>()?;
        let id = self
            .root
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("Invalid run directory")?;
        let mut decision = summarize_panel_decision(id, &self.panel, &self.controller, records);
        decision.settings = self.settings.clone();
        Ok(decision)
    }
}

fn evidence_digest(dir: &Path, wam: bool) -> Result<String, String> {
    let mut files = vec![
        "gpu_frames.json",
        "recording.json",
        "judge.json",
        "result.json",
    ];
    if wam {
        files.push("imagewam_trace.json");
    } else {
        files.push("dora.log");
    }
    let mut hashes = Vec::new();
    for file in files {
        hashes.push(file_digest(&dir.join(file))?);
    }
    digest(&hashes)
}

impl Trial<'_> {
    pub fn record(
        self,
        mut row: EpisodeEvalRecord,
        verdict: &Value,
        dir: &Path,
    ) -> Result<(), String> {
        let dir = dir.canonicalize().map_err(|e| e.to_string())?;
        self.run.validate(self.entry, &row, verdict, &dir)?;
        let replay: Value = read(&dir.join("gpu_frames.json"))?;
        let rec: Value = read(&dir.join("recording.json"))?;
        if !crate::imagewam_client::usable_frames(&replay, &rec) {
            return Err(format!("Unusable replay for trial {}", self.entry.index));
        }
        atomic_write(&dir.join("judge.json"), verdict)?;
        row.run_sha256 = self.run.fingerprint.clone();
        row.evidence_dir = Some(dir.to_str().ok_or("Non-UTF8 evidence path")?.to_owned());
        row.evidence_sha256 = evidence_digest(&dir, self.run.settings["kind"] == "imagewam")?;
        atomic_write(
            &dir.join("trial.json"),
            &json!({"receipt_sha256":digest(&row)?}),
        )?;
        // Only this last rename commits the trial. An interruption at any
        // prior step leaves the index eligible for a fresh attempt.
        atomic_write(&self.run.path(self.entry), &row)
    }
}

fn validate_trace(
    settings: &Value,
    row: &EpisodeEvalRecord,
    verdict: &Value,
    dir: &Path,
    result: &Value,
) -> Result<(), String> {
    let trace: Vec<Value> = read(&dir.join("imagewam_trace.json"))?;
    let policy = &result["imagewam"];
    let bad = || {
        format!(
            "Prediction identity or timing mismatch on trial {}",
            row.index
        )
    };
    let variable_cycles = settings["system2"] == true;
    let required_keys: &[&str] = if variable_cycles {
        &[
            "model",
            "checkpoint_sha256",
            "action_space",
            "best_of_k",
            "flow_steps",
        ]
    } else {
        &[
            "model",
            "checkpoint_sha256",
            "action_space",
            "best_of_k",
            "cycles",
            "flow_steps",
        ]
    };
    if row.timed_out
        || result["scenario_id"] != row.scenario_id
        || result["judge"] != *verdict
        || result["passed"] != row.passed
        || result["task_success"] != row.passed
        || result["judge_available"] != true
        || required_keys
            .iter()
            .any(|k| settings[*k].is_null() || policy[*k] != settings[*k])
        || (!variable_cycles && settings["cycles"].as_u64() != Some(trace.len() as u64))
        || (variable_cycles && policy["cycles"].as_u64() != Some(trace.len() as u64))
        || trace.is_empty()
    {
        return Err(bad());
    }
    let mut total = 0.;
    let mut worst = 0_f64;
    for (cycle, chunk) in trace.iter().enumerate() {
        let ms = chunk["infer_ms"]
            .as_f64()
            .filter(|v| *v > 0.)
            .ok_or_else(bad)?;
        if chunk["cycle"] != cycle
            || chunk["model"] != settings["model"]
            || chunk["checkpoint_sha256"] != settings["checkpoint_sha256"]
            || chunk["best_of_k_candidates"] != settings["best_of_k"]
        {
            return Err(bad());
        }
        for key in ["candidate_infer_ms", "candidate_roundtrip_ms"] {
            let calls = chunk[key].as_array().ok_or_else(bad)?;
            let mut cost = 0.;
            for c in calls {
                cost += c.as_f64().filter(|v| *v >= 0.).ok_or_else(bad)?;
            }
            if calls.is_empty() || settings["best_of_k"] != calls.len() || cost > ms + 1e-6 {
                return Err(bad());
            }
        }
        total += ms;
        worst = worst.max(ms);
    }
    if row.avg_infer_ms != Some(total / trace.len() as f64) || row.max_chunk_ms != Some(worst) {
        return Err(bad());
    }
    Ok(())
}

/// Rebuild an existing score without invalidating it or writing to its root.
/// The caller supplies the expected locked panel and the candidate scenarios.
/// A standalone decision file or a self-reported aggregate is insufficient.
pub fn verified_decision(
    path: &Path,
    panel: &EvalPanelManifest,
    scenarios: &BTreeMap<String, Value>,
) -> Result<PanelEvalDecision, String> {
    if path.file_name() != Some(std::ffi::OsStr::new("decision.json")) {
        return Err(format!(
            "Expected a run decision.json at {}",
            path.display()
        ));
    }
    let path = path
        .canonicalize()
        .map_err(|e| format!("Open {}: {e}", path.display()))?;
    let root = path.parent().ok_or("Missing run directory")?;
    let _lock = directory_lock(root)?;
    let submitted: PanelEvalDecision = read(&path)?;
    let manifest: Value = read(&root.join("manifest_lock.json"))?;
    let identity = &manifest["identity"];
    let settings = &identity["settings"];
    if manifest["instance"].as_str().is_none_or(str::is_empty)
        || identity["schema"] != "aisle.eval_manifest_lock/v2"
        || identity["panel_id"] != panel.panel_id
        || identity["panel_sha256"] != panel.entries_sha256
        || identity["judge_contract_version"] != JUDGE_CONTRACT_VERSION
        || identity["controller"] != submitted.controller
        || submitted.controller.trim().is_empty()
        || settings["kind"] != "imagewam"
        || settings["model"].as_str().is_none_or(str::is_empty)
        || crate::imagewam_client::checkpoint_digest(
            settings["checkpoint_sha256"].as_str().unwrap_or(""),
        )
        .is_err()
        || identity["source_sha256"] != settings["source_sha256"]
        || !identity["source_sha256"].is_string()
        || identity["scenario_sha256"] != settings["scenario_sha256"]
    {
        return Err(format!(
            "Incompatible {} manifest in {}",
            panel.panel_id,
            root.display()
        ));
    }
    for id in STANDARD_SCENARIOS {
        if settings["scenario_sha256"][id] != digest(scenarios.get(id).ok_or("Missing scenario")?)?
        {
            return Err(format!("Different scenario definition for {id}"));
        }
    }
    let run = Run {
        root: root.to_owned(),
        panel: panel.clone(),
        scenarios: scenarios.clone(),
        controller: submitted.controller.clone(),
        settings: settings.clone(),
        fingerprint: digest(&manifest)?,
    };
    let verified = run.decision()?;
    if digest(&submitted)? != digest(&verified)? {
        return Err(format!(
            "Decision differs from trial evidence in {}",
            root.display()
        ));
    }
    Ok(verified)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval_panel::{audit, build_panel_reset_payload, build_standard_panels};
    use std::collections::BTreeSet;

    fn fixture(root: &Path) -> EvalPanelManifest {
        for id in STANDARD_SCENARIOS {
            let mut scenario = crate::eval_panel::judge::tests::drawer().0;
            scenario["id"] = json!(id);
            scenario["robot_start"] = json!([0., 0., 0.]);
            scenario["scene"] = json!({"objects":[]});
            scenario["dynamic_objects"] = json!([]);
            atomic_write(&root.join(id), &scenario).unwrap();
        }
        build_standard_panels(&BTreeSet::new()).unwrap().0
    }

    fn write_trial(run: &Run, e: &EvalPanelEntry, pass: bool) {
        let sc = &run.scenarios[&e.scenario_id];
        let mut sample = crate::eval_panel::judge::tests::drawer().1;
        sample["passed"] = json!(pass);
        sample["task_success"] = json!(pass);
        sample["checks"][0]["passed"] = json!(pass);
        if !pass {
            sample["checks"][0]["measured"]["peak_distance_m"] = json!(0.1);
        }
        let mut frames = vec![sample; 10];
        for (i, f) in frames.iter_mut().enumerate() {
            f["tick"] = json!(5 * i + 5);
            f["eval"]["tick"] = f["tick"].clone();
        }
        let mut verdict = frames.last().unwrap().clone();
        verdict["settle_samples"] = json!(frames);
        verdict["sim_time_s"] = json!(0.5);
        verdict["judge_contract_version"] = json!(JUDGE_CONTRACT_VERSION);
        verdict["settle_window_ok"] = json!(pass);
        let m = judge::rescore(&verdict, sc).unwrap();
        let (_, perturbation) = build_panel_reset_payload(sc, e, &run.panel.panel_id);
        let dir = run.root.join("evidence").join(e.index.to_string());
        fs::create_dir_all(&dir).unwrap();
        let replay = json!({"robot":"Nano","frames":[{"tick":50,"step":50,
            "base_pos":[0,0,0],"base_quat":[0,0,0,1],"link_poses":[["base",[0,0,0],[0,0,0,1]]]}]});
        atomic_write(&dir.join("gpu_frames.json"), &replay).unwrap();
        atomic_write(
            &dir.join("recording.json"),
            &json!({"samples":[{"step":50}]}),
        )
        .unwrap();
        verdict["reference_execution"] = reference_execution(0, false, "").unwrap();
        fs::write(dir.join("dora.log"), "").unwrap();
        atomic_write(&dir.join("result.json"), &verdict).unwrap();
        let row = EpisodeEvalRecord {
            run_sha256: String::new(),
            evidence_sha256: String::new(),
            index: e.index,
            scenario_id: e.scenario_id.clone(),
            seed: e.seed,
            passed: pass,
            timed_out: false,
            sim_ticks: 50,
            sim_time_s: 0.5,
            wall_time_s: 1.,
            avg_infer_ms: None,
            max_chunk_ms: None,
            subgoals: m,
            perturbation,
            error: None,
            evidence_dir: None,
        };
        run.start(e)
            .unwrap()
            .unwrap()
            .record(row, &verdict, &dir)
            .unwrap();
    }

    #[test]
    fn incomplete_or_changed_panel_never_scores() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let panel = fixture(root);
        let run = Run::open(root, panel, "test", json!({"kind":"reference"}), |id| {
            root.join(id)
        })
        .unwrap();
        assert!(run.decision().is_err());
        for e in &run.panel.entries {
            write_trial(&run, e, e.index < 8);
        }
        let complete = run.decision().unwrap();
        assert_eq!((complete.episodes_passed, complete.episodes_total), (8, 30));
        let entry = &run.panel.entries[0];
        assert!(run.start(entry).unwrap().is_none());
        let file = run.path(entry);
        let copy = root.join("episodes/duplicate.json");
        fs::copy(&file, &copy).unwrap();
        assert!(run.decision().is_err());
        fs::remove_file(copy).unwrap();
        let valid: Value = read(&file).unwrap();
        for (key, value) in [
            ("seed", json!(7)),
            ("index", json!(8)),
            ("scenario_id", json!("other")),
            ("run_sha256", json!("old")),
            ("error", json!("unavailable")),
        ] {
            let mut altered = valid.clone();
            altered[key] = value;
            atomic_write(&file, &altered).unwrap();
            assert!(run.start(entry).is_err());
            assert!(run.decision().is_err());
        }
        fs::remove_file(&file).unwrap();
        assert!(run.decision().is_err());
        atomic_write(&file, &valid).unwrap();
        for e in &run.panel.entries[8..] {
            fs::write(run.path(e), b"{").unwrap();
        }
        assert!(run.decision().is_err());
        assert!(run.start(&run.panel.entries[8]).is_err());
        fs::write(root.join("evidence/0/gpu_frames.json"), b"{}").unwrap();
        assert!(run.start(entry).is_err());
    }

    #[test]
    fn only_identical_settings_resume_and_publication_fails_closed() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let panel = fixture(root);
        let open = |which: &str, config: Value| {
            Run::open(root, panel.clone(), which, config, |id| root.join(id))
        };
        let config = json!({"kind":"reference","model":"m","k":2,"exec_horizon":8,"cycles":10});
        let a = open("a", config.clone()).unwrap();
        let e = &a.panel.entries[0];
        // Dropping an uncommitted trial leaves its index retryable.
        drop(a.start(e).unwrap().unwrap());
        write_trial(&a, e, true);
        let b = open("a", config.clone()).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);
        assert!(b.start(e).unwrap().is_none());
        for field in ["model", "k", "exec_horizon", "cycles"] {
            let mut changed = config.clone();
            changed[field] = json!("different");
            assert!(open("a", changed).is_err());
        }
        assert!(open("b", config.clone()).is_err());
        fs::write(root.join("gate_verdict.json"), b"stale").unwrap();
        fs::create_dir(root.join("decision.json")).unwrap();
        assert!(open("a", config).is_err());
        assert!(!root.join("gate_verdict.json").exists());
        fs::remove_dir(root.join("decision.json")).unwrap();
        fs::create_dir(root.join("fp_audit_queue.json")).unwrap();
        let d = crate::eval_panel::tests::make_rec(&panel, 5);
        assert!(audit::publish(root, &d).is_err());
        assert!(!root.join("decision.json").exists());
    }
}

/// A safety stop, missed grasp or other terminal action failure exits the
/// orchestrator with code 1. The Dora CLI uses the same code for a broken
/// dataflow. Accept only known task failures, with independent judge data
/// and a replay. Unknown exits and transport failures remain retryable.
pub fn reference_execution(code: i32, timed_out: bool, log: &str) -> Result<Value, String> {
    let mut outcome = json!({"exit_code":code,"timed_out":timed_out});
    if timed_out || code == 0 {
        return Ok(outcome);
    }
    if code == 1 {
        for line in log.lines() {
            let Some((_, reason)) =
                line.split_once("[nano_dora_node:skill-orchestrator] ERROR: L2 ")
            else {
                continue;
            };
            let lower = reason.to_ascii_lowercase();
            if [
                "connection",
                "http ",
                "timed out",
                "timeout",
                "broken pipe",
                "channel closed",
                "unavailable",
                "failed to send",
                "failed to receive",
                "socket",
                "decode",
                "parse",
                "unexpected eof",
                "invalid json",
                "no response",
                "rpc error",
            ]
            .iter()
            .any(|token| lower.contains(token))
            {
                break;
            }
            if [
                "Wheel guard unsafe:",
                "failed to deliver '",
                "did not hold object after retry",
                "no collision-free path",
                "ended outside centered grasp zone",
                "Unable to visually detect",
                "failed to converge",
                "could not see drawer handle",
                "only opened drawer by",
                "left drawer ",
                "pre-hook IK failed",
                "descend IK failed",
                "face_heading(",
            ]
            .iter()
            .any(|token| reason.contains(token))
            {
                outcome["controller_failure"] = json!(reason.trim());
                return Ok(outcome);
            }
        }
    }
    Err(format!("Unverified controller exit {code}"))
}

fn validate_reference(dir: &Path, verdict: &Value, timed_out: bool) -> Result<bool, String> {
    let status = &verdict["reference_execution"];
    let code = status["exit_code"]
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or("Missing controller exit status")?;
    let log = fs::read_to_string(dir.join("dora.log")).map_err(|e| e.to_string())?;
    if reference_execution(code, timed_out, &log)? != *status {
        return Err("Dora outcome does not match its log".into());
    }
    Ok(code == 0 && !timed_out)
}

#[cfg(test)]
mod controller_tests {
    use super::*;
    #[test]
    fn safety_aborts_and_failed_manipulation_count_but_unverified_exits_retry() {
        let start = "[nano_dora_node:skill-orchestrator] ERROR: L2 ";
        let guard=format!("{start}visual_close_drawer(Plastic Drawer Tray) failed: Wheel guard unsafe: ok=false, tilt=6.98deg, peak=12.89deg");
        let result = reference_execution(1, false, &guard).unwrap();
        assert!(result["controller_failure"].is_string());
        assert!(reference_execution(
            1,
            false,
            &format!("{start}orchestrator failed to deliver 'red'")
        )
        .is_ok());
        assert!(reference_execution(1,false,&format!("{start}skill_visual_grasp(red) failed: did not hold object after retry: connection refused")).is_err());
        assert!(reference_execution(1, false, "failed to launch node").is_err());
        assert!(reference_execution(1, false, "").is_err());
        assert!(reference_execution(101, false, &guard).is_err());
        assert!(reference_execution(124, true, "").is_ok());
    }
}
