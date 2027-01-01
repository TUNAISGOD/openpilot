use super::*;
use crate::{
    model::{Model, ModelLead, Position},
    point::Point,
};

fn fields(l: impl serde::Serialize) -> serde_json::Value {
    serde_json::to_value(l).unwrap()
}

fn car(id: i32, distance: f64) -> Lead {
    Lead {
        status: true,
        radar: true,
        radar_track_id: id,
        d_rel: distance,
        v_lead: 20.,
        v_lead_k: 20.,
        a_lead_tau: 1.5,
        model_prob: 0.95,
        ..Lead::default()
    }
}

fn frame(n: u64, passing: bool) -> (Input, u64, Output) {
    let stamp = 1_000_000_000 + n * 50_000_000;
    let a = car(49, 29.);
    let b = Lead {
        v_rel: 1.,
        v_lead: 21.,
        v_lead_k: 21.,
        ..car(48, 10.)
    };
    let line = |y| Position {
        x: vec![0., 30., 60.],
        y: vec![y; 3],
    };
    let q = Output {
        lead_one: Some(if passing { b } else { a }),
        leads_center: if passing { vec![b, a] } else { vec![a] },
        ..Default::default()
    };
    let input = Input {
        time_s: stamp as f64 * 1e-9,
        v_ego: 20.,
        yaw_rate_rad_s: 0.,
        radar_to_model_time_s: 0.,
        points: q
            .leads_center
            .iter()
            .map(|l| Point {
                track_id: TrackId(i128::from(l.radar_track_id)),
                source: "frontRadar".into(),
                measured: true,
                d_rel: l.d_rel,
                v_lead: l.v_lead,
                v_rel: l.v_rel,
                ..Default::default()
            })
            .collect(),
        model: Model {
            lane_change_state: "off".into(),
            position: line(0.),
            lane_lines: vec![line(-5.), line(-1.8), line(1.8), line(5.)],
            lane_probabilities: vec![0.95; 4],
            lane_stds: vec![0.05; 4],
            leads: vec![ModelLead {
                probability: 0.95,
                x: Some(vec![30.52]),
                y: Some(vec![0.]),
                v: Some(vec![20.]),
                ..Default::default()
            }],
            ..Default::default()
        },
    };
    (input, stamp, q)
}

fn prime() -> Group1 {
    let mut g = Group1::default();
    for n in 0..6 {
        let (i, t, mut q) = frame(n, false);
        g.handoff(&i, Some(t), true, &mut q);
        assert!(q.lead_two.is_none());
    }
    g
}

#[test]
fn scc_and_single_vision_selection_bridge_only_with_a_current_measurement() {
    let mut g = prime();
    for n in 6..=12 {
        let (i, t, mut q) = frame(n, (9..=11).contains(&n));
        if n == 7 {
            q.lead_one = Some(Lead {
                status: true,
                d_rel: 18.,
                ..Default::default()
            })
        } else if n < 10 {
            q.lead_one.as_mut().unwrap().radar_track_id = 0
        }
        if n == 11 {
            q.leads_center[1].d_rel = 28.8;
            q.leads_center[1].a_lead_k = -1.5;
        }
        if n == 9 {
            q.lead_one.as_mut().unwrap().v_rel = 1.;
            q.lead_one.as_mut().unwrap().v_lead = 21.;
        }
        let before = q.lead_one;
        g.handoff(&i, Some(t), true, &mut q);
        assert_eq!(fields(q.lead_one), fields(before));
        if (9..=11).contains(&n) {
            assert_eq!(fields(q.lead_two), fields(Some(q.leads_center[1])))
        } else {
            assert!(q.lead_two.is_none())
        }
        assert!(q.leads_cutin.is_empty() && q.lead_cutin_risk.is_none());
    }
}

#[test]
fn continuity_faults_and_adjacent_lanes_drop_the_old_car_on_this_tick() {
    for fault in 0..20 {
        let mut g = prime();
        let (i, t, mut q) = frame(6, true);
        g.handoff(&i, Some(t), true, &mut q);
        assert!(q.lead_two.is_some());
        let (mut i, t, mut q) = frame(7, true);
        let mut stamp = Some(t);
        match fault {
            0 => i.points[1].measured = false,
            1 => {
                q.leads_center.pop();
            }
            2 => q.leads_left.push(car(49, 29.)),
            3 => q.leads_center[1].d_path = 0.9,
            4 => q.leads_center[1].y_rel = 0.6,
            5 => q.leads_center[1].d_rel = 30.,
            6 => {
                q.leads_center[1].v_lead += 2.;
                q.leads_center[1].v_rel = 2.;
            }
            7 => q.leads_center[1].radar_track_id = 50,
            8 => i.points.push(i.points[1].clone()),
            9 => i.points[1].v_rel = 239.4,
            10 => i.points[1].a_lead = f64::NAN,
            11 => {
                stamp = Some(t - 51_000_000);
                i.radar_to_model_time_s = 0.051;
            }
            12 => stamp = None,
            13 => i.model.lane_change_state = "laneChangeStarting".into(),
            14 => i.yaw_rate_rad_s = 0.05,
            15 => i.model.lane_probabilities[1] = 0.7,
            16 => i.model.lane_lines[1].y.fill(-0.2),
            17 => q.leads_center[0].d_rel = 16.,
            18 => i.points[0].measured = false,
            _ => {}
        }
        let primary = q.lead_one;
        g.handoff(&i, stamp, fault != 19, &mut q);
        assert_eq!(fields(q.lead_one), fields(primary));
        assert!(q.lead_two.is_none(), "fault {fault}");
        let (i, t, mut q) = frame(8, true);
        g.handoff(&i, Some(t), true, &mut q);
        assert!(q.lead_two.is_none(), "history survived fault {fault}");
    }
}

#[test]
fn same_object_invalid_scc_and_other_hazards_do_not_create_an_extra_lead() {
    for case in 0..9 {
        let mut g = prime();
        let (mut i, t, mut q) = frame(6, true);
        match case {
            0 => q.lead_one = Some(car(0, 29.)),
            1 => {
                q.lead_one = Some(car(0, 10.));
                q.lead_one.as_mut().unwrap().v_rel = 239.4;
            }
            2 => {
                q.lead_one = Some(car(0, 10.));
                q.leads_center.push(car(45, 10.4));
            }
            3 => {
                q.leads_center[0].d_rel = 25.;
                q.lead_one = Some(car(48, 25.));
            }
            4 => q.lead_two = Some(car(37, 8.)),
            5 => q.lead_cutin_risk = Some(car(37, 8.)),
            6 => q.leads_cutin.push(car(37, 8.)),
            7 => {
                i.points[0].v_rel = 239.4;
            }
            _ => {
                g = Group1::default();
            }
        }
        let before = (
            q.lead_one,
            q.lead_two,
            q.lead_cutin_risk,
            q.leads_cutin.clone(),
        );
        g.handoff(&i, Some(t), true, &mut q);
        assert_eq!(
            fields((q.lead_one, q.lead_two, q.lead_cutin_risk, q.leads_cutin)),
            fields(before),
            "case {case}"
        );
    }
}

#[test]
fn a_blank_primary_always_remains_the_stock_decision() {
    for case in 0..5 {
        let mut g = prime();
        let (i, t, mut q) = frame(6, true);
        g.handoff(&i, Some(t), true, &mut q);
        let (mut i, t, mut q) = frame(7, true);
        q.lead_one = None;
        let mut side = q.leads_center.remove(0);
        side.d_path = 2.1;
        q.leads_left.push(side);
        i.points[0].y_rel = 2.1;
        match case {
            1 => i.model.leads[0].probability = 0.2,
            2 => i.points[0].measured = false,
            3 => q.leads_left.clear(),
            4 => q.leads_center.push(car(40, 12.)),
            _ => {}
        }
        g.handoff(&i, Some(t), true, &mut q);
        assert!(q.lead_one.is_none());
        assert!(q.lead_two.is_none());
    }
}

#[test]
fn slowing_primary_remains_eligible_for_entry_brake_preview() {
    let mut g = prime();
    let (i, t, mut q) = frame(6, true);
    g.handoff(&i, Some(t), true, &mut q);
    assert!(q.lead_two.is_some());
    let (i, t, mut q) = frame(7, true);
    let l = q.lead_one.as_mut().unwrap();
    l.v_lead = 19.5;
    l.v_rel = -0.5;
    l.a_lead_k = -1.;
    q.leads_center[0] = *l;
    let before = q.lead_one;
    g.handoff(&i, Some(t), true, &mut q);
    assert_eq!(fields(q.lead_one), fields(before));
    assert!(q.lead_two.is_none());
}

#[test]
fn arrivals_already_braking_or_closing_keep_the_stock_response() {
    for braking in [false, true] {
        let mut g = prime();
        let (i, t, mut q) = frame(6, true);
        let b = q.lead_one.as_mut().unwrap();
        if braking {
            b.a_lead_k = -0.7;
        } else {
            b.v_rel = -1.;
            b.v_lead = 19.;
        }
        q.leads_center[0] = *b;
        let original = q.lead_one;
        g.handoff(&i, Some(t), true, &mut q);
        assert_eq!(fields(q.lead_one), fields(original));
        assert!(q.lead_two.is_none() && g.former.is_none());
    }
}

#[test]
fn stock_hazards_mask_publication_without_erasing_measurements() {
    for kind in 0..3 {
        let mut g = Group1::default();
        for n in 0..=8 {
            let (i, t, mut q) = frame(n, n >= 6);
            if (2..=7).contains(&n) {
                match kind {
                    0 => q.lead_two = Some(car(43, 9.)),
                    1 => q.lead_cutin_risk = Some(car(42, 12.)),
                    _ => q.leads_cutin.push(car(42, 12.)),
                }
            }
            let before = fields(&q);
            g.handoff(&i, Some(t), true, &mut q);
            if n == 8 {
                assert_eq!(q.lead_two.unwrap().radar_track_id, 49);
            } else {
                assert_eq!(fields(&q), before);
            }
        }
    }
}

#[test]
fn reused_stamp_never_counts_twice_starts_a_pass_or_extends_it_indefinitely() {
    let mut g = prime();
    let (mut i, t, mut q) = frame(6, true);
    i.radar_to_model_time_s = 0.05;
    assert_eq!(
        g.handoff(&i, Some(t - 50_000_000), true, &mut q),
        Handoff::WaitingForFresh
    );
    assert!(q.lead_two.is_none());
    assert_eq!(g.former.unwrap().samples, 6);
    let (i, t, mut q) = frame(7, true);
    g.handoff(&i, Some(t), true, &mut q);
    assert!(q.lead_two.is_some());
    for n in [8, 9] {
        let (mut i, _, mut q) = frame(n, true);
        i.radar_to_model_time_s = 0.05 * (n - 7) as f64;
        g.handoff(&i, Some(t), true, &mut q);
        assert_eq!(q.lead_two.is_some(), n == 8);
    }
    assert!(g.former.is_none());
    for fault in 0..4 {
        let mut g = prime();
        let (i, t, mut q) = frame(6, true);
        g.handoff(&i, Some(t), true, &mut q);
        let (mut i, _, mut q) = frame(7, true);
        i.radar_to_model_time_s = 0.05;
        match fault {
            0 => {
                i.time_s += 0.06;
                i.radar_to_model_time_s = 0.11;
            }
            1 => {
                q.leads_center.pop();
            }
            2 => q.leads_right.push(car(49, 29.)),
            _ => i.points[1].measured = false,
        }
        g.handoff(&i, Some(t), true, &mut q);
        assert!(q.lead_two.is_none() && g.former.is_none());
    }
}

#[test]
fn scc_zero_can_seed_a_confirmed_identity_and_wait_for_a_distinct_b() {
    for delay in [1, 4, 6, 7] {
        let mut g = Group1::default();
        for n in 0..6 {
            let (i, t, mut q) = frame(n, false);
            q.lead_one.as_mut().unwrap().radar_track_id = 0;
            g.handoff(&i, Some(t), true, &mut q);
        }
        assert_eq!(g.former.unwrap().samples, 6);
        for n in 6..=7 + delay {
            let (mut i, t, mut q) = frame(n, true);
            q.lead_one.as_mut().unwrap().radar_track_id = 0;
            if n < 6 + delay {
                q.leads_center.remove(0);
                i.points.remove(0);
            }
            let before = fields(q.lead_one);
            g.handoff(&i, Some(t), true, &mut q);
            assert_eq!(fields(q.lead_one), before);
            assert_eq!(q.lead_two.is_some(), delay <= 6 && n == 7 + delay);
        }
    }
    let (mut i, t, mut q) = frame(0, false);
    q.lead_one.as_mut().unwrap().radar_track_id = 0;
    i.points.clear();
    q.leads_center.clear();
    let mut g = Group1::default();
    g.handoff(&i, Some(t), true, &mut q);
    assert!(g.former.is_none());
}

#[test]
fn scc_wait_never_survives_lost_a_or_a_braking_or_ambiguous_b() {
    for fault in 0..7 {
        let mut g = prime();
        for n in 6..10 {
            let (mut i, t, mut q) = frame(n, true);
            q.lead_one.as_mut().unwrap().radar_track_id = 0;
            if n == 7 {
                match fault {
                    0 => q.leads_center[0].a_lead_k = -0.7,
                    1 => {
                        q.leads_center[0].v_rel = 0.;
                        q.leads_center[0].v_lead = 20.;
                    }
                    2 => q.leads_center.push(Lead {
                        radar_track_id: 45,
                        ..q.leads_center[0]
                    }),
                    3 => i.points[1].measured = false,
                    4 => q.lead_one.as_mut().unwrap().d_rel = 6.,
                    5 => q.leads_center[0].a_lead_k = 999.,
                    _ => i.points[0].v_lead = 239.4,
                }
            }
            if n == 6 {
                q.leads_center.remove(0);
                i.points.remove(0);
            }
            g.handoff(&i, Some(t), true, &mut q);
            assert!(q.lead_two.is_none(), "fault {fault}, frame {n}");
        }
    }
}

#[test]
fn immediate_second_pass_requires_a_continuously_observed_former_primary() {
    let mut g = prime();
    for n in 6..=8 {
        let (i, t, mut q) = frame(n, n != 7);
        g.handoff(&i, Some(t), true, &mut q);
        assert_eq!(q.lead_two.is_some(), n != 7);
    }
}

#[test]
fn closing_margin_and_lane_departure_end_the_pass() {
    for fault in 0..5 {
        let mut g = prime();
        let (i, t, mut q) = frame(6, true);
        g.handoff(&i, Some(t), true, &mut q);
        let (mut i, t, mut q) = frame(7, true);
        match fault {
            0 => {
                let b = q.lead_one.as_mut().unwrap();
                b.v_rel = -0.21;
                b.v_lead = 19.79;
                q.leads_center[0] = *b;
            }
            1 => q.leads_center[1].v_lat = 2.6,
            2 => i.points[1].d_rel = 1000.,
            3 => i.points[1].a_lead = 999.,
            _ => q.leads_center[1].a_lead_k = 999.,
        }
        g.handoff(&i, Some(t), true, &mut q);
        assert!(q.lead_two.is_none() && g.former.is_none());
        let (i, t, mut q) = frame(8, true);
        g.handoff(&i, Some(t), true, &mut q);
        assert!(q.lead_two.is_none());
    }
}

#[test]
fn asynchronous_overlay_needs_two_selections_and_forgets_a_removed_second_slot() {
    use openpilot_plannerd::{
        fast_radar::{FastInput, FastRadarOverlay},
        radar::{Radar, RadarPoint},
    };
    let mut g = prime();
    let mut fast = FastRadarOverlay::new(0.);
    for n in 6..=10 {
        let (i, t, mut q) = frame(n, true);
        if n == 8 {
            q.lead_cutin_risk = Some(car(40, 9.));
        }
        g.handoff(&i, Some(t), true, &mut q);
        let r = Radar {
            lead_one: q.lead_one.unwrap(),
            lead_two: q.lead_two.unwrap_or_default(),
            ..Default::default()
        };
        fast.observe(&r, t, true);
        fast.observe(&r, t, true);
        let pts = [RadarPoint {
            track_id: 49,
            measured: true,
            d_rel: 29.05,
            v_rel: 0.2,
            ..Default::default()
        }];
        for age in [20_000_000u64, 150_000_000, 150_000_001] {
            let input = FastInput {
                ego_speed: 20.,
                radar_mono_ns: t,
                live_mono_ns: t + age,
                radar_valid: true,
                live_valid: true,
            };
            let f = fast.build(&r, &pts, input).unwrap();
            let refreshed = matches!(n, 7 | 10) && age <= 150_000_000;
            assert_eq!(f.lead_mask & 2 != 0, refreshed);
            assert_eq!(f.radar_state.lead_two.status, n != 8);
            assert_eq!(fields(f.radar_state.lead_one), fields(r.lead_one));
            if refreshed {
                assert!((f.radar_state.lead_two.d_rel - 29.05).abs() < 0.001)
            }
            // A rejected refresh leaves the original selection intact. A new
            // radarState without A is required to actually remove it.
            let miss = fast.build(&r, &[], input).unwrap();
            assert_eq!(miss.lead_mask, 0);
            assert_eq!(fields(miss.radar_state.lead_two), fields(r.lead_two));
        }
    }
}
