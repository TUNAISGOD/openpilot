//! Low-speed stop & go corrections on the planner's output acceleration
//! (`StopGoLongAssist`: 1 stop guard, 2 also departure go, 3 also soft stop).
//!
//! Ported from `joongyu01/carrot-wip-dev` (`openpilot/selfdrive/controls/lib/stop_go_assist.py`),
//! extended with 0..=10 `StopGoStopStrength` and `StopGoStartStrength` (`5` = 100% baseline).

use crate::lead::Lead;

pub const LOW_SPEED: f64 = 3.0;
pub const STOP_GUARD_LEAD_SPEED: f64 = 0.3;
pub const STOP_GUARD_MIN_ACCEL: f64 = -1.5;
pub const STOP_GUARD_MIN_GAP: f64 = 0.2;

pub const SOFT_SPEED: f64 = 2.0;
pub const SOFT_END_SPEED: f64 = 0.5;
pub const SOFT_END_ACCEL: f64 = -0.5;
pub const SOFT_MIN_GAP: f64 = 2.5;
/// How far the guard's stop point may slide past the stop distance.
pub const STOP_SLIDE: f64 = 0.5;

pub const DEPART_WINDOW: f64 = 3.0;
pub const DEPART_ACCEL: f64 = 1.2;
pub const DEPART_LEAD_DV: f64 = 0.3;
pub const DEPART_LEAD_ACCEL: f64 = 0.1;
pub const DEPART_MIN_GAP: f64 = 2.5;
pub const DEFAULT_STRENGTH: i32 = 5;

pub fn stop_guard_min_accel(level: i32) -> f64 {
    let clamped = level.clamp(0, 10);
    if clamped == 0 {
        0.0
    } else {
        -0.5 - 0.2 * f64::from(clamped)
    }
}

pub fn depart_accel(level: i32) -> f64 {
    let clamped = level.clamp(0, 10);
    if clamped == 0 {
        0.0
    } else {
        0.2 + 0.2 * f64::from(clamped)
    }
}

fn stopped_lead(a_target: f64, v_ego: f64, lead: &Lead, top_speed: f64) -> bool {
    0.1 < v_ego
        && v_ego < top_speed
        && a_target <= 0.0
        && lead.status
        && lead.v_lead.abs() < STOP_GUARD_LEAD_SPEED
}

fn stop_accel(v_ego: f64, room: f64) -> f64 {
    -(v_ego * v_ego) / (2.0 * room.max(STOP_GUARD_MIN_GAP))
}

/// Room to the guard's stop point: the stop distance. Where that is no longer
/// reachable, the point slides on toward the soft stop's minimum gap, by a
/// third of what is left and at most `STOP_SLIDE`. The guard used to keep
/// aiming at a point behind the car there and asked for its full braking,
/// against the soft stop, which plans to end between the two (IONIQ 5 PE
/// route 00000068 25:49: the lead settles 3.7 m ahead at 0.6 m/s and the
/// target steps -0.30 -> -0.57).
///
/// A distance that is not a finite number leaves no room, for the full braking.
fn guard_room(lead: &Lead, stop_distance: f64) -> f64 {
    if !lead.d_rel.is_finite() || !stop_distance.is_finite() {
        return STOP_GUARD_MIN_GAP;
    }
    let slide = ((lead.d_rel - SOFT_MIN_GAP) / 3.0).min(STOP_SLIDE);
    (lead.d_rel - stop_distance).max(slide)
}

pub fn stop_guard(a_target: f64, v_ego: f64, lead: &Lead, stop_distance: f64) -> f64 {
    stop_guard_scaled(a_target, v_ego, lead, stop_distance, DEFAULT_STRENGTH)
}

pub fn stop_guard_scaled(
    a_target: f64,
    v_ego: f64,
    lead: &Lead,
    stop_distance: f64,
    level: i32,
) -> f64 {
    if level.clamp(0, 10) == 0 || !stopped_lead(a_target, v_ego, lead, LOW_SPEED) {
        return a_target;
    }
    let min_accel = stop_guard_min_accel(level);
    a_target.min(min_accel.max(stop_accel(v_ego, guard_room(lead, stop_distance))))
}

pub fn soft_stop(a_target: f64, v_ego: f64, lead: &Lead) -> f64 {
    if !stopped_lead(a_target, v_ego, lead, SOFT_SPEED)
        || lead.d_rel - SOFT_MIN_GAP <= STOP_GUARD_MIN_GAP
    {
        return a_target;
    }
    let frac = ((v_ego - SOFT_END_SPEED) / (SOFT_SPEED - SOFT_END_SPEED)).clamp(0.0, 1.0);
    let floor = SOFT_END_ACCEL + (STOP_GUARD_MIN_ACCEL - SOFT_END_ACCEL) * frac;
    a_target.max(floor.min(stop_accel(v_ego, lead.d_rel - SOFT_MIN_GAP)))
}

pub fn departure_go(v_ego: f64, lead: &Lead, since_standstill: f64, track_stable: bool) -> bool {
    since_standstill <= DEPART_WINDOW
        && v_ego < LOW_SPEED
        && track_stable
        && lead.status
        && lead.radar
        && lead.v_lead - v_ego > DEPART_LEAD_DV
        && lead.a_lead_k > DEPART_LEAD_ACCEL
        && lead.d_rel > DEPART_MIN_GAP
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lead(d_rel: f64, v_lead: f64, a_lead_k: f64, radar: bool) -> Lead {
        Lead {
            status: true,
            radar,
            d_rel,
            v_lead,
            a_lead_k,
            ..Lead::default()
        }
    }

    #[test]
    fn stop_guard_strengthens_weak_low_speed_braking() {
        let stopped = lead(7.0, 0.0, 0.0, true);
        let out = stop_guard(-0.2, 2.0, &stopped, 5.0);
        assert!((out - -1.0).abs() < 1e-9);
        assert_eq!(stop_guard(-1.4, 2.0, &stopped, 5.0), -1.4);
    }

    #[test]
    fn a_distance_that_is_not_finite_keeps_the_full_braking() {
        let full = stop_guard_min_accel(DEFAULT_STRENGTH);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(guard_room(&lead(bad, 0., 0., true), 5.), STOP_GUARD_MIN_GAP);
            assert_eq!(guard_room(&lead(7., 0., 0., true), bad), STOP_GUARD_MIN_GAP);
            assert_eq!(stop_guard(-0.2, 2., &lead(bad, 0., 0., true), 5.), full);
            assert_eq!(stop_guard(-0.2, 2., &lead(7., 0., 0., true), bad), full);
        }
    }

    #[test]
    fn stop_guard_and_depart_accel_scale_0_to_10() {
        assert_eq!(stop_guard_min_accel(0), 0.0);
        assert!((stop_guard_min_accel(1) - -0.7).abs() < 1e-9);
        assert!((stop_guard_min_accel(5) - STOP_GUARD_MIN_ACCEL).abs() < 1e-9);
        assert!((stop_guard_min_accel(10) - -2.5).abs() < 1e-9);

        let tight = lead(5.5, 0.0, 0.0, true);
        assert_eq!(stop_guard_scaled(-0.2, 2.0, &tight, 5.0, 0), -0.2);
        assert!((stop_guard_scaled(-0.2, 2.0, &tight, 5.0, 5) - -1.5).abs() < 1e-9);
        assert!((stop_guard_scaled(-0.2, 2.0, &tight, 5.0, 10) - -2.5).abs() < 1e-9);

        assert_eq!(depart_accel(0), 0.0);
        assert!((depart_accel(1) - 0.4).abs() < 1e-9);
        assert!((depart_accel(5) - DEPART_ACCEL).abs() < 1e-9);
        assert!((depart_accel(10) - 2.2).abs() < 1e-9);
    }

    #[test]
    fn soft_stop_eases_but_respects_min_gap() {
        let stopped = lead(5.0, 0.0, 0.0, true);
        let out = soft_stop(-1.2, 0.5, &stopped);
        assert!((out - SOFT_END_ACCEL).abs() < 1e-9);
        let close = lead(2.6, 0.0, 0.0, true);
        assert_eq!(soft_stop(-1.2, 0.5, &close), -1.2);
    }

    #[test]
    fn departure_go_requires_stable_radar_lead_pulling_away() {
        let moving = lead(3.5, 1.0, 0.2, true);
        assert!(departure_go(0.0, &moving, 0.5, true));
        assert!(!departure_go(0.0, &moving, 0.5, false));
        assert!(!departure_go(0.0, &moving, 3.5, true));
        let vision = lead(3.5, 1.0, 0.2, false);
        assert!(!departure_go(0.0, &vision, 0.5, true));
    }

    fn stopped(d_rel: f64) -> Lead {
        lead(d_rel, 0.0, 0.0, true)
    }

    fn near(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
    }

    /// One stop point for the guard: the stop distance, sliding on by at most
    /// `STOP_SLIDE`, and never past the soft stop's minimum gap.
    #[test]
    fn guard_stop_point_slides_without_a_step() {
        for stop in [4.0, 4.3, 5.5] {
            let mut previous = guard_room(&stopped(12.0), stop);
            for cm in (270..1200).rev() {
                let gap = f64::from(cm) / 100.0;
                let room = guard_room(&stopped(gap), stop);
                assert!((0.0..=0.0101).contains(&(previous - room)), "{gap}");
                assert!(
                    room <= gap - SOFT_MIN_GAP + 1e-9,
                    "{gap}: past the minimum gap"
                );
                assert!(room <= (gap - stop).max(0.0) + STOP_SLIDE + 1e-9, "{gap}");
                if gap >= stop + STOP_SLIDE {
                    near(room, gap - stop);
                }
                previous = room;
            }
        }
    }

    /// IONIQ 5 PE route 00000068 25:49: the lead settles 3.7 m ahead of a
    /// 0.6 m/s crawl. The correction stops short of the soft stop's floor
    /// (-0.57, where the two used to meet) and still ends over 2.5 m.
    #[test]
    fn guard_and_soft_stop_agree_inside_the_stop_distance() {
        let ahead = stopped(3.7);
        let guarded = stop_guard(-0.3, 0.6, &ahead, 4.0);
        near(guarded, -0.45);
        near(soft_stop(guarded, 0.6, &ahead), guarded);
        // Too fast for the slid stop point: the soft floor still decides.
        let fast = stop_guard(-0.3, 1.0, &ahead, 4.0);
        near(fast, -1.25);
        near(soft_stop(fast, 1.0, &ahead), -0.5 - 0.5 / 1.5);
    }

    /// Every StopGoStopStrength keeps its cap, and for each StopDistanceCarrot
    /// the guard only ever brakes less than it did, never less than asked.
    #[test]
    fn every_strength_keeps_its_cap_and_never_brakes_harder_than_before() {
        for stop in [2.0, 4.0, 5.5, 6.0, 8.0] {
            for level in 0..=10 {
                for cm in (200..1200).step_by(10) {
                    let ahead = stopped(f64::from(cm) / 100.0);
                    for v_ego in [0.2, 0.6, 1.0, 2.0, 2.9] {
                        let now = stop_guard_scaled(-0.3, v_ego, &ahead, stop, level);
                        if level == 0 {
                            near(now, -0.3);
                            continue;
                        }
                        let cap = stop_guard_min_accel(level);
                        let old = cap.max(stop_accel(v_ego, ahead.d_rel - stop)).min(-0.3);
                        assert!(cap <= now && now <= -0.3, "{level} {stop} {cm} {v_ego}");
                        assert!(old - 1e-9 <= now, "{level} {stop} {cm} {v_ego}");
                        if ahead.d_rel >= stop + STOP_SLIDE {
                            near(now, old);
                        }
                    }
                }
            }
        }
    }

    /// At the minimum gap no room is left: the guard asks for its full braking.
    #[test]
    fn at_the_minimum_gap_the_guard_still_brakes_fully() {
        for (level, cap) in [(1, -0.7), (5, -1.5), (10, -2.5)] {
            for gap in [SOFT_MIN_GAP, 2.2] {
                near(stop_guard_scaled(-0.2, 1.2, &stopped(gap), 5.5, level), cap);
                near(soft_stop(cap, 1.2, &stopped(gap)), cap);
            }
        }
    }
}
