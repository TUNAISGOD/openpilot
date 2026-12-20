use super::*;
use State::*;

fn sample() -> Observation<'static> {
    Observation {
        speed: 15.,
        lane_change_off: true,
        lat_active: true,
        fresh_yaw_deg_s: Some(0.),
        ..Observation::default()
    }
}

#[derive(Default)]
struct Scene {
    px: Selector,
    now: u64,
}

impl Scene {
    fn armed() -> Self {
        let mut s = Self {
            now: 1000 * MS,
            ..Self::default()
        };
        assert_eq!(s.px.update(3, true, 2, true, s.now, None), Some(Ready));
        s
    }

    fn step(&mut self, mut f: Observation<'_>) -> State {
        self.now += 50 * MS;
        f.model_ns.get_or_insert(self.now);
        f.radar_ns.get_or_insert(self.now);
        self.px
            .update(3, true, 2, false, self.now, Some(&f))
            .unwrap()
    }
}

#[test]
fn boot_and_mode_changes_require_a_new_short_lfa() {
    let mut p = Selector::default();
    for (mode, verified) in [(0, true), (1, true), (2, true), (3, false), (4, true)] {
        assert_eq!(p.update(mode, verified, 2, true, 1, None), None);
        assert_eq!(p.update(3, true, 2, false, 2, None), Some(Off));
        assert_eq!(p.update(3, true, 2, true, 3, None), Some(Ready));
    }
    assert_eq!(p.update(3, true, 1, true, 4, None), Some(Off));
    assert_eq!(p.update(3, true, 2, false, 5, None), Some(Off));
    assert_eq!(p.update(3, true, 2, true, 6, None), Some(Ready));
    assert_eq!(p.update(3, true, 2, true, 7, None), Some(Off));
}

fn red() -> Observation<'static> {
    Observation {
        base: Base::Signal { active: true },
        speed: 0.,
        stationary: true,
        should_stop: true,
        traffic: 1,
        x_state: 5,
        color: 1,
        action: 1,
        ..sample()
    }
}
fn green() -> Observation<'static> {
    Observation {
        speed: 0.,
        stationary: true,
        traffic: 2,
        color: 2,
        action: 3,
        ..sample()
    }
}
fn departed() -> Scene {
    let mut s = Scene::armed();
    assert_eq!(s.step(red()), Section);
    assert_eq!(s.step(green()), Ready);
    s
}

#[test]
fn crossing_requires_a_real_red_stop_confirmed_green_and_motion() {
    for (r, g) in [(false, true), (true, false), (false, false)] {
        let mut s = Scene::armed();
        if r {
            s.step(red());
        }
        if g {
            s.step(green());
        }
        for _ in 0..15 {
            assert_eq!(s.step(sample()), Ready);
        }
    }
    let mut s = departed();
    for _ in 0..20 {
        assert_eq!(s.step(green()), Ready);
    }
    for _ in 0..4 {
        assert_eq!(s.step(sample()), Ready);
    }
    assert_eq!(s.step(sample()), Crossing);
}

#[test]
fn crossing_expires_on_straight_time_or_distance_and_cannot_reenter() {
    for (speed, angle_deg, frames) in [(10., 0., 80), (2., 0., 180), (10., 17., 130)] {
        let mut s = departed();
        let f = Observation {
            speed,
            angle_deg,
            ..sample()
        };
        for i in 0..frames + 10 {
            assert_eq!(
                s.step(f),
                if (4..frames).contains(&i) {
                    Crossing
                } else {
                    Ready
                },
                "frame {i}"
            );
        }
    }
}

#[test]
fn interrupted_crossing_forgets_the_departure() {
    for i in 0..17 {
        let mut s = departed();
        for _ in 0..5 {
            s.step(sample());
        }
        assert_eq!(s.step(sample()), Crossing);
        let mut f = sample();
        match i {
            0 => f.has_lead = true,
            1 => f.fcw = true,
            2 => f.blinker = true,
            3 => f.lane_change_off = false,
            4 => f.suspended = true,
            5 => f.should_stop = true,
            6 => f.fresh_yaw_deg_s = None,
            7 => f.fresh_yaw_deg_s = Some(f64::NAN),
            8 => f.angle_deg = 26.,
            9 => f.lat_active = false,
            10 => f.radar_ns = Some(s.now - 100 * MS),
            11 => f.model_ns = Some(s.now + 51 * MS),
            12 => s.now += 100 * MS,
            13 => f.action = 1,
            14 => f.speed = -0.00001,
            15 => f.base = Base::Maneuver { active: false },
            _ => {
                assert_eq!(s.px.update(3, true, 2, false, s.now, None), Some(Ready));
            }
        }
        assert_eq!(s.step(f), Ready, "case {i}");
        for _ in 0..10 {
            assert_eq!(s.step(sample()), Ready);
        }
    }
}

fn curve() -> Observation<'static> {
    Observation {
        times: &[0., 2., 4., 6.],
        velocities: &[15., 14., 13., 11.],
        turn_speed_mode: 1,
        fresh_turn_kph: Some(-50.),
        ..sample()
    }
}
fn stopped() -> Observation<'static> {
    Observation {
        lead: Some(Lead {
            radar: true,
            track: 42,
            distance: 70.,
            speed: 0.2,
            relative_speed: -14.8,
        }),
        turn_speed_mode: 0,
        ..curve()
    }
}

#[test]
fn forecast_and_target_have_independent_confirmation_times() {
    for (mut f, expected) in [(curve(), Curve), (stopped(), StoppedLead)] {
        let mut s = Scene::armed();
        for _ in 0..10 {
            assert_eq!(s.step(f), Ready);
        }
        assert_eq!(s.step(f), expected);
        if let Some(ref mut l) = f.lead {
            l.track += 1;
        } else {
            f.fresh_turn_kph = Some(50.);
        }
        for _ in 0..5 {
            assert_eq!(s.step(f), Ready);
        }
        assert_eq!(s.step(f), expected);
        f.base = Base::Maneuver { active: true };
        assert_eq!(s.step(f), Section);
        f.base = Base::Idle;
        assert_eq!(s.step(f), Ready);
    }
}

#[test]
fn repeated_frames_and_reversing_time_do_not_accumulate_evidence() {
    let mut s = Scene::armed();
    let mut f = stopped();
    f.model_ns = Some(s.now);
    for _ in 0..15 {
        assert_eq!(s.step(f), Ready);
    }
    for _ in 0..10 {
        assert_eq!(s.step(stopped()), Ready);
    }
    assert_eq!(s.step(stopped()), StoppedLead);
    s.now -= 100 * MS;
    assert_eq!(s.step(stopped()), Ready);
}

#[test]
fn invalid_forecast_or_unconfirmed_target_never_requests_deceleration() {
    for i in 0..18 {
        let mut f = if i < 5 { stopped() } else { curve() };
        match i {
            0 => f.lead.as_mut().unwrap().radar = false,
            1 => f.lead.as_mut().unwrap().distance = 81.,
            2 => f.lead.as_mut().unwrap().speed = 2.,
            3 => f.lead.as_mut().unwrap().relative_speed = -3.,
            4 => f.lead.as_mut().unwrap().track = -1,
            5 => f.turn_speed_mode = 0,
            6 => f.fresh_turn_kph = None,
            7 => f.has_lead = true,
            8 => f.times = &[0., 2., 2., 6.],
            9 => f.velocities = &[15., 14., f64::NAN, 11.],
            10 => f.times = &[],
            11 => f.velocities = &[15.; 4],
            12 => f.should_stop = true,
            13 => f.color = 3,
            14 => f.action = 2,
            15 => f.speed = 23.,
            16 => f.blinker = true,
            _ => f.radar_ns = Some(1),
        }
        let mut s = Scene::armed();
        for _ in 0..16 {
            assert_eq!(s.step(f), Ready, "case {i}");
        }
    }
}
