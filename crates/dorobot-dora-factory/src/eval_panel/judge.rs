//! Validation of independent simulator observations. The controller never
//! receives the world coordinates used here to score a completed trajectory.
use super::{SubgoalMetrics, JUDGE_CONTRACT_VERSION};
use crate::http::http_json_timeout;
use dorobot_types::placement;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const SETTLE_SAMPLES: usize = 10;
const TICKS_PER_SAMPLE: u64 = 5;

fn scalar(doc: &Value, key: &str) -> Result<f64, String> {
    doc[key]
        .as_f64()
        .filter(|x| x.is_finite() && *x >= 0.0)
        .ok_or_else(|| format!("Invalid or absent judge measurement {key}"))
}

fn vector(doc: &Value, key: &str) -> Result<[f64; 3], String> {
    serde_json::from_value(doc[key].clone())
        .map_err(|_| format!("Invalid or absent judge vector {key}"))
}

fn scene_object<'a>(scene: &'a Value, name: &str) -> Result<&'a Value, String> {
    scene["objects"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o["name"] == name || o["id"] == name)
        .ok_or_else(|| format!("Missing {name} in scenario"))
}

fn live_shelf<'a>(eval: &'a Value, spec: &Value) -> Result<&'a Value, String> {
    let name = spec["name"].as_str().ok_or("Unnamed shelf")?;
    let mut matches = eval["static_objects"]
        .as_array()
        .ok_or("Missing live shelf measurements")?
        .iter()
        .filter(|o| o["name"] == name);
    let shelf = matches
        .next()
        .ok_or_else(|| format!("Missing live {name}"))?;
    if matches.next().is_some()
        || spec["asset_id"] != "bookshelf"
        || vector(shelf, "dimensions_m")?.iter().any(|x| *x <= 0.)
    {
        return Err(format!("Invalid live shelf measurement for {name}"));
    }
    Ok(shelf)
}

/// Check the response envelope before interpreting any metrics. A protocol
/// error is retryable, whereas a measured task failure counts in the panel.
pub fn validate_checks<'a>(
    judge: &'a Value,
    predicates: &Value,
    tick: u64,
) -> Result<BTreeMap<String, &'a Value>, String> {
    if judge["ok"] != true
        || !judge["error"].is_null()
        || judge["tick"].as_u64() != Some(tick)
        || judge["eval"]["tick"].as_u64() != Some(tick)
    {
        return Err(format!(
            "Missing, rejected or stale judge result at tick {tick}"
        ));
    }
    let expected = predicates
        .as_array()
        .filter(|p| !p.is_empty())
        .ok_or("No expected judge predicates")?;
    let checks = judge["checks"].as_array().ok_or("Missing judge checks")?;
    if checks.len() != expected.len() {
        return Err("Incomplete judge checks".into());
    }
    let mut actual = BTreeMap::new();
    for c in checks {
        let name = c["name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .ok_or("Unnamed judge check")?;
        if !c["passed"].is_boolean()
            || !c["measured"].is_object()
            || actual.insert(name.to_owned(), c).is_some()
        {
            return Err(format!(
                "Missing measurements or duplicate judge check {name}"
            ));
        }
    }
    let mut names = BTreeSet::new();
    for p in expected {
        let name = p["name"].as_str().ok_or("Missing predicate name")?;
        if !names.insert(name)
            || !p["type"].is_string()
            || !actual.get(name).is_some_and(|c| c["type"] == p["type"])
        {
            return Err(format!("Unexpected, missing or duplicate predicate {name}"));
        }
    }
    let passed = checks.iter().all(|c| c["passed"] == true);
    if judge["passed"] != passed || judge["task_success"] != passed {
        return Err("Judge aggregate disagrees with measured checks".into());
    }
    Ok(actual)
}

fn observe(
    judge: &Value,
    predicates: &Value,
    scene: &Value,
    tick: u64,
) -> Result<SubgoalMetrics, String> {
    let actual = validate_checks(judge, predicates, tick)?;
    let eval = &judge["eval"];
    let contacts = eval["contacts"]
        .as_object()
        .ok_or("Missing judge contact measurements")?;
    if contacts.values().any(|c| c.as_u64().is_none()) {
        return Err("Invalid judge contacts".into());
    }
    let contacts_count = contacts
        .values()
        .filter(|c| c.as_u64().unwrap_or(0) > 0)
        .count();
    let guard = &eval["wheel_guard"];
    let peak_tilt_deg = scalar(guard, "peak_tilt_deg")?;
    let tilt = scalar(guard, "tilt_deg")?;
    if peak_tilt_deg < tilt || !guard["ok"].is_boolean() {
        return Err("Inconsistent wheel telemetry".into());
    }
    let mut borderline = BTreeSet::new();
    let mut flags = BTreeMap::new();
    let mut failed_checks = Vec::new();
    let mut in_bounds = true;
    let mut safety = BTreeSet::new();
    let mut safe = true;
    for pred in predicates.as_array().unwrap() {
        let name = pred["name"].as_str().unwrap();
        let check = actual[name];
        let m = &check["measured"];
        let kind = pred["type"].as_str().unwrap();
        let mut ok = check["passed"] == true;
        let mut margin = |value: f64, limit: f64, unit: &str| {
            if limit > 0.0 && (value - limit).abs() <= limit * 0.10 + 1e-10 {
                borderline.insert(format!("{name}: {value:.5}{unit} near {limit:.5}{unit}"));
            }
        };
        if matches!(kind, "zero_contacts" | "wheel_guard_ok") {
            safety.insert(kind);
            let measured_ok = if kind == "zero_contacts" {
                contacts_count == 0
            } else {
                let max = scalar(pred, "max_tilt_deg")?.min(5.);
                margin(peak_tilt_deg, max, "°");
                guard["ok"] == true && peak_tilt_deg < max
            };
            if ok != measured_ok {
                return Err(format!("Contradictory safety verdict for {name}"));
            }
            safe &= ok;
        } else {
            let object = pred["object"].as_str().ok_or("No target for predicate")?;
            let pose = &eval["dynamic_objects"][object];
            let center = vector(pose, "xyz_m")?;
            in_bounds &= placement::in_workspace(center) && pose["in_bounds"] != false;
            match kind {
                "object_peak_moved_by" => {
                    let dist = scalar(m, "peak_distance_m")?;
                    let min = scalar(pred, "min_distance_m")?;
                    margin(dist, min, "m");
                    ok &= dist >= min;
                }
                "object_returned_near" => {
                    let max = scalar(pred, "max_distance_m")?;
                    let start = vector(pose, "initial_xyz_m")?;
                    let mut dist = scalar(m, "distance_m")?;
                    if pred["untouched"] == true {
                        // Also evaluate older simulator observations in 3D. A
                        // toy below the floor cannot be inside its start zone.
                        dist = dist.max(placement::displacement(start, center));
                        if pose.get("peak_displacement_m").is_some() {
                            dist = dist.max(scalar(pose, "peak_displacement_m")?);
                        }
                        ok &= dist + (f32::EPSILON as f64) < max;
                    } else {
                        dist = dist.max((center[0] - start[0]).hypot(center[1] - start[1]));
                        ok &= dist <= max;
                    }
                    margin(dist, max, "m");
                }
                "object_on_surface" => {
                    let lift = scalar(m, "lift_m")?;
                    let min = scalar(pred, "min_lift_m")?;
                    margin(lift, min, "m");
                    if !m["on_surface"].is_boolean()
                        || placement::displacement(vector(m, "xyz_m")?, center) > 1e-6
                    {
                        return Err(format!("Inconsistent surface measurements for {name}"));
                    }
                    ok &= lift >= min && m["on_surface"] == true;
                    if let Some(tier) = pred.get("tier") {
                        let obj = scene_object(scene, object)?;
                        let spec =
                            scene_object(scene, pred["surface"].as_str().ok_or("Missing shelf")?)?;
                        let surf = live_shelf(eval, spec)?;
                        // Older Nexus helpers report position and dimensions
                        // but omit the fixed orientation from the reset scene.
                        let yaw = match surf.get("yaw_deg").or_else(|| spec.get("yaw_deg")) {
                            Some(value) => value.as_f64().ok_or("Invalid shelf heading")?,
                            None => 0.,
                        };
                        let gap = placement::shelf_gap(
                            tier.as_str().ok_or("Invalid tier")?,
                            vector(surf, "position_m")?,
                            vector(surf, "dimensions_m")?,
                            yaw,
                            center,
                            vector(obj, "dimensions_m")?[2],
                        );
                        if let Some(g) = gap {
                            margin(g.abs(), placement::SHELF_TOLERANCE_M, "m");
                        }
                        ok &= gap.is_some_and(|d| d.abs() <= placement::SHELF_TOLERANCE_M);
                    }
                }
                _ => return Err(format!("Unsupported panel predicate {kind}")),
            }
            flags.insert(name.to_owned(), ok);
        }
        if !ok {
            failed_checks.push(name.to_owned());
        }
    }
    if flags.is_empty() || safety.len() != 2 {
        return Err("Missing task, contact or wheel predicates".into());
    }
    let catastrophe = peak_tilt_deg >= 90.
        || eval["catastrophic_collision"] == true
        || eval["flipped"] == true
        || eval["contact_forensics"]
            .as_object()
            .is_some_and(|m| m.values().any(|c| c["catastrophic"] == true));
    // A count alone rules out a clean pass, but says nothing about impact
    // severity. Preserve that uncertainty when evaluating the whole holdout.
    let unclassified_contact = !eval["catastrophic_collision"].is_boolean()
        && contacts.iter().any(|(name, count)| {
            count.as_u64().unwrap_or(0) > 0
                && !eval["contact_forensics"][name]["catastrophic"].is_boolean()
        });
    let hard_safety_ok = safe && in_bounds && !catastrophe;
    let hits = flags.values().filter(|b| **b).count();
    let binary_passed = hard_safety_ok && hits == flags.len();
    Ok(SubgoalMetrics {
        binary_passed,
        hard_safety_ok,
        contacts_count,
        peak_tilt_deg,
        subgoal_passed: hits,
        subgoal_total: flags.len(),
        subgoal_ratio: hits as f64 / flags.len() as f64,
        failed_checks,
        subgoal_flags: flags,
        borderline_pass: binary_passed && !borderline.is_empty(),
        borderline_reasons: borderline.into_iter().collect(),
        catastrophic_failure: catastrophe,
        unclassified_contact,
        all_target_objects_in_bounds: in_bounds,
        settle_window_ok: false,
    })
}

fn aggregate(samples: &[Value], scenario: &Value) -> Result<SubgoalMetrics, String> {
    if samples.len() != SETTLE_SAMPLES {
        return Err("Incomplete settle window".into());
    }
    let first_tick = samples[0]["tick"]
        .as_u64()
        .filter(|t| *t > 0)
        .ok_or("Missing settle tick")?;
    let mut metrics = None::<SubgoalMetrics>;
    let mut borderline = BTreeSet::new();
    let mut failed = BTreeSet::new();
    let mut settled = true;
    for (i, sample) in samples.iter().enumerate() {
        let tick = first_tick
            .checked_add(i as u64 * TICKS_PER_SAMPLE)
            .ok_or("Invalid tick")?;
        let current = observe(
            sample,
            &scenario["judge_predicates"],
            &scenario["scene"],
            tick,
        )?;
        settled &= current.binary_passed;
        borderline.extend(current.borderline_reasons.iter().cloned());
        failed.extend(current.failed_checks.iter().cloned());
        if let Some(ref mut summary) = metrics {
            summary.contacts_count = summary.contacts_count.max(current.contacts_count);
            summary.peak_tilt_deg = summary.peak_tilt_deg.max(current.peak_tilt_deg);
            summary.hard_safety_ok &= current.hard_safety_ok;
            summary.catastrophic_failure |= current.catastrophic_failure;
            summary.unclassified_contact |= current.unclassified_contact;
            summary.all_target_objects_in_bounds &= current.all_target_objects_in_bounds;
            for (name, hit) in &mut summary.subgoal_flags {
                *hit &= current.subgoal_flags[name];
            }
        } else {
            metrics = Some(current);
        }
    }
    let mut m = metrics.unwrap();
    m.subgoal_passed = m.subgoal_flags.values().filter(|v| **v).count();
    m.subgoal_ratio = m.subgoal_passed as f64 / m.subgoal_total as f64;
    m.binary_passed = settled;
    m.settle_window_ok = settled;
    m.failed_checks = failed.into_iter().collect();
    m.borderline_pass = settled && !borderline.is_empty();
    m.borderline_reasons = borderline.into_iter().collect();
    Ok(m)
}

/// Ten observations at 20 Hz. Verify the simulator clock independently for
/// each one. A final snapshot by itself cannot prove continuous settlement.
pub fn settle_and_judge(
    url: &str,
    scenario: &Value,
    previous_tick: Option<u64>,
) -> Result<(Value, SubgoalMetrics), String> {
    let mut samples = Vec::with_capacity(SETTLE_SAMPLES);
    let req = json!({"predicates":scenario["judge_predicates"]});
    let mut previous = previous_tick;
    for _ in 0..SETTLE_SAMPLES {
        let ack = http_json_timeout(
            url,
            "POST",
            "/act/step",
            Some(&json!({"steps":TICKS_PER_SAMPLE})),
            30,
        )
        .map_err(|e| format!("Settle step: {e}"))?;
        let tick = ack["tick"]
            .as_u64()
            .filter(|t| *t >= TICKS_PER_SAMPLE)
            .ok_or("Missing settle acknowledgement")?;
        if ack["ok"] != true
            || !ack["error"].is_null()
            || previous.is_some_and(|p| p.checked_add(TICKS_PER_SAMPLE) != Some(tick))
        {
            return Err(format!("Unexpected settle tick after {previous:?}: {ack}"));
        }
        let sample = http_json_timeout(url, "POST", "/debug/judge", Some(&req), 30)
            .map_err(|e| format!("Judge: {e}"))?;
        if sample["tick"].as_u64() != Some(tick) {
            return Err(format!("Missing or stale judge at tick {tick}"));
        }
        previous = Some(tick);
        samples.push(sample);
    }
    let metrics = aggregate(&samples, scenario)?;
    let mut verdict = samples.last().unwrap().clone();
    verdict["judge_contract_version"] = json!(JUDGE_CONTRACT_VERSION);
    verdict["passed"] = json!(metrics.binary_passed);
    verdict["task_success"] = json!(metrics.binary_passed);
    // Preserve the original measurements as well as the v2 aggregate. A
    // replay or resumed run must be able to reconstruct the same verdict.
    for c in verdict["checks"].as_array_mut().unwrap() {
        if let Some(name) = c["name"].as_str() {
            c["passed"] = json!(!metrics.failed_checks.iter().any(|n| n == name));
        }
    }
    verdict["settle_window_ok"] = json!(metrics.settle_window_ok);
    verdict["settle_samples"] = Value::Array(samples);
    Ok((verdict, metrics))
}

pub fn rescore(verdict: &Value, scenario: &Value) -> Result<SubgoalMetrics, String> {
    let samples = verdict["settle_samples"]
        .as_array()
        .ok_or("Missing settle samples")?;
    let metrics = aggregate(samples, scenario)?;
    if verdict["judge_contract_version"] != JUDGE_CONTRACT_VERSION
        || verdict["tick"] != samples.last().unwrap()["tick"]
        || verdict["passed"] != metrics.binary_passed
        || verdict["task_success"] != metrics.binary_passed
        || verdict["settle_window_ok"] != metrics.settle_window_ok
    {
        return Err("Verdict differs from recorded settle window".into());
    }
    Ok(metrics)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(crate) fn drawer() -> (Value, Value) {
        let pred = json!([
            {"name":"opening","type":"object_peak_moved_by","object":"tray","min_distance_m":0.18},
            {"name":"closed","type":"object_returned_near","object":"tray","max_distance_m":0.075},
            {"name":"contacts","type":"zero_contacts"},
            {"name":"tilt","type":"wheel_guard_ok","max_tilt_deg":5.0}
        ]);
        let sample = json!({"tick":10,"passed":true,"task_success":true,"ok":true,
        "eval":{"tick":10,"wheel_guard":{"tilt_deg":0.1,"peak_tilt_deg":0.2,"ok":true},"contacts":{},
            "dynamic_objects":{"tray":{"initial_xyz_m":[0.,0.,0.1],"xyz_m":[0.074,0.,0.1]}}},
        "checks":[
            {"type":"object_peak_moved_by","name":"opening","passed":true,"measured":{"peak_distance_m":0.181}},
            {"type":"object_returned_near","name":"closed","passed":true,"measured":{"distance_m":0.074}},
            {"type":"zero_contacts","name":"contacts","passed":true,"measured":{}},
            {"type":"wheel_guard_ok","name":"tilt","passed":true,"measured":{}}
        ]});
        (json!({"judge_predicates":pred}), sample)
    }

    #[test]
    fn reject_bad_aggregates_missing_safety_and_stale_snapshots() {
        let (sc, j) = drawer();
        let p = &sc["judge_predicates"];
        assert!(observe(&json!({"passed":true}), p, &Value::Null, 10).is_err());
        assert!(observe(&j, p, &Value::Null, 9).is_err());
        for path in [
            "/eval/contacts",
            "/eval/wheel_guard/peak_tilt_deg",
            "/eval/tick",
            "/checks/0/measured/peak_distance_m",
            "/task_success",
        ] {
            let mut altered = j.clone();
            *altered.pointer_mut(path).unwrap() = Value::Null;
            assert!(observe(&altered, p, &Value::Null, 10).is_err(), "{path}");
        }
        let mut altered = j.clone();
        altered["checks"][0]["passed"] = json!(false);
        assert!(observe(&altered, p, &Value::Null, 10).is_err());
        altered["checks"][0] = altered["checks"][1].clone();
        assert!(observe(&altered, p, &Value::Null, 10).is_err());
        altered["checks"] = json!([]);
        assert!(observe(&altered, p, &Value::Null, 10).is_err());
    }

    #[test]
    fn collision_severity_must_be_measured_even_when_a_task_fails() {
        let (sc, mut j) = drawer();
        j["passed"] = json!(false);
        j["task_success"] = json!(false);
        j["checks"][2]["passed"] = json!(false);
        j["eval"]["contacts"] = json!({"cabinet":1});
        let score =
            |sample: &Value| observe(sample, &sc["judge_predicates"], &Value::Null, 10).unwrap();
        let unknown = score(&j);
        assert!(unknown.unclassified_contact && !unknown.binary_passed);
        j["eval"]["contact_forensics"] = json!({"cabinet":{"catastrophic":false}});
        let mild = score(&j);
        assert!(!mild.catastrophic_failure && !mild.unclassified_contact && !mild.binary_passed);
        j["eval"]["contact_forensics"]["cabinet"]["catastrophic"] = json!(true);
        assert!(score(&j).catastrophic_failure);
    }

    #[test]
    fn shelf_support_follows_the_live_geometry_in_every_sample() {
        let (_, mut sample) = drawer();
        let sc = json!({
            "scene":{"objects":[
                {"name":"apple","dimensions_m":[0.064,0.064,0.064]},
                {"name":"shelf","asset_id":"bookshelf","dimensions_m":[0.54,0.42,0.68],
                 "position_m":[0.,0.,0.]}]},
            "judge_predicates":[
                {"name":"placed","type":"object_on_surface","object":"apple",
                 "surface":"shelf","tier":"middle","min_lift_m":0.18},
                {"name":"contacts","type":"zero_contacts"},
                {"name":"tilt","type":"wheel_guard_ok","max_tilt_deg":5.0}
            ]
        });
        sample["checks"] = json!([
            {"type":"object_on_surface","name":"placed","passed":true,
             "measured":{"xyz_m":[0.,0.,0.386],"lift_m":0.33,"on_surface":true}},
            {"type":"zero_contacts","name":"contacts","passed":true,"measured":{}},
            {"type":"wheel_guard_ok","name":"tilt","passed":true,"measured":{}}
        ]);
        sample["eval"]["dynamic_objects"]["apple"] = json!({"xyz_m":[0.,0.,0.386]});
        sample["eval"]["static_objects"] = json!([sc["scene"]["objects"][1]]);
        let mut frames = vec![sample; 10];
        for (i, frame) in frames.iter_mut().enumerate() {
            frame["tick"] = json!(10 + i * 5);
            frame["eval"]["tick"] = frame["tick"].clone();
        }
        assert!(aggregate(&frames, &sc).unwrap().binary_passed);
        let changed = &mut frames[4]["eval"]["static_objects"][0];
        changed["dimensions_m"][2] = json!(0.82);
        assert!(!aggregate(&frames, &sc).unwrap().binary_passed);
        frames[4]["eval"]["static_objects"] = json!([]);
        assert!(aggregate(&frames, &sc).is_err());
    }

    #[test]
    fn every_sample_must_pass_and_nested_margins_are_audited() {
        let (sc, sample) = drawer();
        let mut frames = vec![sample; 10];
        for (i, j) in frames.iter_mut().enumerate() {
            j["tick"] = json!(10 + i * 5);
            j["eval"]["tick"] = j["tick"].clone();
        }
        let m = aggregate(&frames, &sc).unwrap();
        assert!(m.binary_passed && m.settle_window_ok && m.borderline_pass);
        assert_eq!(m.borderline_reasons.len(), 2);
        frames[2]["checks"][0]["passed"] = json!(false);
        frames[2]["passed"] = json!(false);
        frames[2]["task_success"] = json!(false);
        let m = aggregate(&frames, &sc).unwrap();
        assert!(!m.binary_passed && !m.settle_window_ok);
        assert_eq!(m.subgoal_passed, 1);
        assert!(aggregate(&frames[1..], &sc).is_err());
        frames[2]["tick"] = json!(15);
        assert!(aggregate(&frames, &sc).is_err());
    }
}
