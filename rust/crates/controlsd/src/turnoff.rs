//! Not going after a car that turns off to the left.
//!
//! In a lane for both straight and left the driving models steer after the car ahead when
//! it turns left at the junction, though nothing asks for a turn: on 12-19 08:57 (route 56
//! segment 5) the command went to 50 degrees left at 25 km/h until the driver pulled the
//! wheel back. Only the path bends then. The lane lines the model draws, unsure as they are
//! in a junction, still run straight on; where the road itself bends they do so 1 to 3 s
//! before the path does. And the model does not expect a turn: its own turns, also those
//! without a turn signal in alleys and car parks, come with a turn probability of 0.5 to
//! 0.7, this one with 0.04.
//!
//! So while nothing asks for a turn, a green was in view in the last 8 s, the car ahead is
//! leaving the lane to the left, the lines have not bent to the left in the last 4 s and
//! the path turns away from the lane, it is held to the lane. A path that only shifts to the
//! side is left alone: on 12-12 the car ahead and this one passed a car that stood beyond
//! the junction, and holding the lane would have steered at it.
//!
//! Every frame of 30 h went through this code (1108 km with ramps, alleys and winding roads,
//! 11-08..12-23): it acts at the first place, 1 s before the driver did, and for 0.8 s (a
//! radius of 52 instead of 35 m) in a left turn that the driver meant without a signal. The
//! car ahead and the lines alone would make it 28 places, most of them real bends, ramps and
//! turns.
//!
//! Only to the left, for 3 s at most, and never against a driver who steers left. It takes
//! left steering away and never steers to the right by itself: after a lost Jetson,
//! `jetlink_handoff.rs` gives up steering when the command changes sides.
//! Model y and curvature are positive to the right.

use crate::centering::at;

const DT: f64 = 0.01;
const SPEED: std::ops::Range<f64> = 8. / 3.6..50. / 3.6;
const GREEN_S: f64 = 8.;
const BEND_S: f64 = 4.;
/// The lane centre 20 m ahead lies this far to the left where the road bends.
const BEND: f64 = 1.;
/// The path 20 m ahead leaves the lane centre by this much, and ends to do so.
const PULL: f64 = 3.;
const PULL_END: f64 = 1.5;
/// It is a turn while it is there this many times as far off as 15 m ahead (12-19: 2.4).
/// Passing a car that stands beyond the junction it runs beside the lane (12-12: 1.1).
const TURNING: f64 = 1.8;
const NEAR: f64 = 15.;
const FAR: f64 = 20.;
const CONFIRM_S: f64 = 0.1;
const HOLD_S: f64 = 3.;
/// Left curvature still allowed beyond the lane's own.
const SPARE: f64 = 1. / 250.;
/// The radar measures from the bumper, the model from the camera.
const RADAR_TO_CAMERA: f64 = 1.52;

pub struct Sample<'a> {
    /// No lane change, turn, ATC, turn signal or expected turn, and the driver does not
    /// steer to the left.
    pub allowed: bool,
    /// The camera sees a green now.
    pub green: bool,
    pub speed: f64,
    pub model_curvature: f64,
    /// Distance and offset to the left (m) of the car ahead.
    pub lead: Option<[f64; 2]>,
    pub lane_x: &'a [f64],
    pub left_y: &'a [f64],
    pub right_y: &'a [f64],
    pub path_x: &'a [f64],
    pub path_y: &'a [f64],
}

#[derive(Default)]
pub struct TurnoffHold {
    /// Seconds left of the last green and of the last bend.
    green: f64,
    bend: f64,
    /// Seconds for which the path has been pulled, and held.
    seen: f64,
    held: f64,
}

impl TurnoffHold {
    /// The curvature to follow: the model's, or the lane's where the path is pulled off.
    pub fn limit(&mut self, s: &Sample<'_>) -> f64 {
        let k = s.model_curvature;
        self.green = if s.green { GREEN_S } else { self.green - DT };
        let centre = |x: f64| Some((at(s.lane_x, s.left_y, x)? + at(s.lane_x, s.right_y, x)?) / 2.);
        let path = |x: f64| at(s.path_x, s.path_y, x);
        let (Some(near), Some(far), Some(path_near), Some(path_far)) =
            (centre(NEAR), centre(FAR), path(NEAR), path(FAR))
        else {
            self.stop();
            return k;
        };
        self.bend = if -far >= BEND { BEND_S } else { self.bend - DT };
        let pulled = far - path_far;
        let holding = self.held > 0.;
        if !(s.allowed && SPEED.contains(&s.speed) && k < 0.)
            || pulled < if holding { PULL_END } else { PULL }
            || pulled < TURNING * (near - path_near)
        {
            self.stop();
            return k;
        }
        if !holding {
            let leaving = s.lead.is_some_and(|[distance, left]| {
                (1.5..28.).contains(&distance)
                    && at(s.lane_x, s.left_y, distance + RADAR_TO_CAMERA)
                        .is_some_and(|line| -left < line + 0.5)
            });
            if !(leaving && self.green > 0. && self.bend <= 0.) {
                self.stop();
                return k;
            }
            self.seen += DT;
            if self.seen < CONFIRM_S - 1e-9 {
                return k;
            }
        }
        // After that the driver sees where the car goes, and the model decides again.
        self.held += DT;
        if self.held > HOLD_S {
            return k;
        }
        k.max((2. * near / NEAR.powi(2) - SPARE).min(0.))
    }

    /// Another mode steered meanwhile, so what the lines did is not known: they have to be
    /// seen for as long as after a bend before the lane is held again.
    pub fn reset(&mut self) {
        *self = Self {
            bend: BEND_S,
            ..Self::default()
        };
    }

    fn stop(&mut self) {
        self.seen = 0.;
        self.held = 0.;
    }
}

#[cfg(test)]
mod tests {
    use super::{Sample, TurnoffHold, SPARE};

    const X: [f64; 6] = [0., 5., 10., 15., 20., 30.];
    /// 12-19 08:57 at 15.0 s: the lines straight on, the path after the car ahead.
    const LEFT: [f64; 6] = [-1.9, -1.8, -1.8, -1.9, -2.2, -3.2];
    const RIGHT: [f64; 6] = [1.3, 1.4, 1.5, 1.4, 1.2, 0.3];
    const PATH: [f64; 6] = [0., -0.2, -1.0, -2.5, -5.6, -12.];
    const WISH: f64 = -1. / 75.;

    fn scene() -> Sample<'static> {
        Sample {
            allowed: true,
            green: false,
            speed: 25. / 3.6,
            model_curvature: WISH,
            lead: Some([9., 2.2]),
            lane_x: &X,
            left_y: &LEFT,
            right_y: &RIGHT,
            path_x: &X,
            path_y: &PATH,
        }
    }
    /// The curvatures of `steps` hundredths of a second, a green 3 s before.
    fn run(steps: usize, change: impl Fn(&mut Sample<'static>)) -> Vec<f64> {
        let mut hold = TurnoffHold::default();
        let mut before = scene();
        before.path_y = &[0.; 6];
        before.green = true;
        hold.limit(&before);
        before.green = false;
        for _ in 0..300 {
            assert_eq!(hold.limit(&before), WISH, "a path in the lane");
        }
        let mut s = scene();
        change(&mut s);
        (0..steps).map(|_| hold.limit(&s)).collect()
    }

    #[test]
    fn a_car_that_turns_off_is_not_followed() {
        let out = run(400, |_| {});
        assert!(out[..9].iter().all(|k| *k == WISH), "not before 0.1 s");
        let lane = 2. * (LEFT[3] + RIGHT[3]) / 2. / 225.;
        assert!(out[9..300]
            .iter()
            .all(|k| (k - (lane - SPARE)).abs() < 1e-12));
        assert!(out[320..].iter().all(|k| *k == WISH), "3 s at most");
        // It goes on when the car ahead is out of sight.
        let mut hold = TurnoffHold::default();
        let mut s = scene();
        s.green = true;
        for _ in 0..20 {
            hold.limit(&s);
        }
        s.lead = None;
        assert!(hold.limit(&s) > WISH);
        // The path is back in the lane: the model's own again.
        s.path_y = &[0.; 6];
        assert_eq!(hold.limit(&s), WISH);
    }

    #[test]
    fn nothing_in_a_turn_that_is_meant() {
        let free =
            |change: &dyn Fn(&mut Sample<'static>)| run(100, change).iter().all(|k| *k == WISH);
        assert!(!free(&|_| {}));
        assert!(
            free(&|s| s.allowed = false),
            "asked for, or the driver steers left"
        );
        assert!(free(&|s| s.lead = None), "nobody ahead");
        assert!(
            free(&|s| s.lead = Some([9., 0.8])),
            "the car ahead keeps its lane"
        );
        assert!(free(&|s| s.lead = Some([35., 5.])), "far ahead");
        assert!(free(&|s| s.speed = 60. / 3.6));
        // 12-12: past a car that stands beyond the junction, here by a whole lane.
        const PASS: [f64; 6] = [0., -0.4, -1.3, -2.3, -3.6, -3.8];
        assert!(
            free(&|s| s.path_y = &PASS),
            "beside the lane, not away from it"
        );
        assert!(
            run(100, |s| s.model_curvature = 0.01)
                .iter()
                .all(|k| *k == 0.01),
            "to the right"
        );
    }

    #[test]
    fn a_ramp_and_a_winding_road_are_driven_as_the_model_wants() {
        // 12-18 21:19 (route 54 segment 169), 1.7 s before the path left the lane.
        const BENT_LEFT: [f64; 6] = [-1.4, -1.5, -1.9, -2.6, -3.6, -6.6];
        const BENT_RIGHT: [f64; 6] = [1.6, 1.5, 1.2, 0.5, -0.4, -3.1];
        let mut hold = TurnoffHold::default();
        let mut s = scene();
        s.green = true;
        s.path_y = &[0.; 6];
        hold.limit(&s);
        (s.left_y, s.right_y) = (&BENT_LEFT, &BENT_RIGHT);
        hold.limit(&s);
        s.green = false;
        // The lines are lost in the bend and look straight again; the path does not.
        (s.left_y, s.right_y, s.path_y) = (&LEFT, &RIGHT, &PATH);
        for _ in 0..390 {
            assert_eq!(hold.limit(&s), WISH);
        }
        // No light in the last 8 s: not a junction with one.
        let mut hold = TurnoffHold::default();
        let mut s = scene();
        for _ in 0..500 {
            assert_eq!(hold.limit(&s), WISH);
        }
        s.green = true;
        for _ in 0..12 {
            hold.limit(&s);
        }
        assert!(hold.limit(&s) > WISH);
    }

    #[test]
    fn a_broken_model_output_passes_through() {
        let mut hold = TurnoffHold::default();
        let mut s = scene();
        s.green = true;
        s.lane_x = &[];
        for _ in 0..50 {
            assert_eq!(hold.limit(&s), WISH);
        }
        s.lane_x = &X;
        s.path_y = &[f64::NAN; 6];
        for _ in 0..50 {
            assert_eq!(hold.limit(&s), WISH);
        }
        s.path_y = &PATH;
        s.model_curvature = f64::NAN;
        assert!(hold.limit(&s).is_nan());
    }

    /// A hold that has seen a green and 4 s of straight lines.
    fn ready() -> TurnoffHold {
        let mut hold = TurnoffHold::default();
        let mut s = scene();
        s.green = true;
        s.path_y = &[0.; 6];
        for _ in 0..401 {
            assert_eq!(hold.limit(&s), WISH);
        }
        hold
    }

    #[test]
    fn only_from_8_to_50_kmh() {
        let acts = |speed: f64| {
            let mut hold = ready();
            let mut s = scene();
            s.speed = speed;
            (0..50).any(|_| hold.limit(&s) != WISH)
        };
        for speed in [8., 25., 49.9] {
            assert!(acts(speed / 3.6), "{speed}");
        }
        for speed in [0., 7.9, 50., 51., 120., -25.] {
            assert!(!acts(speed / 3.6), "{speed}");
        }
        for speed in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(!acts(speed), "{speed}");
        }
    }

    #[test]
    fn a_veto_ends_a_hold_at_once() {
        let vetoes: [fn(&mut Sample<'static>); 5] = [
            |s| s.allowed = false,
            |s| s.speed = 0.,
            |s| s.speed = 51. / 3.6,
            |s| s.path_y = &[0.; 6],
            |s| s.right_y = &[],
        ];
        for veto in vetoes {
            let mut hold = ready();
            for _ in 0..50 {
                hold.limit(&scene());
            }
            assert!(hold.limit(&scene()) > WISH);
            let mut s = scene();
            veto(&mut s);
            assert_eq!(hold.limit(&s), WISH);
            // and it has to be confirmed anew
            for _ in 0..9 {
                assert_eq!(hold.limit(&scene()), WISH);
            }
            assert!(hold.limit(&scene()) > WISH);
        }
    }

    #[test]
    fn it_does_not_go_on_beyond_three_seconds() {
        let mut hold = ready();
        let mut s = scene();
        s.green = true;
        let out: Vec<f64> = (0..3000).map(|_| hold.limit(&s)).collect();
        let held = out.iter().filter(|k| **k != WISH).count();
        assert!((299..=301).contains(&held), "{held}");
        assert!(out[311..].iter().all(|k| *k == WISH));
    }

    #[test]
    fn the_last_green_counts_for_eight_seconds() {
        let after = |steps: usize| {
            let mut hold = ready();
            let mut s = scene();
            s.path_y = &[0.; 6];
            for _ in 0..steps {
                hold.limit(&s);
            }
            (0..50).any(|_| hold.limit(&scene()) != WISH)
        };
        assert!(after(780));
        assert!(!after(800));
    }

    #[test]
    fn a_real_bend_to_the_left_is_followed() {
        // The lines bend with the path, a green in view all the time.
        const LEFT_BEND: [f64; 6] = [-1.7, -1.9, -2.6, -3.8, -5.4, -10.];
        const RIGHT_BEND: [f64; 6] = [1.7, 1.5, 0.8, -0.4, -2., -6.6];
        const PATH_BEND: [f64; 6] = [0., -0.3, -1.1, -2.9, -7., -13.];
        let mut hold = ready();
        let mut s = scene();
        s.green = true;
        (s.left_y, s.right_y, s.path_y) = (&LEFT_BEND, &RIGHT_BEND, &PATH_BEND);
        for _ in 0..500 {
            assert_eq!(hold.limit(&s), WISH);
        }
    }

    #[test]
    fn left_steering_is_only_ever_reduced() {
        // Lines that run off to the right would ask for a turn to the right.
        const LEFT_R: [f64; 6] = [-1.8, -1.6, -1.1, 0., 1.6, 5.];
        const RIGHT_R: [f64; 6] = [1.8, 2., 2.5, 3.6, 5.2, 8.6];
        let mut held = 0;
        for (left, right) in [(&LEFT, &RIGHT), (&LEFT_R, &RIGHT_R)] {
            for wish in [-1e-9, -0.002, -0.005, WISH, -0.03, -0.2] {
                let mut hold = ready();
                let mut s = scene();
                (s.left_y, s.right_y, s.model_curvature) = (left, right, wish);
                for _ in 0..400 {
                    let k = hold.limit(&s);
                    assert!((wish..=0.).contains(&k), "{wish} -> {k}");
                    held += usize::from(k != wish);
                }
            }
        }
        assert!(held > 1000, "{held}");
    }

    #[test]
    fn numbers_that_are_none_neither_hold_nor_stay() {
        const BAD: [f64; 3] = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
        for bad in BAD {
            for lead in [[bad, 2.2], [bad, bad]] {
                let mut hold = ready();
                let mut s = scene();
                s.lead = Some(lead);
                assert!((0..50).all(|_| hold.limit(&s) == WISH), "{lead:?}");
            }
            for k in [bad, -bad] {
                let mut hold = ready();
                let mut s = scene();
                s.model_curvature = k;
                let out = hold.limit(&s);
                assert!(out.is_nan() == k.is_nan() && (out.is_nan() || out == k));
            }
            let broken: &'static [f64; 6] = Box::leak(Box::new([bad; 6]));
            let mut hold = ready();
            for change in [
                (|s: &mut Sample<'static>, y| s.left_y = y) as fn(&mut Sample<'static>, _),
                |s, y| s.right_y = y,
                |s, y| s.path_y = y,
                |s, y| s.lane_x = y,
                |s, y| s.path_x = y,
            ] {
                let mut s = scene();
                change(&mut s, &broken[..]);
                assert!((0..50).all(|_| hold.limit(&s) == WISH));
            }
            // Good frames work again right away: nothing broken was remembered.
            let out: Vec<f64> = (0..10).map(|_| hold.limit(&scene())).collect();
            assert!(out.iter().all(|k| k.is_finite()));
            assert!(out[9] > WISH);
        }
        // A lead whose side is not a number leaves no lane.
        let mut hold = ready();
        let mut s = scene();
        s.lead = Some([9., f64::NAN]);
        assert!((0..50).all(|_| hold.limit(&s) == WISH));
    }

    #[test]
    fn after_another_mode_the_lines_are_watched_first() {
        let mut hold = ready();
        for _ in 0..50 {
            hold.limit(&scene());
        }
        assert!(hold.limit(&scene()) > WISH);
        hold.reset();
        let mut s = scene();
        s.green = true;
        for _ in 0..399 {
            assert_eq!(hold.limit(&s), WISH);
        }
        assert!((0..15).any(|_| hold.limit(&s) > WISH));
    }
}
