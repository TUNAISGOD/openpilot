//! Mode 3 only. The current modelV2 session bit is shared by both releases.
//! Call configure_407 instead of configure before processing buttons only when
//! the transport provides the negotiated HELLO and its matching frame receipt.
use super::px407::{Base, Lead, Observation, Selector, State as Auto};
use super::*;

const MODEL: &str = "74830595ed4276e9b897b3a38bb214f93fa58e684e1d1ccd3ee47241813e8be9";
const SPEC: &str = "50f643820370cb61799f1c871b71ee3753ba517cc5e00a5813b1065a84cd2900";

/// From one successful Jetlink exchange. Never derive from a saved model choice.
pub(crate) struct Receipt<'a> {
    /// Effective model ID only after parallax_profile() validates this boot's profile.
    pub verified_profile: Option<&'a str>,
    pub connection: u64,
    pub protocol: u8,
    pub stateful_v2: bool,
    pub model_sha: &'a str,
    pub spec_sha: &'a str,
    pub capabilities: &'a [(&'a str, &'a str)],
    pub frame_id: u32,
    pub model_ns: u64,
    pub turn_speed_mode: i32,
}

impl Receipt<'_> {
    fn valid(&self, sm: &State, now: f64) -> bool {
        // 04c3bc80: NOO is a distinct, boot-verified policy on the device.
        let expected = match self.verified_profile {
            Some("springbock") => "carrot_parallax_v407_grid8",
            Some("springbock-noo-v8") => "carrot_springbock_noo_v8_px407_grid8",
            _ => return false,
        };
        let mut policies = self.capabilities.iter().copied().filter(|(name, _)| {
            name.starts_with("carrot_parallax_") || name.starts_with("carrot_springbock_noo_")
        });
        self.connection != 0
            && self.protocol == 2
            && self.stateful_v2
            && self.model_sha == MODEL
            && self.spec_sha == SPEC
            && policies.next() == Some((expected, SPEC))
            && policies.next().is_none()
            && (0..=3).contains(&self.turn_speed_mode)
            && sm
                .topic("modelV2")
                .is_ok_and(|t| t.log_mono_time == self.model_ns)
            && model(sm, now).is_some_and(|m| {
                m.get_frame_id() == self.frame_id
                    && m.get_action().is_ok_and(|a| a.get_parallax_session())
            })
    }
}

pub(super) struct Adapter {
    connection: u64,
    noo: bool,
    model_ns: u64,
    frame_id: u32,
    turn_speed_mode: i32,
    selector: Selector,
    pub(super) short_lfa: bool,
    pub(super) state: Auto,
}

impl Selection {
    // No policy identity on today's bus. Leave the legacy caller untouched.
    #[allow(dead_code)]
    pub(crate) fn configure_407(
        &mut self,
        mode: u8,
        sm: &State,
        now: f64,
        receipt: Option<Receipt<'_>>,
    ) -> bool {
        if mode != 3 {
            return self.configure(mode, sm, now);
        }
        let Some(r) = receipt.filter(|r| r.valid(sm, now)) else {
            return self.configure(0, sm, now);
        };
        let noo = r.verified_profile == Some("springbock-noo-v8");
        if let Some(px) = &mut self.px {
            if px.connection == r.connection {
                if px.noo != noo
                    || r.model_ns < px.model_ns
                    || (r.model_ns == px.model_ns && r.frame_id != px.frame_id)
                {
                    return self.configure(0, sm, now);
                }
                px.model_ns = r.model_ns;
                px.frame_id = r.frame_id;
                px.turn_speed_mode = r.turn_speed_mode;
                return false;
            }
        }
        *self = Self {
            mode,
            px: Some(Adapter {
                connection: r.connection,
                noo,
                model_ns: r.model_ns,
                frame_id: r.frame_id,
                turn_speed_mode: r.turn_speed_mode,
                selector: Selector::default(),
                short_lfa: false,
                state: Auto::Off,
            }),
            ..Self::default()
        };
        true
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
        let ns = (now * 1e9).round() as u64;
        let short = std::mem::take(&mut self.short_lfa);
        let verified = sm
            .topic("modelV2")
            .is_ok_and(|t| t.log_mono_time == self.model_ns)
            && model(sm, now).is_some_and(|m| {
                m.get_frame_id() == self.frame_id
                    && m.get_action().is_ok_and(|a| a.get_parallax_session())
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
            if short {
                self.selector = Selector::default();
            }
        }
        self.state = self
            .selector
            .update(
                mode,
                verified,
                cruise._lfa_button_mode,
                short && observation.is_some(),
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
