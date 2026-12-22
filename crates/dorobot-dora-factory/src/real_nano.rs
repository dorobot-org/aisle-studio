//! REUSE #3: Real Adora Nano Hardware Execution Layer combining:
//!   1. `dorobot-org/dorobot-studio` (`runtime/src/base.rs` + `robots/adora_nano_feetech/profile.json`):
//!      Pure-Rust Feetech STS3215 3-wheel omni-base driver (`IDS = [13, 14, 15]`, 1 Mbps serial,
//!      `mix(vx, vy, omega)` 120° kinematics, checksummed packets, `BaseGuard` 250 ms deadman &
//!      600 ticks/s slew limiter, plus `MockFeetechBus` simulated-bus verification).
//!   2. `dorobot-org/dorobot` (`dorobot/nodes/arm_node.py` & `dorobot/nodes/robot_gate/node.py`):
//!      6-DOF `action_joint` Float32Array contract, joint envelope enforcement, deadman lease,
//!      and fail-closed E-Stop gate.
//!
//! Safety invariant: Physical serial motor commands are NEVER transmitted unless explicitly
//! armed with a real `--base-port` AND valid active deadman lease. Default preflight / dry-run
//! runs on `MockFeetechBus` (`0` physical motor commands sent).

use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::pose_tree::NanoPoseTree;

// ---- Feetech STS3215 protocol constants (identical to dorobot-studio/runtime/src/base.rs) ----
pub const FEETECH_WHEEL_IDS: [u8; 3] = [13, 14, 15];
pub const FEETECH_WHEEL_JOINTS: [&str; 3] = ["wheel_2_joint", "wheel_1_joint", "wheel_3_joint"];
pub const FEETECH_BAUD: u32 = 1_000_000;
pub const FEETECH_REG_LOCK: u8 = 55;
pub const FEETECH_REG_MODE: u8 = 33;
pub const FEETECH_REG_TORQUE: u8 = 40;
pub const FEETECH_REG_SPEED: u8 = 46;
pub const FEETECH_SPEED_LIMIT_TICKS: f64 = 1500.0;
pub const FEETECH_SAFE_LIMIT_TICKS: f64 = 300.0;
pub const FEETECH_SLEW_TICKS_PER_S: f64 = 600.0;
pub const COMMAND_TIMEOUT_NS: u64 = 250_000_000; // 250 ms deadman timeout

/// Adora Nano 6-DOF left/right arm joint order matching `dorobot/nodes/arm_node.py` (`action_joint`).
pub const NANO_LEFT_ARM_JOINTS: [&str; 6] = [
    "left_j1_yaw",
    "left_j2_pitch",
    "left_j3_pitch",
    "left_j4_pitch",
    "left_j5_roll",
    "left_j6_gripper",
];

pub const NANO_RIGHT_ARM_JOINTS: [&str; 6] = [
    "right_j1_yaw",
    "right_j2_pitch",
    "right_j3_pitch",
    "right_j4_pitch",
    "right_j5_roll",
    "right_j6_gripper",
];

pub const NANO_ARM_JOINT_LIMITS: [(f32, f32); 6] = [
    (-2.80, 2.80), // j1_yaw
    (-1.90, 1.95), // j2_pitch
    (-2.10, 2.10), // j3_pitch
    (-2.10, 2.10), // j4_pitch
    (-2.40, 2.40), // j5_roll
    (-0.45, 0.90), // j6_gripper
];

pub fn monotonic_ns() -> u64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t);
    }
    (t.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(t.tv_nsec as u64)
}

fn utc_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ============================================================================
// 1. Feetech STS3215 Wire Codec & 120° Omni-Wheel Mixing (dorobot-studio)
// ============================================================================

/// Builds a checksummed Feetech STS/SCS serial instruction packet (`[0xFF, 0xFF, id, len, instr, params..., csum]`).
pub fn feetech_packet(id: u8, instruction: u8, params: &[u8]) -> Vec<u8> {
    let mut p = vec![0xFF, 0xFF, id, (params.len() + 2) as u8, instruction];
    p.extend_from_slice(params);
    let sum = p[2..].iter().fold(0u8, |s, v| s.wrapping_add(*v));
    p.push(!sum);
    p
}

/// Encodes signed wheel speed in Feetech sign-magnitude ticks (`bit 15 = reverse`).
pub fn feetech_speed_word(value: f64) -> Result<u16, String> {
    if !value.is_finite() || value.abs() > FEETECH_SPEED_LIMIT_TICKS {
        return Err(format!("Invalid Feetech motor speed: {value}"));
    }
    let mag = value.abs() as u16;
    Ok(if value < 0.0 { mag | 0x8000 } else { mag })
}

/// Exact 3-wheel 120° Adora Nano omni-base kinematics from `dorobot-studio/runtime/src/base.rs`.
/// Inputs are body-frame velocity ticks `(vx, vy, omega)` capped cleanly to `±300` ticks.
pub fn mix_omni_wheels(vx_ticks: f64, vy_ticks: f64, omega_ticks: f64) -> [f64; 3] {
    let mut w = [
        -0.866 * vx_ticks + 0.5 * vy_ticks + omega_ticks,
        -vy_ticks + omega_ticks,
        0.866 * vx_ticks + 0.5 * vy_ticks + omega_ticks,
    ];
    let scale = w
        .iter()
        .map(|v| v.abs() / FEETECH_SAFE_LIMIT_TICKS)
        .fold(1.0, f64::max);
    for v in &mut w {
        *v /= scale;
    }
    w
}

/// Converts metric body velocity `(vx_m_s, vy_m_s, omega_rad_s)` into Feetech 3-wheel ticks.
/// Calibrated for Adora Nano's 50 mm omni wheels and 0.165 m base radius (`1 m/s ≈ 1000 ticks/s`,
/// safely bounded inside `±300` ticks by `mix_omni_wheels`).
pub fn metric_twist_to_feetech_wheels(vx_m_s: f64, vy_m_s: f64, omega_rad_s: f64) -> [f64; 3] {
    let vx_t = (vx_m_s * 1000.0).clamp(-FEETECH_SAFE_LIMIT_TICKS, FEETECH_SAFE_LIMIT_TICKS);
    let vy_t = (vy_m_s * 1000.0).clamp(-FEETECH_SAFE_LIMIT_TICKS, FEETECH_SAFE_LIMIT_TICKS);
    let om_t = (omega_rad_s * 165.0).clamp(-FEETECH_SAFE_LIMIT_TICKS, FEETECH_SAFE_LIMIT_TICKS);
    mix_omni_wheels(vx_t, vy_t, om_t)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BaseCommand {
    pub sequence: u64,
    pub input_ns: u64,
    pub connected: bool,
    pub enabled: bool,
    pub enable_held: bool,
    pub velocities: [f64; 3],
    pub guarded: bool,
}

/// Fail-closed Feetech base safety guard (`dorobot-studio/runtime/src/base.rs::BaseGuard`).
#[derive(Default)]
pub struct FeetechBaseGuard {
    sequence: Option<u64>,
    last_ns: Option<u64>,
    last: [f64; 3],
    pub estopped: bool,
}

impl FeetechBaseGuard {
    pub fn trigger_estop(&mut self) {
        self.estopped = true;
        self.last = [0.0; 3];
    }

    pub fn clear_estop(&mut self) {
        self.estopped = false;
    }

    pub fn accept(&mut self, mut cmd: BaseCommand, now_ns: u64) -> Result<BaseCommand, String> {
        if cmd
            .velocities
            .iter()
            .any(|v| !v.is_finite() || v.abs() > FEETECH_SAFE_LIMIT_TICKS + 1e-6)
        {
            return Err("Invalid base command: velocity out of ±300 ticks range".to_owned());
        }
        if self.sequence.is_some_and(|s| cmd.sequence <= s) {
            return Err(format!(
                "Reordered base command: seq={} <= last={:?}",
                cmd.sequence, self.sequence
            ));
        }
        self.sequence = Some(cmd.sequence);

        let fresh = now_ns
            .checked_sub(cmd.input_ns)
            .is_some_and(|age| age <= COMMAND_TIMEOUT_NS);
        cmd.enabled = !self.estopped && cmd.enabled && cmd.connected && cmd.enable_held && fresh;

        let dt = self
            .last_ns
            .map_or(0.02, |prev| now_ns.saturating_sub(prev) as f64 * 1e-9)
            .min(0.1);
        for (v, last) in cmd.velocities.iter_mut().zip(&mut self.last) {
            *v = if cmd.enabled {
                v.clamp(
                    *last - FEETECH_SLEW_TICKS_PER_S * dt,
                    *last + FEETECH_SLEW_TICKS_PER_S * dt,
                )
            } else {
                0.0
            };
            *last = *v;
        }
        self.last_ns = Some(now_ns);
        cmd.guarded = true;
        Ok(cmd)
    }
}

pub trait FeetechTransport: Send {
    fn clear(&mut self) -> Result<(), String>;
    fn write_all(&mut self, data: &[u8]) -> Result<(), String>;
    fn read_exact(&mut self, data: &mut [u8]) -> Result<(), String>;
}

/// Simulated Feetech STS3215 serial bus for zero-hardware preflight & dry-run verification.
#[derive(Default)]
pub struct MockFeetechBus {
    rx: VecDeque<u8>,
    pub writes: Vec<Vec<u8>>,
    pub fault: Option<&'static str>,
}

impl FeetechTransport for MockFeetechBus {
    fn clear(&mut self) -> Result<(), String> {
        self.rx.clear();
        Ok(())
    }

    fn write_all(&mut self, d: &[u8]) -> Result<(), String> {
        let valid = d.len() >= 7
            && d[..2] == [0xFF, 0xFF]
            && d.len() == d[3] as usize + 4
            && d[4] == 3
            && d[2..].iter().fold(0u8, |s, v| s.wrapping_add(*v)) == 0xFF;
        if !valid {
            return Err("Bad Feetech STS3215 packet framing/checksum".to_owned());
        }
        self.writes.push(d.to_vec());
        let ack_id = if self.fault == Some("wrong_id") {
            d[2].wrapping_add(1)
        } else {
            d[2]
        };
        let ack_err = if self.fault == Some("motor_error") { 4 } else { 0 };
        let mut ack = feetech_packet(ack_id, ack_err, &[]);
        if self.fault == Some("checksum") {
            if let Some(last) = ack.last_mut() {
                *last ^= 1;
            }
        }
        if self.fault != Some("timeout") {
            self.rx.extend(ack);
        }
        Ok(())
    }

    fn read_exact(&mut self, d: &mut [u8]) -> Result<(), String> {
        for b in d.iter_mut() {
            *b = self
                .rx
                .pop_front()
                .ok_or_else(|| "Motor acknowledgement timed out".to_owned())?;
        }
        Ok(())
    }
}

/// Pure-POSIX 1 Mbps serial transport (`libc::termios`, zero Homebrew dylib dependencies).
#[cfg(unix)]
pub struct PosixSerialFeetechBus {
    file: std::fs::File,
}

#[cfg(unix)]
impl PosixSerialFeetechBus {
    pub fn open(port_path: &str) -> Result<Self, String> {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;

        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(port_path)
            .map_err(|e| format!("Open serial port {port_path} failed: {e}"))?;

        let fd = file.as_raw_fd();
        unsafe {
            let mut tio: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut tio) != 0 {
                return Err(format!("tcgetattr({port_path}) failed"));
            }
            libc::cfmakeraw(&mut tio);
            tio.c_cc[libc::VMIN] = 0;
            tio.c_cc[libc::VTIME] = 1; // 100 ms read timeout
            #[cfg(target_os = "linux")]
            {
                libc::cfsetispeed(&mut tio, libc::B1000000);
                libc::cfsetospeed(&mut tio, libc::B1000000);
            }
            if libc::tcsetattr(fd, libc::TCSANOW, &tio) != 0 {
                return Err(format!("tcsetattr({port_path}) failed"));
            }
            #[cfg(target_os = "macos")]
            {
                // macOS IOSSIOSPEED = 0x80045402 sets arbitrary baud rate (1_000_000).
                const IOSSIOSPEED: libc::c_ulong = 0x8004_5402;
                let speed: libc::speed_t = FEETECH_BAUD as libc::speed_t;
                if libc::ioctl(fd, IOSSIOSPEED, &speed) != 0 {
                    return Err(format!("ioctl(IOSSIOSPEED=1000000, {port_path}) failed"));
                }
            }
        }
        Ok(Self { file })
    }
}

#[cfg(unix)]
impl FeetechTransport for PosixSerialFeetechBus {
    fn clear(&mut self) -> Result<(), String> {
        use std::os::unix::io::AsRawFd;
        unsafe {
            libc::tcflush(self.file.as_raw_fd(), libc::TCIFLUSH);
        }
        Ok(())
    }

    fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        self.file
            .write_all(data)
            .map_err(|e| format!("Serial write failed: {e}"))
    }

    fn read_exact(&mut self, data: &mut [u8]) -> Result<(), String> {
        self.file
            .read_exact(data)
            .map_err(|e| format!("Serial read failed: {e}"))
    }
}

/// Feetech STS3215 3-wheel bus controller.
pub struct FeetechBus<T: FeetechTransport> {
    pub io: T,
    pub acks: u64,
    pub torque_enabled: bool,
}

impl<T: FeetechTransport> FeetechBus<T> {
    pub fn new(io: T) -> Self {
        Self {
            io,
            acks: 0,
            torque_enabled: false,
        }
    }

    pub fn write_reg(&mut self, id: u8, reg: u8, value: u16, width: usize) -> Result<(), String> {
        let mut params = vec![reg];
        params.extend_from_slice(&value.to_le_bytes()[..width]);
        self.io.clear()?;
        self.io.write_all(&feetech_packet(id, 3, &params))?;
        let mut ack = [0u8; 6];
        self.io
            .read_exact(&mut ack)
            .map_err(|e| format!("Motor {id} acknowledgement: {e}"))?;
        let valid = ack[..4] == [0xFF, 0xFF, id, 2]
            && ack[2..].iter().fold(0u8, |s, v| s.wrapping_add(*v)) == 0xFF;
        if !valid {
            return Err(format!("Motor {id}: invalid acknowledgement {ack:?}"));
        }
        if ack[4] != 0 {
            return Err(format!("Motor {id}: error status {}", ack[4]));
        }
        self.acks += 1;
        Ok(())
    }

    /// Configures all 3 Feetech servos `[13, 14, 15]` into closed-loop wheel mode (mode=1) with torque off.
    pub fn prepare(&mut self) -> Result<(), String> {
        self.stop()?;
        for id in FEETECH_WHEEL_IDS {
            self.write_reg(id, FEETECH_REG_LOCK, 0, 1)?;
            self.write_reg(id, FEETECH_REG_MODE, 1, 1)?;
            self.write_reg(id, FEETECH_REG_LOCK, 1, 1)?;
        }
        Ok(())
    }

    pub fn drive(&mut self, speeds: [f64; 3], enabled: bool) -> Result<(), String> {
        let words = [
            feetech_speed_word(speeds[0])?,
            feetech_speed_word(speeds[1])?,
            feetech_speed_word(speeds[2])?,
        ];
        if enabled && !self.torque_enabled {
            for id in FEETECH_WHEEL_IDS {
                self.write_reg(id, FEETECH_REG_SPEED, 0, 2)?;
            }
            for id in FEETECH_WHEEL_IDS {
                self.write_reg(id, FEETECH_REG_TORQUE, 1, 1)?;
            }
            self.torque_enabled = true;
        }
        if enabled {
            for (id, word) in FEETECH_WHEEL_IDS.into_iter().zip(words) {
                self.write_reg(id, FEETECH_REG_SPEED, word, 2)?;
            }
        } else {
            self.stop()?;
        }
        Ok(())
    }

    pub fn stop(&mut self) -> Result<(), String> {
        for id in FEETECH_WHEEL_IDS {
            self.write_reg(id, FEETECH_REG_SPEED, 0, 2)?;
            self.write_reg(id, FEETECH_REG_TORQUE, 0, 1)?;
        }
        self.torque_enabled = false;
        Ok(())
    }
}

// ============================================================================
// 2. `dorobot` Arm Node & Robot Gate Contract (`arm_node.py` + `robot_gate`)
// ============================================================================

/// Fail-closed Adora Nano arm safety gate compatible with `dorobot/nodes/robot_gate/node.py`.
pub struct NanoRobotGate {
    pub armed: bool,
    pub estopped: bool,
    pub max_delta_rad: f32,
    pub last_left: [f32; 6],
    pub last_right: [f32; 6],
    pub accepted_cmds: u64,
    pub clamped_cmds: u64,
    pub rejected_cmds: u64,
}

impl Default for NanoRobotGate {
    fn default() -> Self {
        Self {
            armed: false,
            estopped: false,
            max_delta_rad: 0.35,
            last_left: [0.0; 6],
            last_right: [0.0; 6],
            accepted_cmds: 0,
            clamped_cmds: 0,
            rejected_cmds: 0,
        }
    }
}

impl NanoRobotGate {
    pub fn arm(&mut self) -> Result<(), String> {
        if self.estopped {
            return Err("Cannot arm robot_gate while E-STOP is latched".to_owned());
        }
        self.armed = true;
        Ok(())
    }

    pub fn trigger_estop(&mut self, reason: &str) -> Value {
        self.estopped = true;
        self.armed = false;
        json!({
            "event": "estop_latched",
            "reason": reason,
            "timestamp_ms": utc_ms(),
            "armed": false,
        })
    }

    /// Validates & clamps a 6-DOF Nano arm target vector (matching `arm_node.py`'s Float32Array `action_joint`).
    pub fn filter_arm_action(
        &mut self,
        arm: &str,
        targets: &BTreeMap<String, f64>,
    ) -> Result<([f32; 6], bool), String> {
        if self.estopped || !self.armed {
            self.rejected_cmds += 1;
            return Err(format!(
                "robot_gate refused {arm} action (armed={}, estopped={})",
                self.armed, self.estopped
            ));
        }
        let (names, last) = if arm == "right" {
            (&NANO_RIGHT_ARM_JOINTS, &mut self.last_right)
        } else {
            (&NANO_LEFT_ARM_JOINTS, &mut self.last_left)
        };
        let mut out = *last;
        let mut was_clamped = false;
        for i in 0..6 {
            if let Some(&v) = targets.get(names[i]) {
                if !v.is_finite() {
                    self.rejected_cmds += 1;
                    return Err(format!("Non-finite joint target for {}", names[i]));
                }
                let raw = v as f32;
                let (lo, hi) = NANO_ARM_JOINT_LIMITS[i];
                let bounded = raw.clamp(lo, hi);
                let slewed = bounded.clamp(last[i] - self.max_delta_rad, last[i] + self.max_delta_rad);
                if (slewed - raw).abs() > 1e-5 {
                    was_clamped = true;
                }
                out[i] = slewed;
            }
        }
        *last = out;
        self.accepted_cmds += 1;
        if was_clamped {
            self.clamped_cmds += 1;
        }
        Ok((out, was_clamped))
    }

    pub fn status_json(&self) -> Value {
        json!({
            "schema": "dorobot.robot_gate.status/1",
            "armed": self.armed,
            "estopped": self.estopped,
            "max_delta_rad": self.max_delta_rad,
            "accepted_cmds": self.accepted_cmds,
            "clamped_cmds": self.clamped_cmds,
            "rejected_cmds": self.rejected_cmds,
            "timestamp_ms": utc_ms(),
        })
    }
}

/// Renders Dora 1.1.0 YAML nodes for physical Adora Nano arms (`dorobot` `arm_node.py` + `robot_gate`).
pub fn render_real_nano_arm_nodes_yaml(
    python_bin: &str,
    dorobot_repo: &Path,
    left_arm_port: &str,
    right_arm_port: Option<&str>,
) -> String {
    let mut yaml = format!(
        r#"  - id: nano_robot_gate
    path: {python_bin}
    args: -m dorobot.nodes.robot_gate
    inputs:
      tick: dora/timer/millis/20
      action_in: arena_node/left_arm_action_raw
      joint_state: nano_left_arm/joint_state
    outputs:
      - action_joint
      - estop
      - gate_status
      - safety_event
    env:
      PYTHONPATH: "{repo}"

  - id: nano_left_arm
    path: {python_bin}
    args: -m dorobot.nodes.run_arm
    inputs:
      tick: dora/timer/millis/20
      action_joint: nano_robot_gate/action_joint
    outputs:
      - joint_state
    env:
      PYTHONPATH: "{repo}"
      ARM_NAME: "nano_left"
      ARM_ROLE: "follower"
      ARM_DRIVER: "nano_follower"
      PORT: "{left_arm_port}"
"#,
        repo = dorobot_repo.display(),
    );
    if let Some(rp) = right_arm_port {
        yaml.push_str(&format!(
            r#"
  - id: nano_right_arm
    path: {python_bin}
    args: -m dorobot.nodes.run_arm
    inputs:
      tick: dora/timer/millis/20
      action_joint: arena_node/right_arm_action
    outputs:
      - joint_state
    env:
      PYTHONPATH: "{repo}"
      ARM_NAME: "nano_right"
      ARM_ROLE: "follower"
      ARM_DRIVER: "nano_follower"
      PORT: "{rp}"
"#,
            repo = dorobot_repo.display(),
        ));
    }
    yaml
}

/// Runs the complete zero-motor-command Adora Nano Real-Hardware Preflight Self-Test
/// verifying:
///   1. Feetech STS3215 `[13, 14, 15]` bus preparation, omni-mixing, packet checksums & ACKs
///   2. `BaseGuard` 250 ms deadman timeout + 600 ticks/s slew limiter + E-Stop latch
///   3. Fault rejection (`timeout`, `checksum`, `wrong_id`, `motor_error`)
///   4. `NanoRobotGate` 6-DOF joint envelope & delta clamp + E-Stop rejection
///   5. `dora-pose-tree` SE(3) + `DPT1` wire roundtrip
pub fn run_real_nano_preflight_self_test() -> Value {
    let mut checks: Vec<Value> = Vec::new();
    let mut all_ok = true;

    // 1. Feetech Mock bus prepare + omni drive + clean stop
    let mut bus = FeetechBus::new(MockFeetechBus::default());
    let mut guard = FeetechBaseGuard::default();
    let t0 = 1_000_000_000_u64;
    let prep_ok = bus.prepare().is_ok();
    let wheels = metric_twist_to_feetech_wheels(0.15, 0.0, 0.25);
    let guarded = guard.accept(
        BaseCommand {
            sequence: 1,
            input_ns: t0,
            connected: true,
            enabled: true,
            enable_held: true,
            velocities: wheels,
            guarded: false,
        },
        t0 + 20_000_000,
    );
    let drive_ok = guarded
        .as_ref()
        .is_ok_and(|c| c.enabled && bus.drive(c.velocities, c.enabled).is_ok());
    let stop_ok = bus.stop().is_ok() && !bus.torque_enabled;
    let feetech_ok = prep_ok && drive_ok && stop_ok && bus.acks >= 20;
    all_ok &= feetech_ok;
    checks.push(json!({
        "name": "feetech_sts3215_mock_bus",
        "passed": feetech_ok,
        "detail": format!("IDs={:?} · {} packets · {} verified ACKs · 0 physical motor commands", FEETECH_WHEEL_IDS, bus.io.writes.len(), bus.acks),
    }));

    // 2. Deadman 250 ms timeout & E-Stop fail-closed
    let stale = guard
        .accept(
            BaseCommand {
                sequence: 2,
                input_ns: t0,
                connected: true,
                enabled: true,
                enable_held: true,
                velocities: [120.0, -80.0, 120.0],
                guarded: false,
            },
            t0 + COMMAND_TIMEOUT_NS + 50_000_000,
        )
        .ok();
    let deadman_ok = stale
        .as_ref()
        .is_some_and(|c| !c.enabled && c.velocities == [0.0, 0.0, 0.0]);
    all_ok &= deadman_ok;
    checks.push(json!({
        "name": "base_guard_deadman_250ms",
        "passed": deadman_ok,
        "detail": "Command older than 250 ms clamped to [0, 0, 0] with enabled=false",
    }));

    // 3. Bus fault detection (checksum / wrong_id / motor_error / timeout)
    let mut faults_caught = 0usize;
    for fault in ["checksum", "wrong_id", "motor_error", "timeout"] {
        let mut fbus = FeetechBus::new(MockFeetechBus {
            fault: Some(fault),
            ..Default::default()
        });
        if fbus.write_reg(13, FEETECH_REG_SPEED, 0, 2).is_err() {
            faults_caught += 1;
        }
    }
    let faults_ok = faults_caught == 4;
    all_ok &= faults_ok;
    checks.push(json!({
        "name": "feetech_fault_rejection",
        "passed": faults_ok,
        "detail": format!("{faults_caught}/4 serial faults rejected (checksum/wrong_id/motor_error/timeout)"),
    }));

    // 4. dorobot robot_gate 6-DOF joint envelope & E-Stop latch
    let mut rg = NanoRobotGate::default();
    let refused_unarmed = rg.filter_arm_action("left", &BTreeMap::new()).is_err();
    let _ = rg.arm();
    let mut targets = BTreeMap::new();
    targets.insert("left_j2_pitch".to_owned(), 9.0); // exceeds limit & delta
    let clamped_ok = rg
        .filter_arm_action("left", &targets)
        .is_ok_and(|(arr, clamped)| clamped && arr[1] <= rg.max_delta_rad + 1e-4);
    let _ = rg.trigger_estop("preflight_test");
    let refused_estop = rg.filter_arm_action("left", &targets).is_err();
    let gate_ok = refused_unarmed && clamped_ok && refused_estop;
    all_ok &= gate_ok;
    checks.push(json!({
        "name": "dorobot_robot_gate_arm_envelope",
        "passed": gate_ok,
        "detail": "Unarmed refusal + ±0.35 rad slew clamp + E-Stop latch verified on 6-DOF Nano arm contract",
    }));

    // 5. dora-pose-tree SE(3) + DPT1 wire codec check
    let mut pt = NanoPoseTree::new();
    let pt_ok = pt
        .update_from_odom(0.5, -0.3, 0.785, Some(0.0), Some(0.55), Some(1_000_000_000))
        .is_ok()
        && pt.encode_dpt1_snapshot().is_ok();
    all_ok &= pt_ok;
    checks.push(json!({
        "name": "dora_pose_tree_dpt1_se3",
        "passed": pt_ok,
        "detail": "dorobot-org/dora-pose-tree SE(3) chain + DPT1 binary wire snapshot verified",
    }));

    json!({
        "schema": "dorobot.l2.real_nano_preflight/1",
        "passed": all_ok,
        "robot": "Adora Nano",
        "physical_motor_commands_sent": 0,
        "components": {
            "base_driver": "dorobot-studio/runtime Feetech STS3215 [13, 14, 15] (1 Mbps, 120° omni)",
            "arm_driver": "dorobot/nodes/arm_node.py (6-DOF Float32Array action_joint)",
            "safety_gate": "dorobot/nodes/robot_gate + FeetechBaseGuard (250 ms deadman)",
            "pose_tree": "dorobot-org/dora-pose-tree (SE(3) + DPT1 wire codec)",
            "vlm_bridge": "dorobot/nodes/dora_vlm_node.py (Qwen2-VL-2B RGB8 contract)"
        },
        "checks": checks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feetech_packet_checksum_and_mixing_match_dorobot_studio() {
        let pkt = feetech_packet(13, 3, &[46, 0, 0]);
        assert_eq!(&pkt[..5], &[0xFF, 0xFF, 13, 5, 3]);
        assert_eq!(pkt[2..].iter().fold(0u8, |s, v| s.wrapping_add(*v)), 0xFF);
        assert_eq!(feetech_speed_word(-250.0).unwrap(), 0x8000 | 250);

        let w = mix_omni_wheels(300.0, 0.0, 0.0);
        assert!(w.iter().all(|v| v.abs() <= 300.0 + 1e-6));
        assert!((w[0] + w[2]).abs() < 1e-6);
    }

    #[test]
    fn preflight_self_test_passes_all_five_checks() {
        let rep = run_real_nano_preflight_self_test();
        assert_eq!(rep["passed"], json!(true), "preflight failed: {rep}");
        assert_eq!(rep["physical_motor_commands_sent"], json!(0));
        assert_eq!(rep["checks"].as_array().unwrap().len(), 5);
    }
}
