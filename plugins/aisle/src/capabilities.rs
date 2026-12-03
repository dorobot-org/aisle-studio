use dorobot_studio_core::api::aisle::Robot;
use serde_json::Value;
use std::path::Path;

/// Typed capability descriptor for a supported robot platform so generic UI
/// pages avoid ad-hoc robot identity branches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RobotCapabilities {
    pub supports_onboard_rgb: bool,
    pub supports_camera_calibration: bool,
    pub supports_turned_stance: bool,
    pub supports_grasp_training: bool,
    pub supports_reach_training: bool,
    pub calibration_note: &'static str,
    pub camera_mounts: &'static [(&'static str, &'static str)],
}

const NANO_CAMERAS: &[(&str, &str)] = &[
    ("head", "Head"),
    ("left_wrist", "Left wrist"),
    ("right_wrist", "Right wrist"),
];

impl RobotCapabilities {
    pub(crate) fn for_robot(robot: Robot) -> Self {
        match robot {
            Robot::Nano => Self {
                supports_onboard_rgb: true,
                supports_camera_calibration: true,
                supports_turned_stance: false,
                supports_grasp_training: true,
                supports_reach_training: false,
                calibration_note: "",
                camera_mounts: NANO_CAMERAS,
            },
            Robot::G1 => Self {
                supports_onboard_rgb: false,
                supports_camera_calibration: false,
                supports_turned_stance: true,
                supports_grasp_training: false,
                supports_reach_training: true,
                calibration_note: "Standing reach uses joint encoders and the IMU. Check telemetry in Hardware preflight.",
                camera_mounts: &[],
            },
        }
    }
}

/// Shared worker registry loader backed by `DOROBOT_AISLE_WORKERS`, used by
/// both Run -> Simulation's remote worker drawer and Run -> Experiments.
pub(crate) fn registered_worker_aliases() -> Result<Vec<String>, String> {
    let mut aliases = vec!["local".to_string()];
    if let Some(path) = std::env::var_os("DOROBOT_AISLE_WORKERS") {
        let bytes = std::fs::read(Path::new(&path))
            .map_err(|e| format!("Cannot open worker registry: {e}"))?;
        let data: Value = serde_json::from_slice(&bytes)
            .map_err(|e| format!("Cannot parse worker registry: {e}"))?;
        aliases.extend(
            data.as_object()
                .ok_or("Invalid worker registry")?
                .keys()
                .filter(|n| *n != "local")
                .cloned(),
        );
    }
    Ok(aliases)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nano_capabilities_enable_cameras_and_grasp_training() {
        let caps = RobotCapabilities::for_robot(Robot::Nano);
        assert!(caps.supports_onboard_rgb);
        assert!(caps.supports_camera_calibration);
        assert!(caps.supports_grasp_training);
        assert!(!caps.supports_turned_stance);
        assert!(!caps.supports_reach_training);
        assert_eq!(caps.camera_mounts.len(), 3);
    }

    #[test]
    fn g1_capabilities_enable_stance_and_reach_training() {
        let caps = RobotCapabilities::for_robot(Robot::G1);
        assert!(!caps.supports_onboard_rgb);
        assert!(!caps.supports_camera_calibration);
        assert!(!caps.supports_grasp_training);
        assert!(caps.supports_turned_stance);
        assert!(caps.supports_reach_training);
        assert!(caps.camera_mounts.is_empty());
        assert!(!caps.calibration_note.is_empty());
    }
}
