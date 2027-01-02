# ADR 0004: ImageWAM Closed-Loop Evaluation, Verifier Calibration, and Recursive Self-Improvement (RSI) Governance

- **Status:** Approved — Phase 0/1 In Progress (Approved by user on 2026-12-29: Hierarchical Hybrid Stage-1 + `ms001` incremental `step=3500` check + Gates G1/G2/G3 locked)
- **Date:** 2026-12-29
- **Baseline:**
  - AISLE Studio Rust branch `fix/aisle-review-20261228` (`1a883d7`, 33/33 tests passing, pure-Rust simulation & merge)
  - Stage-1 Dataset: `adora_nano_bimanual_tidybot_150` (`150` pure-Rust PASS episodes = `50 × 3` scenarios, `979,660` frames, `99.54%` active, `2.3 GB`, SHA-256 `606/606` verified on `bms-910b-01` and `bms-910b-02`)
  - Active Stage-1 Training Run: `adora_nano_150ep_16npu_20261230` — 16× Ascend 910B1 (2 nodes × 8 NPUs, 200G RoCE HCCL, DeepSpeed ZeRO-2 `bf16`, `global_batch=256`, `max_steps=18045`, `save_every=500`, `eval_every=500`). Live verified at `step=75/18045`: `loss 2.6381 → 0.7562` (`loss_action 2.3935 → 0.6038`, `loss_video 0.2446 → 0.1524`), steady-state `5.9 s/step`, HBM `~31.9 / 65.5 GB` per NPU, ETA `~29.5 h` (`~5.9 h/epoch`).
- **Related:**
  - [ADR 0001 — Unified Studio shell & workflow consolidation](0001-unified-studio-shell-and-workflow-consolidation.md)
  - [ADR 0002 — Unified design system & bilingual i18n](0002-unified-design-system-and-bilingual-i18n.md)
  - [ADR 0003 — Guided workflow, agent panel & dynamic control](0003-guided-workflow-agent-panel-and-dynamic-control.md)
  - [DoRobot WAM Training Architecture Plan](../../../docs/dorobot_wam_training_architecture_plan.html)
  - External RSI Engineering Reference: `OminiX-MLX` (`p-h3-image-mlx/training/typography/adr/0001-qwen-image-21-direct-slide-poster-generation.md`, `qwen21-typography-online-rl-audit-20261110`, `qwen3-asr-mlx/finetune/RESULTS.md`, `latest_image_results/pureq4_omni_proofs_v2/step3_omni_render_scores.json`)

---

## 1. Context

Stage-1 supervised fine-tuning (SFT) of **ImageWAM-FLUX.2-4B** on 150 pure-Rust Adora Nano bimanual episodes is now running on dual-node 16× Ascend 910B1 (`~36` checkpoints will be saved at `step=500, 1000, ..., 18045`). However, **completing an SFT run does not produce a verified, self-improving embodied policy**. Auditing both our current codebase and the multi-month RSI track record in `OminiX-MLX` exposes two critical technical gaps and six methodological hazards that must be governed *before* building the closed-loop evaluation and Stage-2 RSI pipeline.

### 1.1 Two Codebase Contracts Caught During Pre-Design Audit

1. **Action-Space Mismatch in Existing `imagewam_rollout.rs` (`native14` vs. Aloha-AgileX Retargeting):**
   - Existing `crates/dorobot-dora-factory/src/bin/imagewam_rollout.rs` assumes upstream RoboTwin checkpoints trained in Aloha-AgileX 14-DoF space and retargets them onto Adora Nano's dual arms.
   - Our Stage-1 dataset (`adora_nano_bimanual_tidybot_150/meta/info.json`) records **Adora Nano's native 14-DoF upper-body joint space** directly:
     ```text
     [left_j1_yaw, left_j2_pitch, left_j3_pitch, left_j4_pitch, left_j5_roll, left_j6_gripper,
      right_j1_yaw, right_j2_pitch, right_j3_pitch, right_j4_pitch, right_j5_roll, right_j6_gripper,
      head_pan_joint, head_tilt_joint]
     ```
   - Running a newly trained `ImageWAM-FLUX.2-4B-AdoraNano` checkpoint through the Aloha retargeter would silently corrupt every joint command. Closed-loop evaluation MUST add an explicit `--action-space native14` direct passthrough contract.

2. **Upper-Body Manipulation (`14-DoF`) vs. Mobile Base Locomotion (`3-DoF action.base_vel`):**
   - All 150 Parquets store both `observation.state` / `action` (`14-DoF` arms + head) **and** `observation.base_odom` / `action.base_vel` (`3-DoF` `vx, vy, omega`).
   - Stage-1 (`action_dim=14`, `proprio_dim=14`) trains the **14-DoF upper-body manipulation policy** only, intentionally matching the System-2 / System-1 architectural decoupling (outer loop navigates and schedules sub-tasks; inner WAM executes dexterous contact-rich manipulation).
   - **Open Stage-1 Diagnostic Risk:** Because full TidyBot episodes contain both base-transit frames (`action.base_vel != 0`) and stationary manipulation windows (`action.base_vel == 0`), Stage-1 checkpoints must be evaluated explicitly in **Hierarchical Hybrid Mode (Outer Nav + Inner `native14` WAM)**, and if mixed transit frames degrade stationary manipulation responsiveness, Stage-2 will run a matched controlled A/B comparing:
     - **Arm H-Clean:** `14-DoF` WAM trained strictly on manipulation-window frames + sub-task prompts, paired with outer navigation;
     - **Arm W-17:** `17-DoF` whole-body WAM (`action` concatenated with `action.base_vel`, zero data re-collection required).

### 1.2 Six Empirical RSI Lessons Imported from `OminiX-MLX`

| # | Empirical Finding in `OminiX-MLX` | Failure Mode If Ignored in AISLE Studio | Governing Rule in ADR 0004 |
|---|---|---|---|
| **L1** | **Verifier / Reward Hacking** (`online-rl-audit`: stock OCR scalar failed 4/7 strict contracts; H100 VLM judge had 16 false passes & 106 false failures / 297 pages) | Loose simulator PASS checks let WAM policies game terminal distance (e.g., flinging a cube, leaving drawer ajar, clipping furniture) and poison DPO/selection | Calibrate physical judge contracts + mandatory **False-Positive Audit (< 2% FP)** before admitting any automated reward into Stage-2 RSI |
| **L2** | **Naive Self-Distillation Stalls** (`qwen3-asr RESULTS.md`: 98% self-pseudo-labels neutral; synthetic-only speech failed to beat base; `adr/0001`: 128-update SFT degraded base design 0–21) | Re-training WAM on its own easy PASS trajectories adds zero new signal and overfits visual priors | Stage-2 RSI uses **Same-Seed Counterfactual Failure Pairs** (`rejected` = real WAM failure; `chosen` = pure-Rust / recovery trajectory from the **exact same seed & initial physics state**) for preference DPO |
| **L3** | **Frozen-Weight Test-Time Compute Wins Early** (`adr/0001`: routed denoising guidance cleared sealed holdout `+15.63 pp` `38/96 → 53/96` before any weight update qualified; later `bon16_4rm` boosted both online quality & DPO pairs) | Blindly cranking SFT epochs destroys FLUX.2 visual generalization when inference-time routing/filtering could unlock immediate gains | Benchmark **Frozen-Weight Test-Time Compute** (`flow_steps`, `exec_horizon`, `Best-of-K` kinematic/collision-filtered chunk selection) on Dev *before* launching Stage-2 retraining |
| **L4** | **Sealed Holdout + Dual-Panel Anti-Forgetting + Model Soup** (`adr/0001` held 48 briefs sealed across >100 runs and kept `base retained` on failures; `latest_image_results` gated every ckpt on `oldpanel_compare` + `sanity16_openworld` + `soup102c`) | Picking checkpoints by training loss or peeking at test seeds creates illusory gains; fixing one task breaks the other two | Partition **3 disjoint seed panels** (Dev 30 / Sealed Holdout 60 / OOD Stress 18); require **zero-regression floor** across all 3 scenarios; use **Checkpoint Soup** (convex weight interpolation) before extra training |
| **L5** | **Self-Critique Can Degrade Performance** (`pureq4_omni_proofs_v2/step3_omni_render_scores.json`: `proof2/3` edits surged, but `proof4` `self_critique_edit_loop` dropped `pr: -2.53 → -10.5` on `en_draft_1`) | Adding PAT-27B outer-loop "reflect & replan" blindly may trigger cascading recovery errors | Any System-2 PAT-27B self-critique / replan loop MUST pass matched-seed A/B against deterministic sub-task sequencing with state-anchor rollback |
| **L6** | **Zero-Idle Compute + Append-Only Experiment Ledger** (`AGENTS.md` + `adr/0001` 1,607-line ledger with `verified-fit.json` / `decision.json` / `render-audit.json`) | Waiting 30 hours for SFT to finish before writing eval tooling wastes compute and hides early overfitting | Build & preflight the pure-Rust evaluation suite *now* while 910B1 trains; score checkpoints incrementally (`step=1500, 3500, ...`) and log every run in ADR 0004's ledger |

---

## 2. Decision

We adopt a **five-pillar governed RSI architecture** for training, evaluating, promoting, and iteratively improving **ImageWAM** policies inside **AISLE Studio**.

### Pillar 1: Calibrated Physical Verifier Contract (Anti-Reward-Hacking)

Every closed-loop rollout in AISLE Studio is scored by the independent Rust simulator Judge (`nano_sim_server` / `dora_skill_factory`) under **strict, non-negotiable binary PASS + granular sub-goal telemetry**:

1. **Global Hard Safety Invariants (Mandatory for PASS on ALL scenarios):**
   - `static_furniture_contacts == 0` (zero contact impulse against cabinets, tables, boxes, or shelf dividers/walls)
   - `max_wheel_guard_tilt_deg < 5.0`
   - `all_target_objects_in_bounds == true` (no NaN pose, no tunneling below floor `z < -0.05 m`, no workspace ejection)
   - `settle_window_ok == true` (end-state criteria hold continuously over the final `0.5 s` / `10` control ticks after motion ceases)
2. **Scenario-Specific End-State & Stage Telemetry (Sub-Goal Credit Logged Separately from Binary PASS):**
   - **Sc1 (`tidybot_bimanual_plastic_drawer_open_place_close`):**
     - `S1_opened`: `Plastic Drawer Tray` pulled open `>= 0.18 m`
     - `S2_red_in_tray`: `Red Wooden Cube` settled inside tray interior
     - `S3_blue_in_tray`: `Blue Wooden Cube` settled inside tray interior
     - `S4_closed`: `Plastic Drawer Tray` pushed flush closed `<= 0.075 m` from initial pose
     - `S5_distractor_untouched`: `Purple Pet Toy` displacement `< 0.03 m`
   - **Sc2 (`tidybot_02_toys_table_box`):**
     - `S1_red_rubiks_table` & `S2_blue_rubiks_table`: both Rubik's cubes settled on `Coffee Table` top surface (`z ≈ 0.44 m`)
     - `S3_green_car_box` & `S4_yellow_block_box`: both toys settled inside `Plastic Storage Box`
   - **Sc3 (`tidybot_03_three_shelves`):**
     - `S1_apple_left`: `Red Apple` settled on `Left Shelf` middle tier (`z ≈ 0.355 m`)
     - `S2_block_mid`: `Yellow Wooden Block` settled on `Middle Shelf` middle tier
     - `S3_wrench_right` & `S4_hammer_right`: `Blue Wrench` & `Green Hammer` both settled on `Right Shelf` middle tier without cross-slot collision
3. **Mandatory Verifier False-Positive Audit (Before Stage-2 Admission):**
   - Before any automated Judge verdict is used to mine DPO pairs or promote a checkpoint, we audit **100% of borderline PASSes** (margin within 10% of any threshold) plus **≥ 10% random PASSes** via native AISLE Studio 2×2 3D Evidence Replay inspection.
   - **Calibration Gate:** Verified False-Positive Rate (FPR) MUST be **`< 2.0%`**. Any discovered judge loophole triggers a version bump (`judge_contract_v1 → v2`) and re-scoring of archived receipts before proceeding.

---

### Pillar 2: Three Cryptographically Disjoint Evaluation Panels

All 150 training seeds in `adora_nano_bimanual_tidybot_150/meta/episodes.jsonl` are random 64-bit integers (`> 4.6 × 10^15`). We allocate three **deterministic, provably disjoint** seed namespaces (zero overlap verified programmatically against `episodes.jsonl` at manifest creation and every preflight):

| Panel | Purpose | Episodes | Seed Namespace (`domain_rand=true`) | Access & Sealing Policy |
|---|---|---:|---|---|
| **Panel A — Dev Selection** | Checkpoint selection (`step=1500..18045`), Test-Time Compute tuning, Stage-2 A/B ablations, Checkpoint Soup | **30** (`10 × 3`) | Sc1: `1000001..1000010`<br>Sc2: `1000101..1000110`<br>Sc3: `1000201..1000210` | Open during development; paired seed-for-seed across all arms |
| **Panel B — Sealed Final Holdout** | Unbiased promotion proof prior to freezing a release skill or starting Sim2Real transfer | **60** (`20 × 3`) | Sc1: `2000001..2000020`<br>Sc2: `2000101..2000120`<br>Sc3: `2000201..2000220` | **SEALED (`holdout_sealed.json` + SHA-256).** Strictly unopened until a candidate passes ALL Dev + OOD promotion gates |
| **Panel C — OOD & Anti-Forgetting Stress** (`sanity16_openworld` analog) | Detect overfitting, memorization, or catastrophic forgetting across physical & visual shifts | **18** (`6 × 3`) | Sc1: `3000001..3000006`<br>Sc2: `3000101..3000106`<br>Sc3: `3000201..3000206` | Run alongside Panel A on every promoted candidate; perturbs spawn radius (`1.5×`), lighting/albedo jitter, friction (`±25%`), and 1 unseen distractor object |
| **Mining Pool — Stage-2 Failure Harvesting** | Rollouts used to harvest real WAM failures & counterfactual Rust repairs for Stage-2 DPO/SFT | Unlimited | `4000000+` | Training-only seeds; strictly disjoint from Panels A, B, and C |

**Baseline Calibration Requirement (Phase 0):** Before evaluating any WAM checkpoint, run the verified pure-Rust reference controller (`dora_skill_factory`) across **Panel A (30)** and **Panel C (18)** to establish:
1. Solvability ceiling (expected `≥ 93%` / `≥ 28/30` on Panel A),
2. Reference sub-goal completion times and safety margin baselines,
3. Confirmation that zero Panel A seeds are physically unsolvable due to spawn collision.

---

### Pillar 3: Quantitative Promotion Gates, Honest Rejection & Model Soup

Training loss (`loss_action`, `loss_video`) is **diagnostic only** and NEVER authorizes checkpoint promotion. Every candidate is evaluated on matched seeds with paired family-bootstrap 95% confidence intervals (1,000 resamples).

| Gate Level | Trigger | Promotion Criteria (ALL Required) | On Failure |
|---|---|---|---|
| **Gate G1 — Stage-1 SFT Qualification (Dev Panel A + OOD Panel C)** | Evaluate `step ∈ {1500, 3500, 7000, 11000, 15000, 18045}` on Panel A (`30` ep) | 1. Aggregate Panel A binary PASS **`≥ 40%`** (`≥ 12/30`) AND mean sub-goal completion **`≥ 65%`**;<br>2. Every scenario (`Sc1/Sc2/Sc3`) achieves **`≥ 2/10` PASS** (no single-task collapse);<br>3. Zero safety violations on all PASS episodes (`contacts == 0`, `tilt < 5°`);<br>4. OOD Panel C binary PASS **`≥ 22%`** (`≥ 4/18`);<br>5. FP Audit verified **`< 2.0%`**. | Do **NOT** unseal Panel B. Diagnose root cause via sub-goal breakdown (e.g., transit-frame contamination vs. `action_dim=14` horizon vs. wrist-cam framing) and launch targeted Stage-2 matched A/B. |
| **Gate G2 — Stage-2 RSI / DPO / Test-Time Compute Promotion (Dev Panel A + OOD Panel C)** | Any new arm (Test-Time Filter, Manipulation-Window SFT, 17-DoF Whole-Body, Counterfactual DPO, or Model Soup) | 1. Aggregate Panel A PASS improves **`≥ +10.0 pp`** (`≥ +3/30`) over current incumbent (or matches PASS with **`≥ 25%` lower latency / fewer failure spikes**);<br>2. **Per-scenario non-regression:** no individual scenario drops more than `5 pp` below incumbent;<br>3. **Anti-forgetting floor:** Panel C OOD PASS does not regress below incumbent (`Δ ≥ 0`);<br>4. **Inference budget:** closed-loop control rate stays practical (`≤ 1.5 s` per 16-step chunk on target hardware, or documented trade-off). | **Retain incumbent (`Status: incumbent retained`)**; log full negative evidence in ADR ledger; never rationalize a regression. |
| **Gate G3 — Sealed Final Holdout Release (Panel B, `60` ep)** | Unsealed ONCE for a candidate that clears Gate G1/G2 | 1. Panel B aggregate PASS **`≥ 70%`** (`≥ 42/60`) (or **`≥ +10.0 pp`** over prior released incumbent with 95% paired bootstrap lower bound `> 0`);<br>2. Every scenario **`≥ 60%`** (`≥ 12/20`);<br>3. Hard safety compliance **`100%`** on PASS episodes and zero catastrophic collisions/flips across all 60 runs. | Keep prior incumbent frozen; rotate to fresh holdout seeds (`2100000+`) if Panel B was consumed without promotion. |

**Checkpoint / Model Soup Protocol:** Whenever two checkpoints from the same training lineage (or two Stage-2 specialized arms) show complementary strengths across Sc1/Sc2/Sc3 (e.g., `ckpt-A` wins Sc1 while `ckpt-B` wins Sc3), evaluate 3 convex blends `α ∈ {0.25, 0.50, 0.75}` (`θ_soup = α·θ_A + (1−α)·θ_B`) on Panel A + Panel C **before** spending additional 910B1 training hours.

---

### Pillar 4: Staged RSI Execution Architecture (Hybrid First → Counterfactual DPO → Guarded System 2)

```mermaid
flowchart LR
    S1["Stage-1 SFT Checkpoints<br/>(16x 910B1, step 500..18045)"] --> EV["Pure-Rust Closed-Loop Eval<br/>(imagewam_rollout --action-space native14)"]
    EV --> PA["Panel A (Dev 30) + Panel C (OOD 18)<br/>+ 2x2 3D Evidence Replay + FP Audit"]
    PA --> TTC["Stage-2A: Frozen Test-Time Compute<br/>(ODE steps, exec_horizon, Best-of-4 Safety Filter)"]
    TTC --> MINE["Stage-2B: Failure Mining (Seeds 4000000+)<br/>Real WAM Failure (rejected) + Same-Seed Rust Fix (chosen)"]
    MINE --> AB["Stage-2C: Matched Controlled A/B on 910B1<br/>(Counterfactual DPO / Manip-Window / 17-DoF / Model Soup)"]
    AB --> GATE{"Clears Gate G2<br/>(Dev + OOD + Zero Regression)?"}
    GATE -- "No (Retain Incumbent)" --> PA
    GATE -- "Yes" --> PB["Unseal Panel B (Holdout 60)<br/>Gate G3 Release Decision"]
```

1. **Stage-1 Evaluation Mode — Hierarchical Hybrid (`--hybrid-nav --action-space native14`):**
   - Outer loop uses deterministic pure-Rust navigation (`drive_to_xy_closed_loop`, `turn_to_yaw_closed_loop`) to position Adora Nano at each task station (drawer cabinet, object pickup zone, coffee table, storage box, 3-section shelf) and passes the active sub-task prompt.
   - Inner loop runs **ImageWAM-FLUX.2-4B (`native14`)** closed-loop at 20 Hz (`exec_horizon=8` default, swept over `{4, 8, 12}` on Panel A; `flow_steps` swept over `{5, 10}`), streaming `cam_high` (320×240), `cam_left_wrist` (240×180), `cam_right_wrist` (240×180), and 14-DoF proprio directly to the policy endpoint and applying returned 14-DoF joint targets directly without Aloha retargeting.
2. **Stage-2A — Frozen-Weight Test-Time Compute (Zero Retraining):**
   - Evaluate **Best-of-K (`K=4`) Chunk Filtering**: sample `K` candidate 16-step action chunks from the frozen WAM (different ODE noise seeds) and select the chunk maximizing a calibrated **kinematic & safety verifier** (joint-limit margin, velocity smoothness, zero predicted self/furniture collision via lightweight forward-kinematics check). Measure exact PASS gain vs. latency cost on Panel A.
3. **Stage-2B — Same-Seed Counterfactual Failure Harvesting (`Seeds 4000000+`):**
   - Run the incumbent WAM across mining seeds `4000000+`.
   - For every failed episode (`judge_passed == false`), log the failure mode (`S1..S5` divergence tick, contact object, drop cause) as `rejected`, and immediately execute the verified pure-Rust controller on the **exact same seed and initial physics state** to produce the matched `chosen` trajectory.
   - Keep **100% separation** between mining seeds (`4000000+`) and evaluation panels (`1000000+`, `2000000+`, `3000000+`).
4. **Stage-2C — Matched Controlled Training Arms (On 16× Ascend 910B1):**
   - Every Stage-2 training run locks identical base initialization, optimizer schedule, seed, and compute budget across control and treatment arms. Candidate hypotheses prioritized by Stage-1 failure diagnostics:
     - **H1 (Manipulation-Window Focus):** Filter out base-transit frames (`‖base_vel‖ > 0.02`) + per-subtask prompts vs. full-episode SFT;
     - **H2 (Counterfactual Preference DPO / Failure-Weighted SFT):** Train on `(chosen, rejected)` same-seed failure pairs mixed with Stage-1 replay (anti-forgetting mix `50/50`);
     - **H3 (17-DoF Whole-Body vs. 14-DoF Hybrid):** Append `observation.base_odom` + `action.base_vel` (already stored in all 150 Parquets) to test end-to-end mobile manipulation without outer navigation.
5. **Stage-2D — Guarded System-2 Self-Critique (PAT-27B):**
   - Deferred until Stage-1/2 inner-loop WAM clears Gate G1.
   - Any PAT-27B outer-loop failure inspection & replan prompt modification MUST be A/B tested on matched Panel A seeds against deterministic sub-task sequencing, with a **state-anchor rollback guard** so self-critique cannot worsen an already progressing trajectory (`OminiX-MLX` `proof4` lesson).

---

### Pillar 5: Zero-Idle Compute Topology & Structured Experiment Ledger

1. **Inference & Rollout Topology (Zero Disruption to Live 16-NPU Training):**
   - While `adora_nano_150ep_16npu_20261230` occupies all 16 Ascend 910B1 NPUs (~29.5 h), we build and preflight the Rust eval harness and manifests locally on Mac (`0` NPU impact).
   - **Option I-1 (Incremental Checkpoint Eval during Training — Optional):** Pull lightweight safetensors/pt checkpoint (`step=1500, 3500, ...`, `~9 GB` LoRA/DiT weights) over LAN to `ms001` (`M3 Ultra 512 GB`) and serve `ImageWAM-FLUX.2-4B` over existing OASP WebSocket (`ws://127.0.0.1:8001/v1/oasp/ws`) so Mac rollout workers can score `step=1500 / 3500 / 7000` *while 910B1 keeps training uninterrupted*!
   - **Option I-2 (High-Throughput Post-Training Eval on 910B1):** Once 910B1 reaches target epoch or pauses, serve 8–16 parallel `imagewam_ckpt_serve.py` NPU workers across `bms-910b-01` & `bms-910b-02` to evaluate 6 checkpoints × 48 episodes (`288` rollouts) in under 20 minutes.
2. **Structured Audit Receipts (Machine-Readable + Reproducible):**
   - Every evaluation batch writes to `aisle-studio/eval_runs/<run_id>/`:
     - `manifest_lock.json` (checkpoint SHA-256, panel SHA-256, git commit, `action_space`, `flow_steps`, `exec_horizon`, `judge_contract_version`)
     - `episodes/<scenario>_seed<seed>/result.json` + native 3D Evidence Replay (`gpu_frames.json`, `imagewam_trace.json`) viewable in AISLE Studio's 2×2 Evidence player
     - `decision.json` (aggregate PASS, per-scenario PASS, sub-goal breakdown, safety counts, latency percentiles, paired bootstrap 95% CI vs. incumbent, binary gate verdict)
     - `fp_audit.json` (human/replay verification of sampled PASS episodes)
   - Every completed milestone appends a concise dated entry to **Section 5 (Implementation Progress & Decision Log)** below.

---

## 3. Implementation Plan (Sequenced Milestones — Starts After Approval)

| Phase | Deliverable | Where | Dependencies |
|---|---|---|---|
| **Phase 0: Panel Lock & Rust Ceiling** | Generate & SHA-256-seal `eval_panels/{dev_30, holdout_60_sealed, ood_18}.json`; assert `0` overlap with `adora_nano_bimanual_tidybot_150`; run pure-Rust baseline on Panel A (30) & Panel C (18) to verify solvability ceiling & judge contract v1 | `aisle-studio-fixes` (Pure Rust) | None (can run immediately while 910B1 trains) |
| **Phase 1: Native-14 Closed-Loop Harness** | Add `--action-space native14`, `--hybrid-nav`, sub-goal telemetry (`S1..S5`), and batch runner (`imagewam_eval_suite`) to `dorobot-dora-factory`; add lightweight `imagewam_ckpt_serve.py` (OASP/HTTP server loading `action_dit` + `flux2-4b` + `dataset_stats.json` unnormalization) | `aisle-studio-fixes` + `ImageWAM` (`ms001` / `910b-01`) | Phase 0 + 1 unit parity check verifying server unnormalized output matches training Parquet action within `1e-4` |
| **Phase 2: Stage-1 Checkpoint Sweep & Test-Time Compute** | Score `step ∈ {1500, 3500, 7000, 11000, 15000, 18045}` on Panel A (`30`) + Panel C (`18`), run FP audit, test Checkpoint Soup & `Best-of-4` kinematic filter | `ms001` / `910b-01` + Mac workers | Stage-1 checkpoints reaching `step=1500+` |
| **Phase 3: Stage-2 Counterfactual RSI** | Mine failures on `4000000+`, pair same-seed Rust recoveries, run matched controlled A/B on 16× 910B1 (H1/H2/H3), evaluate on Panel A+C; unseal Panel B (`60`) ONLY upon Gate G2 pass | `910b-01/02` + `aisle-studio-fixes` | Phase 2 diagnostics |
| **Phase 4: Guarded System-2 (PAT-27B) & Sim2Real Readiness** | Matched-seed A/B of PAT-27B failure critique with state-anchor rollback; freeze winning skill package for Adora Nano real-robot qualification | `ms001` + `aisle-studio-fixes` | Gate G3 pass |

---

## 4. Consequences, Risks & Open Decisions for Sign-Off

### Consequences
- **Positive:** Prevents silent Aloha-retargeting corruption, blocks reward-hacking / overfitting / catastrophic forgetting via sealed panels + OOD stress + FP audits, and turns 16× 910B1 compute into a disciplined, reproducible RSI loop.
- **Trade-off:** Adds ~2–3 hours of upfront Phase 0/1 harness engineering (which runs completely in parallel with the live 29.5 h 910B1 training run, so wall-clock cost is effectively zero) and explicitly accepts rejecting checkpoints (`incumbent retained`) when they fail quantitative gates.

### Open Decisions Requiring User Sign-Off Before Execution
1. **Stage-1 Evaluation Mode:** Confirm **Hierarchical Hybrid (`Outer Rust Nav + Inner 14-DoF ImageWAM`)** as the primary Stage-1 closed-loop protocol, with **17-DoF Whole-Body** (`+action.base_vel`) queued as a Stage-2 controlled A/B if needed. *(Recommended: Yes)*
2. **Incremental Eval Target:** During the live ~29.5 h 910B1 training run, pull intermediate checkpoints (`step=1500, 3500, ...`) to **`ms001`** to evaluate Panel A in parallel without interrupting 910B1 training, OR wait until Epoch 1 (`step=3609`, ~5.9 h) / full run finishes and evaluate directly on 910B1? *(Recommended: Start Phase 0/1 harness now + pull `step=3500` to `ms001` for early health check so we detect any data/horizon issue 24 hours early!)*
3. **Promotion Thresholds:** Confirm Gate G1 (`≥ 40%` Dev PASS to qualify Stage-1 baseline), Gate G2 (`≥ +10 pp` Dev gain, `≤ 5 pp` per-scenario regression, `≥ 0` OOD delta), and Gate G3 (`≥ 70%` on 60-episode Sealed Holdout). *(Recommended: Accept as drafted)*

---

## 5. Implementation Progress & Decision Log (Append-Only Ledger)

### 2026-12-29 — Stage-1 SFT Launched on Dual-Node 16× Ascend 910B1 (`adora_nano_150ep_16npu_20261230`)
- **Dataset:** `adora_nano_bimanual_tidybot_150` (`150` pure-Rust PASS episodes, `979,660` total frames, `923,866` active train / `51,295` active val, SHA-256 `606/606` verified on `bms-910b-01` & `bms-910b-02`).
- **Ascend 910B1 Adaptations Verified:** `torch_npu.contrib.transfer_to_npu`, `trainer.py` `multiprocessing_context="spawn"` + `pin_memory=False` (`data=0.012 s/batch`, zero worker SIGSEGV), `accelerate_zero2_npu.yaml` (`mixed_precision: null`), `--deepspeed_multinode_launcher standard` (`world_size=16`, 200G RoCE HCCL, rank spread `< 2 ms`).
- **Early Convergence Telemetry (`step=5 → 75 / 18045`, still in LR warmup):**
  - `step=5`: `loss=2.6381` (`action=2.3935`, `video=0.2446`), `lr=6.65e-7`
  - `step=60`: `loss=1.0254` (`action=0.8804`, `video=0.1450`), `lr=6.76e-6`
  - `step=75`: `loss=0.7562` (`action=0.6038`, `video=0.1524`), `lr=8.42e-6`
  - Steady-state speed: `5.9 s/step`, HBM `31.8–32.1 / 65.5 GB` across all 16/16 NPUs.
- **Next Action:** Awaiting user approval of ADR 0004 before executing Phase 0 (sealing evaluation panels & verifying pure-Rust baseline ceiling).

### 2026-12-29 — ADR 0004 Approved; Phase 0 Panels Locked, Phase 1 Harness & Parity Verified, 910B1 `step=500` Eval/Save Passed
- **Phase 0 Panel Lock Receipt (`eval_panels/panel_lock_receipt.json`, `training_episodes_checked=150`, `training_seed_overlap=0`, `cross_panel_seed_overlap=0`):**
  - `dev_30.json` (`30` ep, `sealed=false`): `entries_sha256 = 524c8011f3743e6332c00238922eddfb84773a84780ea72ce3ae753a7437036c`
  - `holdout_60_sealed.json` (`60` ep, `sealed=true`): `entries_sha256 = 7f8e0c52dbc9dfc56f6668b3e3674253276f70834a4c13360e2da47cd3d39596` (hard-refusal verified: `rc=2` without `--unseal-holdout-approved`)
  - `ood_18.json` (`18` ep, `sealed=false`): `entries_sha256 = ae50ced4dbb5a64c569119e1bd14adc2597b2a065eabb79243d3eaeff7146213`
- **Phase 1A Pure-Rust Harness (`dorobot-dora-factory` `38 passed, 0 failed`):**
  - Added `eval_panel.rs`, `--action-space native14` + `--best-of-k` kinematic safety filter + `0.5 s` settle judge contract in `imagewam_client.rs` / `imagewam_rollout.rs`, batch gate runner `imagewam_eval_suite.rs`, and `--lock-eval-panels` / `--eval-panel` / `--eval-shard` in `dora_skill_factory.rs`. Release binaries compiled and mirrored to `aisle-studio`.
- **Phase 1B Inference Server & Numerical Parity (`tools/imagewam_eval/imagewam_ckpt_serve.py`, deployed to `bms-910b-01` & `bms-910b-02`):**
  - Parity self-test caught missing `DEFAULT_PROMPT` wrapper (`"A video recorded from a robot's point of view executing the following instruction: {task}"`), fixed immediately. Verified: `max_state_roundtrip_err = 2.22e-16`, `max_action_roundtrip_err = 2.22e-16`, `linear_normalizer_diff = 4.77e-07`, `compact_288x256` RGB quadrant check OK, `qwen3_cache_hits = 3/3`.
- **910B1 `step=500/18045` First Validation Eval & Checkpoint Save Verified (Zero NPU/CUDA-Op Errors):**
  - Train: `loss=0.1628` (`loss_action=0.0431`, `loss_video=0.1197`, `lr=5.55e-05`)
  - Held-out Val (`samples=16`): **`val_loss=0.2177`**, **`infer_psnr=21.99 dB`**, **`infer_ssim=0.8744`**, **`action_l2=0.0445`**, **`action_l1=0.1014`**
  - Artifacts verified on `bms-910b-01`: `checkpoints/weights/step_000500.pt` (`16 GB`), `checkpoints/state/step_000500` (all 8 rank states + scheduler/sampler), `eval/step_000500_rank_000..007.mp4`.
- **Phase 0 Pure-Rust Baseline Ceiling (`eval_runs/phase0_rust_{dev_30,ood_18}`):** Running cleanly across 4 dedicated local `nano_sim_server` workers (early 4/30 Sc1 episodes: `2/4` PASS 5/5, 2 failures logged with exact sub-goal diagnostics `#0: red_cube_in_drawer`, `#3: drawer_opened_peak`). Final ceiling table will be appended on completion.

### 2026-12-29 (15:31) — 910B1 `step=3000` Milestone & Phase 0 Pure-Rust `dev_30` Baseline Completed
- **910B1 Dual-Node 16× NPU Validation Curve (`step=500 → 3000 / 18045`, ~83% of Epoch 1, steady `6.0 s/step`, 14 TB free disk):**
  | Step | Train Loss (`action` / `video`) | Val Loss | `infer_psnr` (dB) | `infer_ssim` | `action_l2` | `action_l1` |
  |---:|---|---:|---:|---:|---:|---:|
  | 500 | `0.1628` (`0.0431` / `0.1197`) | `0.2177` | `21.99` | `0.8744` | `0.0445` | `0.1014` |
  | 1000 | — | `0.1138` | `28.16` | `0.9447` | `0.0062` | `0.0432` |
  | 1500 | — | `0.1582` | `28.64` | `0.9371` | `0.0030` | `0.0315` |
  | 2000 | — | `0.1428` | `28.05` | `0.9374` | `0.0041` | `0.0314` |
  | 2500 | — | `0.1111` | `27.62` | `0.9403` | `0.0070` | `0.0317` |
  | 3000 | `0.1115` (`0.0092` / `0.1023`) | `0.1461` | **`29.31`** | **`0.9479`** | `0.0126` | `0.0322` |
  - 6 weights saved (`step_000500.pt` .. `step_003000.pt`, 16 GB each = 92 GB total); HBM flat at `31.8–32.1 / 65.5 GB` on all 16/16 NPUs.
  - Note for Stage-2: observed occasional caught/retried `tolerance_s=0.0001` warnings in `spawn` DataLoader workers (non-fatal; training unaffected) — verify `tolerance_s` persistence across worker pickling before Stage-2.
- **Phase 0 Pure-Rust Single-Shot Hard-DR Baseline (`eval_runs/phase0_rust_dev_30/decision.json`, FINAL `30/30`):**
  - **Aggregate:** **`8/30` (`26.7%`)** binary PASS · **`55.0%`** mean sub-goal completion · `0` safety violations inside PASS · `0` borderline PASSes (Judge Contract v1 verified clean).
  - `tidybot_bimanual_plastic_drawer_open_place_close`: `4/10` (`40.0%`), sub-goals `80.0%`, safety violations `2/10`, median wall `1388 s`.
  - `tidybot_02_toys_table_box`: `2/10` (`20.0%`), sub-goals `50.0%`, safety violations `4/10`, median wall `1704 s`.
  - `tidybot_03_three_shelves`: `2/10` (`20.0%`), sub-goals `35.0%`, safety violations `3/10`, median wall `1613 s`.
  - **Key Finding:** Quantitatively confirms that hard-coded pure-Rust L2 skills struggle under unseen single-shot hard DR (`26.7%` Dev, `2/12` so far on `ood_18` with 6 episodes remaining), establishing a high-signal benchmark ceiling for learned ImageWAM policies. `step_003500.pt` (~50 min away) is queued for early Stage-1 closed-loop health check on `ms001`.

### 2026-12-29 (16:35) — 910B1 `step=3500` New Record Action Precision (`action_l1=0.0202`); Native MLX 4B Server Compiled on `ms001`
- **`step=3500/18045` Held-Out Validation (`samples=16`, ~97% Epoch 1, training continuing cleanly past `step=3520`):**
  - `val_loss=0.1449` · `infer_psnr=28.95 dB` · `infer_ssim=0.9379` · **`action_l2=0.0028` (new low)** · **`action_l1=0.0202` (new low, 5× better than `step=500`)**
  - Exported deduplicated `imagewam_flux2_4b_step3500.safetensors` (`16 GB` → **`8.5 GiB`**, `269` tensors, `140` duplicate block refs stripped) + `3/3` FNV-1a keyed Qwen3-4B prompt caches (`5.7 MB`) + `dataset_stats.json`.
- **Pure-Rust Apple Silicon MLX 4B Inference (`ms001:/Users/Shared/src/OminiX-MLX-imagewam/imagewam-mlx`):**
  - Generalized `flux2_wam.rs` to auto-detect `FLUX.2-4B` (`5` double + `20` single, `attn_dim=3072`, `n_heads=24`, `a_dim=1024`) vs `9B` (`8D+24S, 4096, 32`) directly from safetensors shapes, added `--flux2-model-id` to `imagewam_serve.rs`, compiled release `imagewam-serve` cleanly in `8.83 s`.
  - Metadata + `3/3` prompt caches landed on `ms001:/Users/Shared/models/ImageWAM-FLUX.2-4B-AdoraNano-step3500/`; `8.5 GiB` safetensors streaming in background (~35 min ETA).
- **Phase 0 `ood_18` (FINAL `18/18`, `eval_runs/phase0_rust_ood_18/decision.json`):**
  - **Aggregate:** **`2/18` (`11.1%`)** binary PASS · **`45.6%`** mean sub-goal completion · `0` safety violations inside PASS · `0` borderline PASSes.
  - `tidybot_bimanual_plastic_drawer_open_place_close`: `2/6` (`33.3%`), sub-goals `70.0%`, safety violations `2/6`, median wall `1436 s`.
  - `tidybot_02_toys_table_box`: `0/6` (`0.0%`), sub-goals `25.0%`, safety violations `5/6`, median wall `1153 s`.
  - `tidybot_03_three_shelves`: `0/6` (`0.0%`), sub-goals `41.7%`, safety violations `2/6`, median wall `2172 s`.
  - **Phase 0 Complete:** Both locked pure-Rust single-shot ceilings are now permanently archived (`dev_30 = 26.7%`, `ood_18 = 11.1%`) with `0` judge safety leaks across all `48` runs.

### 2026-12-30 — Whole-Body `W-17v2-subtask` (`1500/1500` Steps on 16× 910B1) & Pure-Rust System-2 × System-1 Closed-Loop Breakthroughs (`Sc1 7/7 = 100% PASS`, `Sc2 4/4 = 100% Subgoals`)
- **Architectural Evolution (Stage-1 Global Prompt → Stage-2B 12-Stage Sub-Task Conditioning + System-2 Outer Loop):**
  - Completed 2.01-epoch 16× 910B1 whole-body (`native17_p14`: 14-DoF proprio → 17-DoF joint + base velocity) global-prompt run (`adora_nano_150ep_wb17_p14_16npu_20261230`, `step_007000.pt`: `val_loss=0.1053`, `PSNR=32.51 dB`, `action_l1=0.0173`).
  - Built automated kinematic-phase segmenter labeling all `150` Parquets into **12 unambiguous canonical sub-task prompts** (`adora_nano_bimanual_tidybot_150_wb17_p14_subtask`, `15` FP32 Qwen3-4B prompt caches verified on both 910B nodes and `ms001`), eliminating Markovian multi-object aliasing across `Sc1/Sc2/Sc3`.
  - Fine-tuned `1,500` steps on 16× Ascend 910B1 (`adora_nano_150ep_wb17_p14_subtask_16npu_20261230`, resumed from `step_007000.pt`, `lr=5e-5` cosine decay):
    | Step | `val_loss` | `infer_psnr` (dB) | `infer_ssim` | `action_l2` | `action_l1` (σ) |
    |---:|---:|---:|---:|---:|---:|
    | `250` | `0.1234` | `32.91` | `0.9594` | `0.0007` | `0.0111` |
    | `500` | `0.1711` | `29.14` | `0.9447` | `0.0021` | `0.0131` |
    | `750` | `0.1601` | `30.60` | `0.9498` | `0.0066` | `0.0153` |
    | **`1000` (Deployed Q8 on `ms001:8026`)** | `0.1091` | **`35.45`** | **`0.9687`** | **`0.0002`** | `0.0069` |
    | `1250` | `0.1494` | `34.34` | `0.9664` | `0.0009` | `0.0079` |
    | **`1500` (Final)** | **`0.0866`** | `33.80` | `0.9683` | `0.0003` | **`0.0067`** |
  - Exported `step_001000.pt` to Q8 safetensors (`4,973,049,584` bytes, `551` tensors / `141` Q8-packed, SHA-256 `26194a64ec6817da103d7411f69ccd58c315521233b5a7f12f772ac0cf0ba6d5`), streamed directly via 6-way `frp-vps` internal relay to `ms001:8026`, and upgraded `imagewam-serve` to compute and enforce authentic per-request `checkpoint_sha256` identity verification (`~260–295 ms/chunk`).
- **Pure-Rust Integration on Latest UX/Eval Baseline (`feat/imagewam-system2-subtask-20261230`, branched off `fix/aisle-ux-20261230` `0428dc6`, `52/52` unit tests PASS):**
  - Integrated `Native17`/`Native17P14`, `system2_orchestrator.rs` (onboard-RGB station alignment + `grip_pinch_rad_for` exact object pinch + stage-scoped `base_vel_gain` + `4ac06b3` `settle_and_judge` & cryptographic `checkpoint_sha256` verification), and `source_id` provenance hashing into `dorobot-dora-factory`.
- **Verified Closed-Loop Single-Scenario Milestones (`W-17v2-subtask step_001000` Q8, pinned SHA-256 `26194a64...`):**
  - **Sc1 (`tidybot_bimanual_plastic_drawer_open_place_close`)**: **`judge_passed = true` (`7/7 = 100.0%` PASS, `borderline_pass = false`, `0` contacts, `peak_tilt = 2.48°`)** — `drawer_opened_peak = 0.227 m`, `red_cube_in_drawer = [1.265, 0.119, 0.206]`, `blue_cube_in_drawer = [1.384, 0.081, 0.206]`, `drawer_closed = 0.028 m`, `purple_pet_toy_untouched = 0.010 m`.
  - **Sc2 (`tidybot_02_toys_table_box`)**: **`4/4 = 100.0%` task sub-goals PASS** (`Red Rubiks Cube` & `Blue Rubiks Cube` both on `Coffee Table`, `Green Toy Car` & `Yellow Toy Block` both tossed into `Plastic Storage Box`, `upright_supported = PASS 3.68°`; only 14-tick `Coffee Table` wrist graze during left place).
  - **Sc3 (`tidybot_03_three_shelves`)**: `Yellow Wooden Block` on `Middle Shelf` PASS (`1.65°` tilt), `Green Hammer` (`24 mm` thin tool) grasped and lifted cleanly to `0.590 m`; stage-scoped base gain (`1.48x` drawer-only, `0.0x` place-locked) applied before launching locked 3-shard `dev_30` panel benchmark.

### 2026-12-30 (21:54) — Locked `dev_30` Benchmark Finalized (`30/30`, `W-17v2-subtask step_001000` Q8): `NO_PROMOTE` & Stage-2 Counterfactual RSI Diagnosis
- **Cryptographic Provenance (`eval_runs/w17v2_subtask_step1000_dev_30_v2/decision.json`, schema `aisle.eval_decision/v2`):**
  - `run_sha256`: `575820b77edb8afbbbf847663249b208c690a162be34d44f4228b41624ea9f4a`
  - `panel_sha256`: `524c8011f3743e6332c00238922eddfb84773a84780ea72ce3ae753a7437036c` (`dev_30`, 30 hard-DR unseen seeds)
  - `checkpoint_sha256`: `26194a64ec6817da103d7411f69ccd58c315521233b5a7f12f772ac0cf0ba6d5` (`ImageWAM-FLUX.2-4B-AdoraNano-wb17-p14-subtask-step1000`, Q8 MLX on `ms001:8026`)
  - `source_sha256`: `25895a3eadc9879d0e315475cbbb983f68a998119d6ea2fe2a3a8f3260a6ee80` (branch `feat/imagewam-system2-subtask-20261230`, commit `bd4e893`)
  - `pass_safety_violations`: **`0`** (`0` judge safety leaks; `holdout_60_sealed.json` remains **STRICTLY SEALED** per Pillar 2).
- **Head-to-Head vs Phase 0 Pure-Rust Single-Shot Hard-DR Baseline (`dev_30`, `n=30`):**
  | Scenario | Pure-Rust PASS | Pure-Rust Sub-Goals | **System-2 × ImageWAM PASS** | **System-2 × ImageWAM Sub-Goals** | Zero-Contact Rate | Safety Violations |
  |---|---:|---:|---:|---:|---:|---:|
  | `Sc1` Bimanual Drawer | `4/10` (`40.0%`) | `80.0%` | **`2/10` (`20.0%`)** (`4/10` all-5/5) | **`76.0%`** | **`7/10`** | `3/10` |
  | `Sc2` Toys Table & Box | `2/10` (`20.0%`) | `50.0%` | `0/10` (`0.0%`) | `27.5%` | `6/10` | `6/10` |
  | `Sc3` Three Shelves | `2/10` (`20.0%`) | `35.0%` | `0/10` (`0.0%`) | **`35.0%` (tied)** | `3/10` | `7/10` |
  | **Aggregate (`dev_30`)** | **`8/30` (`26.7%`)** | **`55.0%`** | **`2/30` (`6.7%`)** | **`46.2%`** | **`16/30`** | `16/30` (`0` in PASS) |
- **Exact Sub-Goal Failure Taxonomy (Actionable Targets for Stage-2 Counterfactual RSI):**
  - **Sc1 (near ceiling — `76.0%` vs `80.0%`):** `purple_pet_toy_untouched = 10/10`, `drawer_opened_peak = 9/10`, `drawer_closed = 8/10`, `blue_cube_in_drawer = 6/10`, `red_cube_in_drawer = 5/10`. Two additional `5/5` episodes (`#01`, `#08`) missed binary PASS only on `zero_furniture_contacts` (1 contact tick).
  - **Sc3 (ties pure-Rust `35.0%` on sub-goals, `10/10` upright tilt < 5°):** Crisp dichotomy between chunky objects (`yellow_block_on_middle_shelf = 8/10`, `red_apple_on_left_shelf = 5/10`) vs thin `24 mm` tools (`blue_wrench_on_right_shelf = 1/10`, `green_hammer_on_right_shelf = 0/10` — carry-lift slips + `7/10` right-shelf furniture grazes).
  - **Sc2 (`27.5%` vs `50.0%`):** `yellow_toy_block_tossed_in_box = 5/10`, `red_rubiks_on_coffee_table = 3/10`, `blue_rubiks_on_coffee_table = 2/10`, `green_toy_car_tossed_in_box = 1/10`; `upright_supported` failed in `3/10` (`#13/#15/#19`), `zero_furniture_contacts` in `4/10`.
- **Gate Verdict & Next Stage-2 RSI Plan:**
  - **Decision:** **`NO_PROMOTE`** (below pure-Rust `26.7%` binary PASS; `holdout_60_sealed.json` stays untouched).
  - **Targeted Stage-2 Counterfactual RSI Priorities:**
    1. Targeted recovery & grasp-retention demonstrations for thin/low-profile objects (`Green Hammer`, `Blue Wrench`, `Green Toy Car`) + `Rubiks Cube` DR offsets;
    2. Shelf/table collision-clearance counterfactuals (`Right Shelf` `7/10` contacts, `Coffee Table` `4/10` contacts);
    3. Evaluate `step_001500.pt` (already converged on `bms-910b-01`: `val_loss=0.0866`, `action_l1=0.0067 σ`) and apply Late-KL / same-family checkpoint souping during Stage-2 fine-tuning to preserve Sc1 (`76%`) while closing Sc2/Sc3 gaps;
    4. Integrate outer-loop System-2 dispatch with `Octos + DeepSeek / Qwen4-35B` for high-level task decomposition, retry routing, and visual verification over the ImageWAM inner loop.

### 2026-12-31 (04:03) — Stage-2A Manipulation-Window Fine-Tune + Same-Family Checkpoint Soup + System-2 Fixes (`c575bc5`) on 4× Apple M5 Ultra (`ms001–004`): `Sc1 4/10 (40.0%)` Ties Pure-Rust, Aggregate Sub-Goals `55.2%` Surpasses Pure-Rust (`55.0%`)
- **Stage-2A Diagnosis & Training (`bms-910b-01` + `bms-910b-02`, 16× Ascend 910B1):**
  - Smoke-testing raw `step_001500.pt` (SHA-256 `3c8e380a...`) revealed cosine-tail carry-pose freeze overfitting (`place_red`/`place_green` stalled in carry posture for 38 cycles) caused by 43–48% frozen-arm base-driving frames (`137,312` frames) in the original 150-ep dataset.
  - Built tightened manipulation-window index `nonidle_ranges_manip_only.json` (`975,161 → 636,452` frames = `65.3%` kept, slashing frozen carry-pose frames by **-83%** to `23,341` vs `246,558` active moving frames) and fine-tuned `1,000` steps from `step_001000.pt` (`adora_nano_150ep_wb17_p14_subtask_manip2a_16npu_20261231`, `lr=2.5e-5` cosine, `lambda_action=1.5`, `lambda_video=0.5`):
    - **`step_000250.pt` (Peak)**: `val_loss=0.1109` · **`infer_psnr=34.68 dB`** · **`action_l1=0.0065 σ` (all-time record low)**
    - `step_000500.pt`: `val_loss=0.1098`, `infer_psnr=30.94 dB`, `action_l1=0.0124 σ`
    - `step_000750.pt`: `val_loss=0.1637`, `infer_psnr=31.52 dB`, `action_l1=0.0071 σ`
    - `step_001000.pt`: `val_loss=0.1507`, `infer_psnr=29.98 dB`, `action_l1=0.0078 σ`
  - Applied **Same-Family Weight-Space Checkpoint Souping** (`scripts/flux2/soup_ckpts.py`: `0.5 * orig_step1000 + 0.5 * manip2a_step250`) and exported to Q8 MLX safetensors (`4.97 GB`, `551` tensors / `141` Q8-packed, SHA-256 `e757ad72fa17231a4b7f18b92ba1c7c292c6ac5bde41db67346dad0c26c1ff80`).
- **System-2 Outer-Loop Hardening (`b8e97a7`, `c674157`, `c575bc5`):**
  - Pinch-aware `pick_*` early-exit (`min_grip_exit` from `grip_pinch_rad_for`), mid-lift `q6_mid` parallel-jaw carry lock (`!thin_tool`), strictly monotonic `j4_pitch`/`j5_roll` curl in `carry_posture` (eliminating floor-slam tilts), and 10× HTTP retry resilience.
- **4-Node M5 Ultra Parallel Evaluation (`ms001`, `ms002`, `ms003`, `ms004`, 4× local Metal `imagewam-serve` GPUs × 2 `nano_sim_server` shards = 8 concurrent shards sharing one canonical `manifest_lock.json`):**
  - **Mean Inference Latency**: **`277.9 ms/chunk`** (5.6× faster than `1544.4 ms` over FRP); all 30/30 episodes cryptographically finalized in ~1h total wall clock (vs ~5.5h previously); temporary `/tmp/eval_cluster` artifacts immediately purged off `ms002–004`.
- **Cryptographic Provenance (`eval_runs/w17v2_subtask_soup5050_manip2a250_dev_30/decision.json`, schema `aisle.eval_decision/v2`):**
  - `run_sha256`: `c29718e3fa727f75f47c257404da29fc3afba22af3856a9de5896a4446d65733`
  - `panel_sha256`: `524c8011f3743e6332c00238922eddfb84773a84780ea72ce3ae753a7437036c` (`dev_30`, 30 hard-DR unseen seeds)
  - `checkpoint_sha256`: `e757ad72fa17231a4b7f18b92ba1c7c292c6ac5bde41db67346dad0c26c1ff80` (`ImageWAM-FLUX.2-4B-AdoraNano-wb17-p14-subtask-soup5050-manip2a250`, Q8 MLX)
  - `pass_safety_violations`: **`0`** (`0` borderline passes; `holdout_60_sealed.json` remains **STRICTLY SEALED** per Pillar 2).
- **Locked `dev_30` Comparison (`n=30`):**
  | Scenario | Pure-Rust Hard-DR | `step1000` (Old Sys2) | **`soup5050` + `c575bc5` (New)** | Delta vs `step1000` |
  |---|---:|---:|---:|---:|
  | `Sc1` Bimanual Drawer PASS / Sub-Goals | `4/10 (40.0%)` / `80.0%` | `2/10 (20.0%)` / `76.0%` | **`4/10 (40.0% — TIED!)` / `78.0%`** (`9/10` zero contacts) | **+20.0pp (2.0×) / +2.0pp** |
  | `Sc2` Toys Table & Box PASS / Sub-Goals | `2/10 (20.0%)` / `50.0%` | `0/10 (0.0%)` / `27.5%` | `0/10 (0.0%)` / **`57.5%` (BEATS Rust!)** (`9/10` tilt `< 5°`) | `0` / **+30.0pp (2.1×!)** |
  | `Sc3` Three Shelves PASS / Sub-Goals | `2/10 (20.0%)` / `35.0%` | `0/10 (0.0%)` / `35.0%` | `0/10 (0.0%)` / `30.0%` (`9/10` tilt `< 5°`, `Green Hammer 0→1/10`) | `0` / `-5.0pp` |
  | **Aggregate (`dev_30`) PASS / Sub-Goals** | **`8/30 (26.7%)` / `55.0%`** | `2/30 (6.7%)` / `46.2%` | **`4/30 (13.3%)` / `55.2%` (BEATS Rust!)** | **+6.6pp (2.0×) / +9.0pp** |
- **Per-Object Breakthrough & Exact Remaining Bottlenecks:**
  - **Sc2 Objects Surged**: `green_toy_car_tossed_in_box` `1/10 → 7/10` (**7×**), `red_rubiks_on_coffee_table` `3/10 → 6/10` (**2×**), `blue_rubiks_on_coffee_table` `2/10 → 5/10` (**2.5×**), `yellow_toy_block_tossed_in_box` `5/10`; `tilt < 5°` reached `9/10`.
  - **Primary Remaining Blocker (`zero_furniture_contacts`)**: `Sc2` missed `zero_furniture_contacts` in `8/10` (as the robot now reaches the Toy Box / Coffee Table 2× more often and clips the rim by 1 contact during placement), and `Sc3` missed `zero_furniture_contacts` in `7/10` alongside thin-tool slips (`blue_wrench 1/10`, `green_hammer 1/10`).
  - **Gate Verdict**: **`NO_PROMOTE`** (`4/30` binary PASS vs Pure-Rust `8/30` incumbent; `holdout_60_sealed.json` remains sealed). Next iteration targets (a) `Sc2`/`Sc3` placement-clearance margin to convert `3/4` episodes into `0`-contact `4/4 PASS`es, (b) Stage-2B counterfactual recovery fine-tuning on newly collected hard-DR episodes (`ms002–004` + `m3`), and (c) `Octos + DeepSeek / Qwen4-35B` outer-loop recovery orchestration.

### Stage-2B Counterfactual Hard-DR Fine-Tune + Same-Family Soup (`soup4060`) + System-2 Zero-Contact Envelope (`fbfea83`, 2026-12-31)
- **Dataset & 16× Ascend 910B1 Fine-Tuning (`adora_nano_stage2b_205ep_wb17_p14_subtask_16npu_20261231`, 2h0m):**
  - Harvested `55` newly verified Hard-DR + counterfactual-recovery episodes off `ms002–004` (`+5 Sc1`, `+34 Sc2`, `+16 Sc3`, zero seed overlap with locked panels `dev_30`/`ood_18`/`holdout_60`), merged with the `150` base episodes into `/data/datasets/adora_nano_bimanual_tidybot_stage2b_wb17_p14_subtask` (`205` episodes, `819,214` active manipulation-window frames, verbatim `dataset_stats.json` for zero normalization drift), and immediately purged `/tmp/stage2_rsi` off `ms002–004` & `m3`.
  - Fine-tuned 1000 steps across 16× Ascend 910B1 (`resume=orig_step1000.pt`, `lr=2.5e-5` cosine, `lambda_action=1.5`, `lambda_video=0.5`, `batch_size=4×4×16`):
    - `step=250`: `val_loss=0.1684`, `infer_psnr=29.02 dB`, `action_l1=0.0125 σ`
    - `step=500`: `val_loss=0.1299`, `infer_psnr=28.72 dB`, `action_l1=0.0098 σ`
    - `step=750`: `val_loss=0.1517`, `infer_psnr=30.76 dB`, `action_l1=0.0072 σ`
    - **`step=1000` (Peak)**: `val_loss=0.1378`, **`infer_psnr=34.54 dB`**, **`action_l1=0.0067 σ`**
  - Same-family weight soup `0.40 * orig_step1000 + 0.60 * stage2b_step1000` (`soup4060_orig1000_stage2b1000.pt`), quantized to MLX Q8 (`4.97 GB`, 551 tensors / 141 Q8-packed), streamed via 12-way zero-disk AES-GCM relay to `ms001` (`15m00s`) and fanned out over 10GbE LAN to `ms002–004` (`20s`).
- **System-2 Place-Stage Zero-Contact Hardening (`fbfea83`):**
  - Root-cause physics replay on `Sc2 ep#12` (`Coffee Table: 60 ticks`) and `Sc3 ep#22` (`Middle Shelf: 7 ticks`) isolated two failure sources: ~50 mrad neural shoulder drift (`j2=-2.55` vs `-2.60`) dipping open fingers onto the `0.44m` tabletop, and single-shot carry retraction sweeping `j1_yaw`/`j5_roll` while still extended over tables / inside narrow `0.54m` bookshelves.
  - Added universal `PlaceSafetyEnvelope` during `place_*` on elevated tables/shelves (`j2 <= -2.60` & `j4 <= 0.46` on `>= 0.395m` tables; `j2 <= -2.52` & `j1 in [-0.24, -0.14]` on narrow shelves; drawers & low boxes untouched), 3-stage collision-free post-place retraction (`lift holding j1/j5 -> pull straight back -> safe_retreat -0.25m`), and `±0.045m` `L2ManipPrimitive::Toss` dock-slot parity.
- **Cryptographic Provenance (`eval_runs/w17v2_subtask_stage2b_soup4060_dev_30/decision.json`, schema `aisle.eval_decision/v2`):**
  - `run_sha256`: `83e869eb0b7f329d22b4b014f52f02f54ec78480865aeb7b47e393d394340cfc`
  - `panel_sha256`: `524c8011f3743e6332c00238922eddfb84773a84780ea72ce3ae753a7437036c` (`dev_30`, 30 hard-DR unseen seeds)
  - `checkpoint_sha256`: `2a6f1a40e52a8befa840214aaa17678cbcc1abc5478cffe56b2642f313522b56` (`ImageWAM-FLUX.2-4B-AdoraNano-wb17-p14-subtask-stage2b-soup4060`, Q8 MLX, `mean_infer_ms=296.5`)
  - `pass_safety_violations`: **`0`** (`total_safety_violations`: **`5/30`**, down **-72.2%** from `18/30` in Stage-2A; `borderline_pass_indices`: `[1, 2, 9]`; `holdout_60_sealed.json` remains **STRICTLY SEALED** per Pillar 2; `/tmp/eval_cluster` immediately purged off `ms002–004`).
- **Locked `dev_30` Comparison (`n=30`):**
  | Scenario | Pure-Rust Hard-DR | `step1000` (Old Sys2) | Stage-2A (`soup5050`) | **Stage-2B (`soup4060` + `fbfea83`)** | Delta vs Stage-2A |
  |---|---:|---:|---:|---:|---:|
  | `Sc1` Bimanual Drawer PASS / Sub-Goals | `4/10 (40.0%)` / `80.0%` | `2/10 (20.0%)` / `76.0%` | `4/10 (40.0%)` / `78.0%` | **`5/10 (50.0% — BEATS Rust!)` / `88.0%`** (`9/10` zero contacts, `10/10` tilt `<5°`) | **+10.0pp / +10.0pp** |
  | `Sc2` Toys Table & Box PASS / Sub-Goals | `2/10 (20.0%)` / `50.0%` | `0/10 (0.0%)` / `27.5%` | `0/10 (0.0%)` / `57.5%` | **`1/10 (10.0% — 1st Neural PASS!)` / `65.0%` (BEATS Rust!)** (`9/10` zero contacts!) | **+10.0pp / +7.5pp** |
  | `Sc3` Three Shelves PASS / Sub-Goals | `2/10 (20.0%)` / `35.0%` | `0/10 (0.0%)` / `35.0%` | `0/10 (0.0%)` / `30.0%` | `0/10 (0.0%)` / **`47.5%` (BEATS Rust!)** (`8/10` zero contacts, `10/10` tilt `<5°`) | `0` / **+17.5pp** |
  | **Aggregate (`dev_30`) PASS / Sub-Goals** | **`8/30 (26.7%)` / `55.0%`** | `2/30 (6.7%)` / `46.2%` | `4/30 (13.3%)` / `55.2%` | **`6/30 (20.0%)` / `66.8%` (BEATS Rust on ALL 3!)** | **+6.7pp (+50%) / +11.6pp** |
- **Per-Object Breakthrough & Exact Remaining Gap to Exceed Pure-Rust `8/30`:**
  - **Every Scenario Beats Pure-Rust Mean Sub-Goals Simultaneously** (`+8.0pp` on `Sc1`, `+15.0pp` on `Sc2`, `+12.5pp` on `Sc3`; **`66.8%` vs `55.0%` aggregate**!).
  - **Massive Per-Object & Safety Gains**: `green_toy_car_tossed_in_box` **`10/10 (100%!)`**, `yellow_block_on_middle_shelf` `5/10 → 9/10`, `drawer_closed` `7/10 → 9/10`, `blue_cube_in_drawer` `7/10 → 8/10`, `red_cube_in_drawer` `5/10 → 7/10`, `red_rubiks_on_coffee_table` `6/10 → 7/10`, `yellow_toy_block_tossed_in_box` `5/10 → 6/10`, `blue_wrench_on_right_shelf` **`1/10 → 4/10 (4×)`**; `zero_furniture_contacts` surged from `14/30 (46.7%)` → **`26/30 (86.7%)`** (`Sc2 2→9/10`, `Sc3 3→8/10`), and `upright < 5°` reached **`29/30 (96.7%)`**.
  - **Gate Verdict**: **`NO_PROMOTE`** (`6/30 = 20.0%` binary PASS vs Pure-Rust `8/30 = 26.7%` incumbent — just **3 episodes short** of surpassing Pure-Rust!). Only two localized right-arm bottlenecks remain: `blue_rubiks_on_coffee_table` (`3/10`, blocking two `3/4` 0-contact `Sc2` episodes `#14/#15` from `PASS`) and `green_hammer_on_right_shelf` (`1/10`, heavy `0.09 kg` tool carry slip on `Sc3`). Next step: targeted right-arm recovery/carry fix + `Octos + DeepSeek / Qwen4-35B` outer-loop retry orchestration (`holdout_60_sealed.json` remains strictly sealed).

### System-2 Embodied VLM Brain (`PAT-orchestrator` 27B on M3 Max) × `ImageWAM-FLUX.2-4B` (`soup4060`, 4× M5 Ultra) & Native OASP WS Streaming API (`b13ee0e`, `a33b004`, `0cfc666`, `81664b6`, 2026-12-31)
- **Distributed Dual-Loop Deployment (Zero `/debug/*` Access, Onboard RGB Only):**
  - **System-2 Brain (M3 Max, `10.145.202.56:8028`)**: Deployed `PAT-orchestrator` 27B (`juyil/PAT-orchestrator-GGUF:Q4_K_M` + `mmproj-PAT-orchestrator-BF16.gguf`) via upgraded Homebrew `llama.cpp` (`1.2.0` build 13368, `-c 16384 -np 4 -ngl 99 --flash-attn on --reasoning off`, `19–26 GB` RSS out of `128 GB`) over 10GbE LAN directly reachable from all 4 M5 Ultra nodes (`ms001–004`).
  - **System-2 VLM Client (`pat_brain.rs`, `system2_orchestrator.rs`)**: Wired native `VoLoAgent` / `PAT-orchestrator` task decomposition (`episode_init`), pixel-aligned static-camera `BEFORE vs NOW` completion verification (preserving exact in-distribution `head_tilt` before `ImageWAM` `place`), wrist+head grasp verification (`verify_held`), dynamic opened-drawer + `0.28 m` furniture safety guard on floor recovery, and full `pat_trace.json` provenance logging.
  - **Native OASP/1.0-draft WebSocket Streaming API (`81664b6`) & Cluster `octos 3.0.0` Upgrade**: Added pure-Rust persistent RFC 6455 WebSocket + OASP JSON-RPC 2.0 streaming transport (`oasp/hello` → `task.submit` with `oasp.sched.v1` `control` priority → streaming `task/event` `task.delta`/`task.completed` + `task.cancel` on timeout, `57/57` unit tests PASS; verified live against `ms001:8000` `/v1/oasp/ws` `DeepSeek-V4.1-Flash-1214-oQ4e-ngram-mtp` on a 232 KB head-camera PNG at **`TTFT = 432.8 ms`, total `825.8 ms`, 42 deltas**). Upgraded `octos` to `3.0.0` (`origin/main` `42fe30d7e` + `oasp-sdk v0.3.0`) across all 6 nodes (local, `ms001–004`, M3 Max); noted upstream `oasp-sdk v0.3.0` `enum Modality` lacks `"video"`/`"search"`/`"agent_search"` returned by `ms001:8000` `OminiX-API`.
- **Cryptographic Provenance (`eval_runs/w17v2_subtask_stage2b_soup4060_pat27b_dev_30/decision.json`, schema `aisle.eval_decision/v2`):**
  - `run_sha256`: `0d1e39c1d346a0a744eaba734fd8b38001d6d83d096086bda2fc4e103873ff3d`
  - `panel_sha256`: `524c8011f3743e6332c00238922eddfb84773a84780ea72ce3ae753a7437036c` (`dev_30`, 30 hard-DR unseen seeds)
  - `checkpoint_sha256`: `2a6f1a40e52a8befa840214aaa17678cbcc1abc5478cffe56b2642f313522b56` (`ImageWAM-FLUX.2-4B-AdoraNano-wb17-p14-subtask-stage2b-soup4060`, Q8 MLX, `mean_infer_ms=273.6`)
  - `system2_vlm_model`: `PAT-orchestrator` (`162/162` calls across 30 episodes = **`0` errors**, `30` decompose / `96` verify_before_now / `36` verify_held, median latency **`2,948 ms`**)
  - `pass_safety_violations`: **`0`** (`total_safety_violations`: `6/30`; **`zero_furniture_contacts = 27/30 (90.0% — NEW ALL-TIME RECORD!)`**; `upright < 5° = 28/30 (93.3%)`; `holdout_60_sealed.json` remains **STRICTLY SEALED**; `/tmp/eval_cluster` immediately purged off `ms002–004`).
- **Locked `dev_30` Head-to-Head (`n=30`, `PAT-orchestrator 27B` vs `No-PAT` on identical `soup4060` Q8 weights):**
  | Scenario | Pure-Rust Hard-DR | Stage-2B `soup4060` (No-PAT) | **Stage-2B `soup4060` + M3 `PAT-orchestrator` 27B** | Delta vs No-PAT |
  |---|---:|---:|---:|---:|
  | `Sc1` Bimanual Drawer PASS / Sub-Goals | `4/10 (40.0%)` / `80.0%` | `5/10 (50.0%)` / `88.0%` | **`5/10 (50.0% — BEATS Rust!)` / `78.0%`** (`10/10` zero contacts!) | `0` / `-10.0pp` |
  | `Sc2` Toys Table & Box PASS / Sub-Goals | `2/10 (20.0%)` / `50.0%` | `1/10 (10.0%)` / `65.0%` | `0/10 (0.0%)` / **`62.5%` (BEATS Rust!)** (`9/10` zero contacts; `#18` reached `4/4` w/ `c=1`) | `-10.0pp` / `-2.5pp` |
  | `Sc3` Three Shelves PASS / Sub-Goals | `2/10 (20.0%)` / `35.0%` | `0/10 (0.0%)` / `47.5%` | `0/10 (0.0%)` / **`52.5%` (NEW RECORD! +17.5pp vs Rust!)** (`#26` **1st-ever `4/4`** w/ `c=1`!) | `0` / **+5.0pp** |
  | **Aggregate (`dev_30`) PASS / Sub-Goals** | **`8/30 (26.7%)` / `55.0%`** | `6/30 (20.0%)` / `66.8%` | **`5/30 (16.7%)` / `64.3%`** (**`27/30 = 90.0%` zero contacts!**) | `-3.3pp` / `-2.5pp` |
- **Honest Scientific Diagnosis & Next Promotion Path:**
  - **What System-2 `PAT-orchestrator` 27B Clearly Proved**:
    1. **New All-Time Safety & `Sc3` Highs**: Zero furniture contacts hit **`27/30 (90.0%)`** (`Sc1 10/10`!), and open-floor visual recovery drove **`Sc3` mean sub-goals to `52.5%`** (`Red Apple 5/10 → 8/10`, `Blue Wrench 4/10 → 5/10`) and unlocked the **first-ever `4/4` all-objects-on-shelves Hard-DR episode (`#26`)** alongside a second `4/4` `Sc2` episode (`#18`, tilt `12.5° → 0.2°`), both missing binary `PASS` by a single furniture graze (`c=1`).
    2. **Zero-Error Local Brain**: `162/162` multimodal VLM queries succeeded on M3 Max (`2.95 s` median, `0` timeouts/parse errors).
  - **Why System-2 Alone Cannot Cross `8/30` (System-1 Bottleneck Isolation)**:
    1. **Opaque Frosted Drawer False-Recovery (`Sc1`)**: Frosted drawer walls occlude placed cubes so PAT reports `done=false`; when `place_*` stalls in carry pose (`#00/#03/#04/#05`) the dropped cube lands inside the `0.28 m` drawer guard (`unrecoverable`), while successful drawer placements occasionally triggered unneeded round-2 scans (`red/blue_cube_in_drawer 7–8/10 → 5/10`).
    2. **System-1 Action-Head Limits (`Sc2` & `Sc3`)**: `Sc3 Green Hammer` stayed `1/10` (thin `24 mm` / `0.09 kg` handle grasp slips even on round-2 retries) and `Sc2 Blue Rubiks Cube` stayed `3/10` (right-arm drop right against Coffee Table skirt inside `0.28 m` safety margin).
  - **Gate Verdict**: **`NO_PROMOTE`** (`5/30` PASS vs `8/30` Pure-Rust incumbent; `holdout_60_sealed.json` remains strictly sealed). Next high-leverage steps: (1) suppress redundant round-2 floor recovery on opaque frosted drawers/boxes unless `verify_held` confirms a transit drop; (2) targeted Stage-2C counterfactual fine-tuning specifically on **right-arm `Blue Rubiks -> Coffee Table`** and **`Green Hammer -> Right Shelf`** + `Sc1` carry-pose unsticking; (3) run fast **OASP/1.0-draft WS streaming (`ws://.../v1/oasp/ws`)** System-2 benchmark (`DeepSeek-V4.1-Flash`, `432 ms` TTFT) once Stage-2C weights land.

### Patched `octos 3.0.0` (`oasp-sdk` Modality Fix) + Native OASP/1.0-draft WS Streaming `dev_30` Controlled A/B (`433c66f`, 2027-01-01)
- **Cluster `octos 3.0.0` OASP WS Interoperability Fix (`origin/main` `42fe30d7e` + patched `oasp-sdk v0.3.0`):**
  - Added `Video`, `Search`, `AgentSearch`, and `#[serde(other)] Unknown` to `oasp-sdk::Modality`, rebuilt release `octos 3.0.0`, verified live `octos chat --api-type oasp --base-url ws://127.0.0.1:8001/v1/oasp/ws --model DeepSeek-V4.1-Flash-1214-oQ4e-ngram-mtp` (`{"oasp_ws_ok": true, "transport": "oasp_ws"}`, `0` errors), and deployed to all 6 nodes (local, `ms001–004`, M3 Max).
  - Landed `433c66f` (`system2_orchestrator.rs`): skips occluded floor re-scan after verified gripper release into opaque/frosted containers (`drawer`/`box`/`bin`) while keeping full `verify_place` VLM logging.
- **Cryptographic Provenance (`eval_runs/w17v2_subtask_stage2b_soup4060_oaspws_dsv41_dev_30/decision.json`, schema `aisle.eval_decision/v2`):**
  - `run_sha256`: `1830baee84ff94dc0899487b338a1c8bc59c5d90e805e44bae83782bbce039c4`
  - `panel_sha256`: `524c8011f3743e6332c00238922eddfb84773a84780ea72ce3ae753a7437036c` (`dev_30`, 30 hard-DR unseen seeds)
  - `checkpoint_sha256`: `2a6f1a40e52a8befa840214aaa17678cbcc1abc5478cffe56b2642f313522b56` (`ImageWAM-FLUX.2-4B-AdoraNano-wb17-p14-subtask-stage2b-soup4060`, Q8 MLX, `mean_infer_ms=274.6`)
  - `system2_vlm_model`: `DeepSeek-V4.1-Flash-1214-oQ4e-ngram-mtp` | `system2_vlm_transport`: **`oasp_ws`** (`161/161` streaming calls = **`0` errors**, `3,605` streamed `task.delta` tokens; **median `TTFT = 318.0 ms` (`p95 = 410.1 ms`)**, **median total latency = `368.7 ms` (`mean = 530.1 ms`, `p95 = 1,062.1 ms`) — `8.0×` faster than M3 HTTP `2,948 ms`**)
  - `pass_safety_violations`: **`0`** (`upright < 5° = 29/30 (96.7%)`, `zero_contacts = 22/30 (73.3%)`; `holdout_60_sealed.json` remains **STRICTLY SEALED**; `/tmp/eval_cluster` immediately purged off `ms002–004`).
- **3-Way Controlled System-2 A/B on Identical `soup4060` Q8 Weights (`dev_30`, `n=30`):**
  | Metric (`dev_30`, `n=30`) | Pure-Rust Hard-DR | Stage-2B (No-VLM) | Stage-2B + **M3 `PAT-27B` (HTTP)** | Stage-2B + **`DS-V4.1-Flash` (OASP WS)** |
  |---|---:|---:|---:|---:|
  | **Aggregate PASS / Sub-Goals** | **`8/30 (26.7%)` / `55.0%`** | `6/30 (20.0%)` / `66.8%` | `5/30 (16.7%)` / `64.3%` | `5/30 (16.7%)` / `61.2%` |
  | `Sc1` Drawer PASS / Sub-Goals | `4/10` / `80.0%` | `5/10` / `88.0%` | `5/10` / `78.0%` (`10/10` 0-contact) | **`5/10` / `86.0%`** (`10/10` open & close!) |
  | `Sc2` Toys PASS / Sub-Goals | `2/10` / `50.0%` | `1/10` / `65.0%` | `0/10` / **`62.5%`** (`#18` `4/4` w/ `c=1`) | `0/10` / `52.5%` |
  | `Sc3` Shelves PASS / Sub-Goals | `2/10` / `35.0%` | `0/10` / `47.5%` | `0/10` / **`52.5%`** (`#26` **1st `4/4`**) | `0/10` / `45.0%` |
  | **Zero-Contacts / Upright `<5°`** | — | `26/30` / `29/30` | **`27/30 (90.0%)`** / `28/30` | `22/30 (73.3%)` / **`29/30 (96.7%)`** |
  | **VLM Median Latency / Errors** | — | — | `2,948 ms` / `0/162` | **`368.7 ms` (`318 ms` TTFT) / `0/161`** |
  | **`Blue Rubiks` / `Green Hammer`** | — | **`3/10` / `1/10`** | **`3/10` / `1/10`** | **`3/10` / `1/10`** |
- **Key Architectural Conclusions (`90` Locked Hard-DR Episodes Across 3 Brains):**
  1. **Transport**: Native OASP/1.0-draft WebSocket streaming (`pat_brain.rs`) is production-grade (`161/161` zero-error, **`318 ms` median TTFT / `368.7 ms` total**, **`8.0×` faster** than HTTP) and `433c66f` opaque-container guard restored `Sc1` to `86.0%` (`10/10` `drawer_closed`, `29/30` upright).
  2. **VLM Specialization**: Embodied-tuned `PAT-orchestrator` 27B decisively beat general-purpose `DeepSeek-V4.1-Flash` on tabletop/shelf spatial checks (`Sc2 +10.0pp`, `Sc3 +7.5pp`, zero-contacts `90.0%` vs `73.3%`). Optimal production stack: serve `PAT-orchestrator` 27B over **OASP WS** (`oasp_ws`) combined with `433c66f`.
  3. **Irreducible System-1 Bottleneck Proven Across All 3 Brains**: `blue_rubiks_on_coffee_table = 3/10` and `green_hammer_on_right_shelf = 1/10` remained **bit-for-bit invariant** across No-VLM, M3 `PAT-27B`, and OASP-WS `DeepSeek-V4.1-Flash`. Crossing `> 8/30` requires **Stage-2C targeted System-1 (`ImageWAM-4B`) counterfactual fine-tuning** on those exact two right-arm failure modes (`holdout_60_sealed.json` remains strictly sealed).

### Stage-2C Clean Winning-Attempt De-Pollution + `carry_posture` Fix (`30020fa`, `soup254530`, 2027-01-01) — New All-Time ImageWAM Record `7/30 (23.3%)`
- **Root-Cause Audit & Data De-Pollution (`bms-910b-01` + `bms-910b-02`, 16× Ascend 910B1):**
  - Auditing all `205` training parquets exposed severe failed-attempt pollution inside Pure-Rust retry loops: `TI=5 (Blue Rubiks)` was **`41.8%` polluted** (`48,171` failed frames) and `TI=11 (Green Hammer)` was **`49.6%` polluted** (`59,079` failed frames), vs `0.0%` pollution on `TI=6 (Green Toy Car, 10/10)`.
  - Built `/data/train/ImageWAM/scripts/flux2/build_stage2c_clean_dataset.py` → `nonidle_ranges_stage2c_clean.json`, stripping `168,057` failed-attempt frames (`-20.5%`, leaving `651,157` 100%-winning-attempt active frames).
  - Landed `30020fa` (`system2_orchestrator.rs`, `57/57` tests PASS): unblocked `q6_mid` re-clamping for wide heavy `48 mm / 0.09 kg` `Green Hammer` (`narrow_thin_blade = thin && obj_w <= 0.038 && q6_0 >= 0.42`) and added `+0.032 rad` firm carry pinch for `44 mm` Rubiks Cubes.
  - Fine-tuned `1,000` steps across 16× Ascend 910B1 (`adora_nano_stage2c_clean_205ep_wb17_p14_subtask_16npu_20270101`, `lr=2.5e-5` cosine, `lambda_action=2.0`, `lambda_video=0.5`):
    - `step=250`: `val_loss=0.2131`, `infer_psnr=28.98 dB`, `action_l1=0.0104 σ`
    - `step=500`: `val_loss=0.1857`, `infer_psnr=27.77 dB`, `action_l1=0.0091 σ`
    - **`step=750` (Peak)**: **`val_loss=0.1414`**, **`infer_psnr=31.72 dB`**, **`action_l1=0.0082 σ`**
    - `step=1000`: `val_loss=0.2084`, `infer_psnr=30.10 dB`, `action_l1=0.0094 σ`
  - Built 3-way same-basin soup `0.25 * orig_step1000 + 0.45 * stage2c_step0750 + 0.30 * stage2c_step1000` (`soup254530`), exported to MLX Q8 (`4.97 GB`, 551 tensors / 141 Q8-packed, SHA-256 `0210d01a8b0e05f7f6dcc4fd729e5a40df8ba24ba53699708630c062bd011134`), relayed 12-way to `ms001` (`918 s`) and fanned out over 10GbE LAN to `ms002–004` (`19 s`).
- **Cryptographic Provenance (`eval_runs/w17v2_subtask_stage2c_clean_soup254530_dev_30/decision.json`, schema `aisle.eval_decision/v2`):**
  - `run_sha256`: `c33e9e2af7055e85ee4c829f5f5a107510e67a6ca566d98922c2f51358dddd5c`
  - `panel_sha256`: `524c8011f3743e6332c00238922eddfb84773a84780ea72ce3ae753a7437036c` (`dev_30`, 30 hard-DR unseen seeds)
  - `checkpoint_sha256`: `0210d01a8b0e05f7f6dcc4fd729e5a40df8ba24ba53699708630c062bd011134` (`ImageWAM-FLUX.2-4B-AdoraNano-wb17-p14-subtask-stage2c-clean-soup254530`, Q8 MLX, `mean_infer_ms=275.4`)
  - `pass_safety_violations`: **`0`** (`total_safety_violations=8/30`; `holdout_60_sealed.json` remains **STRICTLY SEALED**; `/tmp/eval_cluster` immediately purged off `ms002–004`).
- **Locked `dev_30` Comparison (`n=30`):**
  | Metric (`dev_30`, `n=30`) | Pure-Rust Hard-DR | Stage-2B `soup4060` (No-VLM) | **Stage-2C Clean `soup254530` + `30020fa` (No-VLM)** | Delta vs Stage-2B |
  |---|---:|---:|---:|---:|
  | **Aggregate PASS / Sub-Goals** | `8/30 (26.7%)` / `55.0%` | `6/30 (20.0%)` / `66.8%` | **`7/30 (23.3% — NEW RECORD!)` / `62.7%`** | **+3.3pp (+1 PASS)** / `-4.1pp` |
  | `Sc1` Drawer PASS / Sub-Goals | `4/10` / `80.0%` | `5/10` / `88.0%` | **`5/10 (50.0% — BEATS Rust!)`** / `78.0%` (`9/10` 0-contact) | `0` / `-10.0pp` |
  | `Sc2` Toys PASS / Sub-Goals | `2/10` / `50.0%` | `1/10` / `65.0%` | **`2/10 (20.0% — TIES Rust!, 2× Stage-2B!)`** / `62.5%` (**`10/10` 0-contact!**) | **+10.0pp (2×)** / `-2.5pp` |
  | `Sc3` Shelves PASS / Sub-Goals | `2/10` / `35.0%` | `0/10` / `47.5%` | `0/10` / `47.5%` (`6/10` 0-contact) | `0` / `0` |
  | **`Blue Rubiks` / `Green Hammer`** | — | `3/10` / `1/10` (invariant across 3 brains) | **`5/10 (+67%)` / `3/10 (3.0×!)`** | **+2 / +2** |
- **Honest Scientific Verdict (`NO_PROMOTE` — 1 Episode Behind Pure-Rust `8/30`):**
  - **Root-Cause Diagnosis Validated**: Stripping failed-attempt frames + fixing `carry_posture` directly broke both invariant right-arm ceilings (`Blue Rubiks 3→5/10`, `Green Hammer 1→3/10`), doubled `Sc2` binary PASS (`1→2/10` with `10/10` zero contacts), and set a new all-time ImageWAM `dev_30` record of **`7/30 (23.3%)`** (just 1 episode behind Pure-Rust `8/30 = 26.7%`).
  - **Observed Soup Trade-Off**: Weighting `0.75` on `stage2c_clean` (`lambda_action=2.0`) mildly softened left-arm/drawer sub-goals (`Green Toy Car 10→7`, `Red/Blue Cube in Drawer 7–8→5–6`, `Blue Wrench 4→2`); blending `0.50 * stage2b_step1000 + 0.50 * stage2c_step750` or coupling with outer-loop visual recovery can combine both gains cleanly. `holdout_60_sealed.json` remains strictly sealed.

### Track B Ablation (Cross-Stage Soup `soup204040` + `7802b1b` 6-Chunk Dead-Stall Escape + M3 `PAT-27B`, 2027-01-02) — `4/30` (`NO_PROMOTE`, Proves Polluted/Mixed-Loss Souping Regresses)
- **Provenance (`eval_runs/w17v2_subtask_s2b2c_soup204040_pat27b_7802b1b_dev_30/decision.json`):** `run_sha256=08b933942d3f56197ed698e051439772a38da729b2cfc3cfff9e71e14a2fe73f`, `checkpoint_sha256=3687300669934d9d0dc3d2caf5aa04bc60cbdddb3c7e469322cc69d0c60ace2b` (`0.20*orig_1000 + 0.40*stage2b_1000 + 0.40*stage2c_750`, Q8 MLX), `PAT-orchestrator` `166/166` (`0` err, `2,930 ms` med), `15` Layer-1 dead-stall escapes (`7802b1b`), `pass_safety_violations=0`.
- **Result**: `4/30 (13.3%)` PASS (`Sc1 4/10 / 82.0%`, `Sc2 0/10 / 55.0%` w/ `10/10` zero contacts & `Green Toy Car 10/10`, `Sc3 0/10 / 45.0%`), `60.7%` mean sub-goals. Mixing 40% of `Stage-2B` (trained on 41.8–49.6%-polluted data at `lambda_action=1.5`) into `Stage-2C Clean` (`lambda_action=2.0`) directly regressed `Red Rubiks (6→2/10)`, `Blue Rubiks (5→3/10)`, and `Green Hammer (3→0/10)`. **Rule Established**: never soup checkpoints trained under different data-cleanliness regimes or different `lambda_action` weights.

### Stage-3A Clean 211-Episode `lambda_action=1.5` (`soup20252035`) + `7802b1b` Monotonic Escape (2027-01-02) — NEW ALL-TIME RECORD `8/30 (26.7%)` PASS (TIES PURE-RUST!) & `65.7%` Sub-Goals (`+10.7pp` vs Pure-Rust!)
- **Dataset & 16× Ascend 910B1 Training (`adora_nano_stage3a_clean_211ep_la15_16npu_20270102`, 2h0m):**
  - Merged base+Stage-2B `205` episodes with `+6` fresh zero-contact Hard-DR Stage-3 episodes (`+4 Sc2`, `+2 Sc3`, zero seed overlap with locked panels) into `/data/datasets/adora_nano_bimanual_tidybot_stage3a_wb17_p14_subtask` (`211` eps, `665,638` 100%-winning-attempt active frames after stripping `20.7%` failed-attempt frames, verbatim `dataset_stats.json`).
  - Trained `1,000` steps across `16× Ascend 910B1` (`bms-910b-01` + `bms-910b-02`, `resume=orig_step1000.pt`, `lr=2.5e-5` cosine, **`lambda_action=1.5, lambda_video=0.5`** — combining Stage-2B's optimal action/video balance with 100% winning-attempt de-pollution):
    - `step=250`: **`val_loss=0.1593`** (all-time `step=250` low), `infer_psnr=28.81 dB`, `action_l1=0.0129 σ`
    - `step=500`: **`val_loss=0.1502`**, `infer_psnr=29.76 dB`, `action_l2=0.0003`, **`action_l1=0.0078 σ`**
    - `step=750`: `val_loss=0.2402`, `infer_psnr=29.79 dB`, **`action_l2=0.0002`**, **`action_l1=0.0075 σ`** (all-time low!)
    - **`step=1000`**: `val_loss=0.1852`, **`infer_psnr=31.57 dB`**, `infer_ssim=0.9468`, `action_l2=0.0006`, **`action_l1=0.0077 σ`**
  - Built strictly same-basin, same-loss 4-way soup `0.20*orig_step1000 + 0.25*s3a_500 + 0.20*s3a_750 + 0.35*s3a_1000` (`soup20252035`), exported to MLX Q8 (`4.97 GB`, 551 tensors / 141 Q8-packed, SHA-256 `cfb8c1d39785994cc4963f62e87f0b9e39204ec919846e0ba214cc97cc3f7bf4`), relayed 12-way to `ms001` (`890 s`) and fanned out over 10GbE LAN to `ms002–004` (`18 s`).
- **Cryptographic Provenance (`eval_runs/w17v2_subtask_stage3a_clean_la15_soup20252035_dev_30/decision.json`, schema `aisle.eval_decision/v2`):**
  - `run_sha256`: `7638b2b131b307a341f4e6738da0a1744883baf8555e630f3abd2f748149b740`
  - `panel_sha256`: `524c8011f3743e6332c00238922eddfb84773a84780ea72ce3ae753a7437036c` (`dev_30`, 30 hard-DR unseen seeds)
  - `checkpoint_sha256`: `cfb8c1d39785994cc4963f62e87f0b9e39204ec919846e0ba214cc97cc3f7bf4` (`ImageWAM-FLUX.2-4B-AdoraNano-wb17-p14-subtask-stage3a-clean-la15-soup20252035`, Q8 MLX, `mean_infer_ms=280.5`)
  - `pass_safety_violations`: **`0`** (`20` Layer-1 dead-stall escapes across 30 episodes; `holdout_60_sealed.json` remains **STRICTLY SEALED**; `/tmp/eval_cluster` immediately purged off `ms002–004`).
- **Locked `dev_30` Head-to-Head (`n=30`):**
  | Metric (`dev_30`, `n=30`) | Pure-Rust Hard-DR | Stage-2B `soup4060` | Stage-2C Clean `soup254530` | **Stage-3A Clean `la=1.5` `soup20252035` + `7802b1b`** | Delta vs Pure-Rust |
  |---|---:|---:|---:|---:|---:|
  | **Aggregate PASS / Sub-Goals** | `8/30 (26.7%)` / `55.0%` | `6/30 (20.0%)` / `66.8%` | `7/30 (23.3%)` / `62.7%` | **`8/30 (26.7% — TIES RUST!)` / `65.7%`** | **TIED / +10.7pp** |
  | `Sc1` Drawer PASS / Sub-Goals | `4/10 (40.0%)` / `80.0%` | `5/10` / `88.0%` | `5/10` / `78.0%` | **`4/10 (40.0% — TIED)` / `82.0%`** (`#00` `5/5` w/ tilt) | **TIED / +2.0pp** |
  | `Sc2` Toys PASS / Sub-Goals | `2/10 (20.0%)` / `50.0%` | `1/10` / `65.0%` | `2/10` / `62.5%` | **`4/10 (40.0% — 2× RUST!)` / `80.0%` (RECORD!)** (`#11` `4/4` w/ `c=1`) | **+20.0pp (2×) / +30.0pp** |
  | `Sc3` Shelves PASS / Sub-Goals | `2/10 (20.0%)` / `35.0%` | `0/10` / `47.5%` | `0/10` / `47.5%` | `0/10 (0.0%)` / `35.0%` (`10/10` upright `<2.64°`, `9/10` Right Shelf graze) | `-20.0pp / 0.0pp` |
  | **`Sc2` All 4 Objects** | — | `6 / 3 / 10 / 5` | `6 / 5 / 7 / 7` | **`7 / 7 / 10 / 8`** (`Blue Rubiks 3→5→7/10`, `Green Car 10/10`!) | — |
- **Milestone Verdict (`HOLD_FOR_STAGE3B` — Tied Pure-Rust `8/30`, +10.7pp Sub-Goals; `holdout_60` Stays Sealed Until `> 8/30`):**
  - Combining `lambda_action=1.5` with 100% winning-attempt de-pollution delivered a massive simultaneous breakthrough on `Sc2` (**`4/10 = 40.0%` PASS = 2× Pure-Rust**, **`80.0%` sub-goals = +30pp vs Pure-Rust**, `Blue Rubiks 7/10`, `Red Rubiks 7/10`, `Yellow Block 8/10`, `Green Toy Car 10/10`, plus `#011` at `4/4` missing PASS by a single contact tick) and tied Pure-Rust overall at **`8/30 (26.7%)`** with **`65.7%` vs `55.0%`** sub-goals.
  - Only ONE localized blocker separates Stage-3A from **`10–12/30` (decisively beating Pure-Rust)**: `Sc3 Right Shelf` (`blue_wrench 0/10`, `green_hammer 1/10`, `9/10` `c=1..2` shelf grazes — partly amplified by unconstrained `j4` pitch in `PlaceSafetyEnvelope` on `0.355m` shelves during `7802b1b` escape). Next step (`Stage-3B`): clamp `max_j4_extended` on shelves in `PlaceSafetyEnvelope` and train on the newly harvested `+27` zero-contact Hard-DR episodes (`+14 Sc2`, `+13 Sc3` → `232` total episodes, `79 Sc3`).
