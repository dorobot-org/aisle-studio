# Real2Sim2Real on Apple Silicon (Metal + 3DGS + Nexus/MuJoCo) Implementation Plan

## 1. Background & Current Baseline

An audit across the three layers of our simulation stack shows that **full 3DGS-based Real2Sim2Real is not yet implemented**, though several foundational pieces already exist:

| Layer | Current Capability | Gap to Real2Sim2Real |
|---|---|---|
| **Upstream `dimforge/nexus` (`nexus3d`)** | Pure GPU physics solver (`nexus_rbd` rigid bodies + upstream `nexus_mpm`). | No 3DGS, photogrammetry, or visual rendering pipeline. |
| **`dorobot-nexus` (Nexus Studio)** | Zealot GPU ↔ MuJoCo cross-sim (`crosssim.rs`, `mujoco.rs`), physics sweep (`sweep.rs`), hardware deployment adapters (Microduck, Open Duck, G1). | No real-scene reconstruction and no Real → Sim parameter identification (SysID) back-propagation. |
| **`aisle-studio`** | Single-photo metric room shell (`survey/photo_room.rs`), manual metric scene authoring (`survey/`), cryptographic room transfer records (`api/aisle/room_pair.rs`), Makepad Metal 3D mesh viewport (`makepad-urdf-player`). | No multi-view/RGB-D 3DGS + object mesh extraction, no Metal 3DGS splat rasterizer/depth compositing, and no automated Real → Sim SysID calibration loop. |

### Target Scope (First-Principles Boundary)
- **In scope (High Sim-to-Real transferability)**: Rigid-body tabletop pick/place/push, articulated furniture (drawers/doors), wheeled/legged navigation & mobile manipulation.
- **Out of scope for pure Sim-to-Real**: Unconstrained thin-cloth folding (use Real2Sim only for coarse planning/layout verification, paired with real teleop demos for policy fine-tuning).

---

## 2. Core Architecture: Dual Representation on Metal Unified Memory

Following the proven **DISCOVERSE / SplatSim** dual-representation paradigm—re-implemented natively for **Apple Silicon Metal** without any NVIDIA CUDA dependency:

```mermaid
flowchart LR
    A["Real Capture<br/>(iPhone / LiDAR / RGB)"] --> B1["Static Background 3DGS<br/>(brush / msplat / ml-sharp)"]
    A --> B2["Per-Object 3DGS + Metric Mesh<br/>(Object Capture / COLMAP)"]
    B2 --> P["Physics Engine<br/>(Nexus Metal GPU or MuJoCo CPU)"]
    P -->|"6D Body Poses (p, q)<br/>Zero-Copy Shared Buffer"| R["Metal 3DGS + Mesh Compositor<br/>(GPU Radix Sort + Tile Raster + Z-Buffer)"]
    B1 --> R
    B2 --> R
    U["Robot URDF / Articulated Mesh"] --> R
    R -->|"Photorealistic Multi-Cam RGB-D"| POL["VLA / Diffusion / ACT / RSI Agent"]
    POL -->|"Actions"| P
    REAL["Real Robot Rollout Telemetry"] --> SYS["SysID Optimizer<br/>(mujoco-sysid / Nexus Metal CEM)"]
    SYS -->|"Calibrated friction, mass,<br/>damping, PD delay -> survey.json"| P
```

### Why Metal + Unified Memory Works Well Here
1. **3DGS Rendering (100% Metal GPU)**: Projection, frustum culling, GPU radix sort, tile-based alpha blending, and Z-buffer depth compositing with robot URDF meshes all run natively in Metal compute/render shaders (`60+ FPS` interactive, high throughput offscreen).
2. **Zero-Copy Pose Sync**: Physics updates only a few KB of rigid-body `SE(3)` transforms per tick; Apple Silicon unified memory eliminates host-to-device copy latency. With **Nexus GPU physics**, body poses stay GPU-resident end-to-end.
3. **Physics Engine Agnostic**: Works identically with **Nexus (Metal Compute)** and **MuJoCo (multi-core CPU, `<0.2 ms/step` for tabletop scenes)** since visual rendering—not rigid-body stepping—is the primary throughput bottleneck.

---

## 3. Mac-Native Open-Source Building Blocks

| Stage | Recommended Open-Source Stack (Runs Natively on Apple Silicon) | Role |
|---|---|---|
| **Single-Photo Fast 3DGS** | `apple/ml-sharp` (PyTorch MPS / MLX) | Drop-in visual upgrade to `survey/photo_room.rs` (<1s per photo). |
| **Multi-View 3DGS Training** | `ArthurBrussee/brush` (Rust + `wgpu` + Burn → Metal), `rayanht/msplat` (C++/Metal), `OpenSplat` / `gsplat-mlx` | Train high-fidelity `.ply` scenes & objects locally without CUDA. |
| **Metric Collision Meshes** | macOS RealityKit **Apple Object Capture**, `COLMAP` / `pycolmap` | Generate metric-scale rigid collision proxies aligned to 3DGS objects. |
| **Metal / wgpu 3DGS Renderer** | `LioQing/wgpu-3dgs-viewer`, `KeKsBoTer/web-splat`, `brush` (Rust `wgpu`); `scier/MetalSplatter` (Swift/Metal reference) | GPU radix-sort splat rasterization + per-body `SE(3)` transform & SH rotation + depth buffer compositing. |
| **Real → Sim SysID** | `based-robotics/mujoco-sysid`, `iit-DLSLab/sim2real-robot-identification`, or Nexus Metal parallel CEM/CMA-ES | Fit friction, mass, inertia, joint damping, and actuator delay from real trajectories. |
| **Architecture Reference** | `TATP-233/DISCOVERSE` & `GaussianRenderer` (CUDA-primary reference) | Reference interface for MuJoCo ↔ 3DGS body pose sync and hybrid foreground/background rendering. |

---

## 4. Real-World Capture Protocol (Data Intake Spec)

To ensure manipulable objects do not fuse with the table, **static background and dynamic objects must be captured separately**:

1. **Fast PoC Mode (Single Photo)**:
   - 1 clean landscape photo of the workbench/room → `apple/ml-sharp` → quick background `.ply`.
2. **Production Real2Sim Mode (Multi-View)**:
   - **Static Workspace/Room (cleared of graspable objects & robot)**: 60–120 sharp photos (or slow 30–60s 4K 30fps video) across high (~45°), mid, and low arcs covering nominal robot head/wrist camera viewpoints, with ≥70% overlap.
   - **Mandatory Metric Scale Reference**: Include an A4 sheet (`210×297 mm`), ruler, or known-size AprilTag in frame—or capture with an **iPhone Pro LiDAR** app (Apple Object Capture / Scaniverse / Polycam) exporting metric camera extrinsics directly.
   - **Per-Object Assets**: 40–80 photos per matte, textured rigid object on a clean surface (flip once if underside is needed). Avoid transparent glass and mirror-reflective bare metal.
3. **Five Capture Invariants**:
   - Lock to **1x main lens** (no zoom/lens switching, no Live Photo).
   - Prioritize sharp static stills over motion-blurred video frames.
   - Uniform diffuse lighting; no moving shadows or reflections.
   - Remove the physical robot arm from background captures (render robot from URDF).
   - Store captures and calibrated transforms in `survey/` with SHA-256 provenance matching `room_pair.rs`.

---

## 5. Phased Implementation Roadmap

### Phase 0: Capture & Asset Schema Extension (`survey/` + `room_pair.rs`)
- **Deliverables**:
  - Extend `crates/dorobot-studio-core/src/survey/` scene schema with optional `splat_background: Option<SplatAsset>` (`.ply`/`.splat` + metric `SE(3)` alignment + SHA-256) and per-object `visual_splat: Option<SplatAsset>` paired with existing convex/box collision proxies.
  - CLI intake helper (`tools/real2sim/ingest_capture.py` or Rust subcommand) wrapping `apple/ml-sharp` (1-photo) and `brush` / Object Capture (multi-view) with AprilTag/A4 metric scale calibration.
- **Exit Gate**: A real workbench photo/video set produces a metric-aligned `background.ply` + 3 rigid object `(mesh.obj, splat.ply)` pairs that pass `survey` collision validation.

### Phase 1: Offscreen Metal/wgpu 3DGS Camera Renderer (Decoupled PoC)
- **Deliverables**:
  - Standalone Rust `wgpu` crate (running natively on macOS Metal) built on `brush` / `wgpu-3dgs-viewer` shaders supporting:
    - Static background Gaussian buffer + N rigid-body Gaussian chunks tagged with `body_id`;
    - Per-frame `body_poses: [SE3; N]` uniform buffer updated directly from Nexus or MuJoCo;
    - Rigid-body transform + spherical harmonics rotation in the vertex/compute shader;
    - Z-buffer depth compositing against rendered robot URDF depth/color maps;
    - Offscreen RGBA + Depth readback over shared memory / HTTP camera endpoint (`/camera/<name>.png`) for VLA/RSI agents and `aisle-studio` preview.
- **Exit Gate**: Simulated robot arm picks and moves a 3DGS-rendered real object across a 3DGS-rendered real desk at ≥30 FPS on Apple Silicon, with correct gripper-object occlusion and zero CUDA dependencies.

### Phase 2: Native Makepad Metal Viewport Fusion (`aisle-studio`)
- **Deliverables**:
  - Port the Metal Compute radix sort + tile splat pass (modeled on `MetalSplatter` / Phase 1 WGSL→MSL shaders) into `vendor/makepad-urdf-player` / `plugins/aisle/src/run_gpu.rs`.
  - Share Makepad's native `MTLDevice`, `MTLCommandBuffer`, and Depth Texture so `RobotView` renders robot URDF meshes + 3DGS background/objects in a single interactive 60 FPS Metal pass.
  - Upgrade `plugins/aisle/src/scene_editor/photo.rs` to offer **"Quick 3DGS Room (`ml-sharp`)"** and **"Import Multi-View `.ply`"** alongside the existing 4-corner wall projection.
- **Exit Gate**: Interactive `aisle-studio` viewport displays and scrubs live/replayed robot rollouts inside a real 3DGS desk scene with accurate occlusion and zero regression on existing mesh scenes.

### Phase 3: Real → Sim System Identification (SysID) Loop
- **Deliverables**:
  - Real-trajectory ingestion format (`real_rollout.jsonl`: commanded actions, joint states, contact/slip events, object start/end poses).
  - SysID runner integrating `based-robotics/mujoco-sysid` (for MuJoCo scenes) and parallel **Nexus Metal CEM/CMA-ES** parameter search (fitting `floor_friction`, `object_friction`, `mass_scale`, `joint_damping`, `actuator_delay_ms`).
  - Automatic write-back of calibrated physics parameters and confidence bounds into `survey.json` / `room.json` (audited by `room_pair.rs` SHA-256 hashes) and `dorobot-nexus` `sweep.rs` randomization ranges.
- **Exit Gate**: Replay error between real robot open-loop/closed-loop trajectory and calibrated sim drops below target joint/object pose RMSE threshold and persists in versioned `survey.json`.

### Phase 4: Closed-Loop Sim-to-Real Policy Transfer Validation
- **Deliverables**:
  - Generate visually randomized (lighting/exposure/camera-extrinsic jitter) + physically randomized (SysID bounds) training demonstrations using the Phase 1/2 Metal 3DGS camera renderer.
  - Train/distill lightweight policies (ACT / Diffusion Policy / SmolVLA LoRA via MPS/MLX, or Dora L2 skills) and verify zero-shot transfer on the physical robot using `room_pair.rs` matched trial verification.
- **Exit Gate**: Documented real-world transfer success rate on the captured physical tabletop task with paired sim-vs-real telemetry evidence.
