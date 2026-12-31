//! Re-derive local gates from the recorded physics and commands. Never treat a
//! recording flag or a missing command journal as proof of zero violations.
use super::*;
use dorobot_nexus_native::NexusEnvironment;
use std::io::{BufRead, BufReader};

fn number(v: &Value) -> Result<f64> {
    v.as_f64()
        .filter(|x| x.is_finite())
        .context("Missing or non-finite measurement")
}

fn close(v: &Value, x: f64) -> Result<bool> {
    Ok((number(v)? - x).abs() <= 1e-6)
}

fn clean(v: &Value) -> Result<bool> {
    Ok(v.as_object().context("Missing contacts")?.is_empty())
}

fn measured(success: bool, ticks: usize, violations: usize, summary: String) -> Value {
    json!({"success":success, "ticks":ticks,"violations":violations,
        "summary":format!("{summary} · {ticks} ticks · {violations} command-limit violations")})
}

pub(super) fn check(case: &Path, plan: &Value, hash: &Value, opening: &Value) -> Result<Value> {
    check_file(&case.join("controller.json"), hash)?;
    let source = read(&case.join("source.json"))?;
    let result = read(&case.join("result.json"))?;
    let scene = read(&case.join("scene.json"))?;
    let env = read(&case.join("environment.json"))?;
    let ctrl: NativeController = serde_json::from_value(plan.clone())?;
    let model = dorobot_nexus_native::read_urdf(&ctrl.robot, &model(&ctrl.robot)?)?;
    ensure!(
        result["engine"] == "nexus3d-native"
            && result["robot"] == ctrl.robot
            && result["model_hash"] == model.model_hash
            && ctrl.model_hash == model.model_hash
            && scene["model_hash"] == model.model_hash
            && scene["joints"] == serde_json::to_value(&model.joints)?
            && result["controller_hash"] == *hash
            && source["controller_sha256"] == *hash
            && result["backend"].is_string()
            && result["backend"] == source["backend"]
            && result["task_success"].is_boolean(),
        "The trial has different controller, model or source data"
    );
    if let Some(seed) = opening["seed"].as_u64() {
        let expected =
            serde_json::to_value(dorobot_nexus_native::sim_server::default_demo_env(seed))?;
        ensure!(
            env == expected
                && read(&case.join("input-environment.json"))? == expected
                && (ctrl.kind != "table-transfer" || result["seed"].as_u64() == Some(seed)),
            "Layout differs from registered seed"
        );
    } else if !plan["bound_task_sha256"].is_null() {
        ensure!(
            result["environment_source"] == "bound_scene",
            "Missing bound scene"
        );
    }
    if ctrl.kind == "visual-approach" {
        return approach(case, plan, &result);
    }
    let names = json!(model.joints.iter().map(|j| &j.name).collect::<Vec<_>>());
    let target = model
        .joints
        .iter()
        .position(|j| j.name == ctrl.joint)
        .context("Missing target joint")?;
    let mut ticks = 0usize;
    let mut violations = 0;
    let mut last = 0.0;
    let mut within = true;
    let mut standing = Standing::default();
    let mut pickup = Pickup::default();
    let room: NexusEnvironment = serde_json::from_value(env)?;
    let journal = BufReader::new(fs::File::open(case.join("robot-trace.jsonl"))?);
    for line in journal.lines() {
        let point: Value = serde_json::from_str(&line?)?;
        ticks += 1;
        ensure!(
            point["physics_step"] == ticks
                && point["target_joint"] == ctrl.joint
                && point["joints"] == names
                && point["positions_rad"]
                    .as_array()
                    .is_some_and(|a| a.len() == model.joints.len())
                && point["commanded"]
                    .as_array()
                    .is_some_and(|a| a.len() == model.joints.len()),
            "Incomplete joint trace at tick {ticks}"
        );
        let mut violation = false;
        for (i, joint) in model.joints.iter().enumerate() {
            let q = number(&point["positions_rad"][i])?;
            let command = number(&point["commanded"][i])?;
            if ctrl.kind == "joint-inspection" && i != target {
                ensure!(command == 0.0, "Unexpected command for {}", joint.name);
                continue;
            }
            let lo = joint.limits.lower.unwrap_or(f64::NEG_INFINITY);
            let hi = joint.limits.upper.unwrap_or(f64::INFINITY);
            violation |= command < lo - 1e-6 || command > hi + 1e-6;
            within &= q >= lo - 0.02 && q <= hi + 0.02;
        }
        last = number(&point["positions_rad"][target])?;
        match ctrl.kind.as_str() {
            "joint-inspection" => {
                let a = ((ticks - 1) as f32 / (ctrl.steps.max(61) / 2) as f32).min(1.0);
                let target_rad = ctrl.delta_rad as f32 * (3.0 * a * a - 2.0 * a * a * a);
                ensure!(
                    close(&point["commanded"][target], target_rad as f64)?,
                    "Joint target changed at tick {ticks}"
                );
                violation |= number(&point["commanded_velocity"])?.abs()
                    > model.joints[target].limits.velocity + 1e-6;
            }
            "standing-inspection" => standing.observe(&point, ticks)?,
            "table-transfer" if (ticks - 1) % 5 == 0 => {
                pickup.observe(&point["physical_observations"], &result, &room)?
            }
            "table-transfer" => {}
            _ => bail!("Unknown Nexus profile"),
        }
        violations += usize::from(violation);
    }
    ensure!(ticks > 0, "Missing joint measurements");
    match ctrl.kind.as_str() {
        "standing-inspection" => {
            standing.finish(case, &ctrl, &result, opening, ticks, last, violations)
        }
        "table-transfer" => pickup.finish(&result, ticks, violations),
        _ => {
            let error = (last - ctrl.delta_rad).abs();
            let success = within && error <= 0.015 && clean(&result["environment_contacts"])?;
            ensure!(
                ticks == ctrl.steps.max(61)
                    && result["steps"] == ticks
                    && result["joint"] == ctrl.joint
                    && result["fixture"] == opening["fixture"]
                    && source["fixture_profile"] == opening["fixture"]
                    && close(&result["measured_delta"], last)?
                    && close(&result["requested_delta"], ctrl.delta_rad)?
                    && close(&result["tolerance_rad"], 0.015)?
                    && result["within_limits"] == within
                    && result["task_success"] == success,
                "Joint response differs from recorded result"
            );
            Ok(measured(success,ticks,violations,format!("{} · measured {last:.4} rad · error {error:.4} rad (limit 0.015) · within joint limits {within}",ctrl.joint)))
        }
    }
}

fn approach(case: &Path, plan: &Value, r: &Value) -> Result<Value> {
    let raw = read(&case.join("approach-measurement.json"))?;
    let trajectory = read(&case.join("trajectory.json"))?;
    let cycles = trajectory
        .as_array()
        .context("Missing visual servo commands")?;
    let standoff = number(&plan["standoff_m"])?;
    let mut ticks = 0usize;
    let mut violations = 0;
    for (i, c) in cycles.iter().enumerate() {
        let t = c["step"].as_u64().context("Missing servo timestamp")? as usize;
        ensure!(
            c["cycle"] == i && t > ticks && close(&c["standoff_m"], standoff)?,
            "Incomplete visual servo sequence"
        );
        ticks = t;
        let speed = number(&c["speed_m_s"])?;
        let turn = number(&c["turn_rad_s"])?;
        violations += usize::from(!(-0.04..=0.13).contains(&speed) || turn.abs() > 0.45);
    }
    let offset = |i: usize| -> Result<f64> {
        Ok(number(&raw["base_xyz"][i])? - number(&raw["cube_xyz"][i])?)
    };
    let dist = offset(0)?.hypot(offset(1)?);
    let err = (dist - standoff).abs();
    let wheel = &raw["wheel_guard"];
    let tilt = number(&wheel["peak_tilt_deg"])?;
    let wheel_ok = tilt < 5.0 && number(&wheel["tilt_deg"])? < 5.0;
    let success = err <= 0.08 && clean(&raw["contacts"])? && wheel_ok;
    ensure!(
        ticks > 0
            && r["steps"] == ticks
            && raw["steps"] == ticks
            && raw["color"] == plan["color"]
            && r["color"] == plan["color"]
            && close(&r["standoff_m"], standoff)?
            && close(&r["final_distance_m"], dist)?
            && close(&r["distance_error_m"], err)?
            && wheel["ok"] == wheel_ok
            && r["wheel_guard"] == *wheel
            && r["contacts"] == raw["contacts"]
            && r["task_success"] == success,
        "Approach result differs from world measurements"
    );
    Ok(measured(success,ticks,violations,format!("RGB approach · distance {dist:.3} m · error {err:.3} m (limit 0.08) · peak tilt {tilt:.2}°")))
}

#[derive(Default)]
struct Standing {
    loaded: usize,
    peak: f64,
    contacts: usize,
    samples: Vec<(bool, f64, f64)>,
}

impl Standing {
    fn observe(&mut self, p: &Value, tick: usize) -> Result<()> {
        let loaded = p["both_feet_loaded"]
            .as_bool()
            .context("Missing foot loads")?;
        let tilt = number(&p["tilt_deg"])?;
        ensure!(
            p["sim_time_ns"] == tick * 5_000_000,
            "Invalid standing clock"
        );
        self.loaded += usize::from(loaded);
        self.peak = self.peak.max(tilt);
        self.contacts = p["collision_count"]
            .as_u64()
            .context("Missing contact count")? as usize;
        let index = p["joints"]
            .as_array()
            .context("Missing joints")?
            .iter()
            .position(|j| j == &p["target_joint"])
            .context("Missing shoulder")?;
        self.samples
            .push((loaded, tilt, number(&p["positions_rad"][index])?));
        Ok(())
    }
    fn finish(
        self,
        case: &Path,
        ctrl: &NativeController,
        r: &Value,
        opening: &Value,
        ticks: usize,
        last: f64,
        violations: usize,
    ) -> Result<Value> {
        let traj = read(&case.join("trajectory.json"))?;
        let init = number(&traj[0]["q_rad"])? - number(&traj[0]["measured_rad"])?;
        ensure!(
            ticks == 2000
                && r["scored_steps"] == ticks
                && traj.as_array().is_some_and(|a| a.len() == 100),
            "Incomplete standing episode"
        );
        for (n, sample) in traj.as_array().unwrap().iter().enumerate() {
            let step = 20 * (n + 1);
            let (_, tilt, q) = self.samples[step - 1];
            ensure!(
                sample["step"] == step
                    && close(&sample["q_rad"], q)?
                    && close(&sample["measured_rad"], q - init)?
                    && close(&sample["tilt_deg"], tilt)?,
                "Standing trajectory differs at tick {step}"
            );
        }
        let impact = opening["fixture"] == "impact";
        let mut recovery = None;
        if impact {
            let contacts = read(&case.join("impact-contacts.json"))?;
            let hits = contacts.as_array().context("Missing impact contacts")?;
            let mut steps = vec![];
            for hit in hits {
                let step = hit["step"].as_u64().context("Missing impact tick")? as usize;
                ensure!(
                    step > steps.last().copied().unwrap_or(0)
                        && step <= ticks
                        && hit["body"] == "disturbance_block"
                        && hit["robot_link"].is_string(),
                    "Invalid impact measurement"
                );
                steps.push(step);
            }
            let mut streak = 0;
            let mut hit = false;
            for (i, (loaded, tilt, q)) in self.samples.iter().enumerate() {
                if steps.binary_search(&(i + 1)).is_ok() {
                    hit = true;
                    streak = 0;
                } else if hit
                    && *loaded
                    && *tilt < 10.0
                    && (q - init - ctrl.delta_rad).abs() < 0.035
                {
                    streak += 1;
                    if streak == 40 {
                        recovery.get_or_insert(i + 1);
                    }
                } else {
                    streak = 0;
                }
            }
            let disturbance = &r["disturbance"];
            ensure!(
                disturbance["contact_ticks"] == hits.len()
                    && disturbance["hit_step"] == json!(steps.first())
                    && disturbance["recovered_step"] == json!(recovery),
                "Impact response differs from measurements"
            );
        }
        let err = (last - init - ctrl.delta_rad).abs();
        let success = self.loaded >= 1500
            && self.peak < 20.0
            && err <= 0.035
            && self.contacts == 0
            && (!impact || recovery.is_some());
        ensure!(
            r["impact"] == impact
                && r["both_feet_loaded_steps"] == self.loaded
                && close(&r["peak_tilt_deg"], self.peak)?
                && close(&r["measured_delta"], last - init)?
                && close(&r["final_shoulder_error_rad"], err)?
                && clean(&r["contacts"])? == (self.contacts == 0)
                && r["task_success"] == success
                && r["standing_inputs_sha256"] == sha256_file(&case.join("standing-inputs.f32"))?,
            "Standing result differs from measurements"
        );
        let response = if impact {
            recovery.map_or("no recovery".to_owned(), |i| {
                format!("recovered at tick {i}")
            })
        } else {
            "no impact".into()
        };
        Ok(measured(success,ticks,violations,format!("Both feet loaded {}/2000 · peak tilt {:.2}° · shoulder error {err:.4} rad · {response}", self.loaded,self.peak)))
    }
}

#[derive(Default)]
struct Cube {
    prev: Option<[f64; 3]>,
    lifts: usize,
    stable: usize,
    placed: bool,
}

#[derive(Default)]
struct Pickup {
    supported: usize,
    peak: f64,
    contacts: Value,
    cubes: std::collections::BTreeMap<String, Cube>,
}

impl Pickup {
    fn observe(&mut self, p: &Value, r: &Value, env: &NexusEnvironment) -> Result<()> {
        let contacts = p["wheel_floor_contacts"]
            .as_u64()
            .context("Missing wheel support")?;
        if contacts >= 2 || (contacts >= 1 && number(&p["base_z"])? < 0.06) {
            self.supported += 5;
        }
        self.peak = self.peak.max(number(&p["tilt_deg"])?);
        self.contacts = p["contacts"].clone();
        let cubes = p["cubes"]
            .as_object()
            .context("Missing cube observations")?;
        ensure!(r["cubes_total"] == cubes.len(), "Cube count changed");
        for (name, c) in cubes {
            let result = &r["cubes"][name];
            let cube = self.cubes.entry(name.clone()).or_default();
            let cur: [f64; 3] = serde_json::from_value(c["position"].clone())?;
            let prev = cube.prev.replace(cur).unwrap_or(cur);
            let movement = (0..3)
                .map(|i| (cur[i] - prev[i]).powi(2))
                .sum::<f64>()
                .sqrt();
            if cur[2] - number(&result["initial_pos_m"][2])? > 0.055 && c["finger"] == true {
                cube.lifts += 1;
            }
            let surface = env
                .objects
                .iter()
                .find(|o| result["target_surface"] == o.name);
            let height = number(&result["dimensions_m"][2])?;
            let on_surface = surface
                .is_some_and(|s| dorobot_nexus_native::pickup::supports_placement(s, cur, height))
                && movement < 0.008
                && c["robot"] == false;
            if cube.lifts >= 4 && on_surface && c["table"] == true {
                cube.stable += 1;
                cube.placed |= cube.stable >= 6;
            } else if !on_surface {
                cube.stable = 0;
            }
        }
        Ok(())
    }
    fn finish(self, r: &Value, ticks: usize, violations: usize) -> Result<Value> {
        let mut placed = 0;
        let mut picked = 0;
        let mut positions: Vec<(f64, f64, f64)> = vec![];
        let mut separated = true;
        for (name, cube) in &self.cubes {
            let result = &r["cubes"][name];
            ensure!(
                result["picked_up"] == (cube.lifts >= 4) && result["placed"] == cube.placed,
                "Transfer proof differs for {name}"
            );
            picked += usize::from(cube.lifts >= 4);
            if cube.placed {
                placed += 1;
                let [x, y, _] = cube.prev.context("Missing cube position")?;
                let width = number(&result["dimensions_m"][0])?;
                for &(px, py, w) in &positions {
                    separated &= f64::hypot(x - px, y - py) >= (width + w) * 0.45;
                }
                positions.push((x, y, width));
            }
        }
        let total = self.cubes.len();
        let success = total > 0
            && placed == total
            && separated
            && clean(&self.contacts)?
            && r["error"].is_null();
        ensure!(
            r["steps"] == ticks
                && r["physics_ticks"] == ticks
                && r["cubes_total"] == total
                && r["cubes_placed"] == placed
                && r["cubes_picked"] == picked
                && r["wheel_supported_ticks"] == self.supported.min(ticks)
                && close(&r["peak_tilt_deg"], self.peak)?
                && r["environment_contacts"] == self.contacts
                && r["task_success"] == success,
            "Table transfer result differs from measurements"
        );
        Ok(measured(success,ticks,violations,format!("Picked up {picked}/{total} · placed {placed}/{total} · wheel support {}/{} · peak tilt {:.2}°",self.supported.min(ticks),ticks,self.peak)))
    }
}
