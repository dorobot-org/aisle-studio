//! Promotion is a separate, offline step. Validate all artifacts before
//! issuing a verdict, including the prior public verdict for a sealed run.
use super::audit::verified_rate;
use super::run::{atomic_write, digest, directory_lock, read, source_id, verified_decision, Run};
use super::{evaluate_rules, EvalPanelManifest, GateLevel, PanelEvalDecision, STANDARD_SCENARIOS};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateInputs {
    pub ood: Option<PathBuf>,
    pub incumbent: Option<PathBuf>,
    pub incumbent_ood: Option<PathBuf>,
    pub latency_tradeoff: Option<PathBuf>,
    pub eligibility_verdict: Option<PathBuf>,
}

impl GateInputs {
    pub fn canonicalize(&mut self) -> Result<(), String> {
        for file in [
            &mut self.ood,
            &mut self.incumbent,
            &mut self.incumbent_ood,
            &mut self.latency_tradeoff,
            &mut self.eligibility_verdict,
        ]
        .into_iter()
        .flatten()
        {
            *file = file
                .canonicalize()
                .map_err(|e| format!("Open {}: {e}", file.display()))?;
        }
        Ok(())
    }
    pub fn check(&self, level: GateLevel) -> Result<(), String> {
        use GateLevel::*;
        match level {
            G1Stage1Dev
                if self.ood.is_some()
                    && self.incumbent.is_none()
                    && self.incumbent_ood.is_none()
                    && self.latency_tradeoff.is_none()
                    && self.eligibility_verdict.is_none() =>
            {
                Ok(())
            }
            G2Stage2Promotion
                if self.ood.is_some()
                    && self.incumbent.is_some()
                    && self.incumbent_ood.is_some()
                    && self.eligibility_verdict.is_none() =>
            {
                Ok(())
            }
            G3SealedHoldout
                if self.ood.is_none()
                    && self.incumbent_ood.is_none()
                    && self.latency_tradeoff.is_none()
                    && self.eligibility_verdict.is_some() =>
            {
                Ok(())
            }
            _ => Err(format!("Missing or incompatible gate inputs for {level:?}")),
        }
    }
}

fn root(file: &Path) -> Result<&Path, String> {
    file.parent().ok_or_else(|| "Missing run root".to_owned())
}

fn public_panel(stress: bool) -> Result<EvalPanelManifest, String> {
    let bytes = if stress {
        include_str!("../../../../eval_panels/ood_18.json")
    } else {
        include_str!("../../../../eval_panels/dev_30.json")
    };
    let panel: EvalPanelManifest = serde_json::from_str(bytes).map_err(|e| e.to_string())?;
    super::verify_panel(panel, false)
}

fn reviewed(root: &Path, d: &PanelEvalDecision) -> Result<(f64, String), String> {
    let rate = verified_rate(root, d)?;
    let review: Value = read(&root.join("fp_audit.json"))?;
    Ok((rate, digest(&review)?))
}

fn calculate(
    level: GateLevel,
    inputs: &GateInputs,
    primary: &Path,
    panel: &EvalPanelManifest,
    scenarios: &BTreeMap<String, Value>,
) -> Result<Value, String> {
    inputs.check(level)?;
    let candidate = verified_decision(primary, panel, scenarios)?;
    let sealed = level == GateLevel::G3SealedHoldout;
    if (sealed && panel.panel_id != "holdout_60_sealed") || (!sealed && panel.panel_id != "dev_30")
    {
        return Err(format!(
            "Wrong primary panel {} for {level:?}",
            panel.panel_id
        ));
    }
    let stress = public_panel(true)?;
    let load = |p: &Option<PathBuf>, which: &EvalPanelManifest| {
        p.as_deref()
            .map(|f| verified_decision(f, which, scenarios))
            .transpose()
    };
    let ood = load(&inputs.ood, &stress)?;
    let incumbent = load(&inputs.incumbent, panel)?;
    let inc_stress = load(&inputs.incumbent_ood, &stress)?;
    let (mut rate, review_hash) = reviewed(root(primary)?, &candidate)?;
    let mut reviews = vec![review_hash];
    if let (Some(s), Some(f)) = (&ood, &inputs.ood) {
        let (stress_rate, hash) = reviewed(root(f)?, s)?;
        // A good development audit cannot dilute a failed stress audit.
        rate = rate.max(stress_rate);
        reviews.push(hash);
    }
    let tradeoff = if let Some(path) = &inputs.latency_tradeoff {
        let exception: Value = read(path)?;
        if exception["schema"] != "aisle.latency_tradeoff/v1"
            || exception["decision_sha256"] != digest(&candidate)?
            || exception["ood_sha256"] != digest(ood.as_ref().ok_or("Missing stress results")?)?
            || ["reason", "reviewer"]
                .iter()
                .any(|key| exception[*key].as_str().is_none_or(|s| s.trim().is_empty()))
        {
            return Err(
                "Latency exception must document and identify both decisions and the reviewer"
                    .into(),
            );
        }
        Some(exception)
    } else {
        None
    };
    let mut proof = serde_json::to_value(evaluate_rules(
        level,
        &candidate,
        ood.as_ref(),
        incumbent.as_ref(),
        inc_stress.as_ref(),
        Some(rate),
        tradeoff.is_some(),
    ))
    .map_err(|e| e.to_string())?;
    proof["schema"] = json!("aisle.gate_verdict/v2");
    proof["inputs"] = json!(inputs);
    proof["decision_sha256"] = json!(digest(&candidate)?);
    proof["ood_sha256"] = json!(ood.as_ref().map(digest).transpose()?);
    proof["incumbent_sha256"] = json!(incumbent.as_ref().map(digest).transpose()?);
    proof["incumbent_ood_sha256"] = json!(inc_stress.as_ref().map(digest).transpose()?);
    proof["audit_sha256"] = json!(reviews);
    proof["worst_panel_fp_rate"] = json!(rate);
    proof["latency_tradeoff"] = json!(tradeoff);
    Ok(proof)
}

/// The prior verdict is rederived from both public panels and their reviews.
/// No sealed panel file is needed to check eligibility. Bind the one allowed
/// evaluation to an output root, allowing only shards or resumes of that run.
pub fn authorize_holdout(
    file: &Path,
    settings: &Value,
    resolve: impl Fn(&str) -> PathBuf,
    out: &Path,
) -> Result<(), String> {
    if file
        .file_name()
        .is_none_or(|name| name != "gate_verdict.json")
    {
        return Err("Expected the public gate_verdict.json".into());
    }
    let proof: Value = read(file)?;
    let level: GateLevel =
        serde_json::from_value(proof["gate"].clone()).map_err(|e| e.to_string())?;
    if level == GateLevel::G3SealedHoldout || proof["promoted"] != true {
        return Err("A promoted public gate is required before opening a holdout".into());
    }
    let inputs: GateInputs =
        serde_json::from_value(proof["inputs"].clone()).map_err(|e| e.to_string())?;
    let public_root = root(file)?;
    let primary = public_root.join("decision.json");
    let candidate: PanelEvalDecision = read(&primary)?;
    let mut expected = settings.clone();
    let mut scenarios = BTreeMap::new();
    let mut hashes = BTreeMap::new();
    for id in STANDARD_SCENARIOS {
        let scenario: Value = read(&resolve(id))?;
        hashes.insert(id, digest(&scenario)?);
        scenarios.insert(id.to_owned(), scenario);
    }
    expected["scenario_sha256"] = json!(hashes);
    expected["source_sha256"] = json!(source_id(true));
    if expected != candidate.settings
        || proof != calculate(level, &inputs, &primary, &public_panel(false)?, &scenarios)?
    {
        return Err(
            "Public eligibility no longer matches the checkpoint, scenarios, settings or evidence"
                .into(),
        );
    }
    let _guard = directory_lock(public_root)?;
    let use_path = public_root.join("holdout_use.json");
    let out = std::path::absolute(out).map_err(|e| e.to_string())?;
    let claim = json!({"eligibility_sha256":digest(&proof)?,"out":out});
    if use_path.try_exists().map_err(|e| e.to_string())? {
        if read::<Value>(&use_path)? != claim {
            return Err("This public verdict already authorized a different holdout".into());
        }
    } else {
        atomic_write(&use_path, &claim)?;
    }
    Ok(())
}

pub fn publish(run: &Run, level: GateLevel, inputs: &GateInputs) -> Result<Value, String> {
    let mut proof = calculate(
        level,
        inputs,
        &run.root.join("decision.json"),
        &run.panel,
        &run.scenarios,
    )?;
    if let Some(file) = &inputs.eligibility_verdict {
        let prior: Value = read(file)?;
        let claim: Value = read(&root(file)?.join("holdout_use.json"))?;
        if claim["eligibility_sha256"] != digest(&prior)?
            || Path::new(claim["out"].as_str().ok_or("Missing authorization path")?)
                .canonicalize()
                .map_err(|e| e.to_string())?
                != run.root
        {
            return Err("Public authorization changed".into());
        }
        proof["eligibility_sha256"] = claim["eligibility_sha256"].clone();
    }
    atomic_write(&run.root.join("gate_verdict.json"), &proof)?;
    Ok(proof)
}
