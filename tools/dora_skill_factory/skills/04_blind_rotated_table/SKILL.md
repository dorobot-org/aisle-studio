# Frozen L2 Skill: 04_blind_rotated_table — Pure-RGB Blind Pick-and-Place onto a Rotated Wood Table (12 deg)

- **Teacher Agent**: `codex` (solved on round 3)
- **Gate Verification**: 2/3 (67%, tier=`gate-verified`, perturb=±0.020m / ±3.0°)
- **Runtime Graph**: Dora 1.1.0 L2 (`perception=rust`, `target=sim`)

## Task Instruction
Use the map priors for coarse navigation. Locate the Red Cube using onboard RGB and leave the Blue Cube untouched. Visually servo until the red cube center in base_link lies within x = [0.292, 0.328] m and y = [0.152, 0.188] m. Grasp at the observed center and lift into a supported cradle. Verify held_in_left_wrist on the red detection. If verification fails, return to observe_posture, reacquire the cube and retry. Scan in place in 30 degree increments until RGB reliably detects the wooden rim. Align perpendicular to its observed normal and dock at 0.395 m from the rim, maintaining at least 0.33 m clearance. Use the observed surface height, 0.445 m forward reach and 0.16 m lateral reach. Release the cube over the tabletop and lift the wrist housing clear of the rim before retracting.

## Verified Rules & Physical Policies
1. `red` (Red Cube) -> `Place` on `Wood Table @ [0.24, 0.98] h=0.440m yaw=102° standoff=0.395m` | narrow_w=0.040m h=0.040m slot_offset=0.000m
   - `release_policy`: {"extend_joints":[-0.2,-2.68,1.22,0.74,1.55],"release_joints":[1.2,0.85,0.0],"tip_off_joints":[1.16,0.89],"nav_clearance_m":0.25}

## Student Execution Guidelines
1. Preserve the verified `plan.json` obstacle layout, narrow `obj_width_m`, `dock_standoff_m`, `grasp_policy`, and `release_policy` unless the live scenario objects have moved or changed.
2. Output one valid `dorobot.l2.plan/1` JSON block for `skill_orchestrator` to execute over Dora 1.1.0 Arrow IPC.
3. Never reference `/debug/*` or localhost URLs.
