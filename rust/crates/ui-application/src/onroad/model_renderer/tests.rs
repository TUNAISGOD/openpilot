use super::{
    fixture::{Drive, Recorder, Rig},
    points::SamplePoint,
    projection::Projection,
    settings::Settings,
    ModelRenderer,
};
use crate::{
    params::Read,
    render_diagnostics::{Clock, Timings},
    Error,
};
use openpilot_cereal::{car_capnp::car_state::GearShifter, log_capnp::LongitudinalPersonality};
use openpilot_ui_framework::{geometry::Rect, widget::Frame};
use std::cell::{Cell, RefCell};
struct Parameters(RefCell<Vec<String>>);
impl Read for Parameters {
    fn bytes(&self, key: &str) -> Result<Option<Vec<u8>>, Error> {
        self.0.borrow_mut().push(key.into());
        Ok(Some(b"14".to_vec()))
    }
}
#[test]
fn parameter_refresh_preserves_order_and_one_second_boundary() {
    let parameters = Parameters(RefCell::new(Vec::new()));
    let mut settings = Settings::default();
    settings.refresh(&parameters, 100.).unwrap();
    let expected = [
        "ShowLaneInfo",
        "ShowRadarInfo",
        "ShowPathMode",
        "ShowPathColor",
        "ShowPathModeLane",
        "ShowPathColorLane",
        "ShowPathColorCruiseOff",
        "CarrotTireTrajectory",
        "StopDistanceCarrot",
        "TFollowGap1",
        "TFollowGap2",
        "TFollowGap3",
        "TFollowGap4",
    ];
    assert_eq!(*parameters.0.borrow(), expected);
    parameters.0.borrow_mut().clear();
    settings.refresh(&parameters, 100.999999).unwrap();
    assert!(parameters.0.borrow().is_empty());
    settings.refresh(&parameters, 101.).unwrap();
    assert_eq!(*parameters.0.borrow(), expected);
    assert_eq!(settings.next_refresh, 102.);
}
#[test]
fn single_point_projection_rejects_nonfinite_and_near_zero_depth() {
    let mut projection = Projection {
        clip: openpilot_ui_framework::geometry::Rect {
            x: -10.,
            y: -10.,
            width: 20.,
            height: 20.,
        },
        ..Default::default()
    };
    projection.set_transform([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]);
    assert!(projection.point(SamplePoint([1., 2., 0.])).is_none());
    assert!(projection
        .point(SamplePoint([1., 2., 0.00000099]))
        .is_none());
    assert!(projection.point(SamplePoint([f64::NAN, 2., 1.])).is_none());
    assert!(projection
        .point(SamplePoint([1., f64::INFINITY, 1.]))
        .is_none());
    assert_eq!(
        projection.point(SamplePoint([1., 2., -1.])).unwrap().0,
        [-1., -2.]
    );
}
struct Ticks(Cell<i128>);
impl Clock for Ticks {
    fn monotonic_ns(&self) -> i128 {
        let v = self.0.get();
        self.0.set(v + 1_000_000);
        v
    }
    fn thread_ns(&self) -> i128 {
        self.monotonic_ns()
    }
}
#[test]
fn timing_accumulates_repeated_stage_and_propagates_failure() {
    let mut timing = Timings::new(Ticks(Cell::new(0)));
    timing.start();
    timing.call("path", || Ok(())).unwrap();
    assert!(timing
        .call("path", || Err::<(), _>(Error::Contract("failed frame")))
        .is_err());
    let values = timing.finish().unwrap();
    assert_eq!(values.iter().filter(|(k, _)| k == "path_ms").count(), 1);
    assert!(values.iter().any(
        |(k, v)| k == "path_ms" && matches!(v, openpilot_logging::Number::Float(n) if *n == 6.)
    ));
}

const GEARS: [GearShifter; 3] = [
    GearShifter::Drive,
    GearShifter::Neutral,
    GearShifter::Reverse,
];

/// The large screen after one frame of `drive`.
fn render(drive: Drive) -> (ModelRenderer, Recorder) {
    let rig = Rig::new(true);
    let mut renderer = renderer_for(&rig);
    let draw = render_into(&rig, &mut renderer, drive);
    (renderer, draw)
}

fn renderer_for(rig: &Rig) -> ModelRenderer {
    let mut renderer = ModelRenderer::new(rig.context.clone()).unwrap();
    renderer.widget.rect = Rect {
        x: 0.,
        y: 0.,
        width: 2160.,
        height: 1080.,
    };
    renderer.set_transform([[1080., 1000., 0.], [540., 0., 1000.], [1., 0., 0.]]);
    renderer
}

fn render_into(rig: &Rig, renderer: &mut ModelRenderer, drive: Drive) -> Recorder {
    rig.publish(&drive);
    let mut draw = Recorder::default();
    let frame = Frame {
        index: 0,
        now: rig.now(),
        monotonic: rig.now(),
        keyboard: &Default::default(),
        navigation: &Default::default(),
        dt: 0.05,
        target_fps: 20.,
        awake: true,
        events: &[],
        last_event: Default::default(),
        cursor: Default::default(),
        wheel: 0.,
        show_touches: false,
    };
    renderer.render_model(&frame, &mut draw).unwrap();
    draw
}
/// Label and screen width of the following-gap line. A 2 m line drawn at
/// distance `d` spans `2 * 1000 / d` pixels.
fn follow_line(draw: &Recorder) -> Option<(&str, f32)> {
    let label = draw.texts.iter().find(|text| text.ends_with(" m"))?;
    let (start, end, _) = draw
        .lines
        .iter()
        .find(|(start, end, thick)| *thick == 3. && start.y == end.y)?;
    Some((label, end.x - start.x))
}
fn assert_gap(drive: Drive, label: &str, gap: f32) {
    let (renderer, draw) = render(drive);
    assert!((renderer.carrot.follow_distance - f64::from(gap)).abs() < 1e-4);
    let (text, width) = follow_line(&draw).unwrap();
    assert_eq!(text, label);
    assert!((width - 2000. / gap).abs() < 0.01, "{width}");
}

#[test]
fn gap_line_moves_continuously_on_a_curve_or_slope_and_holds_the_end() {
    use super::{path_end::marker_position, points::ModelPoint};
    let line = [ModelPoint([12., 1., -2.]), ModelPoint([20., 5., 0.])];
    assert_eq!(marker_position(&line, 4.), [1., -2.]);
    assert_eq!(marker_position(&line, 14.), [2., -1.5]);
    assert_eq!(marker_position(&line, 26.), [5., 0.]);
}

#[test]
fn the_reference_gap_is_drawn_without_a_lead_in_any_cruise_state() {
    for enabled in [false, true] {
        for gear in GEARS {
            let drive = Drive {
                gear,
                enabled,
                ..Default::default()
            };
            assert_gap(drive, "36 m", 36.);
            assert_gap(Drive { v_ego: 0., ..drive }, "4 m", 4.);
        }
    }
}

#[test]
fn a_lead_uses_the_planner_gap_independent_of_lead_position() {
    for lead in [(12., 20.), (36., 28.), (60., 5.)] {
        assert_gap(
            Drive {
                enabled: true,
                desired_distance: 17.3,
                lead: Some(lead),
                ..Default::default()
            },
            "17 m",
            17.3,
        );
    }
    assert_gap(
        Drive {
            desired_distance: 70.,
            ..Default::default()
        },
        "36 m",
        36.,
    );
    assert_gap(
        Drive {
            desired_distance: 24.,
            lead: Some((15., 10.)),
            ..Default::default()
        },
        "24 m",
        24.,
    );
}

#[test]
fn line_and_label_follow_the_same_filtered_gap_and_reset_in_park() {
    let rig = Rig::new(true);
    let mut renderer = renderer_for(&rig);
    let drive = Drive {
        lead: Some((60., 22.)),
        desired_distance: 50.,
        ..Default::default()
    };
    render_into(&rig, &mut renderer, drive);
    let cut = Drive {
        lead: Some((13., 20.)),
        desired_distance: 15.,
        ..drive
    };
    let draw = render_into(&rig, &mut renderer, cut);
    let (label, width) = follow_line(&draw).unwrap();
    assert_eq!(label, "49 m");
    assert!((width - 2000. / 49.2).abs() < 0.01);
    let lost = render_into(&rig, &mut renderer, Drive { lead: None, ..cut });
    assert_eq!(follow_line(&lost), Some((label, width)));
    let parked = render_into(
        &rig,
        &mut renderer,
        Drive {
            gear: GearShifter::Park,
            ..cut
        },
    );
    assert_eq!(follow_line(&parked), None);
    let again = render_into(&rig, &mut renderer, cut);
    assert_eq!(follow_line(&again).unwrap().0, "15 m");
}

#[test]
fn the_gap_settings_alone_set_the_reference_gap() {
    use LongitudinalPersonality::{Aggressive, MoreRelaxed, Relaxed, Standard};
    for (personality, label, gap) in [
        (Aggressive, "17 m", 17.),
        (Standard, "24 m", 24.),
        (Relaxed, "36 m", 36.),
        (MoreRelaxed, "52 m", 52.),
    ] {
        for t_follow in [0., 1.1] {
            assert_gap(
                Drive {
                    personality,
                    t_follow,
                    ..Default::default()
                },
                label,
                gap,
            );
        }
    }
}

#[test]
fn other_cars_are_hidden_only_in_park() {
    // The car on the left, at 10 m/s.
    let side = "36";
    for enabled in [false, true] {
        let drive = Drive {
            enabled,
            lead: Some((25., 15.)),
            ..Default::default()
        };
        for gear in GEARS {
            let (renderer, draw) = render(Drive { gear, ..drive });
            assert!(renderer.carrot.lead_status);
            assert_eq!(draw.outlines.len(), 2, "both lead boxes");
            assert!(draw.texts.iter().any(|text| text == "25.0"));
            assert!(draw.texts.iter().any(|text| text == side));
        }
        let (renderer, draw) = render(Drive {
            gear: GearShifter::Park,
            ..drive
        });
        assert!(!renderer.carrot.lead_status);
        assert!(draw.outlines.is_empty() && draw.texts.is_empty());
        assert!(follow_line(&draw).is_none());
    }
}
