//! Lane evidence belongs to the published model frame, even when the model
//! has no signal head. Never infer an exit from a lane reached after signalling.
use openpilot_cereal::{
    car_capnp::car_state,
    log_capnp::{event, LaneChangeDirection, LaneChangeState},
};
use std::collections::VecDeque;

const SECOND: u64 = 1_000_000_000;
const WINDOW: u64 = 5 * SECOND / 2;
const STANDSTILL_MPS: f32 = 1.5;
const ESTIMATE_DELAY: u64 = 6 * SECOND / 5;
// Limit continued curb support to about five seconds at 54 km/h. Waiting
// at a light consumes no distance, but creeping and moving off do.
const YELLOW_SUPPORT_M: f32 = 75.;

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

#[derive(Clone, Copy, Default)]
struct Frame {
    edges: [f32; 2],
    outer: [f32; 2],
    width: Option<f32>,
    left_yellow: bool,
    change: Option<(LaneChangeState, LaneChangeDirection)>,
}

impl Frame {
    fn read(model: event::Reader<'_>, left_yellow: bool) -> Option<Self> {
        let event::ModelV2(Ok(data)) = model.which().ok()? else {
            return None;
        };
        let edges = data.get_road_edges().ok()?;
        let probs = data.get_lane_line_probs().ok()?;
        if edges.len() != 2 || probs.len() != 4 {
            return None;
        }
        let edge = |i| edges.get(i).get_y().ok()?.iter().next();
        let edges = [-edge(0)?, edge(1)?];
        let outer = [probs.get(0), probs.get(3)];
        // Missing inner lines or metadata must never invalidate exit evidence.
        let width = data.get_lane_lines().ok().and_then(|lines| {
            if lines.len() != 4 || ![1, 2].iter().all(|&i| (0.7..=1.).contains(&probs.get(i))) {
                return None;
            }
            let y = |i| lines.get(i).get_y().ok()?.iter().next();
            let w = y(2)? - y(1)?;
            (w.is_finite() && w > 0.).then(|| w.clamp(2.7, 3.8))
        });
        let change = data.get_meta().ok().and_then(|m| {
            Some((
                m.get_lane_change_state().ok()?,
                m.get_lane_change_direction().ok()?,
            ))
        });
        Some(Self {
            edges,
            outer,
            width,
            left_yellow,
            change,
        })
    }
}

/// Display history only. No value from this filter enters an exit vote or signal latch.
#[derive(Default)]
struct Display {
    count: i8,
    last: (i8, Confidence),
    width: Option<f32>,
    pending: Option<(i8, u64)>,
    outer_since: Option<u64>,
    yellow_since: Option<u64>,
    // Last update and distance travelled since the last sustained yellow.
    yellow_anchor: Option<(u64, f32)>,
    origin: Option<(LaneChangeDirection, i8)>,
}

impl Display {
    fn sustained(since: &mut Option<u64>, on: bool, now: u64) -> bool {
        if !on {
            *since = None;
            return false;
        }
        now - *since.get_or_insert(now) >= SECOND
    }

    // The edges can move well before Finishing. Count from the lane at Starting,
    // and keep that target through Finishing without stepping a second time.
    fn change_target(&mut self, frame: Frame) -> Option<i8> {
        match frame.change {
            Some((LaneChangeState::LaneChangeStarting, dir)) => {
                if self.origin.is_none_or(|(old, _)| old != dir) {
                    self.origin = Some((dir, self.last.0));
                }
            }
            Some((LaneChangeState::LaneChangeFinishing, dir)) => {
                if let Some((_, index)) = self.origin.filter(|&(old, i)| old == dir && i > 0) {
                    return match dir {
                        LaneChangeDirection::Left => Some(index - 1),
                        LaneChangeDirection::Right => Some(index.saturating_add(1)),
                        LaneChangeDirection::None => None,
                    };
                }
                self.origin = None;
            }
            _ => self.origin = None,
        }
        None
    }

    fn estimate(&mut self, x: f32, width: f32, bounds: [i8; 2], now: u64) -> i8 {
        let [lo, hi] = bounds;
        let candidate = ((x / width + 0.5).round() as i8).clamp(lo, hi);
        let previous = self.last.0.clamp(lo, hi);
        let center = (f32::from(previous) - 0.5) * width;
        if self.last.0 == 0 {
            return candidate;
        }
        if (x - center).abs() <= width * 0.5 + 0.45 || previous == candidate {
            self.pending = None;
            return previous;
        }
        let (lane, since) = self.pending.get_or_insert((candidate, now));
        if *lane != candidate {
            (*lane, *since) = (candidate, now);
        }
        if now - *since < ESTIMATE_DELAY {
            previous
        } else {
            self.pending = None;
            candidate
        }
    }

    fn update(
        &mut self,
        car: car_state::Reader<'_>,
        count: i8,
        now: u64,
        frame: Frame,
        confirmed: [bool; 2],
    ) -> (i8, Confidence) {
        let speed = car.get_v_ego();
        let drive =
            car.get_gear_shifter() == Ok(car_state::GearShifter::Drive) && speed.is_finite();
        if count != self.count || !drive {
            *self = Self::default();
        }
        if count <= 0 {
            return (0, Confidence::Unknown);
        }
        if let Some((at, distance)) = &mut self.yellow_anchor {
            *distance += speed.max(0.) * ((now - *at) as f32 / SECOND as f32);
            *at = now;
            if *distance > YELLOW_SUPPORT_M {
                self.yellow_anchor = None;
            }
        }
        let moving = drive && speed >= STANDSTILL_MPS;
        if !moving {
            self.pending = None;
            self.yellow_since = None;
            self.outer_since = None;
            self.origin = None;
            if drive && self.last.0 > 0 {
                return self.last;
            }
        }
        if drive {
            self.count = count;
        }

        let [left, right] = frame.edges;
        let [leftmost, rightmost] = confirmed;
        let straight = car.get_steering_angle_deg().abs() < 25.;
        let off = matches!(frame.change, Some((LaneChangeState::Off, _)));
        if let Some(w) = frame.width.filter(|_| moving && off) {
            let width = self.width.get_or_insert(3.5);
            *width += 0.1 * (w - *width);
        }
        let width = self.width.unwrap_or(3.5);
        let road = f32::from(count) * width;
        let wide = left + right > road + 2.;
        let middle = Self::sustained(
            &mut self.outer_since,
            count >= 3 && frame.outer.iter().all(|&p| p >= 0.7),
            now,
        );
        let yellow = Self::sustained(
            &mut self.yellow_since,
            moving && off && straight && frame.left_yellow,
            now,
        );
        let target = if moving {
            self.change_target(frame)
        } else {
            None
        };
        // A confirmed yellow can vanish seconds before standstill. Continue the
        // anchor only with supporting geometry and no departure to the right.
        let curb_matches = wide && right > 4.6 && (road - width..=road + 2.).contains(&right);
        if yellow {
            self.yellow_anchor = Some((now, 0.));
        } else if !straight
            || car.get_right_blinker()
            || rightmost
            || middle
            || matches!(frame.change, Some((_, LaneChangeDirection::Right)))
            || target.is_some()
            || !(leftmost || curb_matches)
        {
            self.yellow_anchor = None;
        }

        let bounds = if count >= 3 && (middle || (!leftmost && !rightmost)) {
            [2, count - 1]
        } else {
            [1, count]
        };
        let edge = match (leftmost, rightmost) {
            _ if middle => None,
            (true, true) if count > 1 => Some(0),
            (true, _) => Some(1),
            (_, true) => Some(count),
            _ => None,
        };
        if target.is_some() || self.yellow_anchor.is_some() || edge.is_some() {
            self.pending = None;
        }
        self.last = if let Some(i) = target {
            let index = i.clamp(bounds[0], bounds[1]);
            let confidence = if edge == Some(index) {
                Confidence::Confirmed
            } else {
                Confidence::Estimated
            };
            (index, confidence)
        } else if self.yellow_anchor.is_some() {
            (1, Confidence::Confirmed)
        } else if let Some(i) = edge {
            (
                i,
                if i == 0 {
                    Confidence::Unknown
                } else {
                    Confidence::Confirmed
                },
            )
        } else {
            // A wide left edge often includes opposing traffic. Otherwise fuse
            // both measurements in metres from the left edge of the carriageway.
            let x = if wide {
                road - right
            } else {
                (left + road - right) * 0.5
            };
            (self.estimate(x, width, bounds, now), Confidence::Estimated)
        };
        self.last
    }
}

#[derive(Default)]
pub struct Estimator {
    history: VecDeque<(u64, [bool; 2])>,
    last_right: Option<u64>,
    right_blinker: Option<bool>,
    // Selected path epoch, last signal time, extension still eligible.
    signal: Option<(u64, u64, bool)>,
    display: Display,
}

impl Estimator {
    pub fn observe(
        &mut self,
        model: event::Reader<'_>,
        car: car_state::Reader<'_>,
        count: i8,
        valid: bool,
        now: u64,
        left_yellow: bool,
    ) -> Position {
        let Some(frame) = Frame::read(model, left_yellow).filter(|_| {
            valid && model.get_valid() && car.get_can_valid() && !car.get_can_timeout()
        }) else {
            *self = Self::default();
            return Position::default();
        };
        self.update(car, count, now, frame)
    }

    fn update(
        &mut self,
        car: car_state::Reader<'_>,
        count: i8,
        now: u64,
        frame: Frame,
    ) -> Position {
        let Frame { edges, outer, .. } = frame;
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
        let (index, confidence) =
            self.display
                .update(car, count, now, frame, [leftmost, rightmost]);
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
    fn frame(edges: [f32; 2], outer: [f32; 2]) -> Frame {
        Frame {
            edges,
            outer,
            change: Some((LaneChangeState::Off, LaneChangeDirection::None)),
            ..Frame::default()
        }
    }

    fn car(mut c: car_state::Builder<'_>) {
        c.set_gear_shifter(car_state::GearShifter::Drive);
        c.set_v_ego(15.);
        c.set_can_valid(true);
        c.set_vehicle_navi_curve_route_active(true);
        c.set_vehicle_navi_curve_route_state(1);
        c.set_vehicle_navi_curve_road_allowed(true);
        let mut r = c.init_vehicle_navi_display_route();
        r.set_status(2);
        r.set_display_status(2);
        r.set_display_start_mono_time(1);
    }

    #[test]
    fn standstill_holds_the_badge_only_until_a_break_in_drive_or_continuity() {
        use car_state::GearShifter::{Drive, Neutral, Park, Reverse};
        let mut m = capnp::message::Builder::new_default();
        let mut c = m.init_root::<car_state::Builder>();
        let far = frame([8., 8.], [0.; 2]);
        for gear in [Park, Reverse, Neutral, Drive] {
            car(c.reborrow());
            let mut e = Estimator::default();
            for i in 1..=40 {
                e.update(
                    c.reborrow_as_reader(),
                    3,
                    i * STEP,
                    frame([1.4, 8.], [0.; 2]),
                );
            }
            c.set_v_ego(1.49);
            for i in 50..=100 {
                let p = e.update(c.reborrow_as_reader(), 3, i * STEP, far);
                assert_eq!((p.index, p.confidence), (1, Confidence::Confirmed));
                if i == 100 {
                    assert!(!p.leftmost && !p.rightmost);
                }
                c.set_v_ego(0.);
            }
            c.set_gear_shifter(gear);
            let gap = if gear == Drive { SECOND / 2 + 1 } else { STEP };
            let p = e.update(c.reborrow_as_reader(), 3, 100 * STEP + gap, far);
            assert_eq!((p.index, p.confidence), (2, Confidence::Estimated));
            c.set_gear_shifter(Drive);
            let p = e.update(c.reborrow_as_reader(), 1, 112 * STEP, far);
            assert_eq!(p.index, 1);
        }
    }

    #[test]
    fn model_width_is_optional_clamped_and_reset_with_invalid_input() {
        let mut m = capnp::message::Builder::new_default();
        let mut c = m.init_root::<car_state::Builder>();
        car(c.reborrow());
        let mut model = capnp::message::Builder::new_default();
        let mut ev = model.init_root::<event::Builder>();
        ev.set_valid(true);
        let mut data = ev.reborrow().init_model_v2();
        let mut edges = data.reborrow().init_road_edges(2);
        edges.reborrow().get(0).init_y(1).set(0, -12.);
        edges.get(1).init_y(1).set(0, 6.);
        let mut probs = data.reborrow().init_lane_line_probs(4);
        probs.set(1, 0.9);
        probs.set(2, 0.9);
        let mut e = Estimator::default();
        let p = e.observe(
            ev.reborrow_as_reader(),
            c.reborrow_as_reader(),
            4,
            true,
            STEP,
            false,
        );
        assert_eq!(p.index, 3);
        assert!(e.display.width.is_none());
        let event::ModelV2(Ok(mut data)) = ev.reborrow().which().unwrap() else {
            unreachable!()
        };
        let mut lines = data.reborrow().init_lane_lines(4);
        lines.reborrow().get(1).init_y(1).set(0, -1.2);
        lines.get(2).init_y(1).set(0, 1.2);
        for i in 2..=80 {
            e.observe(
                ev.reborrow_as_reader(),
                c.reborrow_as_reader(),
                4,
                true,
                i * STEP,
                false,
            );
        }
        assert!((e.display.width.unwrap() - 2.7).abs() < 0.001);
        assert_eq!(e.display.last, (2, Confidence::Estimated));
        c.set_v_ego(0.);
        for i in 81..=84 {
            c.set_can_timeout(i == 81);
            c.set_can_valid(i != 82);
            ev.set_valid(i != 83);
            let p = e.observe(
                ev.reborrow_as_reader(),
                c.reborrow_as_reader(),
                4,
                i != 84,
                i * STEP,
                false,
            );
            assert!(!p.valid);
            assert!(e.display.width.is_none());
            assert_eq!(e.display.last.0, 0);
        }
        let p = e.observe(
            ev.reborrow_as_reader(),
            c.reborrow_as_reader(),
            4,
            true,
            85 * STEP,
            false,
        );
        assert_eq!(p.index, 3);
    }

    #[test]
    fn estimates_respect_middle_lanes_curb_and_outer_lines() {
        let mut m = capnp::message::Builder::new_default();
        let mut c = m.init_root::<car_state::Builder>();
        car(c.reborrow());
        let c = c.into_reader();
        for edges in [[1., 12.], [8., 8.], [19., 1.]] {
            let p = Estimator::default().update(c, 3, STEP, frame(edges, [0.; 2]));
            assert_eq!((p.index, p.confidence), (2, Confidence::Estimated));
        }
        for (edges, index) in [
            ([20., 12.], 2),
            ([20., 8.], 3),
            ([20., 5.], 4),
            ([6.9, 10.], 3),
        ] {
            let p = Estimator::default().update(c, 5, STEP, frame(edges, [0.; 2]));
            assert_eq!(p.index, index);
        }
        let mut e = Estimator::default();
        for i in 1..=30 {
            let p = e.update(c, 3, i * STEP, frame([3., 7.], [0.9; 2]));
            if i >= 21 {
                assert!(p.leftmost);
                assert_eq!((p.index, p.confidence), (2, Confidence::Estimated));
            }
        }
    }

    #[test]
    fn yellow_requires_one_moving_second_without_a_turn_or_lane_change() {
        let mut m = capnp::message::Builder::new_default();
        let mut c = m.init_root::<car_state::Builder>();
        car(c.reborrow());
        let mut e = Estimator::default();
        let mut f = frame([8., 8.], [0.; 2]);
        for i in 1..=161 {
            c.set_v_ego(if i <= 25 { 1.49 } else { 1.5 });
            c.set_steering_angle_deg(if (26..=50).contains(&i) { -25. } else { 0. });
            f.change = Some((
                if (51..=75).contains(&i) {
                    LaneChangeState::PreLaneChange
                } else {
                    LaneChangeState::Off
                },
                LaneChangeDirection::None,
            ));
            f.left_yellow = i != 90 && i <= 120;
            let p = e.update(c.reborrow_as_reader(), 3, i * STEP, f);
            assert!(!p.leftmost && !p.rightmost);
            if i < 111 {
                assert_eq!(p.index, 2);
            } else {
                assert_eq!((p.index, p.confidence), (1, Confidence::Confirmed));
            }
        }
        c.set_right_blinker(true);
        assert_eq!(e.update(c.reborrow_as_reader(), 3, 162 * STEP, f).index, 2);
    }

    #[test]
    fn yellow_support_requires_a_distant_curb_and_expires_by_distance_after_a_stop() {
        let mut m = capnp::message::Builder::new_default();
        let mut c = m.init_root::<car_state::Builder>();
        car(c.reborrow());
        for count in [2, 3] {
            let mut e = Estimator::default();
            let mut f = frame([8., 8.], [0.; 2]);
            for i in 1..=181 {
                f.left_yellow = i <= 21;
                c.set_v_ego(if (22..=80).contains(&i) { 0. } else { 15. });
                if i > 80 && count == 2 {
                    f.edges[1] = 4.;
                }
                let p = e.update(c.reborrow_as_reader(), count, i * STEP, f);
                if (21..=80).contains(&i) || (count == 3 && (81..=180).contains(&i)) {
                    assert_eq!((p.index, p.confidence), (1, Confidence::Confirmed));
                } else if i == 81 || i == 181 {
                    assert!(e.display.yellow_anchor.is_none());
                    if count == 3 {
                        assert_eq!((p.index, p.confidence), (2, Confidence::Estimated));
                    }
                }
            }
        }
    }

    #[test]
    fn estimates_reject_jitter_but_step_once_on_a_matching_completion() {
        use LaneChangeDirection::{Left, Right};
        use LaneChangeState::{LaneChangeFinishing, LaneChangeStarting};
        let mut m = capnp::message::Builder::new_default();
        let mut c = m.init_root::<car_state::Builder>();
        car(c.reborrow());
        let c = c.into_reader();
        let mut e = Estimator::default();
        for i in 1..=110 {
            let x = match i {
                1 => 5.5,
                2..=40 => {
                    if i % 2 == 0 {
                        7.6
                    } else {
                        6.4
                    }
                }
                41..=80 => 7.4,
                _ => 8.2,
            };
            let p = e.update(c, 4, i * STEP, frame([x, 14. - x], [0.; 2]));
            assert_eq!(p.index, if i < 105 { 2 } else { 3 }, "frame {i}");
        }
        let mut f = frame([8.2, 5.8], [0.; 2]);
        for (i, state, dir, expected) in [
            (111, LaneChangeStarting, Left, 3),
            (112, LaneChangeFinishing, Right, 3),
            (113, LaneChangeFinishing, Left, 3),
            (114, LaneChangeStarting, Left, 3),
            (115, LaneChangeFinishing, Left, 2),
            (116, LaneChangeFinishing, Left, 2),
        ] {
            f.change = Some((state, dir));
            assert_eq!(e.update(c, 4, i * STEP, f).index, expected);
        }
    }

    #[test]
    fn every_exit_field_keeps_its_original_frame_boundaries_while_the_badge_is_held() {
        let mut m = capnp::message::Builder::new_default();
        let mut c = m.init_root::<car_state::Builder>();
        car(c.reborrow());
        let mut e = Estimator::default();
        // At 20 Hz a full window contains 51 frames. 34 hits confirm an edge.
        for i in 1..=220 {
            c.set_v_ego(if i < 50 { 15. } else { 0. });
            c.set_right_blinker((100..=105).contains(&i));
            c.set_left_blinker(i == 155);
            let edges = match i {
                1..=60 => [2., 11.],
                61..=120 | 160..=168 | 201..=210 => [14., 3.],
                _ => [8., 8.],
            };
            let mut f = frame(edges, [0.; 2]);
            f.left_yellow = true;
            f.width = Some(2.8);
            let p = e.update(c.reborrow_as_reader(), 4, i * STEP, f);
            if i >= 50 {
                assert_eq!((p.index, p.confidence), (1, Confidence::Confirmed));
            }
            assert_eq!(
                (
                    p.leftmost,
                    p.rightmost,
                    p.dedicated_exit,
                    p.exit_signal_epoch
                ),
                (
                    (10..=77).contains(&i),
                    (94..=137).contains(&i),
                    (94..=120).contains(&i) || (160..=168).contains(&i),
                    u64::from((100..155).contains(&i))
                ),
                "frame {i}"
            );
        }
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
                let p = e.update(c, 4, i * STEP, frame(edges, [0.24; 2]));
                if i == 19 {
                    assert_eq!(p.confidence, Confidence::Estimated);
                }
                if i == 20 {
                    assert_eq!(p.confidence, Confidence::Confirmed);
                    assert_eq!(p.index, [1, 4][side]);
                }
            }
            assert!(
                !e.update(c, 4, 21 * STEP, frame([f32::NAN; 2], [0.; 2]))
                    .valid
            );
            assert_eq!(
                e.update(c, 0, 22 * STEP, frame([3., 9.], [0.; 2]))
                    .confidence,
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
                let p = e.update(c.reborrow_as_reader(), 4, i * STEP, frame(edges, [0.; 2]));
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
                let pos = e.update(
                    c.reborrow_as_reader(),
                    count,
                    i * STEP,
                    frame(edges, [0.02; 2]),
                );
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
                let p = e.update(
                    c.reborrow_as_reader(),
                    4,
                    i * STEP,
                    frame([14., 3.], [0.; 2]),
                );
                assert_eq!(p.exit_signal_epoch != 0, i == 60);
            }
        }
    }
}
