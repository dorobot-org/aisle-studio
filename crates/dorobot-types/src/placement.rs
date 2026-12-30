//! Geometry shared between Nexus and the independent panel verifier.

/// TidyBot uses the simulator's default six-metre navigation square.
pub fn in_workspace([x, y, z]: [f64; 3]) -> bool {
    x.abs() <= 3.0 && y.abs() <= 3.0 && z.is_finite() && z >= -0.05
}

pub fn displacement(start: [f64; 3], end: [f64; 3]) -> f64 {
    (end[0] - start[0])
        .hypot(end[1] - start[1])
        .hypot(end[2] - start[2])
}

/// Thickness of the boards used to construct the physical bookshelf.
pub fn board_thickness(width: f64, depth: f64) -> f64 {
    (width.min(depth) * 0.065).clamp(0.020, 0.036)
}

/// Distance from the bottom of the object to the specified shelf's support
/// plane. The board is inset between the two side panels and the back panel.
pub fn shelf_gap(
    tier: &str,
    base: [f64; 3],
    [width, depth, height]: [f64; 3],
    yaw_deg: f64,
    center: [f64; 3],
    object_height: f64,
) -> Option<f64> {
    let (s, c) = yaw_deg.to_radians().sin_cos();
    let dx = center[0] - base[0];
    let dy = center[1] - base[1];
    let x = c * dx + s * dy;
    let y = c * dy - s * dx;
    let t = board_thickness(width, depth);
    let (top, inset) = match tier {
        "bottom" => (0.015 + t, t),
        "middle" => ((height + t) * 0.5, t),
        "top" => (height, 0.0),
        _ => return None,
    };
    let on_board = x.abs() <= width * 0.5 - inset && y >= -depth * 0.5 + inset && y <= depth * 0.5;
    let gap = center[2] - object_height * 0.5 - (base[2] + top);
    (on_board && in_workspace(center) && object_height > 0.0 && gap.is_finite()).then_some(gap)
}

/// The rounded tool colliders and mesh origins differ by up to a centimetre.
pub const SHELF_TOLERANCE_M: f64 = 0.012;
