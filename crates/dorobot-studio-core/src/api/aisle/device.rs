//! The optional G1 SDK process subscribes to LowState only. A file check is
//! independent of DDS and must never be reported as an external observation.
use super::*;
use dorobot_nexus_native::SimCancel;
use serde_json::json;

pub const OBSERVER_SETUP: &str = "To observe a G1, set DOROBOT_G1_DDS_PYTHON to the Python executable with Unitree SDK2 and Cyclone DDS. You can still check local simulation files.";

pub(super) struct Observer {
    python: PathBuf,
    script: PathBuf,
}

impl Observer {
    pub(super) fn configured() -> io::Result<Self> {
        let python = std::env::var_os("DOROBOT_G1_DDS_PYTHON")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_file())
            .ok_or_else(|| io::Error::other(OBSERVER_SETUP))?;
        let script = crate::runtime::root().join("tools/g1/observe.py");
        if !script.is_file() {
            return Err(io::Error::other(
                "G1 DDS observer is missing from this installation",
            ));
        }
        Ok(Self { python, script })
    }

    pub(super) fn observe(
        &self,
        interface: &str,
        domain: u8,
        out: &Path,
        stop: &SimCancel,
        receipt: &mut Value,
    ) -> io::Result<()> {
        if stop.is_cancelled() {
            return Err(io::Error::other("Observation stopped"));
        }
        let logfile = out.join("transport.log");
        let log = fs::File::create(&logfile)?;
        let mut child = Command::new(&self.python)
            .arg("-B")
            .arg(&self.script)
            .arg(interface)
            .arg(domain.to_string())
            .arg(out)
            .current_dir(out)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?;
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(_)) => {
                    let log = fs::read_to_string(&logfile).unwrap_or_default();
                    return Err(io::Error::other(format!(
                        "G1 DDS observer failed. {}",
                        log.lines().last().unwrap_or(OBSERVER_SETUP)
                    )));
                }
                Ok(None) if !stop.is_cancelled() && start.elapsed() < Duration::from_secs(30) => {
                    std::thread::sleep(Duration::from_millis(25))
                }
                err => {
                    let _ = child.kill();
                    let _ = child.wait();
                    err?;
                    return Err(io::Error::other(if stop.is_cancelled() {
                        "Observation stopped"
                    } else {
                        "G1 DDS observation timed out"
                    }));
                }
            }
        }
        let info: Value = serde_json::from_slice(&fs::read(out.join("dds.json"))?)?;
        let telemetry = out.join("lowstate.jsonl");
        let mut publisher = None;
        let mut first = None;
        let mut last = None;
        let mut samples = 0u64;
        for line in io::BufReader::new(fs::File::open(&telemetry)?).lines() {
            let row: Value = serde_json::from_str(&line?)?;
            let invalid = || io::Error::other("Invalid or inconsistent G1 LowState telemetry");
            let time = row["source_ns"].as_u64().ok_or_else(invalid)?;
            let source = row["publisher"].as_u64().ok_or_else(invalid)?;
            if publisher.is_some_and(|p| p != source)
                || last.is_some_and(|t| time <= t)
                || row["mode_pr"] != 0
                || [("q", 29), ("dq", 29), ("quat", 4)].iter().any(|&(k, n)| {
                    row[k]
                        .as_array()
                        .is_none_or(|v| v.len() != n || !v.iter().all(Value::is_number))
                })
            {
                return Err(invalid());
            }
            first.get_or_insert(time);
            publisher = Some(source);
            last = Some(time);
            samples += 1;
        }
        if info["samples"] != samples
            || !(2..=25000).contains(&samples)
            || last
                .unwrap_or_default()
                .saturating_sub(first.unwrap_or_default())
                < 10_995_000_000
        {
            return Err(io::Error::other("Incomplete G1 observation window"));
        }
        receipt["state"] = json!("G1 LowState observed");
        receipt["mode"] = json!("dds-observation");
        receipt["source_kind"] = json!("External DDS telemetry");
        receipt["interface"] = json!(interface);
        receipt["domain"] = json!(domain);
        receipt["samples"] = json!(samples);
        receipt["telemetry_sha256"] = json!(dorobot_nexus_native::sha256_file(&telemetry)?);
        receipt["reason"]=json!(format!("{samples} read-only samples on {interface}@{domain}. No motor commands sent. Physical qualification pending."));
        Ok(())
    }
}

pub fn device_observer_available() -> bool {
    Observer::configured().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn observer_receives_endpoint_and_requires_complete_telemetry() {
        let t = tempfile::tempdir().unwrap();
        let script = t.path().join("mock.py");
        fs::write(&script,r#"import sys,json
from pathlib import Path
_,interface,domain,out=sys.argv
assert (interface,domain)==('placeholder','23')
assert Path.cwd().resolve()==Path(out).resolve()
Path('dds.json').write_text(json.dumps(dict(samples=2)))
with open('lowstate.jsonl','w') as f:
 for t in [1,11000000001]:
  print(json.dumps(dict(source_ns=t,publisher=5,mode_pr=0,q=[0]*29,dq=[0]*29,quat=[1,0,0,0])),file=f)
"#).unwrap();
        let observer = Observer {
            python: "python3".into(),
            script: script.clone(),
        };
        let mut report = json!({"physical_qualification":false,"motor_commands_sent":0});
        let stop = SimCancel::default();
        observer
            .observe("placeholder", 23, t.path(), &stop, &mut report)
            .unwrap();
        assert_eq!(report["source_kind"], "External DDS telemetry");
        assert_eq!(report["samples"], 2);
        assert_eq!(report["physical_qualification"], false);
        fs::write(&script, "open('lowstate.jsonl','w').close()").unwrap();
        assert!(observer
            .observe("placeholder", 23, t.path(), &stop, &mut report)
            .is_err());
        stop.cancel();
        assert!(observer
            .observe("placeholder", 23, t.path(), &stop, &mut report)
            .is_err());
    }
}
