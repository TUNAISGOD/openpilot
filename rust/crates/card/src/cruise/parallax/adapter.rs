//! Use only a live Grid8 response. A stored choice or legacy session bit
//! cannot enable the selector or repurpose the driver's buttons.
use super::selector::{Base, Lead, Observation, Selector, State as Auto};
use super::*;
use openpilot_messaging::parallax::Session;

#[derive(Clone, Copy)]
pub(super) struct Receipt {
    session: Session,
    model_ns: u64,
    frame_id: u32,
    conflicted: bool,
}

pub(super) struct Adapter {
    session: Session,
    model_ns: u64,
    frame_id: u32,
    turn_speed_mode: i32,
    selector: Selector,
    pub(super) short_lfa: bool,
    pub(super) state: Auto,
}

impl Selection {
    pub(crate) fn connection(&self) -> u64 {
        self.px.as_ref().map_or(0, |px| px.session.connection)
    }

    pub(crate) fn profile(&self) -> u8 {
        self.px.as_ref().map_or(0, |px| px.session.profile as u8)
    }

    fn accept(&mut self, next: Receipt) -> bool {
        if let Some(last) = self.receipt.as_mut() {
            // Jetlink allocates connection IDs from CLOCK_MONOTONIC at HELLO.
            // A re-published old session cannot replace the current one.
            if next.session.connection < last.session.connection {
                return false;
            }
            if next.session.connection == last.session.connection {
                // The negotiated profile is immutable for a transport connection.
                last.conflicted |= next.session != last.session;
                if last.conflicted {
                    return false;
                }
                if (next.model_ns, next.frame_id) == (last.model_ns, last.frame_id) {
                    return self.px.is_some();
                }
                if next.frame_id <= last.frame_id {
                    return false;
                }
            }
            if next.model_ns <= last.model_ns {
                return false;
            }
        }
        self.receipt = Some(next);
        true
    }

    /// Run before reading buttons. Clear any old request on a mode change or
    /// reconnect, including manual modes and a reconnect to the same model.
    pub(crate) fn configure(
        &mut self,
        mode: u8,
        sm: &State,
        now: f64,
        turn_speed_mode: i32,
    ) -> bool {
        let previous = self.mode;
        let current = model(sm, now);
        let receipt = current.and_then(|m| {
            Some(Receipt {
                session: Session::read(m)?,
                model_ns: sm.topic("modelV2").ok()?.log_mono_time,
                frame_id: m.get_frame_id(),
                conflicted: false,
            })
        });
        // Mode zero may acknowledge the NOO base model. It never selects
        // Parallax, changes button handling or clears ordinary Carrot Cruise.
        let Some(Receipt {
            session,
            model_ns,
            frame_id,
            ..
        }) = receipt.filter(|r| mode <= 3 && self.accept(*r))
        else {
            *self = Self {
                receipt: self.receipt,
                ..Self::default()
            };
            return previous != 0;
        };
        if let Some(px) = &mut self.px {
            if px.session == session && previous == mode {
                px.model_ns = model_ns;
                px.frame_id = frame_id;
                px.turn_speed_mode = turn_speed_mode;
                return false;
            }
        }
        *self = Self {
            mode,
            receipt: self.receipt,
            px: Some(Adapter {
                session,
                model_ns,
                frame_id,
                turn_speed_mode,
                selector: Selector::default(),
                short_lfa: false,
                state: Auto::Off,
            }),
            ..Self::default()
        };
        previous != 0 || mode != 0
    }
}

impl Adapter {
    pub(super) fn update(
        &mut self,
        mode: u8,
        section: &mut Section,
        cruise: &CruiseState,
        cs: car_state::Reader<'_>,
        sm: &State,
        now: f64,
    ) {
        if mode != 3 {
            return;
        }
        let ns = (now * 1e9).round() as u64;
        let short = std::mem::take(&mut self.short_lfa);
        let verified = sm
            .topic("modelV2")
            .is_ok_and(|t| t.log_mono_time == self.model_ns)
            && model(sm, now).is_some_and(|m| {
                m.get_frame_id() == self.frame_id && Session::read(m) == Some(self.session)
            });
        let mut times = [0.; 33];
        let mut velocities = [0.; 33];
        let sample = self.read(cruise, cs, sm, now, &mut times, &mut velocities);
        let observation = sample.map(|(frame, mut obs)| {
            section.update(frame, ns);
            let active = section.active;
            obs.base = match section.source {
                1..=4 => Base::Maneuver { active },
                5 => Base::Signal { active },
                _ => Base::Idle,
            };
            obs
        });
        if observation.is_none() {
            *section = Section::default();
        }
        self.state = self
            .selector
            .update(
                mode,
                verified,
                cruise._lfa_button_mode,
                // READY is a preference. Missing control permission must
                // inhibit a proposal without swallowing a valid short press.
                short && cs.get_can_valid() && !cs.get_can_timeout(),
                ns,
                observation.as_ref(),
            )
            .unwrap_or(Auto::Off);
        if self.state == Auto::Off {
            *section = Section::default();
        }
    }

    fn read<'a>(
        &self,
        cruise: &CruiseState,
        cs: car_state::Reader<'_>,
        sm: &State,
        now: f64,
        times: &'a mut [f64],
        velocities: &'a mut [f64],
    ) -> Option<(Frame, Observation<'a>)> {
        use openpilot_cereal::car_capnp::car_control::h_u_d_control::VisualAlert;
        let f = Frame::read(cruise, cs, sm, now)?;
        let m = model(sm, now)?;
        let model_ns = sm.topic("modelV2").ok()?.log_mono_time;
        if !m.has_meta() {
            return None;
        }
        let event::CarControl(Ok(cc)) = fresh(sm, "carControl", now, 0.15)?.which().ok()? else {
            return None;
        };
        let event::LongitudinalPlan(Ok(plan)) =
            fresh(sm, "longitudinalPlan", now, 0.15)?.which().ok()?
        else {
            return None;
        };
        let radar = fresh(sm, "radarState", now, 0.15)?;
        let event::RadarState(Ok(r)) = radar.which().ok()? else {
            return None;
        };
        let err = r.get_radar_errors().ok()?;
        if !r.has_lead_one()
            || err.get_can_error()
            || err.get_radar_fault()
            || err.get_wrong_config()
            || err.get_radar_unavailable_temporary()
            || !(0..=2).contains(&plan.get_traffic_state())
            || !(0..=6).contains(&plan.get_x_state())
            || plan.get_signal_observation_color() > 3
            || plan.get_signal_assist_action() > 3
        {
            return None;
        }
        let l = r.get_lead_one().ok()?;
        let lead = l.get_status().then(|| Lead {
            radar: l.get_radar(),
            track: l.get_radar_track_id(),
            distance: l.get_d_rel().into(),
            speed: l.get_v_lead().into(),
            relative_speed: l.get_v_rel().into(),
        });
        let v = m.get_velocity().ok()?;
        let (t, x) = (v.get_t().ok()?, v.get_x().ok()?);
        let n = t.len() as usize;
        if n != x.len() as usize || n > times.len() || n < 3 {
            return None;
        }
        for (i, (time, speed)) in t.iter().zip(x.iter()).enumerate() {
            if !time.is_finite() || !speed.is_finite() || (i > 0 && f64::from(time) <= times[i - 1])
            {
                return None;
            }
            times[i] = time.into();
            velocities[i] = speed.into();
        }
        if times[0] != 0. || times[n - 1] < 5. {
            return None;
        }
        let fresh_turn_kph = match fresh(sm, "carrotMan", now, 0.3).and_then(|e| e.which().ok()) {
            Some(event::CarrotMan(Ok(nav))) => Some(nav.get_v_turn_speed().into()),
            _ => None,
        };
        Some((
            f,
            Observation {
                base: Base::Idle,
                speed: f.speed,
                stationary: f.stopped,
                angle_deg: f.angle,
                fresh_yaw_deg_s: f.yaw,
                lat_active: cc.get_lat_active(),
                fcw: plan.get_fcw()
                    || cc.get_hud_control().ok()?.get_visual_alert().ok()? == VisualAlert::Fcw,
                blinker: cs.get_left_blinker() || cs.get_right_blinker(),
                lane_change_off: m.get_meta().ok()?.get_lane_change_state().ok()?
                    == LaneChangeState::Off,
                model_ns: Some(model_ns),
                radar_ns: Some(radar.get_log_mono_time()),
                traffic: plan.get_traffic_state().try_into().ok()?,
                x_state: plan.get_x_state().try_into().ok()?,
                color: plan.get_signal_observation_color(),
                action: plan.get_signal_assist_action(),
                suspended: plan.get_signal_detection_suspended(),
                should_stop: plan.get_should_stop(),
                has_lead: plan.get_has_lead(),
                lead,
                turn_speed_mode: self.turn_speed_mode,
                fresh_turn_kph,
                times: &times[..n],
                velocities: &velocities[..n],
            },
        ))
    }
}
