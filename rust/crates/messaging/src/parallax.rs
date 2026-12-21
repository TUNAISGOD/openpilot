//! Session and proposal fields shared by card, driving-modeld and controlsd.
use crate::state::{State, Topic};
use openpilot_cereal::log_capnp::{
    event,
    jetlink_frame_status::{Grid8Profile, Source},
    model_data_v2,
};
use std::hash::{DefaultHasher, Hash, Hasher};

fn identity(value: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish().clamp(1, u64::MAX - 1)
}

/// Zero identifies navd. MAX means the sender could not establish ownership.
pub fn route_owner(source: &str, session: &str) -> Option<u64> {
    (!source.is_empty() && !session.is_empty()).then(|| identity((source, session)))
}

fn deadline(topic: &Topic, now: f64, limit_ns: u64) -> Option<u64> {
    let received = (topic.receive_time * 1e9).round() as u64;
    let ns = (now * 1e9).round() as u64;
    let expires = received.min(topic.log_mono_time).checked_add(limit_ns)?;
    (topic.seen
        && topic.valid
        && received != 0
        && topic.log_mono_time != 0
        && ns >= received.max(topic.log_mono_time)
        && ns < expires)
        .then_some(expires)
}

/// A route may stay unchanged for many seconds. The selected owner and turn
/// instructions must still be live both at inference and on each control tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guidance {
    pub owner: u64,
    pub key: u64,
    pub instruction_ns: u64,
    pub expires_ns: u64,
}

impl Guidance {
    pub fn read(state: &State, now: f64) -> Option<Self> {
        let carrot = state.topic("carrotMan").ok()?;
        deadline(carrot, now, 300_000_000)?;
        let event::CarrotMan(Ok(c)) = carrot.event().ok()?.which().ok()? else {
            return None;
        };
        let owner = if c.get_external_route_active() {
            if !c.get_navi_control_allowed()
                || c.get_navi_lifecycle().ok()?.as_bytes() != b"guiding"
                || !(0..=1000).contains(&c.get_navi_owner_age_ms())
                || matches!(
                    c.get_navi_safety_rejection().ok()?.to_str().ok()?,
                    "off_route" | "no_owner"
                )
                || c.get_atc_type().ok()?.to_str().ok()?.contains("canceled")
            {
                return None;
            }
            route_owner(
                c.get_navi_owner().ok()?.to_str().ok()?,
                c.get_navi_session_id().ok()?.to_str().ok()?,
            )?
        } else {
            0
        };
        let route = state.topic("navRoute").ok()?;
        if !route.seen
            || !route.valid
            || route.log_mono_time == 0
            || route.log_mono_time > (now * 1e9).round() as u64
        {
            return None;
        }
        let event::NavRoute(Ok(r)) = route.event().ok()?.which().ok()? else {
            return None;
        };
        let heartbeat = owner != 0
            && r.get_carrot_route_owner() == 0
            && r.get_carrot_route_id() == 0
            && r.has_coordinates()
            && r.get_coordinates().ok()?.is_empty();
        if !heartbeat
            && (r.get_carrot_route_owner() != owner || r.get_coordinates().ok()?.len() < 2)
        {
            return None;
        }
        let nav = state.topic("navInstructionCarrot").ok()?;
        let expires_ns = deadline(nav, now, 2_000_000_000)?;
        let event::NavInstructionCarrot(Ok(ni)) = nav.event().ok()?.which().ok()? else {
            return None;
        };
        let steps = ni.get_all_maneuvers().ok()?;
        if ni.get_carrot_route_owner() != owner || steps.is_empty() {
            return None;
        }
        // Distance counts down within a maneuver. A direction change or route
        // publication invalidates the cached readout, even before the next camera frame.
        let mut h = DefaultHasher::new();
        (owner, route.log_mono_time).hash(&mut h);
        for step in steps.iter().take(2) {
            step.get_type().ok()?.as_bytes().hash(&mut h);
            step.get_modifier().ok()?.as_bytes().hash(&mut h);
        }
        Some(Self {
            owner,
            key: h.finish().max(1),
            instruction_ns: nav.log_mono_time,
            expires_ns,
        })
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NooValidity {
    pub key: u64,
    pub expires_ns: u64,
}

impl NooValidity {
    pub fn current(self, state: &State, now: f64) -> bool {
        let ns = (now * 1e9).round() as u64;
        self.key != 0
            && self
                .expires_ns
                .checked_sub(ns)
                .is_some_and(|left| (1..=500_000_000).contains(&left))
            && Guidance::read(state, now)
                .is_some_and(|g| self.key == g.key && self.expires_ns <= g.expires_ns)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Session {
    pub profile: Grid8Profile,
    pub connection: u64,
}

pub fn timely(ms: f64) -> bool {
    ms > 0. && ms < 50.
}

impl Session {
    /// The Jetlink worker verifies the v2 HELLO, graph, spec, unique policy and
    /// response sequence. Never infer the policy from the shared model SHA.
    pub fn read(model: model_data_v2::Reader<'_>) -> Option<Self> {
        let link = model.get_jetlink().ok()?;
        if !model.get_action().ok()?.get_parallax_session()
            || link.get_source() != Ok(Source::Jetlink)
            || link.get_phase().ok()?.as_bytes() != b"ACTIVE"
            || !link.get_validated()
            || link.get_native_standby()
            || link.get_loss_latched()
            || link.get_generation().ok()?.as_bytes().is_empty()
            || link.get_frame_id() != model.get_frame_id()
        {
            return None;
        }
        let profile = link.get_grid8_profile().ok()?;
        let connection = link.get_grid8_connection();
        (matches!(
            profile,
            Grid8Profile::Parallax420 | Grid8Profile::SpringbockNooV8Px420
        ) && connection != 0
            && timely(f64::from(link.get_execution_ms())))
        .then_some(Self {
            profile,
            connection,
        })
    }
}

/// Mode 3 must echo the exact section even where requests share a wire mode.
pub fn grid8_wire_mode(mode: u8, section: u8) -> Option<u8> {
    match (mode, section) {
        (1 | 2, 0) => Some(mode),
        (3, 1 | 3) => Some(2),
        (3, 4 | 5) => Some(1),
        _ => None,
    }
}

#[test]
fn policy_session_rejects_retired_profiles_even_with_valid_timing() {
    use Grid8Profile::*;
    for (profile, accepted) in [
        (Grid8Profile::None, false),
        (Parallax407, false),
        (SpringbockNooV8, false),
        (Parallax420, true),
        (SpringbockNooV8Px420, true),
    ] {
        let mut packet = capnp::message::Builder::new_default();
        let mut model = packet.init_root::<model_data_v2::Builder<'_>>();
        model.set_frame_id(12);
        model.reborrow().init_action().set_parallax_session(true);
        let mut link = model.reborrow().init_jetlink();
        link.set_frame_id(12);
        link.set_source(Source::Jetlink);
        link.set_phase("ACTIVE");
        link.set_generation("test");
        link.set_validated(true);
        link.set_execution_ms(25.);
        link.set_grid8_profile(profile);
        link.set_grid8_connection(99);
        assert_eq!(
            Session::read(model.into_reader()).is_some(),
            accepted,
            "{profile:?}"
        );
    }
}
