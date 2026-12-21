use super::*;
use crate::{
    controller::Options,
    model::{Model, ModelLead, Position},
};

fn sample(tick: u64, probability: f64) -> (Input, u64) {
    let ns = 1_000_000_000 + tick * 50_000_000;
    // Beyond the stock 100 m radar-only acquisition limit, a confidence dip
    // removes leadOne even though the same current radar return is present.
    let input = Input {
        time_s: ns as f64 * 1e-9,
        v_ego: 20.,
        yaw_rate_rad_s: 0.,
        radar_to_model_time_s: 0.,
        points: vec![Point {
            source: "frontRadar".into(),
            track_id: TrackId(38),
            measured: true,
            d_rel: 110.,
            v_lead: 20.,
            ..Default::default()
        }],
        model: Model {
            position: Position {
                x: (0..100).map(|x| f64::from(x * 2)).collect(),
                y: vec![0.; 100],
            },
            velocity: vec![20.],
            lane_change_state: "off".into(),
            // leadsV3 has three probability horizons, each with six trajectory
            // samples. Future confidence can stay high during a current dip.
            leads: [probability, 0.95, 0.92]
                .into_iter()
                .map(|probability| ModelLead {
                    probability,
                    x: Some((0..6).map(|i| 111.52 + 40. * f64::from(i)).collect()),
                    y: Some(vec![0.; 6]),
                    v: Some(vec![20.; 6]),
                    a: Some(vec![0.; 6]),
                    x_std: Some(vec![2.; 6]),
                    y_std: Some(vec![0.5; 6]),
                    v_std: Some(vec![1.5; 6]),
                })
                .collect(),
            ..Default::default()
        },
    };
    (input, ns)
}

fn prime(mode: i32) -> (Controller, Controller, Group1) {
    let options = Options {
        enable_radar_tracks: mode,
        production_live_tracks: true,
        ..Default::default()
    };
    let mut stock: Controller = Controller::new(options);
    let mut trial: Controller = Controller::new(options);
    let mut gate = Group1::default();
    for i in 0..6 {
        let (input, ns) = sample(i, 0.98);
        let a = stock.update(&input).unwrap();
        let b = gate.update(&mut trial, &input, Some(ns)).unwrap();
        assert_eq!(
            serde_json::to_vec(&a).unwrap(),
            serde_json::to_vec(&b).unwrap()
        );
        assert_eq!(gate.trusted(), i == 5);
    }
    (stock, trial, gate)
}

#[test]
fn exact_opt_in_nx4_non_bosch_only() {
    assert!(requested(b"1"));
    for value in ["", "0", "2", "-1", "true", "01", "1.0", "1x", " 1", "1\n"] {
        assert!(!requested(value.as_bytes()));
    }
    let nx4 = "HYUNDAI_TUCSON_4TH_GEN";
    for mode in -2..=4 {
        assert_eq!(
            eligible("hyundai", nx4, 8192, 128, mode),
            matches!(mode, 1 | 3)
        );
    }
    assert!(!eligible("hyundai", nx4, 8192, 128 | (1 << 17), 1));
    assert!(!eligible("hyundai", nx4, 0, 128, 1));
    assert!(!eligible("hyundai", nx4, 8192, 0, 1));
    assert!(!eligible("hyundai", "OTHER", 8192, 128, 1));
    assert!(!eligible("OTHER", nx4, 8192, 128, 1));
}

#[test]
fn one_live_sample_then_stock_without_contaminating_history() {
    for mode in [1, 3] {
        let (mut stock, mut trial, mut gate) = prime(mode);
        for i in 6..9 {
            let (input, ns) = sample(i, if i == 8 { 0.98 } else { 0.3 });
            let a = stock.update(&input).unwrap();
            let b = gate.update(&mut trial, &input, Some(ns)).unwrap();
            if i == 6 {
                assert!(a.lead_one.is_none());
                assert_eq!(b.lead_one.unwrap().radar_track_id, 38);
                assert!(gate.filled);
            } else {
                assert_eq!(
                    serde_json::to_vec(&a).unwrap(),
                    serde_json::to_vec(&b).unwrap()
                );
                assert!(!gate.filled);
            }
        }
    }
}

#[test]
fn only_one_close_moving_scc_duplicate_can_corroborate_the_front() {
    for (source, id, d_rel, v_rel, allow) in [
        ("scc", 0, 109.65, -0.15, true),
        ("scc", 0, 109.65, -20., false),
        ("scc", 0, 109.65, -1., false),
        ("scc", 0, 109., 0., false),
        ("scc", 1, 109.65, 0., false),
        ("frontRadar", 39, 109.65, 0., false),
    ] {
        let (_, mut trial, mut gate) = prime(1);
        let (mut input, ns) = sample(6, 0.3);
        input.points.push(Point {
            source: source.into(),
            track_id: TrackId(id),
            measured: true,
            d_rel,
            v_rel,
            v_lead: 20. + v_rel,
            ..Default::default()
        });
        gate.update(&mut trial, &input, Some(ns)).unwrap();
        assert_eq!(gate.filled, allow, "{source} {id} {d_rel} {v_rel}");
    }
}

#[test]
fn real_secondary_or_cutin_still_veto_with_three_horizons() {
    let hazard = crate::Lead {
        status: true,
        radar: true,
        d_rel: 20.,
        ..Default::default()
    };
    for output in [
        Output {
            lead_two: Some(hazard),
            ..Default::default()
        },
        Output {
            lead_cutin_risk: Some(hazard),
            ..Default::default()
        },
        Output {
            leads_cutin: vec![hazard],
            ..Default::default()
        },
    ] {
        let (_, trial, gate) = prime(1);
        let (input, ns) = sample(6, 0.3);
        assert!(Group1::observe(&trial, &input, ns, &output, gate.lead).is_none());
    }
}

#[test]
fn stop_with_far_car_visible_and_bad_frames_are_stock_immediately() {
    for case in 0..11 {
        let (mut stock, mut trial, mut gate) = prime(1);
        let (mut input, ns) = sample(6, 0.3);
        let mut stamp = Some(ns);
        match case {
            0 | 1 => {
                input.points.push(Point {
                    track_id: TrackId(42),
                    d_rel: 20.,
                    v_rel: -20.,
                    v_lead: 0.,
                    ..input.points[0].clone()
                });
                if case == 0 {
                    let v = &mut input.model.leads[0];
                    v.probability = 0.98;
                    v.x = Some(vec![21.52]);
                    v.v = Some(vec![3.8]);
                }
            }
            2 => stamp = None, // FCW/AEB or invalid topic
            3 => stamp = Some(ns - 50_000_000),
            4 => input.points[0].measured = false,
            5 => input.points[0].y_rel = f64::NAN,
            6 => input.points.push(input.points[0].clone()),
            7 => input.points[0].a_lead = f64::NAN,
            8 => input.points[0].a_rel = f64::NAN,
            9 => input.points[0].j_lead = f64::INFINITY,
            _ => input.points[0].track_id = TrackId(39),
        }
        let a = stock.update(&input).unwrap();
        let b = gate.update(&mut trial, &input, stamp).unwrap();
        if case == 0 {
            assert_eq!(a.lead_one.unwrap().radar_track_id, 42);
        }
        assert_eq!(
            serde_json::to_vec(&a).unwrap(),
            serde_json::to_vec(&b).unwrap(),
            "case {case}"
        );
        assert!(!gate.filled && !gate.trusted());
    }
}

#[test]
fn group1_changes_published_lead_only_on_first_missing_frame() {
    use openpilot_cereal::{car_capnp::radar_data, log_capnp::event};
    let mut data = capnp::message::Builder::new_default();
    let errors = data.init_root::<radar_data::error::Builder>().into_reader();
    for mode in [1, 3] {
        let (mut stock, mut trial, mut gate) = prime(mode);
        for tick in [6, 7] {
            let (input, ns) = sample(tick, 0.3);
            let a = stock.update(&input).unwrap();
            let b = gate.update(&mut trial, &input, Some(ns)).unwrap();
            for (output, expected) in [(a, false), (b, tick == 6)] {
                let bytes = crate::wire::publication(&output, errors, ns, ns, true, ns).unwrap();
                let msg =
                    capnp::serialize::read_message(bytes.as_slice(), Default::default()).unwrap();
                let root = msg.get_root::<event::Reader>().unwrap();
                assert!(root.get_valid());
                let event::RadarState(value) = root.which().unwrap() else {
                    panic!("expected radarState");
                };
                let lead = value.unwrap().get_lead_one().unwrap();
                assert_eq!(lead.get_status(), expected);
                if expected {
                    assert!(lead.get_radar());
                    assert_eq!(lead.get_radar_track_id(), 38);
                    assert_eq!(lead.get_d_rel(), 110.);
                    assert!(!lead.get_fcw());
                }
            }
        }
    }
}

// 20 Hz, empty vision, 10 m/s uphill. Range initially closes faster than
// Doppler suggests. The two measurements after the last moving return shorten
// the range by an extra 0.4 m. Confirm only if that discrepancy keeps growing.
fn uphill_sample(tick: u64, collapse: u64, drift: f64) -> (Input, u64) {
    let (mut input, ns) = sample(tick, 0.);
    input.v_ego = 10.;
    input.model.velocity[0] = input.v_ego;
    let p = &mut input.points[0];
    let low = tick.saturating_sub(collapse);
    p.d_rel =
        50. - 0.5 * tick as f64 - 0.2 * low.min(2) as f64 - drift * low.saturating_sub(2) as f64;
    p.v_lead = match low {
        0 => 5.,
        1 => 2.,
        2 => 0.8,
        _ => -0.4,
    };
    p.v_rel = p.v_lead - input.v_ego;
    input.model.leads[0].x = Some(vec![p.d_rel + 1.52]);
    (input, ns)
}

fn production(mode: i32) -> Controller {
    Controller::new(Options {
        enable_radar_tracks: mode,
        production_live_tracks: true,
        ..Default::default()
    })
}

#[test]
fn uphill_only_withholds_a_fresh_uncorroborated_stopping_hold() {
    for mode in [1, 3] {
        for (collapse, drift, pitch, expected) in [
            (7, 0.08, Some(0.14), true),
            (7, 0.00, Some(0.14), false),  // range correction settles
            (7, 0.02, Some(0.14), false),  // coherent 0.4 m/s rollback
            (24, 0.08, Some(0.14), false), // established moving car
            (7, 0.08, Some(0.), false),
            (7, 0.08, None, false),
        ] {
            let (mut base, mut trial) = (production(mode), production(mode));
            let mut gate = Group1::default();
            for tick in 0..=collapse + 5 {
                let (input, ns) = uphill_sample(tick, collapse, drift);
                let stock = base.update(&input).unwrap();
                let out = gate
                    .update_with_pitch(&mut trial, &input, Some(ns), pitch)
                    .unwrap();
                assert!(!gate.filled);
                if expected && tick >= collapse + 3 {
                    assert_eq!(stock.lead_one.unwrap().radar_track_id, 38);
                    assert!(out.lead_one.is_none());
                    assert_eq!(
                        trial.primary_matcher.radar_only_moving_identity,
                        Some(input.points[0].identity())
                    );
                } else {
                    assert_eq!(
                        serde_json::to_vec(&stock).unwrap(),
                        serde_json::to_vec(&out).unwrap()
                    );
                }
            }
        }
    }
}

#[test]
fn uphill_hands_a_closer_reused_slot_back_to_stock_on_the_same_tick() {
    for mode in [1, 3] {
        for reuse in [10, 11] {
            let (mut base, mut trial) = (production(mode), production(mode));
            let mut gate = Group1::default();
            for tick in 0..=reuse + 3 {
                let (mut input, ns) = uphill_sample(tick, 7, 0.08);
                if tick >= reuse {
                    // At the first confirmation or one tick into suppression,
                    // slot 38 switches to a stopped car 1 m closer than
                    // stationary travel predicts, within stock's 2.5 m gate.
                    let p = &mut input.points[0];
                    p.d_rel = 49.6 - 0.5 * tick as f64 - 0.08 * (reuse - 10) as f64 - 1.;
                    p.v_lead = 0.;
                    p.v_rel = -input.v_ego;
                    input.model.leads[0].x = Some(vec![p.d_rel + 1.52]);
                }
                let stock = base.update(&input).unwrap();
                let out = gate
                    .update_with_pitch(&mut trial, &input, Some(ns), Some(0.14))
                    .unwrap();
                if tick >= 10 {
                    assert_eq!(stock.lead_one.unwrap().radar_track_id, 38);
                    if tick < reuse {
                        assert!(out.lead_one.is_none());
                    } else {
                        assert_eq!(out.lead_one.unwrap().radar_track_id, 38);
                        assert!(gate.uphill.is_none());
                    }
                }
            }
        }
    }
}

#[test]
fn uphill_delayed_doppler_does_not_delay_acquisition_or_interrupt_braking() {
    let (mut base, mut trial) = (production(3), production(3));
    let mut gate = Group1::default();
    let mut range = 48.;
    let speed = |t: f64| (6. - 9. * (t - 0.38).max(0.)).max(0.);
    for tick in 0..40 {
        let (mut input, ns) = sample(tick, 0.);
        let t = tick as f64 * 0.05;
        input.v_ego = 12.5;
        input.model.velocity[0] = input.v_ego;
        if tick > 0 {
            range += (0.5 * (speed(t - 0.05) + speed(t)) - input.v_ego) * 0.05;
        }
        let p = &mut input.points[0];
        p.d_rel = range;
        p.v_lead = speed(t - 0.16) + (3.3 - 3.8 * t).max(0.);
        p.v_rel = p.v_lead - input.v_ego;
        let a = base.update(&input).unwrap();
        let b = gate
            .update_with_pitch(&mut trial, &input, Some(ns), Some(0.14))
            .unwrap();
        assert_eq!(a.lead_one.is_some(), tick >= 5);
        assert_eq!(
            serde_json::to_vec(&a).unwrap(),
            serde_json::to_vec(&b).unwrap()
        );
    }
}

#[test]
fn uphill_never_forgets_support_seen_only_during_acquisition() {
    for tick_with_support in [0, 3, 5, 7] {
        let (mut base, mut trial) = (production(3), production(3));
        let mut gate = Group1::default();
        for tick in 0..=14 {
            let (mut input, ns) = uphill_sample(tick, 7, 0.08);
            if tick == tick_with_support {
                input.model.leads[0].probability = 0.26;
            }
            let a = base.update(&input).unwrap();
            let b = gate
                .update_with_pitch(&mut trial, &input, Some(ns), Some(0.14))
                .unwrap();
            assert_eq!(
                serde_json::to_vec(&a).unwrap(),
                serde_json::to_vec(&b).unwrap()
            );
        }
    }
}

#[test]
fn uphill_releases_to_stock_on_the_first_supported_or_unhealthy_frame() {
    for case in 0..8 {
        let mut trial = production(3);
        let mut gate = Group1::default();
        for tick in 0..=12 {
            let (mut input, ns) = uphill_sample(tick, 7, 0.08);
            let mut sample_ns = Some(ns);
            if tick == 11 {
                match case {
                    0 => input.model.leads[0].probability = 0.26,
                    1 | 2 => {
                        let mut p = input.points[0].clone();
                        (p.source, p.track_id) = if case == 1 {
                            ("scc".into(), TrackId(0))
                        } else {
                            ("corner235".into(), TrackId(235))
                        };
                        input.points.push(p);
                    }
                    3 => sample_ns = None,
                    4 => input.points[0].j_lead = f64::NAN,
                    5 => input.points.push(input.points[0].clone()),
                    6 => input.model.leads[0].probability = f64::NAN,
                    _ => input.points[0].v_rel = -8.,
                }
            }
            let out = gate
                .update_with_pitch(&mut trial, &input, sample_ns, Some(0.14))
                .unwrap();
            if tick == 10 {
                assert!(out.lead_one.is_none());
            } else if tick >= 5 {
                assert_eq!(
                    out.lead_one.unwrap().radar_track_id,
                    38,
                    "case {case}, tick {tick}"
                );
            }
        }
    }
}
