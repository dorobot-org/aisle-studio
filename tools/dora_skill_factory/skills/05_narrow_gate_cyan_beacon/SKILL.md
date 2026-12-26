# Frozen L2 Skill: 05_narrow_gate_cyan_beacon — S-Chicane Narrow-Gate A* Slalom & Cyan vs Purple Inspection

- **Teacher Agent**: `codex` (solved on round 2)
- **Gate Verification**: 3/3 (100%, tier=`gate-verified`, perturb=±0.020m / ±3.0°)
- **Runtime Graph**: Dora 1.1.0 L2 (`perception=rust`, `target=sim`)

## Task Instruction
Keep arms tucked in navigation posture. Navigate through the north pass and center gate using A* with 0.28 m clearance. Continue south beyond the East North Wall before turning east, maintaining additional lateral separation throughout the exit. Approach the Cyan Target Beacon from the west, inspect cyan using onboard RGB while ignoring purple, and stop approximately 0.42 m from cyan with zero obstacle contacts and wheel_guard maintained.

## Verified Rules & Physical Policies

## Student Execution Guidelines
1. Preserve the verified `plan.json` obstacle layout, narrow `obj_width_m`, `dock_standoff_m`, `grasp_policy`, and `release_policy` unless the live scenario objects have moved or changed.
2. Output one valid `dorobot.l2.plan/1` JSON block for `skill_orchestrator` to execute over Dora 1.1.0 Arrow IPC.
3. Never reference `/debug/*` or localhost URLs.
