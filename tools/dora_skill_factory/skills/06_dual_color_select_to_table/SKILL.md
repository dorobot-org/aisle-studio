# Frozen L2 Skill: 06_dual_color_select_to_table — Multi-Color Selective Pick-and-Place: Green Cube to Table (Red & Blue Distractors)

- **Teacher Agent**: `codex` (solved on round 3)
- **Gate Verification**: 1/1 (100%, tier=`scene-verified`, perturb=±0.000m / ±0.0°)
- **Runtime Graph**: Dora 1.1.0 L2 (`perception=rust`, `target=sim`)

## Task Instruction
Use only onboard RGB perception and Dora motion primitives to locate the Green Cube. Align it within the left-arm grasp zone at x [0.292, 0.328] m and y [0.152, 0.188] m. Grasp the Green Cube and verify carry using left wrist RGB. Turn toward +Y, detect the Wood Table edge using head RGB, align perpendicular to the edge, and dock at 0.365 m standoff. Cradle-place the Green Cube onto the tabletop while maintaining elevated wrist housing and finger clearance during extension, release, tip-off, and withdrawal. Leave the Red Cube and Blue Cube completely untouched. Maintain zero robot-table contacts and upright wheel support throughout.

## Verified Rules & Physical Policies
1. `green` (Green Cube) -> `Place` on `Wood Table @ [0.22, 0.98] h=0.440m yaw=90° standoff=0.365m` | narrow_w=0.040m h=0.040m slot_offset=0.000m
   - `release_policy`: {"extend_joints":[-0.2,-2.72,1.18,0.72,1.55],"release_joints":[1.18,0.85,0.0],"tip_off_joints":[1.18,0.95],"nav_clearance_m":0.25}

## Student Execution Guidelines
1. Preserve the verified `plan.json` obstacle layout, narrow `obj_width_m`, `dock_standoff_m`, `grasp_policy`, and `release_policy` unless the live scenario objects have moved or changed.
2. Output one valid `dorobot.l2.plan/1` JSON block for `skill_orchestrator` to execute over Dora 1.1.0 Arrow IPC.
3. Never reference `/debug/*` or localhost URLs.
