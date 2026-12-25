# Frozen Skill: tidybot_10_bimanual_tshirt_fold — 双臂叠衣 · 3件儿童T恤整理入干净区（MuJoCo 3.11）

- **Runtime Engine**: `mujoco` (`tools/mujoco_sim_server/bimanual_tshirt_fold_runner.py`, port `:8767`)
- **Verification**: ALL 8/8 STRICT CHECKS PASS (`ticks=13147`, `sim_time=131.47s`, `contacts=0`, `peak_tilt=0.00 deg`)
- **Garment Metrics (Verified)**:
  1. `Sky Kids T-Shirt`: `flat=84.3%`, `flip_coh=0.99`, `iou=0.83`, `area=0.32`, `aspect=0.82`, `z95=1.1cm`, Clean Zone `100%`
  2. `Coral Kids T-Shirt`: `flat=92.9%`, `flip_coh=0.95`, `iou=0.90`, `area=0.34`, `aspect=0.82`, `z95=0.6cm`, Clean Zone `100%`
  3. `Lemon Kids T-Shirt`: `flat=97.8%`, `flip_coh=1.00`, `iou=0.89`, `area=0.33`, `aspect=0.82`, `z95=0.0cm`, Clean Zone `100%`

## Operating Sequence
1. Bimanual shoulder lift & gravity drape-flat in Folding Zone (`area_ratio >= 0.85`).
2. 2-point bimanual left sleeve + left third fold (`yaw = -28 deg`).
3. 2-point bimanual right sleeve + right third fold (`yaw = +28 deg`).
4. 2-corner bottom-hem to collar square fold (`yaw = 0 deg`) + flat-palm crease press (`conaffinity=9`).
5. Wide dual-palm push (`roll = pi/2`) into assigned Clean Zone slot (`y = -1.04, -0.78, -0.52`).
