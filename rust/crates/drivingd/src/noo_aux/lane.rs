//! Lane evidence belongs to the published model frame, even when the model
//! has no signal head. Never infer an exit from a lane reached after signalling.
use openpilot_cereal::{car_capnp::car_state, log_capnp::event};
use std::collections::VecDeque;

const SECOND: u64 = 1_000_000_000;
const WINDOW: u64 = 5 * SECOND / 2;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Confidence {
    #[default]
    Unknown,
    Estimated,
    Confirmed,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub valid: bool,
    pub index: i8,
    pub confidence: Confidence,
    pub leftmost: bool,
    pub rightmost: bool,
    pub dedicated_exit: bool,
    pub exit_signal_epoch: u64,
}

#[derive(Default)]
pub struct Estimator {
    history: VecDeque<(u64, [bool; 2])>,
    last_right: Option<u64>,
    right_blinker: Option<bool>,
    // Selected path epoch, last signal time, extension still eligible.
    signal: Option<(u64, u64, bool)>,
}

impl Estimator {
    pub fn observe(
        &mut self,
        model: event::Reader<'_>,
        car: car_state::Reader<'_>,
        count: i8,
        valid: bool,
        now: u64,
    ) -> Position {
        let geometry = || {
            let event::ModelV2(Ok(data)) = model.which().ok()? else {
                return None;
            };
            let edges = data.get_road_edges().ok()?;
            let probs = data.get_lane_line_probs().ok()?;
            if edges.len() != 2 || probs.len() != 4 {
                return None;
            }
            let edge = |i| edges.get(i).get_y().ok()?.iter().next();
            Some(([-edge(0)?, edge(1)?], [probs.get(0), probs.get(3)]))
        };
        let Some((edges, outer)) = geometry().filter(|_| {
            valid && model.get_valid() && car.get_can_valid() && !car.get_can_timeout()
        }) else {
            *self = Self::default();
            return Position::default();
        };
        self.update(car, count, now, edges, outer)
    }

    fn update(
        &mut self,
        car: car_state::Reader<'_>,
        count: i8,
        now: u64,
        edges: [f32; 2],
        outer: [f32; 2],
    ) -> Position {
        if edges.iter().any(|d| !d.is_finite() || *d <= 0.)
            || outer.iter().any(|p| !(0. ..=1.).contains(p))
        {
            *self = Self::default();
            return Position::default();
        }
        if self
            .history
            .back()
            .is_some_and(|(last, _)| now <= *last || now - last > SECOND / 2)
        {
            *self = Self::default();
        }
        let near = |i: usize| edges[i] <= 3.4 || (edges[i] <= 4.6 && outer[i] < 0.25);
        self.history.push_back((now, [near(0), near(1)]));
        while self
            .history
            .front()
            .is_some_and(|(at, _)| now - at > WINDOW)
        {
            self.history.pop_front();
        }
        let confirmed = |i: usize| {
            let n = self.history.len();
            n >= 10 && self.history.iter().filter(|(_, hits)| hits[i]).count() * 100 >= n * 65
        };
        let (leftmost, rightmost) = (confirmed(0), confirmed(1));
        let [left, right] = edges;
        let (index, confidence) = match (leftmost, rightmost) {
            _ if count <= 0 => (0, Confidence::Unknown),
            (true, true) if count > 1 => (0, Confidence::Unknown),
            (true, _) => (1, Confidence::Confirmed),
            (_, true) => (count, Confidence::Confirmed),
            _ if left < 30. => (
                ((left / 3.5).ceil() as i8).clamp(1, count),
                Confidence::Estimated,
            ),
            _ => (0, Confidence::Unknown),
        };
        let recent = |seconds| {
            self.last_right
                .is_some_and(|at| now - at <= seconds * SECOND)
        };
        let dedicated_exit = count >= 2
            && (rightmost || recent(3))
            && left >= 7.5_f32.max(3. * f32::from(count) - 0.8)
            && right <= 4.3
            && outer[1] < 0.15;
        let route = car.get_vehicle_navi_display_route();
        let epoch = route.get_display_start_mono_time();
        let on = car.get_right_blinker();
        let onset = self.right_blinker.replace(on) == Some(false) && on;
        if car.get_left_blinker()
            || car.get_gear_shifter() != Ok(car_state::GearShifter::Drive)
            || !car.get_vehicle_navi_curve_route_active()
            || car.get_vehicle_navi_curve_route_state() != 1
            || !car.get_vehicle_navi_curve_road_allowed()
            || car.get_vehicle_navi_junction_type() == 2
            || route.get_status() != 2
            || route.get_display_status() != 2
            || epoch == 0
            || epoch > now
        {
            self.signal = None;
        } else if onset {
            // Check the edge only at onset. A recent vote may still
            // refer to the lane we left to pass.
            let at_edge = rightmost && (!leftmost || count == 1) && near(1);
            self.signal = (at_edge && recent(5)).then_some((epoch, now, true));
        } else if let Some((selected, last_on, stayed)) = self.signal {
            let age = now - last_on;
            let stayed = stayed && (on || recent(5) || right <= 5.5);
            let latched = age <= 15 * SECOND || (age <= 40 * SECOND && stayed && dedicated_exit);
            self.signal = (selected == epoch && (on || latched)).then_some((
                epoch,
                if on { now } else { last_on },
                stayed,
            ));
        }
        if rightmost && (!leftmost || count == 1) {
            self.last_right = Some(now);
        }
        Position {
            valid: true,
            index,
            confidence,
            leftmost,
            rightmost,
            dedicated_exit,
            exit_signal_epoch: self.signal.map_or(0, |s| s.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const STEP: u64 = SECOND / 20;
    fn car(mut c: car_state::Builder<'_>) {
        c.set_gear_shifter(car_state::GearShifter::Drive);
        c.set_vehicle_navi_curve_route_active(true);
        c.set_vehicle_navi_curve_route_state(1);
        c.set_vehicle_navi_curve_road_allowed(true);
        let mut r = c.init_vehicle_navi_display_route();
        r.set_status(2);
        r.set_display_status(2);
        r.set_display_start_mono_time(1);
    }

    #[test]
    fn edge_fraction_is_symmetric_and_invalid_frames_break_continuity() {
        let mut m = capnp::message::Builder::new_default();
        let c = m.init_root::<car_state::Builder>().into_reader();
        for side in 0..2 {
            let mut e = Estimator::default();
            for i in 1..=20 {
                let mut edges = [8., 8.];
                if i > 7 {
                    edges[side] = 4.6;
                }
                let p = e.update(c, 4, i * STEP, edges, [0.24; 2]);
                if i == 19 {
                    assert_eq!(p.confidence, Confidence::Estimated);
                }
                if i == 20 {
                    assert_eq!(p.confidence, Confidence::Confirmed);
                    assert_eq!(p.index, [1, 4][side]);
                }
            }
            assert!(!e.update(c, 4, 21 * STEP, [f32::NAN; 2], [0.; 2]).valid);
            assert_eq!(
                e.update(c, 0, 22 * STEP, [3., 9.], [0.; 2]).confidence,
                Confidence::Unknown
            );
        }
    }

    #[test]
    fn inner_lane_change_never_arms_and_exit_latch_cannot_revive() {
        for (inner, dedicated, until) in [(true, false, 0), (false, false, 15), (false, true, 40)] {
            let mut m = capnp::message::Builder::new_default();
            let mut c = m.init_root::<car_state::Builder>();
            car(c.reborrow());
            let mut e = Estimator::default();
            for i in 1..=920 {
                c.set_right_blinker((61..=100).contains(&i));
                let edges = if inner && i <= 61 {
                    [2., 9.]
                } else if dedicated || i > 401 {
                    [14., 3.]
                } else {
                    [9., 3.]
                };
                let p = e.update(c.reborrow_as_reader(), 4, i * STEP, edges, [0.; 2]);
                assert_eq!(
                    p.exit_signal_epoch != 0,
                    !inner && (61..=100 + until * 20).contains(&i),
                    "frame {i}"
                );
            }
        }
    }

    #[test]
    fn overtaking_return_to_lane_two_cannot_arm_an_exit_after_signal_cancels() {
        for (count, quick_return) in [(2, false), (2, true), (3, false), (3, true)] {
            let mut m = capnp::message::Builder::new_default();
            let mut c = m.init_root::<car_state::Builder>();
            car(c.reborrow());
            c.set_vehicle_navi_junction_type(1);
            c.set_vehicle_navi_junction_side(2);
            c.set_vehicle_navi_frw_info(4);
            let mut route = c.reborrow().get_vehicle_navi_display_route();
            route.set_turn_connectable(true);
            route.set_turn_side(2);
            route.set_display_turn_side(2);
            route.set_turn_mono_time(2);
            route.set_display_turn_mono_time(2);
            route.set_turn_distance(300.);
            let mut e = Estimator::default();
            for i in 1..=320 {
                // Also cover a recent edge vote left over from before passing.
                c.set_right_blinker((101..=140).contains(&i));
                let inner = if count == 2 { 2. } else { 5.8 };
                let edges = match i {
                    1..=40 if quick_return => [inner + 3.5, 3.],
                    1..=120 => [inner, 6.5],
                    121..=140 => [inner, 5.],
                    _ => [inner + 3.5, 3.],
                };
                let pos = e.update(c.reborrow_as_reader(), count, i * STEP, edges, [0.02; 2]);
                if i == 101 {
                    assert_eq!(pos.index, count - 1);
                    assert!(!pos.rightmost);
                }
                if i >= 180 {
                    assert!(pos.rightmost);
                    assert_eq!(pos.index, count);
                }
                assert_eq!(pos.exit_signal_epoch, 0, "{count} lanes, frame {i}");
            }
        }
    }

    #[test]
    fn hazards_opposite_merge_and_reroute_clear_the_latch() {
        for fault in 0..4 {
            let mut m = capnp::message::Builder::new_default();
            let mut c = m.init_root::<car_state::Builder>();
            car(c.reborrow());
            let mut e = Estimator::default();
            for i in 1..=70 {
                c.set_right_blinker(i == 60 || (fault == 0 && i == 61));
                c.set_left_blinker(fault <= 1 && i == 61);
                c.set_vehicle_navi_junction_type(if fault == 2 && i == 61 { 2 } else { 1 });
                if fault == 3 && i == 61 {
                    c.reborrow()
                        .get_vehicle_navi_display_route()
                        .set_display_start_mono_time(2);
                }
                let p = e.update(c.reborrow_as_reader(), 4, i * STEP, [14., 3.], [0.; 2]);
                assert_eq!(p.exit_signal_epoch != 0, i == 60);
            }
        }
    }
}
