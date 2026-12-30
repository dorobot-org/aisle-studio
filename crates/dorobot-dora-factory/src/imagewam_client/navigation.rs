//! The policy may operate only from a confirmed manipulation station.
//! This adapter speaks the same L2 navigation calls as the Dora controller.
//! Route targets use the public scenario hints, never judge observations.
use super::{arena_post, confirmed_tick, http_json_timeout};
use crate::l2_graph::{
    compile_scenario_to_l2_plan, L2ExecutionTarget, L2Obstacle, L2PerceptionMode,
};
use crate::l2_skills::{
    check_stability, dist2, exec_face_heading, exec_safe_nav_corridor,
    pick_approach_staging_for_arm, sense_pose, wrap_deg, L2ServiceClient, OdomSnapshot,
};
use crate::rsi::{wheel_drive_request, wheel_turn_request};
use serde_json::{json, Value};

type Point = [f64; 2];
const DISTANCE_TOLERANCE: f64 = 0.06;
const ANGLE_TOLERANCE: f64 = 4.;

#[derive(Debug)]
struct Station {
    xy: Point,
    yaw: f64,
    instruction: String,
}

impl Station {
    fn drawer(handle: Point, yaw: f64, right: bool, standoff: f64, instruction: String) -> Self {
        let (s, c) = yaw.to_radians().sin_cos();
        let offset = if right { -0.175 } else { 0.175 };
        Self {
            xy: [
                handle[0] - c * standoff + s * offset,
                handle[1] - s * standoff - c * offset,
            ],
            yaw,
            instruction,
        }
    }
    fn check(&self, xy: Point, yaw: f64) -> Result<(), String> {
        let distance = dist2(self.xy, xy);
        let angle = wrap_deg(self.yaw - yaw).abs();
        if !distance.is_finite()
            || !angle.is_finite()
            || distance > DISTANCE_TOLERANCE
            || angle > ANGLE_TOLERANCE
        {
            return Err(format!("Station '{}' not reached, position error {distance:.3} m, heading error {angle:.2}°",self.instruction));
        }
        Ok(())
    }
}

pub(super) struct Route {
    obstacles: Vec<L2Obstacle>,
    stations: Vec<Station>,
    active: Option<usize>,
}

impl Route {
    pub(super) fn compile(sc: &Value) -> Result<Self, String> {
        let plan = compile_scenario_to_l2_plan(sc, L2PerceptionMode::Rust, L2ExecutionTarget::Sim)
            .map_err(|e| e.to_string())?;
        let mut stations = Vec::new();
        for rule in &plan.open_drawer_rules {
            stations.push(Station::drawer(
                rule.handle_hint_xy,
                rule.approach_yaw_deg,
                rule.arm.is_right(),
                0.60,
                format!(
                    "Open the {} with the {} arm",
                    rule.drawer_name,
                    rule.arm.as_str()
                ),
            ));
        }
        let start = &sc["robot_start"];
        for rule in &plan.rules {
            let from = stations.last().map_or(
                [
                    start[0].as_f64().unwrap_or(0.),
                    start[1].as_f64().unwrap_or(0.),
                ],
                |s| s.xy,
            );
            let (xy, yaw) = pick_approach_staging_for_arm(
                from,
                rule.search_hint_xy,
                &plan.obstacles,
                0.50,
                rule.arm.is_right(),
            );
            let item = rule.vlm_label.as_deref().unwrap_or(&rule.color);
            stations.push(Station {
                xy,
                yaw,
                instruction: format!(
                    "Pick up the {item} object with the {} arm",
                    rule.arm.as_str()
                ),
            });
            let target = rule
                .receptacle
                .as_ref()
                .ok_or_else(|| format!("No destination for {item}"))?;
            stations.push(Station {
                xy: target.base_dock_xy_for_arm(
                    target.dock_standoff_m,
                    rule.slot_offset_m,
                    rule.arm.is_right(),
                ),
                yaw: target.approach_yaw_deg,
                instruction: format!(
                    "Place the {item} object at {} using the {} arm",
                    target.name,
                    rule.arm.as_str()
                ),
            });
        }
        for rule in &plan.close_drawer_rules {
            let (s, c) = rule.approach_yaw_deg.to_radians().sin_cos();
            let [x, y] = rule.closed_handle_hint_xy;
            let handle = [x - c * rule.push_distance_m, y - s * rule.push_distance_m];
            stations.push(Station::drawer(
                handle,
                rule.approach_yaw_deg,
                rule.arm.is_right(),
                0.56,
                format!(
                    "Close the {} with the {} arm",
                    rule.drawer_name,
                    rule.arm.as_str()
                ),
            ));
        }
        if stations.is_empty() {
            return Err("No hybrid navigation stations".into());
        }
        Ok(Self {
            obstacles: plan.obstacles,
            stations,
            active: None,
        })
    }

    pub(super) fn fixed(pose: [f64; 3], instruction: &str) -> Self {
        Self {
            obstacles: vec![],
            stations: vec![Station {
                xy: [pose[0], pose[1]],
                yaw: pose[2],
                instruction: instruction.to_owned(),
            }],
            active: None,
        }
    }

    pub(super) fn prepare(
        &mut self,
        url: &str,
        tick: &mut u64,
        cycle: usize,
        total: usize,
    ) -> Result<(String, Value), String> {
        let n = self.stations.len();
        let index = if total < n {
            cycle
        } else {
            (cycle as u128 * n as u128 / total as u128) as usize
        };
        let station = &self.stations[index];
        let mut client = WheelClient { url, tick: *tick };
        let first = self.active != Some(index);
        let arrived = (|| {
            if first {
                exec_safe_nav_corridor(&mut client, &self.obstacles, station.xy, 0.31, 0.16)?;
                exec_face_heading(&mut client, station.yaw, 0.55)?;
            }
            let obs = client.sense()?;
            let pose = odometry(&obs, client.tick)?;
            station.check([pose.x_m, pose.y_m], pose.yaw_deg)?;
            Ok::<_, String>(obs)
        })();
        let sense = arrived.map_err(|error| {
            // Fail safe even if a command was applied but its ack was lost.
            let _ = arena_post(url, "/act/stop", &json!({}), 15);
            format!(
                "Hybrid station {}/{} ({}): {error}",
                index + 1,
                n,
                station.instruction
            )
        })?;
        *tick = client.tick;
        self.active = Some(index);
        if first {
            println!(
                "[hybrid] station {}/{} at tick {}: {}",
                index + 1,
                n,
                tick,
                station.instruction
            );
        }
        Ok((station.instruction.clone(), sense))
    }
}

fn odometry(sense: &Value, tick: u64) -> Result<OdomSnapshot, String> {
    if sense["tick"].as_u64() != Some(tick) || sense["ok"] == false || !sense["error"].is_null() {
        return Err(format!(
            "Missing, rejected or stale odometry at tick {tick}"
        ));
    }
    let od = &sense["odometry"];
    let guard = &sense["wheel_guard"];
    let number = |from: &Value, key: &str| {
        from[key]
            .as_f64()
            .filter(|x| x.is_finite())
            .ok_or_else(|| format!("Missing finite {key}"))
    };
    let yaw_rad = number(od, "yaw_rad")?;
    let pose = OdomSnapshot {
        x_m: number(od, "x_m")?,
        y_m: number(od, "y_m")?,
        yaw_rad,
        yaw_deg: yaw_rad.to_degrees(),
        wheel_guard_ok: guard["ok"] == true,
        tilt_deg: number(guard, "tilt_deg")?,
        peak_tilt_deg: number(guard, "peak_tilt_deg")?,
    };
    if od.get("yaw_deg").is_some() && wrap_deg(number(od, "yaw_deg")? - pose.yaw_deg).abs() > 0.1 {
        return Err("Inconsistent heading".into());
    }
    check_stability(&pose)?;
    Ok(pose)
}
struct WheelClient<'a> {
    url: &'a str,
    tick: u64,
}
impl WheelClient<'_> {
    fn sense(&self) -> Result<Value, String> {
        let obs =
            http_json_timeout(self.url, "GET", "/sense", None, 15).map_err(|e| e.to_string())?;
        odometry(&obs, self.tick)?;
        Ok(obs)
    }

    fn command(&mut self, path: &str, command: Value) -> Result<(), String> {
        let ack = arena_post(self.url, path, &command, 45)?;
        self.tick = confirmed_tick(path, &ack, self.tick)?;
        odometry(&ack, self.tick)?;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), String> {
        self.command("/act/stop", json!({}))
    }
    fn turn(&mut self, heading: f64, rate: f64) -> Result<(), String> {
        for _ in 0..45 {
            let (_, yaw) = sense_pose(self)?;
            let err = wrap_deg(heading - yaw);
            if err.abs() <= 3. {
                return self.stop();
            }
            self.command("/act/wheel", wheel_turn_request(err.to_radians(), rate))?;
        }
        Err(format!("Could not reach heading {heading:.1}°"))
    }
    fn goto(&mut self, point: Point, speed: f64, tolerance: f64) -> Result<(), String> {
        for _ in 0..80 {
            let (p, yaw) = sense_pose(self)?;
            let dist = dist2(p, point);
            if dist <= tolerance {
                return self.stop();
            }
            let heading = (point[1] - p[1]).atan2(point[0] - p[0]).to_degrees();
            let err = wrap_deg(heading - yaw).to_radians();
            if err.abs() > 0.30 {
                self.turn(heading, 0.55)?;
            } else {
                self.command("/act/wheel", wheel_drive_request(dist, err, speed))?;
            }
        }
        Err(format!("Could not reach waypoint {point:?}"))
    }
}
impl L2ServiceClient for WheelClient<'_> {
    fn call_perception(&mut self, op: &str, _: Value) -> Result<Value, String> {
        if op != "sense" {
            return Err(format!("Unexpected perception request {op}"));
        }
        self.sense()
    }
    fn call_nav(&mut self, op: &str, args: Value) -> Result<Value, String> {
        match op {
            "nav_plan" => {
                let plan = arena_post(self.url, "/nav/plan", &args, 30)?;
                if plan["ok"] != true
                    || serde_json::from_value::<Vec<Point>>(plan["waypoints"].clone()).is_err()
                {
                    return Err("Missing or malformed navigation plan".into());
                }
                return Ok(plan);
            }
            "turn_to_yaw" => self.turn(
                args["target_yaw_deg"].as_f64().ok_or("No heading")?,
                args["turn_rate"].as_f64().ok_or("No turn rate")?,
            )?,
            "follow_waypoints" => {
                let points: Vec<Point> =
                    serde_json::from_value(args["waypoints"].clone()).map_err(|e| e.to_string())?;
                for p in points {
                    self.goto(
                        p,
                        args["speed_m_s"].as_f64().ok_or("No driving speed")?,
                        args["tol_m"].as_f64().ok_or("No tolerance")?,
                    )?;
                }
            }
            _ => return Err(format!("Unexpected navigation request {op}")),
        }
        Ok(json!({"ok":true,"tick":self.tick}))
    }
    fn call_manip(&mut self, _: &str, _: Value) -> Result<Value, String> {
        Err("Manipulation belongs to the policy".into())
    }
    fn call_pose_tree(&mut self, _: &str, _: Value) -> Result<Value, String> {
        Err("No privileged pose service in hybrid mode".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pose_and_clock_must_match_before_policy_dispatch() {
        let station = Station::drawer([0.6, 0.175], 0., false, 0.60, "Open drawer".into());
        assert!(station.check([0.05, 0.], 359.).is_ok());
        assert!(station.check([0.061, 0.], 0.).is_err());
        assert!(station.check([0., 0.], 4.1).is_err());
        let frame = json!({"odometry":{"x_m":0.1,"y_m":0.1,"yaw_rad":0.,"yaw_deg":0.},
            "wheel_guard":{"ok":true,"tilt_deg":0.2,"peak_tilt_deg":0.3},"tick":35});
        assert!(odometry(&frame, 35).is_ok());
        assert!(odometry(&frame, 36).is_err());
        for path in [
            "/odometry/x_m",
            "/odometry/yaw_rad",
            "/wheel_guard/ok",
            "/wheel_guard/peak_tilt_deg",
        ] {
            let mut missing = frame.clone();
            *missing.pointer_mut(path).unwrap() = Value::Null;
            assert!(odometry(&missing, 35).is_err());
        }
        let mut trip = frame;
        trip["wheel_guard"]["peak_tilt_deg"] = json!(5.);
        assert!(odometry(&trip, 35).is_err());
    }

    #[test]
    fn station_prompts_follow_the_public_manipulation_plan() {
        for (json,n,first,last) in [
            (include_str!("../../../../tools/dora_skill_factory/scenarios/tidybot_bimanual_plastic_drawer_open_place_close.json"),6,"Open","Close"),
            (include_str!("../../../../tools/dora_skill_factory/scenarios/tidybot_02_toys_table_box.json"),8,"Pick up","Place"),
            (include_str!("../../../../tools/dora_skill_factory/scenarios/tidybot_03_three_shelves.json"),8,"Pick up","Place"),
        ] {
            let scenario=serde_json::from_str(json).unwrap();
            let route=Route::compile(&scenario).unwrap();
            assert_eq!(route.stations.len(),n);
            assert!(route.stations.first().unwrap().instruction.starts_with(first));
            assert!(route.stations.last().unwrap().instruction.starts_with(last));
            assert!(route.stations.windows(2).all(|pair|pair[0].instruction!=pair[1].instruction));
            for station in &route.stations{
                assert!(station.yaw.is_finite());
                assert!(station.xy.iter().all(|c|c.abs()<3.0));
            }
        }
    }
}
