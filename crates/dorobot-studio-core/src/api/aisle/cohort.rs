//! Verify measured trial results and match comparable repetitions by identity.
use super::cube_counts;
use crate::api::native_batch::trial_dir;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub(super) struct NativeCase {
    index: usize,
    pub(super) seed: Option<u64>,
    robot: String,
    task: String,
    repetition: Option<u64>,
    pub(super) passed: bool,
    pub(super) verified: bool,
    guard_bypasses: Option<u64>,
    pub(super) reasons: Vec<String>,
}

fn wilson_interval_95(successes: usize, total: usize) -> [f64; 2] {
    if total == 0 {
        return [0.0, 0.0];
    }
    let n = total as f64;
    let p = successes as f64 / n;
    let z = 1.959963984540054;
    let z2 = z * z;
    let denom = 1.0 + z2 / n;
    let center = (p + z2 / (2.0 * n)) / denom;
    let half = (z * ((p * (1.0 - p) + z2 / (4.0 * n)) / n).sqrt()) / denom;
    [
        (center - half).clamp(0.0, 1.0),
        (center + half).clamp(0.0, 1.0),
    ]
}

fn format_native_failure_reason(r: &Value) -> String {
    let kind = r["kind"].as_str().unwrap_or("");
    if let Some((placed, target)) = cube_counts(r) {
        if let Some(reason) = r["reason"].as_str().filter(|s| !s.is_empty()) {
            return format!("Placed {placed}/{target} cubes ({reason})");
        }
        return format!("Placed {placed}/{target} cubes");
    }
    if kind == "table-transfer" {
        return "Placement counts unavailable".into();
    }
    if let Some(dist) = r["final_distance_m"].as_f64() {
        return match r["standoff_m"].as_f64() {
            Some(target) => format!("Final distance {dist:.3} m vs target {target:.2} m"),
            None => format!("Final distance {dist:.3} m"),
        };
    }
    if let Some(reason) = r["reason"]
        .as_str()
        .or_else(|| r["error"].as_str())
        .filter(|s| !s.is_empty())
    {
        return reason.to_owned();
    }
    if !r["tracking_error"].is_number() {
        return "Measured task failure".into();
    }
    format!(
        "Tracking error {:+.4} rad (target {:+.3}, measured {:+.4})",
        r["tracking_error"].as_f64().unwrap_or(0.0),
        r["requested_delta"].as_f64().unwrap_or(0.0),
        r["measured_delta"].as_f64().unwrap_or(0.0),
    )
}

pub(super) fn load_native_cohort(path: &Path) -> io::Result<(String, String, Vec<NativeCase>)> {
    if path.is_file() && path.file_name().and_then(|n| n.to_str()) != Some("batch.json") {
        // The only single file that stands for a batch is its own `batch.json`.
        let zip = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
        return Err(io::Error::other(if zip {
            format!(
                "A ZIP archive cannot be verified here. Unpack {} and choose the unpacked batch folder or its batch.json.",
                path.display()
            )
        } else {
            format!(
                "{} is not a batch. Choose a batch folder or its batch.json.",
                path.display()
            )
        }));
    }
    let dir = if path.is_file() && path.file_name().and_then(|n| n.to_str()) == Some("batch.json") {
        path.parent().unwrap_or(path).to_path_buf()
    } else {
        path.to_path_buf()
    };
    if !dir.exists() {
        return Err(io::Error::other(format!(
            "Cohort path not found: {}",
            path.display()
        )));
    }
    let mut inventory = Sha256::new();
    let mut cases = Vec::new();
    let mut add_case = |entry: io::Result<PathBuf>, doc: &Value, row: Option<&Value>| {
        let mut issues = vec![];
        let mut result = Value::Null;
        let mut digest = None;
        match entry {
            Ok(trial) => {
                let file = trial.join("result.json");
                let relative = file
                    .strip_prefix(&dir)
                    .unwrap()
                    .as_os_str()
                    .as_encoded_bytes();
                inventory.update((relative.len() as u64).to_le_bytes());
                inventory.update(relative);
                let read = if file.is_symlink() || trial.is_symlink() {
                    Err(io::Error::other("Expected an in-batch result file"))
                } else {
                    fs::read(file)
                };
                match read {
                    Ok(bytes) => {
                        let hash = Sha256::digest(&bytes);
                        inventory.update(hash);
                        digest = Some(format!("{hash:x}"));
                        match serde_json::from_slice::<Value>(&bytes) {
                            Ok(value) if value["task_success"].is_boolean() => result = value,
                            _ => issues
                                .push("Invalid result.json or missing task_success".to_owned()),
                        }
                    }
                    Err(e) => {
                        inventory.update([0; 32]);
                        issues.push(format!("Cannot read result.json: {e}"));
                    }
                }
            }
            Err(e) => issues.push(e.to_string()),
        }
        cases.push(measured_case(
            cases.len() + 1,
            doc,
            row,
            &result,
            digest.as_deref(),
            issues,
        ));
    };

    let batch = dir.join("batch.json");
    if batch.is_file() {
        let raw = fs::read(batch)?;
        let doc: Value = serde_json::from_slice(&raw)
            .map_err(|e| io::Error::other(format!("Invalid batch.json: {e}")))?;
        let rows = doc["repetitions"]
            .as_array()
            .ok_or_else(|| io::Error::other("Missing repetitions"))?;
        // A retry has its own measured outcome, but cannot replace an omitted
        // original repetition when checking the declared batch size.
        let originals = rows.iter().filter(|r| r["retry_of"].is_null()).count();
        if let Some(count) = doc["configuration"].get("repeat_count") {
            let expected = count.as_u64().ok_or_else(|| {
                io::Error::other("Cannot verify batch. Invalid original repetition count.")
            })?;
            if expected != originals as u64 {
                return Err(io::Error::other(format!(
                    "Cannot verify batch. Expected {expected} original repetitions, found {originals}."
                )));
            }
        }
        let mut used = BTreeSet::new();
        for row in rows {
            let trial = trial_dir(&dir, row)
                .map_err(io::Error::other)
                .and_then(|trial| {
                    if !used.insert(trial.clone()) {
                        Err(io::Error::other("Duplicate trial directory"))
                    } else {
                        Ok(trial)
                    }
                });
            add_case(trial, &doc, Some(row));
        }
        inventory.update(Sha256::digest(&raw));
    } else if dir.join("result.json").is_file() {
        add_case(Ok(dir.clone()), &Value::Null, None);
    } else {
        let mut entries = fs::read_dir(&dir)?
            .map(|e| e.map(|item| item.path()))
            .collect::<io::Result<Vec<_>>>()?;
        entries.sort();
        for entry in entries
            .into_iter()
            .filter(|p| p.join("result.json").is_file())
        {
            add_case(Ok(entry), &Value::Null, None);
        }
    }
    let Some(first) = cases.first() else {
        return Err(io::Error::other(format!(
            "No batch.json or trial result.json files found in {}",
            path.display()
        )));
    };
    let robot = if cases.iter().all(|c| c.robot == first.robot) {
        first.robot.clone()
    } else {
        "Mixed".into()
    };
    Ok((robot, format!("{:x}", inventory.finalize()), cases))
}

// Older recordings have no task digest. In those cases use task inputs only,
// so a change in the measured outcome cannot change the pairing.
fn task_identity(doc: &Value, rep: &Value, result: &Value) -> String {
    for field in ["task_sha256", "scenario_id"] {
        for record in [rep, doc, result] {
            if let Some(id) = record[field].as_str().filter(|s| !s.is_empty()) {
                return id.to_owned();
            }
        }
    }
    let kind = result["kind"].as_str().unwrap_or_else(|| {
        if result["joint"].is_string() {
            "joint-inspection"
        } else if result["final_distance_m"].is_number() {
            "visual-approach"
        } else {
            ""
        }
    });
    let fields: &[&str] = match kind {
        "joint-inspection" => &["joint", "requested_delta", "fixture"],
        "standing-inspection" => &["joint", "requested_delta", "impact"],
        "visual-approach" => &["color", "standoff_m"],
        "table-transfer" => &["requested", "target_surface"],
        _ => &[],
    };
    let mut key = kind.to_owned();
    for &field in fields {
        if !result[field].is_null() {
            key.push_str(&format!(" {field}={}", result[field]));
        }
    }
    key
}

fn disagree(values: &[&Value]) -> bool {
    let mut present = values
        .iter()
        .filter(|v| !v.is_null() && v.as_str() != Some(""));
    present
        .next()
        .is_some_and(|first| present.any(|v| v != first))
}

fn measured_case(
    index: usize,
    doc: &Value,
    row: Option<&Value>,
    result: &Value,
    digest: Option<&str>,
    mut issues: Vec<String>,
) -> NativeCase {
    let rep = row.unwrap_or(&Value::Null);
    let outcome = &rep["outcome"];
    let passed = result["task_success"].as_bool() == Some(true);
    let robot = [&result["robot"], &rep["robot"], &doc["robot"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|s| !s.is_empty())
        .unwrap_or("Unknown")
        .to_owned();
    let seed = rep["seed"].as_u64().or_else(|| result["seed"].as_u64());
    let task = task_identity(doc, rep, result);

    if !result["passed"].is_null() && result["passed"].as_bool() != Some(passed) {
        issues.push("Inconsistent task verdict in result.json".into());
    }
    if row.is_some() {
        if !matches!(rep["status"].as_str(), Some("completed" | "failed")) {
            issues.push("Trial did not finish".into());
        }
        match outcome["result_sha256"].as_str() {
            None => issues.push("Missing result digest".into()),
            Some(expected) if digest != Some(expected) => {
                issues.push("Result digest mismatch".into())
            }
            _ => {}
        }
        if !result.is_null() {
            let row_pass = rep["status"] == "completed";
            if row_pass != passed
                || [&rep["task_success"], &outcome["passed"]]
                    .into_iter()
                    .any(|v| !v.is_null() && v.as_bool() != Some(passed))
            {
                issues.push("Measured outcome disagrees with the batch".into());
            }
            if disagree(&[&result["robot"], &rep["robot"], &doc["robot"]])
                || disagree(&[&result["seed"], &rep["seed"]])
                || disagree(&[&result["repetition"], &rep["repetition"]])
                || disagree(&[
                    &result["task_sha256"],
                    &rep["task_sha256"],
                    &doc["task_sha256"],
                ])
                || disagree(&[
                    &result["scenario_id"],
                    &rep["scenario_id"],
                    &doc["scenario_id"],
                ])
                || disagree(&[
                    &result["controller_hash"],
                    &result["controller_sha256"],
                    &rep["controller_sha256"],
                    &doc["controller_sha256"],
                ])
            {
                issues.push("The recorded robot, task, seed, repetition or controller disagrees with the batch".into());
            }
            let ticks = result["steps"]
                .as_u64()
                .or_else(|| result["physics_ticks"].as_u64())
                .or_else(|| result["scored_steps"].as_u64());
            if !outcome["physics_ticks"].is_null()
                && (ticks.is_none() || outcome["physics_ticks"].as_u64() != ticks)
            {
                issues.push("Physics step count disagrees with the batch".into());
            }
        }
    }

    let guard = result["verified_guard_bypasses"]
        .as_u64()
        .or_else(|| result["guard_bypasses"].as_u64());
    if [
        &result["verified_guard_bypasses"],
        &result["guard_bypasses"],
        &outcome["verified_guard_bypasses"],
        &outcome["guard_bypasses"],
        &rep["verified_guard_bypasses"],
        &rep["guard_bypasses"],
    ]
    .into_iter()
    .any(|value| !value.is_null() && (guard.is_none() || value.as_u64() != guard))
    {
        issues.push("Invalid or inconsistent guard bypass measurement".into());
    }
    let verified = issues.is_empty();
    if !passed && !result.is_null() {
        issues.insert(0, format_native_failure_reason(result));
    }
    if let Some(count) = guard.filter(|&n| n > 0) {
        let suffix = if count == 1 { "" } else { "es" };
        issues.push(format!("{count} measured guard bypass{suffix}"));
    }
    NativeCase {
        index,
        seed,
        robot,
        task,
        repetition: rep["repetition"]
            .as_u64()
            .or_else(|| result["repetition"].as_u64()),
        passed: verified && passed,
        verified,
        guard_bypasses: guard.filter(|_| verified),
        reasons: issues,
    }
}

fn side_summary(cases: &[NativeCase], digest: &str) -> Value {
    let guards = cases
        .iter()
        .try_fold(0u64, |n, case| n.checked_add(case.guard_bypasses?));
    let verified = cases.iter().filter(|c| c.verified).count();
    let successes = cases.iter().filter(|c| c.passed).count();
    json!({
        "cases":cases.len(), "archive_sha256":digest, "verified":verified, "successes":successes,
        "qualified": successes == cases.len() && verified == cases.len() && guards == Some(0),
        "verified_guard_bypasses":guards,
        "guard_measurements":cases.iter().filter(|c|c.guard_bypasses.is_some()).count()
    })
}

fn comparison(base: &[NativeCase], cand: &[NativeCase]) -> Value {
    // A repetition number is an ordinal in most batches. Use it only to resolve
    // repeated seeds; reordering distinct seeds cannot change the pairing.
    let mut groups = BTreeMap::new();
    for (side, cases) in [base, cand].into_iter().enumerate() {
        for case in cases {
            groups
                .entry((&case.robot, &case.task, case.seed))
                .or_insert_with(|| [Vec::new(), Vec::new()])[side]
                .push(case);
        }
    }
    let mut changes = Vec::new();
    let mut counts = BTreeMap::from([
        ("both_passed", 0usize),
        ("both_failed", 0),
        ("improved", 0),
        ("regressed", 0),
        ("unverified", 0),
        ("baseline_only", 0),
        ("candidate_only", 0),
        ("ambiguous", 0),
    ]);
    let mut record = |kind: &'static str, b: Option<&NativeCase>, c: Option<&NativeCase>| {
        *counts.get_mut(kind).unwrap() += 1;
        if matches!(kind, "both_passed" | "both_failed") {
            return;
        }
        let case = b.or(c).unwrap();
        changes.push(json!({
            "outcome":kind, "seed":case.seed, "robot":case.robot, "task":case.task,
            "baseline_index":b.map(|r|r.index),"candidate_index":c.map(|r|r.index),
            "baseline_reasons":b.map(|r|&r.reasons),"candidate_reasons":c.map(|r|&r.reasons),
        }));
    };
    for ((robot, task, seed), [before, after]) in groups {
        let repeated = before.len() > 1 || after.len() > 1;
        let mut pairs = BTreeMap::new();
        for (side, rows) in [before, after].into_iter().enumerate() {
            for row in rows {
                let id = if repeated { row.repetition } else { None };
                pairs.entry(id).or_insert_with(|| [Vec::new(), Vec::new()])[side].push(row);
            }
        }
        for (rep, [b, c]) in pairs {
            if seed.is_none()
                || robot == "Unknown"
                || task.is_empty()
                || (repeated && rep.is_none())
                || b.len() > 1
                || c.len() > 1
            {
                for row in b {
                    record("ambiguous", Some(row), None);
                }
                for row in c {
                    record("ambiguous", None, Some(row));
                }
                continue;
            }
            let b = b.first().copied();
            let c = c.first().copied();
            let kind = match (b, c) {
                (None, _) => "candidate_only",
                (_, None) => "baseline_only",
                (Some(b), Some(c)) if !b.verified || !c.verified => "unverified",
                (Some(b), Some(c)) => match (b.passed, c.passed) {
                    (true, true) => "both_passed",
                    (false, false) => "both_failed",
                    (true, false) => "regressed",
                    (false, true) => "improved",
                },
            };
            record(kind, b, c);
        }
    }
    let unmatched = counts["baseline_only"] + counts["candidate_only"] + counts["ambiguous"];
    let matched =
        counts["both_passed"] + counts["both_failed"] + counts["improved"] + counts["regressed"];
    json!({"comparison":true,"cases":matched+counts["unverified"],"matched":matched,
        "unmatched":unmatched,"counts":counts,"changes":changes})
}

pub(super) fn evaluate_native_cohort(
    archive: &Path,
    baseline: Option<&Path>,
    out_dir: &Path,
) -> io::Result<()> {
    let (robot, sha, cases) = load_native_cohort(archive)?;
    let mut candidate = side_summary(&cases, &sha);
    let mut doc = if let Some(path) = baseline {
        let (_, base_sha, base) = load_native_cohort(path)?;
        let mut doc = comparison(&base, &cases);
        doc["baseline"] = side_summary(&base, &base_sha);
        doc["candidate"] = candidate;
        doc
    } else {
        candidate["comparison"] = json!(false);
        candidate["interval_95"] = json!(wilson_interval_95(
            candidate["successes"].as_u64().unwrap() as usize,
            cases.len()
        ));
        candidate["failures"] = Value::Array(cases.iter().filter(|c|!c.passed || c.guard_bypasses.is_some_and(|v|v>0))
            .map(|c|json!({"index":c.index,"seed":c.seed,"verified":c.verified,"reasons":c.reasons})).collect());
        candidate
    };
    doc["robot"] = json!(robot);
    fs::write(
        out_dir.join("evaluation.json"),
        serde_json::to_vec_pretty(&doc).map_err(io::Error::other)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(dir: &Path, cases: &[(u64, bool)], guard: Option<u64>) {
        let mut rows = vec![];
        for (i, &(seed, passed)) in cases.iter().enumerate() {
            let id = format!("r{i}");
            let trial = format!("trials/{id}");
            fs::create_dir_all(dir.join(&trial)).unwrap();
            let result = json!({
                "robot":"Nano","kind":"table-transfer","seed":seed,"task_success":passed,
                "guard_bypasses":guard, "cubes_placed":u8::from(passed),"cubes_total":1,
            });
            let raw = serde_json::to_vec(&result).unwrap();
            fs::write(dir.join(&trial).join("result.json"), &raw).unwrap();
            rows.push(json!({
                "trial_dir":trial,"run_id":id,"repetition":i+1,"seed":seed,
                "status":if passed {"completed"} else {"failed"},
                "outcome":{"passed":passed,"result_sha256":format!("{:x}", Sha256::digest(&raw))},
            }));
        }
        fs::write(
            dir.join("batch.json"),
            json!({"robot":"Nano","repetitions":rows}).to_string(),
        )
        .unwrap();
    }

    fn eval(dir: &Path, base: Option<&Path>) -> Value {
        let out = tempfile::tempdir().unwrap();
        evaluate_native_cohort(dir, base, out.path()).unwrap();
        serde_json::from_slice(&fs::read(out.path().join("evaluation.json")).unwrap()).unwrap()
    }

    #[test]
    fn qualification_requires_measured_results_digests_and_zero_bypasses() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        batch(dir, &[(42, true)], Some(0));
        assert_eq!(eval(dir, None)["qualified"], true);
        let file = dir.join("trials/r0/result.json");
        let original = fs::read(&file).unwrap();
        let manifest = dir.join("batch.json");
        let mut doc: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        fs::create_dir(dir.join("r0")).unwrap();
        fs::write(dir.join("r0/result.json"), &original).unwrap();
        fs::remove_file(&file).unwrap();
        assert_eq!(eval(dir, None)["verified"], 0);
        for bytes in [
            b"{".to_vec(),
            b"{}".to_vec(),
            [original.as_slice(), b" "].concat(),
        ] {
            fs::write(&file, bytes).unwrap();
            let invalid = eval(dir, None);
            assert_eq!(invalid["verified"], 0);
            assert_eq!(invalid["qualified"], false);
        }
        fs::write(&file, &original).unwrap();
        doc["repetitions"][0]["outcome"]["passed"] = json!(false);
        fs::write(&manifest, doc.to_string()).unwrap();
        assert_eq!(eval(dir, None)["verified"], 0);
        doc["repetitions"][0]["outcome"]["passed"] = json!(true);
        doc["repetitions"][0]["outcome"]["result_sha256"] = Value::Null;
        fs::write(&manifest, doc.to_string()).unwrap();
        assert_eq!(eval(dir, None)["successes"], 0);
        for guard in [Some(2), None] {
            batch(dir, &[(42, true)], guard);
            let doc = eval(dir, None);
            assert_eq!(doc["verified_guard_bypasses"], json!(guard));
            assert_eq!(doc["qualified"], false);
            assert_eq!(doc["successes"], 1);
        }
    }

    #[test]
    fn contradictory_measurements_cannot_qualify_even_with_a_matching_digest() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        batch(dir, &[(21, true)], Some(0));
        let file = dir.join("batch.json");
        let doc: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        for ptr in ["/repetitions/0", "/repetitions/0/outcome"] {
            for field in ["guard_bypasses", "verified_guard_bypasses"] {
                let mut conflict = doc.clone();
                conflict.pointer_mut(ptr).unwrap()[field] = json!(2);
                fs::write(&file, conflict.to_string()).unwrap();
                let report = eval(dir, None);
                assert_eq!(report["verified"], 0);
                assert_eq!(report["qualified"], false);
                assert!(report["verified_guard_bypasses"].is_null());
            }
        }
        let mut invalid = doc.clone();
        invalid["configuration"] = json!({"repeat_count":-1});
        fs::write(&file, invalid.to_string()).unwrap();
        assert!(load_native_cohort(dir).is_err());

        let result = dir.join("trials/r0/result.json");
        let mut data: Value = serde_json::from_slice(&fs::read(&result).unwrap()).unwrap();
        data["passed"] = json!(false);
        let bytes = serde_json::to_vec(&data).unwrap();
        let mut manifest = doc;
        manifest["repetitions"][0]["outcome"]["result_sha256"] =
            json!(format!("{:x}", Sha256::digest(&bytes)));
        fs::write(result, bytes).unwrap();
        fs::write(file, manifest.to_string()).unwrap();
        let report = eval(dir, None);
        assert_eq!(report["verified"], 0);
        assert_eq!(report["qualified"], false);
    }

    #[test]
    fn detect_missing_originals_and_contradictions_in_declared_inputs() {
        let tmp = tempfile::tempdir().unwrap();
        batch(tmp.path(), &[(21, true)], Some(0));
        let file = tmp.path().join("batch.json");
        let mut doc: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        doc["configuration"] = json!({"repeat_count":2});
        fs::write(&file, doc.to_string()).unwrap();
        assert!(load_native_cohort(tmp.path()).is_err());
        doc["configuration"]["repeat_count"] = json!(1);
        for field in ["controller_sha256", "task_sha256", "scenario_id"] {
            let mut inconsistent = doc.clone();
            inconsistent[field] = json!("first");
            inconsistent["repetitions"][0][field] = json!("second");
            fs::write(&file, inconsistent.to_string()).unwrap();
            let report = eval(tmp.path(), None);
            assert_eq!(report["verified"], 0);
            assert_eq!(report["qualified"], false);
        }
    }

    #[test]
    fn same_seed_different_unbound_targets_are_unpaired() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        for (a, b) in [
            (
                json!({"joint":"elbow","requested_delta":0.2}),
                json!({"joint":"elbow","requested_delta":0.3}),
            ),
            (
                json!({"kind":"visual-approach","color":"red"}),
                json!({"kind":"visual-approach","color":"blue"}),
            ),
            (
                json!({"kind":"table-transfer","target_surface":"A"}),
                json!({"kind":"table-transfer","target_surface":"B"}),
            ),
        ] {
            for (dir, mut result, ok) in [(first.path(), a, true), (second.path(), b, false)] {
                result["task_success"] = json!(ok);
                result["seed"] = json!(1);
                result["robot"] = json!("Nano");
                fs::write(dir.join("result.json"), result.to_string()).unwrap();
            }
            let report = eval(second.path(), Some(first.path()));
            assert_eq!(report["matched"], 0);
            assert_eq!(report["unmatched"], 2);
            assert_eq!(report["counts"]["regressed"], 0);
        }
    }

    #[test]
    fn comparison_uses_identity_and_keeps_unpaired_denominators() {
        let b = tempfile::tempdir().unwrap();
        let c = tempfile::tempdir().unwrap();
        batch(b.path(), &[(21, true), (22, false)], Some(0));
        let base = eval(b.path(), None);
        assert!(base["failures"][0]["reasons"][0]
            .as_str()
            .unwrap()
            .contains("Placed 0/1 cubes"));
        batch(c.path(), &[(22, false), (21, true)], Some(0));
        let same = eval(c.path(), Some(b.path()));
        assert_eq!(same["matched"], 2);
        assert_eq!(same["changes"], json!([]));
        assert!(same["baseline"]["archive_integrity"].is_null());
        batch(c.path(), &[(21, true)], Some(0));
        let shorter = eval(c.path(), Some(b.path()));
        assert_eq!(shorter["baseline"]["cases"], 2);
        assert_eq!(shorter["candidate"]["cases"], 1);
        assert_eq!(shorter["counts"]["baseline_only"], 1);
        assert_eq!(shorter["changes"][0]["seed"], 22);
        batch(c.path(), &[(23, true)], Some(0));
        let different = eval(c.path(), Some(b.path()));
        assert_eq!(different["matched"], 0);
        assert_eq!(different["unmatched"], 3);
        batch(c.path(), &[(22, true), (21, false)], Some(0));
        let changed = eval(c.path(), Some(b.path()));
        assert_eq!(changed["counts"]["improved"], 1);
        assert_eq!(changed["counts"]["regressed"], 1);
    }

    #[test]
    fn loose_results_hash_paths_and_bytes_and_do_not_guess_duplicate_identities() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        batch(root, &[(22, true), (22, false)], None);
        let loose = root.join("trials");
        let original = eval(&loose, None);
        assert_eq!(original["archive_sha256"].as_str().unwrap().len(), 64);
        assert_eq!(eval(&loose, None), original);
        let ambiguous = eval(&loose, Some(&loose));
        assert_eq!(ambiguous["matched"], 0);
        assert_eq!(ambiguous["counts"]["ambiguous"], 4);
        fs::rename(loose.join("r1"), loose.join("other")).unwrap();
        let renamed = eval(&loose, None);
        assert_ne!(renamed["archive_sha256"], original["archive_sha256"]);
        fs::copy(
            loose.join("r0/result.json"),
            loose.join("other/result.json"),
        )
        .unwrap();
        let changed = eval(&loose, None);
        assert_ne!(changed["archive_sha256"], renamed["archive_sha256"]);
        assert_eq!(changed["successes"], 2);
    }
}
