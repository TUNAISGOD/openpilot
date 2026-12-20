//! Standalone port of db28363 car/parallax_auto.py. Deliberately absent from
//! the production module tree. No cruise, actuator, DM or bus writes.
//! Run with rustc --edition=2021 --test px407.rs.

const MS: u64 = 1_000_000;
const GAP: u64 = 150 * MS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    Section = 1,
    Off = 2,
    Crossing = 3,
    Curve = 4,
    StoppedLead = 5,
    Ready = 6,
}

#[derive(Clone, Copy)]
pub struct Lead {
    pub radar: bool,
    pub track: i32,
    pub distance: f64,
    pub speed: f64,
    pub relative_speed: f64,
}

/// Existing Section decides route ownership, approach, exit and debounce.
/// A pending turn/fork also blocks extra assistance. Signal stops may prime Crossing.
#[derive(Clone, Copy, Default)]
pub enum Base {
    #[default]
    Idle,
    Maneuver {
        active: bool,
    },
    Signal {
        active: bool,
    },
}

/// Only supply Some after the existing Frame::read safety checks. In particular,
/// keep this fork's CAN timeout, paddle, session and nonnegative-speed checks.
/// Timestamps use monotonic ns. Missing/invalid samples are None, never zero age.
#[derive(Clone, Copy, Default)]
pub struct Observation<'a> {
    pub base: Base,
    pub speed: f64,
    pub stationary: bool,
    pub angle_deg: f64,
    pub fresh_yaw_deg_s: Option<f64>, // validated by yaw_rate()
    pub lat_active: bool,
    pub fcw: bool,
    pub blinker: bool,
    pub lane_change_off: bool,
    pub model_ns: Option<u64>,
    pub radar_ns: Option<u64>,
    pub traffic: u8,
    pub x_state: u8,
    pub color: u8,
    pub action: u8,
    pub suspended: bool,
    pub should_stop: bool,
    pub has_lead: bool,
    pub lead: Option<Lead>, // leadOne.status, including non-radar leads
    pub turn_speed_mode: i32,
    pub fresh_turn_kph: Option<f64>, // carrotMan age < 300 ms
    pub times: &'a [f64],
    pub velocities: &'a [f64],
}

impl Observation<'_> {
    fn stop_signal(&self) -> bool {
        self.traffic == 1 || self.action == 1 || matches!(self.color, 1 | 3)
    }

    fn braking(&self) -> bool {
        let (t, v) = (self.times, self.velocities);
        if t.len() != v.len()
            || t.len() < 3
            || t[0] != 0.
            || t[t.len() - 1] < 5.
            || !t.iter().chain(v).all(|x| x.is_finite())
            || t.windows(2).any(|w| w[0] >= w[1])
            || (v[0] - self.speed).abs() >= 5. / 3.6
        {
            return false;
        }
        let loss = |s| {
            let i = t.partition_point(|&x| x < s);
            let f = (s - t[i - 1]) / (t[i] - t[i - 1]);
            v[0] - (v[i - 1] + f * (v[i] - v[i - 1]))
        };
        loss(3.) >= 4. / 3.6 && loss(5.) >= 8. / 3.6
    }

    fn target(&self) -> Option<Target> {
        let kph = self.speed * 3.6;
        if !(25. ..82.).contains(&kph)
            || self.stationary
            || self.should_stop
            || self.action != 0
            || self.stop_signal()
        {
            return None;
        }
        if let Some(l) = self.lead {
            return (l.radar
                && l.track >= 0
                && l.distance > 4.
                && l.distance <= 80.
                && l.speed.abs() < 2.
                && l.relative_speed > -self.speed - 3.
                && l.relative_speed < -2.
                && (self.speed + l.relative_speed - l.speed).abs() < 3.)
                .then_some(Target::Lead(l.track));
        }
        let limit = self.fresh_turn_kph?;
        (matches!(self.turn_speed_mode, 1 | 2)
            && !self.has_lead
            && limit.abs() > 0.
            && limit.abs() <= kph + 5.)
            .then_some(Target::Curve(limit > 0.))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Lead(i32),
    Curve(bool),
}

#[derive(Default)]
struct Approach {
    last: Option<u64>,
    forecast: Option<u64>,
    target: Option<(Target, u64)>,
}

impl Approach {
    fn update(&mut self, f: &Observation<'_>, frame: u64) -> State {
        if self.last != Some(frame) {
            if self.last.is_none_or(|prev| !continuous(frame, prev)) {
                *self = Self::default();
            }
            self.last = Some(frame);
            if f.braking() {
                self.forecast.get_or_insert(frame);
            } else {
                self.forecast = None;
            }
        }
        let Some((start, key)) = self.forecast.zip(f.target()) else {
            self.target = None;
            return State::Ready;
        };
        let (old, since) = self.target.get_or_insert((key, frame));
        if *old != key {
            self.target = Some((key, frame));
            return State::Ready;
        }
        if frame - start < 500 * MS || frame - *since < 250 * MS {
            return State::Ready;
        }
        match key {
            Target::Lead(_) => State::StoppedLead,
            Target::Curve(_) => State::Curve,
        }
    }
}

#[derive(Default)]
enum Crossing {
    #[default]
    Idle,
    Red(u64),
    Green(u64),
    Moving {
        start: u64,
        last: u64,
        distance: f64,
        straight: Option<u64>,
    },
}

impl Crossing {
    fn update(&mut self, f: &Observation<'_>, now: u64) -> State {
        if f.suspended || f.has_lead || f.lead.is_some() {
            *self = Self::Idle;
            return State::Ready;
        }
        if f.stop_signal() {
            if f.stationary
                && f.speed < 0.1
                && f.traffic == 1
                && f.x_state == 5
                && f.color == 1
                && f.action == 1
            {
                *self = Self::Red(now);
            } else if !f.stationary || f.color == 3 || !matches!(self, Self::Red(_)) {
                *self = Self::Idle;
            }
            return State::Ready;
        }
        if let Self::Red(red) = self {
            if now - *red > 3000 * MS {
                *self = Self::Idle;
            } else if f.action == 3 && f.traffic == 2 && f.color == 2 && f.speed < 5. / 3.6 {
                *self = Self::Green(now);
            }
        }
        if let Self::Green(green) = self {
            if now - *green > 4000 * MS || f.action == 2 || (f.stationary && f.action != 3) {
                *self = Self::Idle;
            } else if !f.stationary && f.speed >= 5. / 3.6 && !f.should_stop {
                *self = Self::Moving {
                    start: now,
                    last: now,
                    distance: 0.,
                    straight: None,
                };
            }
        }
        let Self::Moving {
            start,
            last,
            distance,
            straight,
        } = self
        else {
            return State::Ready;
        };
        *distance += f.speed * (now - *last) as f64 * 1e-9;
        *last = now;
        let yaw = f.fresh_yaw_deg_s.unwrap_or(f64::INFINITY).abs();
        let angle = f.angle_deg.abs();
        if f.stationary
            || f.speed < 0.3
            || f.should_stop
            || !f.lat_active
            || !yaw.is_finite()
            || yaw > 8.
            || angle > 25.
            || now - *start >= 9000 * MS
            || *distance >= 65.
        {
            *self = Self::Idle;
            return State::Ready;
        }
        if *distance < 35. || yaw > 3. || angle > 12. {
            *straight = None;
        } else if now - *straight.get_or_insert(now) >= 500 * MS {
            *self = Self::Idle;
            return State::Ready;
        }
        if now - *start >= 200 * MS {
            State::Crossing
        } else {
            State::Ready
        }
    }
}

fn continuous(now: u64, then: u64) -> bool {
    now.checked_sub(then).is_some_and(|dt| dt < GAP)
}

#[derive(Default)]
pub struct Selector {
    armed: bool,
    last: Option<u64>,
    crossing: Crossing,
    approach: Approach,
}

impl Selector {
    fn reset_evidence(&mut self) {
        self.last = None;
        self.crossing = Crossing::default();
        self.approach = Approach::default();
    }

    /// None leaves the legacy selector in charge. Only an independently verified
    /// V4.0.7 session may enter here. short_lfa is a single short-release event.
    pub fn update(
        &mut self,
        mode: u8,
        verified_407: bool,
        lfa_mode: i32,
        short_lfa: bool,
        now: u64,
        sample: Option<&Observation<'_>>,
    ) -> Option<State> {
        if mode != 3 || !verified_407 {
            *self = Self::default();
            return None;
        }
        if lfa_mode != 2 {
            *self = Self::default();
        } else if short_lfa {
            self.armed = !self.armed;
            self.reset_evidence();
        }
        if !self.armed {
            return Some(State::Off);
        }
        let Some(f) =
            sample.filter(|f| f.speed.is_finite() && f.speed >= 0. && f.angle_deg.is_finite())
        else {
            self.reset_evidence();
            return Some(State::Ready);
        };
        if self.last.is_some_and(|last| !continuous(now, last)) {
            self.reset_evidence();
        }
        self.last = Some(now);
        let fresh = |t: &u64| *t > 0 && continuous(now, *t);
        let extra = match f.model_ns.filter(fresh) {
            Some(frame)
                if !matches!(f.base, Base::Maneuver { .. })
                    && !f.fcw
                    && !f.blinker
                    && f.lane_change_off
                    && f.radar_ns.filter(fresh).is_some() =>
            {
                let crossing = self.crossing.update(f, now);
                if matches!(self.crossing, Crossing::Green(_) | Crossing::Moving { .. }) {
                    self.approach = Approach::default();
                    crossing
                } else {
                    self.approach.update(f, frame)
                }
            }
            _ => {
                self.reset_evidence();
                State::Ready
            }
        };
        Some(match f.base {
            Base::Maneuver { active } | Base::Signal { active } => {
                if active {
                    State::Section
                } else {
                    State::Ready
                }
            }
            Base::Idle => extra,
        })
    }
}

#[cfg(test)]
#[path = "px407_tests.rs"]
mod tests;
