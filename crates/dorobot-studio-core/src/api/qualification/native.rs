//! Local Nexus simulation checks. The release archives use a different protocol,
//! including SPEC receipts and a separate observation and acceptance contract.
use super::*;
use crate::api::{aisle::Robot, native_batch, skill_registry};
use dorobot_nexus_native::{run_native_simulation_for_layout, NativeController, NativeSimRequest};
use std::path::PathBuf;

mod measure;

pub(super) const PROTOCOL: &str = "aisle-nexus-local-simulation-v1";
pub(super) const SCOPE: &str = "Local Nexus simulation only";

fn model(robot: &str) -> Result<PathBuf> {
    Ok(match robot {
        "Nano" => Robot::Nano,
        "G1" => Robot::G1,
        _ => bail!("Select Nano or G1"),
    }
    .model())
}

/// Shared by the panel and the worker. The disk pin is checked again at dispatch.
pub fn registration_issue(robot: &str, plan: &Value) -> Option<&'static str> {
    let skill = &plan["spec_skill"];
    if !skill["package"].is_object() || plan["robot"] != robot {
        return Some("In Task, select a skill for this robot and prepare its controller.");
    }
    if skill["runtime"]["engine"] != "dorobot-nexus-native" {
        return Some(
            "Local sign-off requires a Nexus controller. Use Dora Factory for Dora skills.",
        );
    }
    let kind = plan["kind"].as_str().unwrap_or("");
    if skill["kind"] == "builtin-baseline" && skill["package"]["controller_kind"] != kind {
        return Some("Prepare a controller matching the selected baseline.");
    }
    match (robot, kind) {
        ("Nano" | "G1", "joint-inspection")
        | ("Nano", "table-transfer" | "visual-approach")
        | ("G1", "standing-inspection") => None,
        _ => Some("This controller has no local Nexus simulation protocol."),
    }
}

pub fn registration_pin_issue(plan: &Value, locked_skill: &Value) -> Option<&'static str> {
    (locked_skill != &plan["spec_skill"] || !locked_skill.is_object())
        .then_some("The pinned skill changed. Select it in Task and prepare again.")
}

fn check_pin(req: &Request, plan: &Value) -> Result<()> {
    if let Some(issue) = registration_issue(req.robot, plan) {
        bail!("{issue}");
    }
    let aisle = req.state.parent().context("Missing project")?;
    let lock = skill_registry::lock(
        &crate::runtime::root(),
        aisle,
        &aisle.join("spec-skills"),
        req.robot,
    );
    if let Some(issue) = registration_pin_issue(plan, &lock["spec_skill"]) {
        bail!("{issue}");
    }
    ensure!(
        plan["model_hash"] == sha256_file(&model(req.robot)?)?,
        "The robot model changed. Prepare again."
    );
    let _: NativeController =
        serde_json::from_value(plan.clone()).context("Invalid native controller")?;
    Ok(())
}

fn openings(plan: &Value) -> Vec<Value> {
    let bound = plan["bound_task_sha256"].is_string();
    match plan["kind"].as_str() {
        Some("joint-inspection") => vec![
            json!({"fixture":"standard"}),
            json!({"fixture":"compliant"}),
        ],
        Some("standing-inspection") => {
            let mut v = vec![];
            if !bound && plan["impact"] != true && !plan["impact"].is_object() {
                v.push(json!({"fixture":"standard"}));
            }
            v.push(json!({"fixture":"impact"}));
            v
        }
        _ if bound => vec![json!({"fixture":"bound"})],
        _ => [1u64, 2]
            .into_iter()
            .map(|seed| json!({"fixture":"demo","seed":seed}))
            .collect(),
    }
}

fn suite(plan: &Value) -> Value {
    let cases = openings(plan);
    json!({"protocol": PROTOCOL, "openings":cases, "commitments":cases.iter().map(digest).collect::<Vec<_>>()})
}

fn registration(plan: &Value, dir: &Path, created: &str) -> Result<Value> {
    let cases = openings(plan).len();
    let description = match plan["kind"].as_str() {
        Some("joint-inspection") => "fixed-base joint inspection",
        Some("standing-inspection") => "standing shoulder reach and impact response",
        Some("visual-approach") => "onboard RGB approach",
        _ => "table transfer",
    };
    let inputs = match plan["kind"].as_str() {
        Some("joint-inspection") => json!(["joint_encoders"]),
        Some("standing-inspection") => json!(["joint_encoders", "imu"]),
        Some("visual-approach") => json!(["joint_encoders", "onboard_rgb"]),
        _ if plan["rgb_only"] == true
            || !(plan["table_perception"].is_null() || plan["table_perception"] == false) =>
        {
            json!(["joint_encoders", "onboard_rgb"])
        }
        _ => json!(["joint_encoders", "scene"]),
    };
    Ok(json!({
        "protocol":PROTOCOL, "scope":SCOPE, "created_ns":created,
        "suite_description":format!("{description} · local simulation only · require {cases}/{cases} and zero command-limit violations"),
        "robot":plan["robot"], "kind":plan["kind"], "model_sha256":plan["model_hash"],
        "controller_sha256":sha256_file(&dir.join("controller.json"))?,
        "manifest_sha256":sha256_file(&dir.join("suite.json"))?,
        "bound_task_sha256":plan["bound_task_sha256"],
        "spec_skill":plan["spec_skill"], "observation_inputs":inputs,
        "cases":cases, "required":cases,
    }))
}

fn freeze(req: &Request, dir: &Path) -> Result<Value> {
    let controller = req.controller.context("Prepare a controller in Task")?;
    let bytes = fs::read(controller)?;
    let plan: Value = serde_json::from_slice(&bytes)?;
    check_pin(req, &plan)?;
    if !plan["bound_task_sha256"].is_null() {
        let root = req.state.parent().context("Missing project")?;
        let scene = native_batch::bound_task_source(root, controller)
            .map_err(anyhow::Error::msg)?
            .context("Missing bound task")?;
        let frozen = dir.join("bound-task.json");
        fs::copy(scene, &frozen)?;
        check_file(&frozen, &plan["bound_task_sha256"])?;
    }
    fs::write(dir.join("controller.json"), bytes)?;
    Ok(plan)
}

pub(super) fn register(req: &Request) -> Result<String> {
    let tmp = tempfile::tempdir_in(req.state)?;
    let dir = tmp.path();
    let plan = freeze(req, dir)?;
    save(&dir.join("suite.json"), &suite(&plan))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_nanos()
        .to_string();
    let reg = registration(&plan, dir, &stamp)?;
    let id = digest(&reg);
    save(&dir.join("registration.json"), &reg)?;
    let dest = req.state.join(&id);
    ensure!(!dest.exists(), "Registration already exists");
    fs::rename(dir, dest)?;
    Ok(id)
}

pub(super) fn check_registration(dir: &Path, reg: &Value, manifest: &Value) -> Result<Value> {
    let plan = read(&dir.join("controller.json"))?;
    let stamp = reg["created_ns"]
        .as_str()
        .context("Missing registration time")?;
    let robot = reg["robot"].as_str().context("Missing robot")?;
    ensure!(
        registration_issue(robot, &plan).is_none()
            && suite(&plan) == *manifest
            && registration(&plan, dir, stamp)? == *reg,
        "Invalid local simulation registration"
    );
    if !plan["bound_task_sha256"].is_null() {
        check_file(&dir.join("bound-task.json"), &plan["bound_task_sha256"])?;
    }
    Ok(plan)
}

fn execute(dir: &Path, case: &Path, robot: &str, opening: &Value) -> Result<()> {
    fs::create_dir(case)?;
    let env_path = if let Some(seed) = opening["seed"].as_u64() {
        let path = case.join("input-environment.json");
        let env = dorobot_nexus_native::sim_server::default_demo_env(seed);
        save(&path, &serde_json::to_value(env)?)?;
        Some(path)
    } else {
        None
    };
    let controller_path = dir.join("controller.json");
    let bound_scene_path = read(&controller_path)?["bound_task_sha256"]
        .as_str()
        .map(|_| dir.join("bound-task.json"));
    let request = NativeSimRequest {
        robot: robot.into(),
        urdf_path: model(robot)?,
        controller_path,
        out_dir: case.into(),
        fixture: opening["fixture"]
            .as_str()
            .context("Missing fixture")?
            .into(),
        bound_scene_path,
        env_path,
        record_video: false,
        record_fps: 20,
        live_view: None,
        cancel: None,
        robot_trace: true,
    };
    run_native_simulation_for_layout(&request, opening["seed"].as_u64())?;
    Ok(())
}

fn artifacts(case: &Path) -> Result<Value> {
    let mut hashes = json!({});
    for p in files(case)? {
        if p.is_file() {
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .context("Invalid case file")?;
            hashes[name] = json!(sha256_file(&p)?);
        }
    }
    Ok(hashes)
}

/// A started case stays in the denominator even across a crash. Never reuse its slot.
pub(super) fn run(req: &Request, dir: &Path, reg: &Value, plan: &Value) -> Result<()> {
    ensure!(
        !dir.join("verification.json").exists(),
        "This cohort is closed"
    );
    check_pin(req, plan)?;
    for (i, opening) in openings(plan).iter().enumerate() {
        let log = dir.join(format!("case-{i:03}.log"));
        if log.exists() {
            continue;
        }
        let mut file = fs::File::create_new(&log)?;
        let start = json!({"registration":digest(reg),"index":i,"opening":opening});
        file.write_all(canonical(&start).as_bytes())?;
        file.sync_all()?;
        let case = dir.join(format!("case-{i:03}"));
        let attempt = match execute(dir, &case, req.robot, opening).and_then(|_| artifacts(&case)) {
            Ok(hashes) => json!({"exit_code":0,"artifacts":hashes,"start_sha256":digest(&start)}),
            Err(e) => json!({"exit_code":1,"error":format!("{e:#}"),"start_sha256":digest(&start)}),
        };
        save(&dir.join(format!("attempt-{i:03}.json")), &attempt)?;
    }
    Ok(())
}

pub(super) fn evaluate(dir: &Path, reg: &Value, plan: &Value) -> Result<(Value, Value)> {
    let id = digest(reg);
    let mut rows = vec![];
    let mut guards = Some(0u64);
    let mut successes = 0;
    let mut verified = 0;
    for (i, opening) in openings(plan).iter().enumerate() {
        let start = read(&dir.join(format!("case-{i:03}.log")))
            .context("Run remaining cases before verification")?;
        ensure!(
            start == json!({"registration":id,"index":i,"opening":opening}),
            "Case {i} start changed"
        );
        let path = dir.join(format!("attempt-{i:03}.json"));
        let mut row = json!({"index":i, "opening":opening,"passed":false,"verified":false});
        if path.exists() {
            let attempt = read(&path)?;
            ensure!(
                attempt["start_sha256"] == digest(&start),
                "Case {i} attempt changed"
            );
            row["attempt_sha256"] = json!(digest(&attempt));
            if attempt["exit_code"] == 0 {
                let case = dir.join(format!("case-{i:03}"));
                ensure!(
                    artifacts(&case)? == attempt["artifacts"],
                    "Case {i} evidence changed"
                );
                let data = measure::check(&case, plan, &reg["controller_sha256"], opening)
                    .with_context(|| format!("Case {i} measurement"))?;
                row["verified"] = json!(true);
                row["guard_bypasses"] = data["violations"].clone();
                row["passed"] = json!(data["success"] == true && data["violations"] == 0);
                if row["passed"] != true {
                    row["issue"] = data["summary"].clone();
                }
                row["measurement"] = data;
                verified += 1;
                successes += usize::from(row["passed"] == true);
            } else {
                row["issue"] = attempt["error"].clone();
            }
        } else {
            row["issue"] = json!("Interrupted before the case finished");
        }
        guards = guards
            .zip(row["guard_bypasses"].as_u64())
            .and_then(|(a, b)| a.checked_add(b));
        rows.push(row);
    }
    let rows = Value::Array(rows);
    let report = json!({
        "scope":SCOPE,"protocol":PROTOCOL,"registration_sha256":id,
        "controller_sha256":reg["controller_sha256"], "robot":reg["robot"],
        "cases":reg["cases"],"required":reg["required"],"verified":verified,
        "successes":successes,"guard_bypasses":guards,"rows_sha256":digest(&rows),
        "qualified":reg["cases"]==successes && guards==Some(0),
    });
    Ok((rows, report))
}

fn replay_dir(req: &Request, reg: &Value) -> Result<PathBuf> {
    Ok(req
        .state
        .parent()
        .context("Missing project")?
        .join("case-replays")
        .join(digest(reg))
        .join(format!("case-{:03}", req.case)))
}

fn compatible(reg: &Value, candidate: &Value, original: &Value) -> Result<()> {
    ensure!(
        candidate["robot"] == reg["robot"]
            && candidate["kind"] == reg["kind"]
            && candidate["model_hash"] == reg["model_sha256"]
            && candidate["bound_task_sha256"] == reg["bound_task_sha256"]
            && openings(candidate) == openings(original),
        "Prepare a controller for the same task, model and registered scene"
    );
    for key in [
        "joint",
        "delta_rad",
        "target_objects",
        "target_surfaces",
        "color",
        "standoff_m",
        "rgb_only",
        "table_perception",
        "impact",
        "trunk_pitch_rad",
        "trunk_yaw_rad",
    ] {
        ensure!(
            candidate[key] == original[key],
            "A comparison must keep the original {key}"
        );
    }
    Ok(())
}

pub(super) fn replay(req: &Request, reg: &Value, plan: &Value, rows: &[Value]) -> Result<Value> {
    let row = rows.get(req.case).context("Select a registered case")?;
    ensure!(row["verified"] == true, "Choose a measured case to replay");
    let root = replay_dir(req, reg)?;
    fs::create_dir_all(&root)?;
    let tmp = tempfile::tempdir_in(&root)?;
    let dir = tmp.path();
    let candidate = freeze(req, dir)?;
    compatible(reg, &candidate, plan)?;
    let hash = json!(sha256_file(&dir.join("controller.json"))?);
    let case = dir.join("run");
    execute(dir, &case, req.robot, &row["opening"])?;
    let data = measure::check(&case, &candidate, &hash, &row["opening"])?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_nanos()
        .to_string();
    let receipt = json!({"original_registration":digest(reg), "case":req.case,"trial":stamp,
        "baseline":digest(row),"candidate_controller_sha256":hash,"measurement":data,"artifacts":artifacts(&case)?});
    let comparison = json!({"original_registration":digest(reg), "case":req.case,"trial":stamp,
        "candidate_receipt":{"receipt_sha256":digest(&receipt)},"candidate_controller_sha256":hash,
        "baseline_passed":row["passed"], "candidate_passed":data["success"]==true && data["violations"]==0,
        "physics_ticks":data["ticks"], "bypasses":data["violations"],"evidence":data});
    save(&dir.join("receipt.json"), &receipt)?;
    fs::rename(dir, root.join(stamp))?;
    save(&root.join("latest.json"), &comparison)?;
    Ok(comparison)
}

pub(super) fn inspect_case(
    req: &Request,
    reg: &Value,
    plan: &Value,
    rows: &[Value],
) -> Result<Value> {
    let row = rows.get(req.case).context("Select a registered case")?;
    let (data, label) = if let Some((trial, hash)) = req.retry {
        ensure!(
            !trial.is_empty() && trial.bytes().all(|b| b.is_ascii_digit()),
            "Invalid replay ID"
        );
        let dir = replay_dir(req, reg)?.join(trial);
        let receipt = read(&dir.join("receipt.json"))?;
        let candidate = read(&dir.join("controller.json"))?;
        compatible(reg, &candidate, plan)?;
        check_file(
            &dir.join("controller.json"),
            &receipt["candidate_controller_sha256"],
        )?;
        let case = dir.join("run");
        ensure!(
            digest(&receipt) == *hash
                && receipt["original_registration"] == digest(reg)
                && receipt["trial"] == *trial
                && receipt["case"] == req.case
                && receipt["baseline"] == digest(row)
                && receipt["artifacts"] == artifacts(&case)?,
            "Replay receipt changed"
        );
        let data = measure::check(
            &case,
            &candidate,
            &receipt["candidate_controller_sha256"],
            &row["opening"],
        )?;
        ensure!(
            digest(&receipt["measurement"]) == digest(&data),
            "Replay measurement changed"
        );
        (data, "Development replay")
    } else {
        (row["measurement"].clone(), "Registered case")
    };
    let summary = data["summary"]
        .as_str()
        .or_else(|| row["issue"].as_str())
        .unwrap_or("No measurement");
    let fixture = row["opening"]["fixture"].as_str().unwrap_or("");
    Ok(
        json!({"coverage":format!("{label} {} · {fixture} · {SCOPE}",req.case),
        "summary":summary,"exposures":0}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use dorobot_nexus_native as nexus;

    fn prepare(root: &Path, robot: &str, kind: &str) -> Result<PathBuf> {
        let urdf = model(robot)?;
        let studio = crate::runtime::root();
        let skills = root.join("spec-skills");
        skill_registry::select(
            &studio,
            root,
            &skills,
            robot,
            &format!("builtin:{robot}:{kind}"),
            None,
        )?;
        let dir = root.join("prepared");
        fs::create_dir_all(&dir)?;
        match kind {
            "visual-approach" => nexus::prepare_visual_approach_controller(
                robot,
                &urdf,
                "approach red",
                "reference",
                &dir,
                None,
                None,
                None,
            )?,
            "table-transfer" => nexus::prepare_pickup_controller(
                robot,
                &urdf,
                "pick up the Red Cube and put it on the Coffee Table",
                "reference",
                &dir,
                vec!["Red Cube".into()],
                vec!["Coffee Table".into()],
                None,
            )?,
            "standing-inspection" => nexus::prepare_standing_inspection_controller(
                robot,
                &urdf,
                "reach",
                "reference",
                &dir,
                None,
                None,
                None,
                None,
                None,
            )?,
            _ => nexus::prepare_controller(
                robot,
                &urdf,
                "joint",
                "reference",
                &dir,
                None,
                None,
                None,
                None,
                None,
            )?,
        };
        let file = dir.join("controller.json");
        let mut plan = read(&file)?;
        plan["spec_skill"] =
            skill_registry::lock(&studio, root, &skills, robot)["spec_skill"].clone();
        save(&file, &plan)?;
        Ok(file)
    }

    fn req<'a>(
        op: &'a str,
        robot: &'a str,
        state: &'a Path,
        controller: &'a Path,
        id: Option<&'a str>,
        expected: &'a str,
    ) -> Request<'a> {
        Request {
            op,
            robot,
            state,
            controller: Some(controller),
            id,
            expected,
            case: 0,
            exposure: 0,
            retry: None,
            reviewer: "",
            rationale: "",
        }
    }

    #[test]
    fn registration_freezes_the_bound_scene_and_rejects_dora() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("qualifications");
        let file = prepare(root.path(), "Nano", "visual-approach")?;
        let mut plan = read(&file)?;
        let scene = file.with_file_name("bound-task.json");
        save(&scene, &json!({"scene":{"objects":[]},"seed":31}))?;
        plan["bound_task_sha256"] = json!(sha256_file(&scene)?);
        save(&file, &plan)?;
        let register = || review(req("register", "Nano", &state, &file, None, "")).map(|v| v.0);
        let v = register()?;
        assert_eq!(v["cases"], 1);
        let dir = state.join(v["id"].as_str().unwrap());
        fs::write(&scene, "{}")?;
        assert!(register().is_err());
        let reg = read(&dir.join("registration.json"))?;
        let manifest = read(&dir.join("suite.json"))?;
        check_registration(&dir, &reg, &manifest)?;
        fs::write(dir.join("bound-task.json"), "{}")?;
        assert!(check_registration(&dir, &reg, &manifest).is_err());
        plan["kind"] = json!("dora-skill");
        plan["spec_skill"]["runtime"]["engine"] = json!("dora-1.1.0-atomic");
        assert!(registration_issue("Nano", &plan)
            .unwrap()
            .contains("Dora Factory"));
        save(&file, &plan)?;
        assert!(register().is_err());
        Ok(())
    }

    #[test]
    fn unpin_revokes_eligibility_and_registration_rechecks_the_live_skill() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("qualifications");
        let file = prepare(root.path(), "Nano", "joint-inspection")?;
        let plan = read(&file)?;
        let pins = root.path().join("spec-skills");
        let current = || skill_registry::lock(&crate::runtime::root(), root.path(), &pins, "Nano");
        assert!(registration_pin_issue(&plan, &current()["spec_skill"]).is_none());
        let rev = skill_registry::pin_revision();
        skill_registry::clear_pin(&pins, "Nano")?;
        assert_ne!(rev, skill_registry::pin_revision());
        let issue = registration_pin_issue(&plan, &current()["spec_skill"]).unwrap();
        let result = review(req("register", "Nano", &state, &file, None, ""));
        assert!(result.unwrap_err().to_string().contains(issue));
        assert!(state.read_dir()?.next().is_none());
        Ok(())
    }

    #[test]
    fn registration_is_pinned_and_interrupted_slots_are_not_retried() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("qualifications");
        let plan = prepare(root.path(), "Nano", "joint-inspection")?;
        let action = |op, id| review(req(op, "Nano", &state, &plan, id, "")).map(|v| v.0);
        let registered = action("register", None)?;
        let id = registered["selected"].as_str().unwrap();
        assert_eq!(id.len(), 64);
        assert_eq!(registered["cases"], 2);
        assert!(action("verify", Some(id)).is_err());
        let dir = state.join(id);
        let frozen = read(&dir.join("controller.json"))?;
        let mut changed = frozen.clone();
        changed["spec_skill"]["package"]["package_sha256"] = json!("changed");
        save(&plan, &changed)?;
        assert!(action("register", None).is_err());
        assert_eq!(read(&dir.join("controller.json"))?, frozen);
        for (i, opening) in openings(&frozen).iter().enumerate() {
            save(
                &dir.join(format!("case-{i:03}.log")),
                &json!({"registration":id,"index":i,"opening":opening}),
            )?;
        }
        assert_eq!(action("run", Some(id))?["finished"], 0);
        let verified = action("verify", Some(id))?;
        assert_eq!(verified["report"]["verified"], 0);
        assert_eq!(verified["report"]["qualified"], false);
        assert!(verified["report"]["guard_bypasses"].is_null());
        assert_eq!(verified["failures"].as_array().unwrap().len(), 2);
        assert!(action("run", Some(id)).is_err());
        Ok(())
    }

    fn exercise(robot: &str, kind: &str, replay: bool) -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("qualifications");
        let plan = prepare(root.path(), robot, kind)?;
        let registered = review(req("register", robot, &state, &plan, None, ""))?.0;
        let id = registered["selected"].as_str().unwrap();
        let call =
            |op, expected| review(req(op, robot, &state, &plan, Some(id), expected)).map(|v| v.0);
        let run = call("run", "")?;
        assert_eq!(run["finished"], registered["cases"]);
        let v = call("verify", "")?;
        eprintln!("{robot} {kind}: {} {}", v["report"], v["failures"]);
        assert_eq!(v["report"]["verified"], registered["cases"]);
        let sha = v["verdict_sha256"].as_str().unwrap();
        assert!(call("inspect", "stale").is_err());
        assert!(call("inspect", sha)?["summary"].is_string());
        let dir = state.join(id);
        if kind == "table-transfer" {
            for (index, opening) in openings(&read(&plan)?).iter().enumerate() {
                let result = read(&dir.join(format!("case-{index:03}/result.json")))?;
                assert_eq!(result["seed"], opening["seed"]);
            }
        }
        if replay {
            let original = artifacts(&dir)?;
            let cmp = call("replay", sha)?;
            assert_eq!(cmp["original_registration"], id);
            assert_eq!(artifacts(&dir)?, original);
            let retry = (
                cmp["trial"].as_str().unwrap().to_string(),
                cmp["candidate_receipt"]["receipt_sha256"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            );
            let mut request = req("inspect", robot, &state, &plan, Some(id), sha);
            request.retry = Some(&retry);
            assert!(review(request)?.0["summary"].is_string());
        }
        assert_eq!(call("verify", sha)?["report"], v["report"]);
        fs::write(dir.join("case-000/result.json"), "{}")?;
        assert!(call("verify", sha).is_err());
        assert!(call("inspect", sha).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "runs three full Nexus simulations"]
    fn local_joint_lifecycle() -> Result<()> {
        exercise("Nano", "joint-inspection", true)
    }
    #[test]
    #[ignore = "runs RGB perception with Nexus"]
    fn local_visual_lifecycle() -> Result<()> {
        exercise("Nano", "visual-approach", false)
    }
    #[test]
    #[ignore = "runs pickup physics with Nexus"]
    fn local_transfer_lifecycle() -> Result<()> {
        exercise("Nano", "table-transfer", false)
    }
    #[test]
    #[ignore = "runs G1 floating-base and impact simulations with Nexus"]
    fn local_standing_lifecycle() -> Result<()> {
        exercise("G1", "standing-inspection", false)
    }
}
