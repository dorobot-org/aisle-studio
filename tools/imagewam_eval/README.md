# Closed-loop evaluation

See [ADR 0004](../../docs/adr/0004-imagewam-closed-loop-rsi-evaluation-and-promotion.md) for the experiment design. Keep the original calibration results and panel locks unchanged. Judge v2 requires fresh measurements and replay evidence that older receipts can lack. Use a new output directory when collecting v2 trials.

## Check policy inputs

Run the checkpoint server in the model environment, with ImageWAM, PyArrow, Pillow, NumPy, Torch and torchvision available. Check parity on a matching dataset before loading weights.

```sh
python3 tools/imagewam_eval/imagewam_ckpt_serve.py \
  --parity-test "$DATASET" --imagewam-repo "$IMAGEWAM_REPO" \
  --qwen-cache-dir "$PROMPT_CACHE"
```

Only exit 0 with `status=passed` verifies the reference normalizer for state and action, camera layout, and cached prompt tensors. Exit 2 with `status=incomplete` identifies missing checks. Fix missing prerequisites and rerun. This check does not measure policy performance.

The server advertises the loaded model and the SHA-256 of the weights at `/health`. The suite can discover that digest over HTTP or accept `--checkpoint-sha256` explicitly. Supply it explicitly for WebSocket inference. Every prediction, including discarded candidates, must confirm the requested model and pinned digest. Keep credentials out of output files and command histories.

## Collect the two public panels

From a source checkout, use the existing Relax JIT runner and a dedicated local Nexus instance. Each concurrent worker needs its own arena and runtime state. Pick an empty location for `RUN`, and keep it at the same absolute path for review and resume. The following shell function fixes the settings used by both collection and finalization.

```sh
evaluate_panel() {
    relax run --unattended dorobot-dora-factory --no-default-features \
        --bin imagewam_eval_suite -- \
        --model "$MODEL" --checkpoint-sha256 "$WEIGHTS_SHA256" \
        --action-space native14 --hybrid-nav --cycles 40 \
        --best-of-k 1 --exec-horizon 8 --flow-steps 10 --sim-steps 5 "$@"
}

for panel in dev_30 ood_18
do
    evaluate_panel --panel "eval_panels/$panel.json" --out-dir "$RUN/$panel" \
        --arena "$ARENA_URL" --endpoint "$POLICY_URL" || exit 1
done
```

The macOS app ships the two public panels, the lock receipt, and the compiled tools. For release use, start in `Contents/Resources/studio` and invoke `../runtime/bin/imagewam_eval_suite` with the same evaluation arguments. The sealed panel is excluded from the app.

With `--shard K/N`, worker `K` collects only trials whose zero-based index has remainder `K` modulo `N`. Use the same output directory and settings for shards of one panel. After every worker finishes, run the same command with `--finalize` and omit the shard, arena and endpoint. Finalization makes no policy calls. Without sharding, the collector finalizes automatically.

- `manifest_lock.json` fixes the controller, checkpoint, scenario and panel identities, source, judge and action settings. Change the run directory when changing those inputs. Reuse the same directory for an interrupted run with identical inputs.
- Each completed trial has a receipt in `episodes/` and a linked replay. Infrastructure failures leave the index open. A measured task failure counts in the denominator. A corrupt receipt or edited replay blocks finalization. Preserve the damaged run for diagnosis and recover from an intact backup or collect afresh.
- `decision.json` is a complete panel score. It requires all 30 development or all 18 stress trials. Only `gate_verdict.json` with `promoted=true` is a positive gate result. A successful CLI exit alone can also mean the incumbent was retained.

For the Rust reference, use `dora_skill_factory --eval-panel PATH --eval-out DIR` with the matching prebuilt Dora helpers. Its shard and offline flags are `--eval-shard K/N` and `--finalize-eval-panel`. Calibration is limited to public panels and cannot issue checkpoint verdicts.

## Review replays and apply gates

Review every entry in each candidate panel's `fp_audit_queue.json`, including all borderline passes and a reproducible sample drawn from the remaining passes. Inspect the linked recordings and judge measurements. Save one `fp_audit.json` next to each queue. Copy the decision and evidence digests from that queue. The following example shows one row only.

```json
{
  "schema": "aisle.fp_audit/v2",
  "decision_sha256": "<queue decision_sha256>",
  "reviewer": "<reviewer name>",
  "reviews": [
    {
      "index": 0,
      "evidence_sha256": "<audit item evidence_sha256>",
      "false_positive": true
    }
  ]
}
```

Set `false_positive` from the actual review of that trial. Duplicate, absent, stale and extra reviews invalidate the audit. A false-positive rate of 2% or higher on either candidate panel blocks approval. Keep the full run directories and evidence available for the verifier.

```sh
evaluate_panel --panel eval_panels/dev_30.json --out-dir "$RUN/dev_30" \
    --finalize --gate g1 --ood-decision "$RUN/ood_18/decision.json"

# Use G2 for a candidate with a paired incumbent.
evaluate_panel --panel eval_panels/dev_30.json --out-dir "$RUN/dev_30" \
    --finalize --gate g2 --ood-decision "$RUN/ood_18/decision.json" \
    --incumbent-dev "$INCUMBENT/dev_30/decision.json" \
    --incumbent-ood "$INCUMBENT/ood_18/decision.json"
```

G2 uses end-to-end time for each 16-action chunk, including all candidates. A spike is an episode with a chunk over 1,500 ms. Equal development passes require a 25% improvement in average time or spike count. The budget applies on both panels. An explicit reviewed exception can waive the budget alone. Use `--latency-tradeoff PATH` with a JSON object containing `schema` equal to `aisle.latency_tradeoff/v1`, `decision_sha256` and `ood_sha256` copied from the candidate development and stress queues, a named `reviewer` and a documented `reason`. The gate retains that exception with its evidence.

G3 requires explicit approval and `--eligibility-verdict` pointing to a promoted G1 or G2 verdict. The verifier recomputes the public result, checks its reviews and binds authorization to one holdout output directory before reading sealed inputs. Preserve `holdout_use.json` and the public verdict. Reuse only the authorized directory for retries or finalization. The same audit format applies to the holdout. Use synthetic fixtures for gate tests and keep the real panel sealed during development.

G3 checks all trials for flips and catastrophic collisions, including failed tasks. If the simulator reports contacts but supplies neither an explicit `eval.catastrophic_collision` result nor `catastrophic` flags for each contacted object in `eval.contact_forensics`, the impact severity remains unknown and G3 withholds approval. Every furniture contact still disqualifies the individual trial.
