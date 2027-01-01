//! What the factory cluster is told in each gear, through the whole CAN-FD
//! controller: the two display frames, decoded, and every other frame's bytes.
use super::{
    config::CarConfig,
    controller::Controller,
    controller_control::Command,
    controller_fd,
    controller_model::Model,
    flags,
    lead::Lead,
    side_radar::SideLead,
    state::{CanSetup, State},
    wire::{CanWriter, Values},
};
use crate::core::ApplyInput;
use capnp::message::Builder;
use openpilot_can::Frame;
use openpilot_cereal::car_capnp::{
    car_control, car_params,
    car_state::{self, GearShifter},
};
use openpilot_params::Params;
use std::{collections::BTreeMap, path::PathBuf};

const HUD: u32 = 0x161;
const CARS: u32 = 0x162;
const GEARS: [GearShifter; 6] = [
    GearShifter::Drive,
    GearShifter::Neutral,
    GearShifter::Reverse,
    GearShifter::Sport,
    GearShifter::Manumatic,
    GearShifter::Unknown,
];
const SLOTS: [&str; 6] = [
    "FF_DETECT",
    "FF_DETECT_ALT",
    "LF_DETECT",
    "RF_DETECT",
    "LR_DETECT",
    "RR_DETECT",
];

#[derive(Clone, Copy)]
struct Case {
    settings: &'static [(&'static str, &'static str)],
    gear: GearShifter,
    enabled: bool,
    main: bool,
    steering: bool,
    /// Two cars ahead, one on the left from radar.
    leads: bool,
    /// Radar y of the first of them (left positive).
    lead_y: f64,
    v_ego: f32,
    bars: u8,
}

/// The Tucson NX4's settings.
const NX4: &[(&str, &str)] = &[
    ("HyundaiCameraSCC", "2"),
    ("CcncClusterDisplay", "1"),
    ("CcncFrontRadarSide", "1"),
    ("StopDistanceCarrot", "400"),
    ("TFollowGap1", "65"),
    ("TFollowGap2", "100"),
    ("TFollowGap3", "160"),
    ("TFollowGap4", "240"),
];
const DISPLAY_OFF: &[(&str, &str)] = &[
    ("HyundaiCameraSCC", "2"),
    ("CcncClusterDisplay", "0"),
    ("CcncFrontRadarSide", "1"),
];

/// 20 m/s in gap 3: a 36 m gap.
const DRIVING: Case = Case {
    settings: NX4,
    gear: GearShifter::Drive,
    enabled: false,
    main: false,
    steering: false,
    leads: true,
    lead_y: 0.,
    v_ego: 20.,
    bars: 3,
};
const PARKED: Case = Case {
    gear: GearShifter::Park,
    v_ego: 0.,
    ..DRIVING
};

fn dbc() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../opendbc_repo/opendbc/dbc")
}

fn decode(writer: &CanWriter, name: &str, bytes: Option<&[u8]>) -> Values {
    let message = writer.packer.dbc.message(name).unwrap();
    let empty = vec![0; message.size];
    let bytes = bytes.unwrap_or(&empty);
    message
        .signals
        .iter()
        .map(|signal| {
            let value = signal.physical(&signal.raw(bytes).unwrap()).unwrap();
            (signal.name.as_str().into(), value)
        })
        .collect()
}

/// The camera's own frames, with a neighbour on the right and two behind.
fn camera(writer: &CanWriter) -> BTreeMap<&'static str, Values> {
    let mut captures: BTreeMap<_, _> = [
        ("adrv_0x161", "ADRV_0x161"),
        ("ccnc_0x162", "CCNC_0x162"),
        ("lfahda_cluster", "LFAHDA_CLUSTER"),
        ("mdps", "MDPS"),
        ("lfa", "LFA"),
        ("scc_control", "SCC_CONTROL"),
        ("cruise_buttons_msg", "CRUISE_BUTTONS"),
        ("tcs", "TCS"),
    ]
    .map(|(key, name)| (key, decode(writer, name, None)))
    .into();
    for (key, fields) in [
        (
            "adrv_0x161",
            &[("TARGET_DISTANCE", 12.3), ("FCA_ICON", 1.)][..],
        ),
        (
            "ccnc_0x162",
            &[
                ("RF_DETECT", 3.),
                ("RF_DETECT_DISTANCE", 15.),
                ("RF_DETECT_LATERAL", 3.),
                ("LR_DETECT", 3.),
                ("LR_DETECT_DISTANCE", 8.),
                ("LR_DETECT_LATERAL", 3.),
                ("RR_DETECT", 4.),
                ("RR_DETECT_DISTANCE", 5.),
                ("RR_DETECT_LATERAL", 3.),
                ("SPEEDLIMIT", 50.),
                ("SPEEDLIMIT_FLASH", 2.),
                ("SIGNS", 1.),
                ("FAULT_FCA", 2.),
                ("VIBRATE", 1.),
            ][..],
        ),
    ] {
        super::wire::set(captures.get_mut(key).unwrap(), fields);
    }
    captures
}

fn lead(distance: f64) -> Lead {
    Lead {
        status: true,
        radar: true,
        radar_track_id: 1,
        d_rel: distance,
        y_rel: 0.,
        v_rel: 0.,
    }
}

/// The last display frames after 0.4 s, and the bytes of every other frame.
fn run(case: Case) -> (Values, Values, Vec<Frame>) {
    run_with_plan(case, |_| 0.)
}

fn run_with_plan(case: Case, desired: fn(u32) -> f32) -> (Values, Values, Vec<Frame>) {
    let root = tempfile::tempdir().unwrap();
    let settings = Params::open(root.path(), "d").unwrap();
    for (key, value) in case.settings {
        settings.put(key, value.as_bytes()).unwrap();
    }
    let mut params = Builder::new_default();
    let mut cp = params.init_root::<car_params::Builder<'_>>();
    cp.set_car_fingerprint("HYUNDAI_TUCSON_4TH_GEN");
    cp.set_flags(flags::CANFD | flags::CAMERA_SCC | flags::HYBRID);
    cp.set_openpilot_longitudinal_control(true);
    cp.set_wheelbase(2.756);
    cp.set_steer_ratio(16.);
    cp.set_wheel_speed_factor(1.);
    cp.init_safety_configs(1);
    let config = CarConfig::decode(
        &capnp::serialize::write_message_to_words(&params),
        &settings,
    );
    let mut state = State::new(
        config.unwrap(),
        settings,
        CanSetup {
            path: &dbc().join("hyundai_canfd_generated.dbc"),
            fingerprints: &Vec::new(),
            now_ns: 0,
        },
    )
    .unwrap();
    {
        let mut car = state.out.init_root::<car_state::Builder<'_>>();
        car.set_gear_shifter(case.gear);
        car.set_v_ego(case.v_ego);
        car.set_v_ego_cluster(case.v_ego);
        car.set_can_valid(true);
        car.set_left_blindspot(true);
        car.init_cruise_state().set_available(case.main);
    }
    let mut control = Builder::new_default();
    let mut cc = control.init_root::<car_control::Builder<'_>>();
    cc.set_enabled(case.enabled);
    cc.set_long_active(case.enabled);
    cc.set_lat_active(case.steering);
    cc.reborrow()
        .init_hud_control()
        .set_lead_distance_bars(case.bars.try_into().unwrap());
    let mut model = Model {
        x: vec![0., 100.],
        y: vec![0., 0.],
        ..Model::default()
    };
    if case.leads {
        model.leads = vec![lead(30.), lead(45.)];
        model.leads[0].y_rel = case.lead_y;
        model.sides[0] = Some(SideLead {
            d_rel: 20.,
            d_path: 3.2,
            v_lead: 20.,
        });
    }
    let command = Command {
        torque: 0.,
        request: false,
        angle: 0.,
        authority: 0.,
        accel: 0.,
        stopping: false,
        speed: 80.,
        warning: false,
        sys_state: 0.,
        lane_warning: [0.; 2],
    };
    // The hand-over after a restart is over, so SCC_CONTROL is sent.
    state.stock_adopt.pending = false;
    let mut controller = Controller::new(&state).unwrap();
    controller.settings.refresh(&state.settings).unwrap();
    let captures = camera(&controller.writer);
    let (mut hud, mut cars) = (None, None);
    let mut others = Vec::new();
    for frame in 0..40 {
        controller.frame = frame;
        control
            .get_root::<car_control::Builder<'_>>()
            .unwrap()
            .get_hud_control()
            .unwrap()
            .set_desired_distance(desired(frame));
        let now = u64::from(frame) * 10_000_000;
        let cc = control
            .get_root_as_reader::<car_control::Reader<'_>>()
            .unwrap();
        let sent = controller_fd::messages(
            &mut controller,
            (cc, &state),
            (&command, &model, &captures),
            &ApplyInput {
                control: cc,
                now_ns: now,
                subscribers: None,
                initialized: true,
                lateral_ready: true,
                impact_reboot: false,
                vision: None,
                monotonic_ns: now,
                model: None,
                radar: None,
            },
        )
        .unwrap();
        for message in sent {
            let decoded = |name| Some(decode(&controller.writer, name, Some(&message.data)));
            match message.address {
                HUD => hud = decoded("ADRV_0x161"),
                CARS => cars = decoded("CCNC_0x162"),
                _ => others.push(message),
            }
        }
    }
    (hud.unwrap(), cars.unwrap(), others)
}

fn bytes(frames: Vec<Frame>) -> Vec<(u32, u8, Vec<u8>)> {
    frames
        .into_iter()
        .map(|frame| (frame.address, frame.bus, frame.data))
        .collect()
}

fn changed(left: &Values, right: &Values) -> Vec<String> {
    assert_eq!(left.len(), right.len());
    left.iter()
        .filter(|(name, value)| right[*name] != **value)
        .map(|(name, _)| name.to_string())
        .collect()
}

#[test]
fn cars_and_the_target_gap_stay_in_every_gear_but_park() {
    for gear in GEARS {
        for (enabled, main) in [(false, false), (false, true), (true, true)] {
            let case = Case {
                gear,
                enabled,
                main,
                ..DRIVING
            };
            let (target, shown) = if enabled { (1., 2.) } else { (3., 1.) };
            let (hud, cars, _) = run(case);
            assert_eq!(hud["DISTANCE_LEAD"], shown);
            assert_eq!((hud["TARGET"], hud["TARGET_DISTANCE"]), (target, 36.));
            for slot in SLOTS {
                assert_ne!(cars[slot], 0., "{slot} enabled={enabled} main={main}");
            }
            assert_eq!(
                (cars["FF_DISTANCE"], cars["LF_DETECT_DISTANCE"]),
                (30., 20.)
            );

            // The gap is marked without a lead too.
            let (hud, cars, _) = run(Case {
                leads: false,
                ..case
            });
            assert_eq!(hud["DISTANCE_LEAD"], 0.);
            assert_eq!((hud["TARGET"], hud["TARGET_DISTANCE"]), (target, 36.));
            assert_eq!((cars["FF_DETECT"], cars["LF_DETECT"]), (0., 0.));
            assert_ne!(cars["RF_DETECT"], 0.);
        }
    }
}

/// The NX4 camera sends lateral 0 for the car ahead in both messages.
#[test]
fn a_radar_angle_error_does_not_move_the_car_ahead_sideways() {
    let writer = CanWriter::new(&dbc().join("hyundai_canfd_generated.dbc")).unwrap();
    use super::ccnc_display::CcncInput;
    assert!(CcncInput::for_car("HYUNDAI_TUCSON_4TH_GEN").steady_front);
    assert!(!CcncInput::for_car("HYUNDAI_IONIQ_5").steady_front);
    for enabled in [false, true] {
        let mut first = None;
        for (lead_y, shown) in [(0., 0.), (-1.2, 0.2), (0.9, 0.), (-1.7, 0.7), (1.7, -0.7)] {
            let (_, cars, others) = run(Case {
                enabled,
                main: enabled,
                lead_y,
                ..DRIVING
            });
            // FF_LATERAL is a signed 7-bit field that the DBC lists as unsigned.
            let lateral = cars["FF_LATERAL"];
            let lateral = if lateral >= 6.4 {
                lateral - 12.8
            } else {
                lateral
            };
            assert!((lateral - shown).abs() < 0.051, "{lead_y}: {lateral}");
            assert_eq!(cars["FF_DISTANCE"], 30.);
            let scc = others.iter().rfind(|frame| frame.address == 0x1a0).unwrap();
            let scc = decode(&writer, "SCC_CONTROL", Some(&scc.data));
            assert!(scc["ACC_ObjLatPos"].abs() < 1e-6, "{lead_y}");
            assert!((scc["ACC_ObjDist"] - 30.).abs() < 1e-6);
            // The gap, speed and acceleration fields do not depend on it.
            assert_eq!(first.get_or_insert_with(|| scc.clone()), &scc, "{lead_y}");
        }
    }
}

#[test]
fn the_center_line_switch_changes_only_the_center_line() {
    let with = |display, line: Option<&'static str>, steering| {
        let mut settings = vec![("HyundaiCameraSCC", "2"), ("CcncClusterDisplay", display)];
        settings.extend(line.map(|line| ("CcncCenterLine", line)));
        run(Case {
            settings: Vec::leak(settings),
            enabled: true,
            main: true,
            steering,
            ..DRIVING
        })
    };
    for display in ["0", "1"] {
        for steering in [false, true] {
            let (hud, cars, other) = with(display, None, steering);
            assert_eq!(hud["CENTERLINE"], 0., "off unless chosen");
            let other = bytes(other);
            for line in ["0", "1", "2"] {
                let (now, now_cars, now_other) = with(display, Some(line), steering);
                let shown = steering && (display, line) == ("1", "1");
                let mut names = changed(&hud, &now);
                names.sort();
                let expected: &[&str] = if shown {
                    &["CENTERLINE", "CHECKSUM"]
                } else {
                    &[]
                };
                assert_eq!(names, expected, "display={display} line={line}");
                assert_eq!(now["CENTERLINE"], f64::from(u8::from(shown)));
                assert_eq!((&cars, &other), (&now_cars, &bytes(now_other)));
            }
        }
    }
}

#[test]
fn only_the_displayed_target_moves_when_the_plan_changes() {
    for enabled in [false, true] {
        let case = Case {
            enabled,
            main: enabled,
            ..DRIVING
        };
        let color = if enabled { 1. } else { 3. };
        let (hud, cars, other) = run_with_plan(case, |_| 48.);
        assert_eq!((hud["TARGET"], hud["TARGET_DISTANCE"]), (color, 48.));
        // The final 0x161 is at 350 ms. Only one 50 ms step toward the cut-in.
        let (cut, cut_cars, cut_other) =
            run_with_plan(case, |frame| if frame < 35 { 48. } else { 12. });
        assert!((cut["TARGET_DISTANCE"] - 47.2).abs() < 1e-6);
        assert_eq!(cut["TARGET"], color);
        assert_eq!(cars, cut_cars);
        assert_eq!(bytes(other), bytes(cut_other));
        let (drop, _, _) = run_with_plan(case, |frame| if frame < 25 { 48. } else { 0. });
        assert_eq!(drop["TARGET_DISTANCE"], 48.);
        let (alone, _, _) = run_with_plan(
            Case {
                leads: false,
                ..case
            },
            |_| 48.,
        );
        assert_eq!(alone["TARGET_DISTANCE"], 36.);
    }
}

#[test]
fn disabling_the_display_or_parking_ignores_the_plan() {
    for case in [
        PARKED,
        Case {
            settings: DISPLAY_OFF,
            ..DRIVING
        },
        Case {
            settings: DISPLAY_OFF,
            enabled: true,
            main: true,
            ..DRIVING
        },
    ] {
        let (hud, cars, other) = run(case);
        let (hud_plan, cars_plan, other_plan) = run_with_plan(case, |_| 99.);
        assert_eq!(
            (hud, cars, bytes(other)),
            (hud_plan, cars_plan, bytes(other_plan))
        );
    }
}

#[test]
fn park_hides_the_cars_and_the_target_gap_and_nothing_else() {
    for (enabled, main) in [(false, false), (false, true), (true, true)] {
        for leads in [false, true] {
            let parked = Case {
                enabled,
                main,
                leads,
                ..PARKED
            };
            let (hud, cars, _) = run(parked);
            assert_eq!((hud["TARGET"], hud["DISTANCE_LEAD"]), (0., 0.));
            assert_eq!(hud["TARGET_DISTANCE"], 12.3, "the camera's value");
            for slot in SLOTS {
                assert_eq!(cars[slot], 0., "{slot}");
            }
            assert_eq!((cars["SPEEDLIMIT"], cars["SIGNS"]), (50., 1.));
            assert_eq!((cars["FAULT_FCA"], cars["VIBRATE"]), (2., 1.));

            let (drive_hud, drive_cars, _) = run(Case {
                gear: GearShifter::Drive,
                ..parked
            });
            let hidden = ["CHECKSUM", "TARGET", "TARGET_DISTANCE", "DISTANCE_LEAD"];
            for name in changed(&drive_hud, &hud) {
                assert!(hidden.contains(&name.as_str()), "0x161 {name}");
            }
            for name in changed(&drive_cars, &cars) {
                let slot = ["FF_", "LF_", "RF_", "LR_", "RR_"]
                    .iter()
                    .any(|slot| name.starts_with(slot));
                assert!(slot || name == "CHECKSUM", "0x162 {name}");
            }
        }
    }
}

#[test]
fn park_hides_what_the_local_map_and_the_test_cars_draw() {
    for (extra, slot) in [
        // The local map draws a blind-spot car behind on the left.
        (("CcncHda1MapDisplay", "1"), "LR_DETECT"),
        (("CcncFrontRadarSide", "2"), "LF_DETECT"),
    ] {
        let settings = Vec::leak(vec![
            ("HyundaiCameraSCC", "2"),
            ("CcncClusterDisplay", "1"),
            extra,
        ]);
        let parked = Case { settings, ..PARKED };
        let (_, drive, _) = run(Case {
            gear: GearShifter::Drive,
            ..parked
        });
        assert_ne!(drive[slot], 0., "{slot}");
        let (_, cars, _) = run(parked);
        assert_eq!(SLOTS.map(|slot| cars[slot]), [0.; 6]);
    }
}

#[test]
fn a_canfd_debug_probe_still_shows_its_car_in_park() {
    let (_, cars, _) = run(Case {
        settings: &[
            ("HyundaiCameraSCC", "2"),
            ("CcncClusterDisplay", "1"),
            ("CanfdDebug", "1203"),
        ],
        leads: false,
        ..PARKED
    });
    assert_eq!((cars["FF_DETECT"], cars["FF_DISTANCE"]), (3., 25.));
}

#[test]
fn the_target_gap_follows_the_driver_settings() {
    let gap = |settings, v_ego, bars| {
        let (hud, _, _) = run(Case {
            settings,
            leads: false,
            v_ego,
            bars,
            ..DRIVING
        });
        (hud["TARGET"], hud["TARGET_DISTANCE"])
    };
    for (bars, metres) in [(1, 17.), (2, 24.), (3, 36.), (4, 52.)] {
        assert_eq!(gap(NX4, 20., bars), (3., metres));
        assert_eq!(gap(NX4, 0., bars), (3., 4.));
    }
    // Never past what the signal can carry.
    assert_eq!(gap(NX4, 100., 4), (3., 204.5));
    // An unknown gap setting keeps the camera's distance and draws nothing.
    assert_eq!(gap(NX4, 20., 0), (0., 12.3));
    // Missing and unusable settings use their defaults: 5.5 m + 20 * 1.40 s.
    for settings in [
        &[("HyundaiCameraSCC", "2"), ("CcncClusterDisplay", "1")][..],
        &[
            ("HyundaiCameraSCC", "2"),
            ("CcncClusterDisplay", "1"),
            ("StopDistanceCarrot", "far"),
            ("TFollowGap3", "-5"),
        ][..],
    ] {
        assert_eq!(gap(settings, 20., 3), (3., 33.5));
    }
}

#[test]
fn without_cluster_display_the_gear_changes_nothing() {
    for (enabled, main, shown) in [(false, false, 0.), (false, true, 1.), (true, true, 2.)] {
        let parked = Case {
            settings: DISPLAY_OFF,
            enabled,
            main,
            ..PARKED
        };
        let (hud, cars, _) = run(parked);
        let (drive_hud, drive_cars, _) = run(Case {
            gear: GearShifter::Drive,
            ..parked
        });
        assert_eq!((&hud, &cars), (&drive_hud, &drive_cars));
        // The conservative display: the ring sits on the lead, while engaged.
        assert_eq!(hud["DISTANCE_LEAD"], shown);
        assert_eq!(hud["TARGET"], f64::from(u8::from(enabled)));
        assert_eq!(hud["TARGET_DISTANCE"], 30.);
        assert_ne!(cars["FF_DETECT"], 0.);
    }
}

#[test]
fn no_other_can_frame_depends_on_the_cluster_display() {
    for gear in [GearShifter::Park, GearShifter::Drive] {
        for enabled in [false, true] {
            let case = Case {
                gear,
                enabled,
                main: enabled,
                ..DRIVING
            };
            let (_, _, on) = run_with_plan(case, |_| 57.);
            let (_, _, off) = run_with_plan(
                Case {
                    settings: DISPLAY_OFF,
                    ..case
                },
                |_| 57.,
            );
            assert!(on.iter().any(|frame| frame.address == 0x1a0), "SCC_CONTROL");
            assert_eq!(bytes(on), bytes(off));
        }
    }
}
