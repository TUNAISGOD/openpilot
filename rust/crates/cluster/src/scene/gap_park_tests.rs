//! The dynamic following-gap marker, and other vehicles hidden only in Park.
use super::{lines::render_scene_forward_m, ClusterScene, SceneBuilder, SceneStateKey};
use crate::{
    config::light_theme,
    models::{ClusterUiState, CruiseDisplayState, DetectedVehicle, ModelPathPoint, RadarPoint},
};
use openpilot_ui_core::follow_gap::GapSettings;

const CRUISE: [CruiseDisplayState; 3] = [
    CruiseDisplayState::Off,
    CruiseDisplayState::Paused,
    CruiseDisplayState::Engaged,
];

fn path(end_m: f64, lateral_m: f64) -> Vec<ModelPathPoint> {
    (0..=32)
        .map(|step| {
            let ratio = f64::from(step) / 32.0;
            ModelPathPoint {
                forward_m: end_m * ratio,
                lateral_m: lateral_m * ratio,
                ..ModelPathPoint::default()
            }
        })
        .collect()
}

/// The settings of the Tucson NX4.
const SETTINGS: GapSettings = GapSettings {
    stop_m: 4.0,
    times_s: [0.65, 1.0, 1.6, 2.4],
};

/// 72 km/h in Drive with cruise off and gap 3 of `SETTINGS`: a 36 m gap.
fn driving() -> ClusterUiState {
    ClusterUiState {
        onroad: true,
        gear_text: Some("D".into()),
        cruise_display_state: CruiseDisplayState::Off,
        speed_kph: 72.0,
        cruise_gap: Some(3),
        follow_gap: SETTINGS,
        model_path: path(100.0, 0.0),
        ..ClusterUiState::default()
    }
}

fn lead(distance_m: f64, relative_speed_mps: f64) -> DetectedVehicle {
    DetectedVehicle {
        label: "L1".into(),
        longitudinal_m: distance_m,
        source: "radarState".into(),
        relative_speed_mps: Some(relative_speed_mps),
        primary: true,
        radar_track_id: Some(1),
        ..DetectedVehicle::default()
    }
}

/// Drawn as a car in the next lane, or as a bare radar point further out.
fn corner_track(label: &str, lateral_m: f64) -> RadarPoint {
    RadarPoint {
        label: label.into(),
        longitudinal_m: 20.0,
        lateral_m,
        source: "cornerRadar".into(),
        relative_speed_mps: Some(1.0),
        absolute_speed_kph: Some(75.0),
        probability: Some(1.0),
        valid: Some(1),
        valid_count: Some(40),
        ..RadarPoint::default()
    }
}

fn build(state: &ClusterUiState) -> ClusterScene {
    SceneBuilder::default().build(state, false, &light_theme(), None)
}

/// Center of the white marker bar: across the road, then along it.
fn marker(state: &ClusterUiState) -> Option<(f64, f64)> {
    let scene = build(state);
    let bar = scene
        .planned_path
        .iter()
        .find(|strip| strip.color == [255, 255, 255, 242])?;
    let middle = bar.left.len() / 2;
    let (left, right) = (bar.left[middle], bar.right[middle]);
    Some((f64::midpoint(left.x, right.x), left.y))
}

fn assert_marker_at(state: &ClusterUiState, gap_m: f64) {
    let (_, forward) = marker(state).expect("marker");
    let expected = render_scene_forward_m(gap_m, state);
    assert!((forward - expected).abs() < 1e-9, "{forward} {expected}");
}

#[test]
fn the_marker_needs_neither_a_lead_nor_cruise() {
    for cruise_display_state in CRUISE {
        for (speed_kph, gap_m) in [(0.0, 4.0), (36.0, 20.0), (72.0, 36.0), (108.0, 52.0)] {
            let state = ClusterUiState {
                speed_kph,
                cruise_display_state,
                ..driving()
            };
            assert_marker_at(&state, gap_m);
        }
    }
}

#[test]
fn the_marker_follows_the_gap_settings_alone() {
    for (gap, gap_m) in [(1, 17.0), (2, 24.0), (3, 36.0), (4, 52.0)] {
        for longitudinal_t_follow_s in [None, Some(0.0), Some(1.1)] {
            let state = ClusterUiState {
                cruise_gap: Some(gap),
                longitudinal_t_follow_s,
                ..driving()
            };
            assert_marker_at(&state, gap_m);
        }
    }
    let defaults = ClusterUiState {
        follow_gap: GapSettings::default(),
        ..driving()
    };
    assert_marker_at(&defaults, 5.5 + 20.0 * 1.4);
    assert!(!SceneStateKey::from_state(&driving()).matches(&defaults));

    let unknown = ClusterUiState {
        cruise_gap: None,
        ..driving()
    };
    assert_eq!(marker(&unknown), None);
}
#[test]
fn lead_geometry_alone_does_not_move_the_marker() {
    let alone = ClusterUiState {
        model_path: path(100.0, 3.0),
        ..driving()
    };
    let expected = marker(&alone);
    assert!(expected.is_some());
    for (distance_m, relative_speed_mps) in [(8.0, -5.0), (36.0, 6.0), (70.0, -15.0)] {
        let state = ClusterUiState {
            detected_vehicles: vec![lead(distance_m, relative_speed_mps)],
            ..alone.clone()
        };
        assert_eq!(marker(&state), expected, "lead at {distance_m} m");
    }
}

#[test]
fn marker_and_cache_follow_the_displayed_gap() {
    let mut state = ClusterUiState {
        longitudinal_desired_distance_m: Some(17.),
        ..driving()
    };
    assert_marker_at(&state, 36.);
    state.detected_vehicles = vec![lead(12., 1.)];
    assert_marker_at(&state, 17.);
    let first = SceneStateKey::from_state(&state);
    state.display_gap_m = Some(28.);
    assert_marker_at(&state, 28.);
    assert!(!first.matches(&state));
    let moving = SceneStateKey::from_state(&state);
    state.display_gap_m = Some(27.2);
    assert!(!moving.matches(&state));
    state.gear_text = Some("P".into());
    assert_eq!(marker(&state), None);
}

#[test]
fn projected_car_frames_smooth_lead_changes_and_forget_stale_plans() {
    use capnp::message::Builder;
    use openpilot_cereal::{car_capnp::car_state, log_capnp::event};
    let mut projection = crate::live::Projection::default();
    projection.state.follow_gap = SETTINGS;
    let mut car = Builder::new_default();
    let mut cs = car.init_root::<car_state::Builder<'_>>();
    cs.set_v_ego(20.);
    cs.set_pcm_cruise_gap(3);
    cs.set_gear_shifter(car_state::GearShifter::Drive);
    let mut radar = Builder::new_default();
    let mut event = radar.init_root::<event::Builder<'_>>();
    event.set_valid(true);
    event
        .reborrow()
        .init_radar_state()
        .init_lead_two()
        .set_status(true);
    projection.apply(event.into_reader()).unwrap();
    let mut plan = Builder::new_default();
    let mut event = plan.init_root::<event::Builder<'_>>();
    event.set_valid(true);
    event
        .reborrow()
        .init_longitudinal_plan()
        .set_desired_distance(50.);
    projection.apply(event.reborrow_as_reader()).unwrap();
    let first = projection.car_frame(cs.reborrow_as_reader().into(), 0.);
    assert_marker_at(&first, 50.);
    event
        .reborrow()
        .init_longitudinal_plan()
        .set_desired_distance(15.);
    projection.apply(event.reborrow_as_reader()).unwrap();
    let cut = projection.car_frame(cs.reborrow_as_reader().into(), 0.05);
    assert_marker_at(&cut, 49.2);
    assert_eq!(cut.longitudinal_desired_distance_m, Some(15.));
    event
        .reborrow()
        .init_longitudinal_plan()
        .set_desired_distance(f32::NAN);
    projection.apply(event.reborrow_as_reader()).unwrap();
    let lost = projection.car_frame(cs.reborrow_as_reader().into(), 0.1);
    assert_eq!(lost.longitudinal_desired_distance_m, None);
    assert_marker_at(&lost, 49.2);
    cs.set_gear_shifter(car_state::GearShifter::Park);
    assert_eq!(
        marker(&projection.car_frame(cs.reborrow_as_reader().into(), 0.15)),
        None
    );
    cs.set_gear_shifter(car_state::GearShifter::Neutral);
    assert_marker_at(
        &projection.car_frame(cs.reborrow_as_reader().into(), 0.2),
        36.,
    );
    event
        .reborrow()
        .init_longitudinal_plan()
        .set_desired_distance(90.);
    projection.apply(event.into_reader()).unwrap();
    // Both lead and plan are from t=0. Neither may seed a later drive.
    assert_marker_at(&projection.car_frame(cs.into_reader().into(), 1.), 36.);
}

#[test]
fn a_short_or_missing_model_path_keeps_the_marker() {
    // Held at the end of a path that is shorter than the gap.
    let short = ClusterUiState {
        model_path: path(20.0, 1.0),
        ..driving()
    };
    assert_marker_at(&short, 36.0);
    let long = ClusterUiState {
        model_path: path(36.0, 1.0),
        ..driving()
    };
    assert_eq!(marker(&short), marker(&long));

    for model_path in [Vec::new(), path(0.4, 0.0)] {
        let state = ClusterUiState {
            model_path,
            ..driving()
        };
        assert_marker_at(&state, 36.0);
        assert!(marker(&state).unwrap().0.abs() < 1e-9);
    }
}

#[test]
fn only_park_hides_the_other_cars() {
    for cruise_display_state in CRUISE {
        let state = ClusterUiState {
            cruise_display_state,
            detected_vehicles: vec![lead(30.0, 0.0)],
            radar_points: vec![corner_track("R7", 3.6), corner_track("R9", 12.0)],
            ..driving()
        };
        let alone = build(&ClusterUiState {
            detected_vehicles: Vec::new(),
            radar_points: Vec::new(),
            ..state.clone()
        });
        assert_eq!(alone.vehicles.len(), 1, "the ego car");
        for gear in ["D", "1", "2", "3", "4", "5", "6", "7", "8", "N", "R"] {
            let scene = build(&ClusterUiState {
                gear_text: Some(gear.into()),
                ..state.clone()
            });
            assert_eq!(scene.vehicles.len(), 3, "ego, lead and side car in {gear}");
            assert_eq!(scene.radar_points.len(), 1, "{gear}");
        }
        let parked = ClusterUiState {
            gear_text: Some("P".into()),
            ..state
        };
        let scene = build(&parked);
        assert_eq!(scene.vehicles, alone.vehicles);
        assert!(scene.radar_points.is_empty());
        assert_eq!(marker(&parked), None);
    }
}

#[test]
fn shifting_in_or_out_of_park_rebuilds_the_scene() {
    let with = |gear: &str| ClusterUiState {
        gear_text: Some(gear.into()),
        detected_vehicles: vec![lead(30.0, 0.0)],
        ..driving()
    };
    let (drive, park) = (with("D"), with("P"));
    assert!(!SceneStateKey::from_state(&drive).matches(&park));
    assert!(!SceneStateKey::from_state(&park).matches(&drive));
    assert!(SceneStateKey::from_state(&park).matches(&park));
    // Other gear changes draw the same scene.
    assert!(SceneStateKey::from_state(&drive).matches(&with("4")));
}
