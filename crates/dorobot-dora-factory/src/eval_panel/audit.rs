//! Human replay reviews are bound to a specific decision and sample.
//! A caller-supplied rate is never proof of a completed review.
use super::run::{atomic_write, digest, read};
use super::{sha256_hex, PanelEvalDecision};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// Sample without replacement after the mandatory borderline reviews.
/// Size the additional sample from *all* passes, even when many are borderline.
pub fn queue(d: &PanelEvalDecision) -> Result<Value, String> {
    let mut candidates = Vec::new();
    let mut mandatory = Vec::new();
    for row in d.records.iter().filter(|r| r.passed) {
        if row.evidence_dir.as_deref().is_none_or(str::is_empty) || row.evidence_sha256.is_empty() {
            return Err(format!("Missing replay for trial {}", row.index));
        }
        if row.subgoals.borderline_pass {
            mandatory.push(row);
        } else {
            // The immutable run instance seeds a stable shuffle. Repeated
            // finalizations cannot select different examples for this run.
            let key = sha256_hex(format!("{}:{}:{}", d.run_sha256, row.index, row.seed).as_bytes());
            candidates.push((key, row));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    let mut items = Vec::new();
    for r in mandatory.into_iter().chain(
        candidates
            .into_iter()
            .take(d.episodes_passed.div_ceil(10))
            .map(|(_, r)| r),
    ) {
        items.push(json!({
            "index":r.index,"scenario_id":r.scenario_id,"seed":r.seed,
            "reason":if r.subgoals.borderline_pass {"borderline_pass"} else {"random_10pct_audit"},
            "details":r.subgoals.borderline_reasons,
            "evidence_dir":r.evidence_dir,"evidence_sha256":r.evidence_sha256,
        }));
    }
    Ok(json!({
        "schema":"aisle.fp_audit_queue/v2","panel_id":d.panel_id,"run_sha256":d.run_sha256,
        "decision_sha256":digest(d)?,"total_passes":d.episodes_passed,"audit_items":items,
    }))
}

pub fn publish(root: &Path, d: &PanelEvalDecision) -> Result<(), String> {
    atomic_write(&root.join("fp_audit_queue.json"), &queue(d)?)?;
    atomic_write(&root.join("decision.json"), d)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    schema: String,
    decision_sha256: String,
    reviewer: String,
    reviews: Vec<ReviewItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewItem {
    index: usize,
    evidence_sha256: String,
    false_positive: bool,
}

pub(super) fn verified_rate(root: &Path, d: &PanelEvalDecision) -> Result<f64, String> {
    let expected = queue(d)?;
    let submitted: Value = read(&root.join("fp_audit_queue.json"))?;
    if submitted != expected {
        return Err("Audit queue is stale or incomplete".into());
    }
    let review: Review = read(&root.join("fp_audit.json"))?;
    verify(d, &expected, review)
}

fn verify(d: &PanelEvalDecision, expected: &Value, review: Review) -> Result<f64, String> {
    if review.schema != "aisle.fp_audit/v2"
        || review.decision_sha256 != digest(d)?
        || review.reviewer.trim().is_empty()
    {
        return Err("Review has no valid reviewer or belongs to another decision".into());
    }
    let mut pending: BTreeMap<_, _> = expected["audit_items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["index"].as_u64().unwrap() as usize,
                &item["evidence_sha256"],
            )
        })
        .collect();
    let total = pending.len();
    let mut incorrect = 0;
    for item in review.reviews {
        if !pending
            .remove(&item.index)
            .is_some_and(|sha| *sha == item.evidence_sha256)
        {
            return Err(format!(
                "Unknown, changed or duplicate review for trial {}",
                item.index
            ));
        }
        incorrect += usize::from(item.false_positive);
    }
    if !pending.is_empty() {
        return Err(format!("{} outstanding replay reviews", pending.len()));
    }
    // A zero-pass stress panel has no samples. Its pass floor is still
    // evaluated independently, and the reviewer must attest to the empty queue.
    Ok(incorrect as f64 / total.max(1) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval_panel::{build_standard_panels, tests::make_rec};
    use std::collections::BTreeSet;
    #[test]
    fn all_borderline_plus_reproducible_random_sample_have_verified_reviews() {
        let panel = build_standard_panels(&BTreeSet::new()).unwrap().0;
        let mut d = make_rec(&panel, 7);
        for r in &mut d.records[0..3] {
            r.subgoals.borderline_pass = true;
        }
        let q = queue(&d).unwrap();
        assert_eq!(q, queue(&d).unwrap());
        let rows = q["audit_items"].as_array().unwrap();
        assert_eq!(rows.len(), 6);
        assert!(rows[..3]
            .iter()
            .enumerate()
            .all(|(i, r)| r["index"] == i && r["reason"] == "borderline_pass"));
        let review = || Review {
            schema: "aisle.fp_audit/v2".into(),
            decision_sha256: digest(&d).unwrap(),
            reviewer: "reviewer".into(),
            reviews: rows
                .iter()
                .map(|r| ReviewItem {
                    index: r["index"].as_u64().unwrap() as usize,
                    evidence_sha256: "test".into(),
                    false_positive: false,
                })
                .collect(),
        };
        assert_eq!(verify(&d, &q, review()).unwrap(), 0.);
        let mut bad = review();
        bad.reviews.pop();
        assert!(verify(&d, &q, bad).is_err());
        let mut bad = review();
        bad.reviews[1].index = 0;
        assert!(verify(&d, &q, bad).is_err());
        let mut bad = review();
        bad.reviews[2].evidence_sha256 = "wrong".into();
        assert!(verify(&d, &q, bad).is_err());
        let mut bad = review();
        bad.decision_sha256 = "stale".into();
        assert!(verify(&d, &q, bad).is_err());
        let mut fp = review();
        fp.reviews[1].false_positive = true;
        assert!(verify(&d, &q, fp).unwrap() >= 0.02);
        d.records[0].evidence_dir = None;
        assert!(queue(&d).is_err());
    }
}
