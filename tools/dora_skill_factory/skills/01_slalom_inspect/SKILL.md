# Frozen L2 Skill: 01_slalom_inspect — Multi-Obstacle Slalom Navigation & Yellow Beacon Inspection

- **Teacher Agent**: `codex` (solved on round 2)
- **Gate Verification**: 3/3 (100%, tier=`gate-verified`, perturb=±0.020m / ±3.0°)
- **Runtime Graph**: Dora 1.1.0 L2 (`perception=rust`, `target=sim`)

## Task Instruction
Tuck the arms into navigation posture before driving. Follow the A* waypoints south to y = -0.80 m, cross east below the Center Barrier Wall, then turn north at x = 1.34 m. From the east vantage point, face the Yellow Beacon and acquire yellow using onboard RGB with a 0.04 m width prior and a 0.18 m height prior. Use fused base_xy, distance_m, and bearing_rad to refine the final approach. Stop facing the beacon at a nominal range of 0.41 m, within 0.30–0.52 m and 18 degrees of its center. Maintain wheel support and zero wall contacts throughout.

## Verified Rules & Physical Policies

## Student Execution Guidelines
1. Preserve the verified `plan.json` obstacle layout, narrow `obj_width_m`, `dock_standoff_m`, `grasp_policy`, and `release_policy` unless the live scenario objects have moved or changed.
2. Output one valid `dorobot.l2.plan/1` JSON block for `skill_orchestrator` to execute over Dora 1.1.0 Arrow IPC.
3. Never reference `/debug/*` or localhost URLs.
