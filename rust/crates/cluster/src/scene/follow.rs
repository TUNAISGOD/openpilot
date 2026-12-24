use super::{lines::render_scene_forward_m, path::path_center_x, Color, MeshStrip, Vec3};
use crate::{config::PATH_HEIGHT_M, models::ClusterUiState};

/// The gap for the current speed, with or without a lead and in any cruise
/// state. A parked car keeps no gap.
#[must_use]
pub fn cruise_follow_distance_marker_m(state: &ClusterUiState) -> Option<f64> {
    if state.is_park_gear() {
        return None;
    }
    state
        .follow_gap
        .reference_gap_m(state.speed_kph / 3.6, state.cruise_gap)
}

fn marker_strip(
    center: f64,
    forward: f64,
    width: f64,
    half_forward: f64,
    height: f64,
    color: Color,
) -> MeshStrip {
    let radius = (width * 0.5).min(half_forward);
    let straight_half = width * 0.5 - radius;
    let mut left = Vec::with_capacity(11);
    let mut right = Vec::with_capacity(11);
    for index in 0..=10 {
        let offset = -half_forward + 2.0 * half_forward * f64::from(index) / 10.0;
        let cap = 0.0_f64.max(radius * radius - offset * offset).sqrt();
        let half_width = straight_half + cap;
        left.push(Vec3::new(center - half_width, forward + offset, height));
        right.push(Vec3::new(center + half_width, forward + offset, height));
    }
    MeshStrip::new(left, right, color)
}

/// Drawn at the reference gap even where a lead cuts the path short of it.
#[must_use]
pub fn follow_distance_marker_strips(state: &ClusterUiState, lane_width: f64) -> Vec<MeshStrip> {
    let Some(distance) = cruise_follow_distance_marker_m(state) else {
        return Vec::new();
    };
    let forward = render_scene_forward_m(distance, state);
    let center = path_center_x(state, lane_width, forward);
    vec![
        marker_strip(
            center,
            forward,
            1.8 + 0.07 * 2.0,
            0.26 + 0.07,
            PATH_HEIGHT_M + 0.116,
            [5, 9, 12, 230],
        ),
        marker_strip(
            center,
            forward,
            1.8,
            0.26,
            PATH_HEIGHT_M + 0.116 + 0.001,
            [255, 255, 255, 242],
        ),
    ]
}
