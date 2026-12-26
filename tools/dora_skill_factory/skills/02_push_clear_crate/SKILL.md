# Frozen L2 Skill: 02_push_clear_crate — Non-Graspable 12 cm Heavy Yellow Crate Pushing

- **Teacher Agent**: `codex` (solved on round 2)
- **Gate Verification**: 2/3 (67%, tier=`gate-verified`, perturb=±0.020m / ±3.0°)
- **Runtime Graph**: Dora 1.1.0 L2 (`perception=rust`, `target=sim`)

## Task Instruction
Stage west of the Yellow Crate with the paddle raised, then face east. Keep robot world Y at or below 0.25 m throughout and maintain zero contacts with the North Guide Wall. Perceive yellow with skill.perceive(&["yellow"], 0.04, &[("yellow", 0.10)], false, false). Inspect estimated_width_m against the 0.085 m jaw opening and push the 0.12 m crate. Record its initial world X from odometry and the fused base_xy. Before each sweep, align with skill.turn_to_yaw(0.0, 0.45), strafe to center the observed crate at base-frame Y = 0.03 m, and drive to base-frame X = 0.43 m. Stop and perceive again after alignment. Lower the paddle only with yaw settled at 0 degrees, crate X in [0.40, 0.45] m and crate Y in [-0.01, 0.06] m. If alignment has drifted, correct it with the paddle raised and recheck. Execute skill.push_sweep([0.33, 0.03, 0.055], 0.56, 0.09, 0.14). Retreat, return to observe posture, and perceive again. Transform the fresh base_xy using the current odometry pose. Finish when the crate has advanced at least 0.36 m in world X and lies inside X [1.00, 1.65] m and Y [-0.35, 0.35] m. If more eastward travel is required, realign from the updated crate position and repeat.

## Verified Rules & Physical Policies
1. `yellow` (Yellow Crate) -> `Push` on `none (push)` | narrow_w=0.120m h=0.100m slot_offset=0.000m

## Student Execution Guidelines
1. Preserve the verified `plan.json` obstacle layout, narrow `obj_width_m`, `dock_standoff_m`, `grasp_policy`, and `release_policy` unless the live scenario objects have moved or changed.
2. Output one valid `dorobot.l2.plan/1` JSON block for `skill_orchestrator` to execute over Dora 1.1.0 Arrow IPC.
3. Never reference `/debug/*` or localhost URLs.
