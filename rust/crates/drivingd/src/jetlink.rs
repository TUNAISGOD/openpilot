use crate::{noo_v8::Corrections, parallax::Request, publication::Messages, Error};
use openpilot_cereal::log_capnp::{
    event, jetlink_frame_status, jetlink_frame_status::Grid8Profile, model_data_v2,
};
use openpilot_jetlink::{
    px420_wire::{Profile, Scene, LEAD_SECONDS},
    runtime::{Status, LINK_WARNING_SECS},
    transition::{Phase, Source},
};
use openpilot_messaging::parallax::{timely, NooValidity, Session};
use openpilot_params::Params;
pub fn raw_predictions(
    requested: bool,
    source: Source,
    native: &[u8],
) -> Result<Option<&[u8]>, Error> {
    if !requested {
        return Ok(None);
    }
    match source {
        Source::Native => Ok(Some(native)),
        Source::Jetlink => Err(Error::JetlinkRawPredictionsUnavailable),
    }
}
pub fn persist(
    params: &Params,
    stored: &mut Option<(bool, bool)>,
    status: &Status,
) -> Result<(), Error> {
    let state = (
        status.decision.source == Source::Jetlink,
        status.decision.loss_latched,
    );
    if *stored != Some(state) {
        params.put_bool("JetlinkActive", state.0)?;
        params.put_bool("JetlinkLossLatched", state.1)?;
        *stored = Some(state);
    }
    Ok(())
}
fn fill(
    mut builder: jetlink_frame_status::Builder<'_>,
    status: &Status,
    handoff: Option<u32>,
    standby_guard: bool,
) {
    builder.set_source(match status.decision.source {
        Source::Native => jetlink_frame_status::Source::Native,
        Source::Jetlink => jetlink_frame_status::Source::Jetlink,
    });
    builder.set_phase(match status.decision.phase {
        Phase::Off => "OFF",
        Phase::Preparing => "PREPARING",
        Phase::Ready => "READY",
        Phase::Active => "ACTIVE",
        Phase::Lost => "LOST",
    });
    builder.set_loss_latched(status.decision.loss_latched);
    builder.set_generation(&status.generation);
    builder.set_frame_id(handoff.unwrap_or(status.frame));
    builder.set_execution_ms(status.execution_ms as f32);
    builder.set_validated(status.validated);
    builder.set_native_standby(handoff.is_some());
    builder.set_handoff_mono_time(status.handoff_mono_time);
    builder.set_delay_mono_time(status.delay_mono_time);
    builder.set_standby_guard(standby_guard);
}
/// Never convert a missing Grid8 response into a legacy session. Both
/// releases have the same graph SHA and can return the same stock tensors.
pub fn policy_session(
    sha: &str,
    selected: Option<Profile>,
    receipt: Option<(Profile, u64)>,
) -> Option<Session> {
    if sha != selected?.model() {
        return None;
    }
    match (selected, receipt) {
        (Some(expected), Some((profile, connection))) if profile == expected && connection != 0 => {
            let profile = match profile {
                // The V4.2.14 retrain keeps the 4.2.0 cereal payload and control gates.
                // Only the version-pinned Jetlink handshake selects a policy.
                Profile::Px421 => Grid8Profile::Parallax420,
                // r2 has its own engine and HELLO, but uses exactly the PX420 action policy.
                Profile::NooV8 | Profile::NooV8R2 => Grid8Profile::SpringbockNooV8Px420,
            };
            Some(Session {
                profile,
                connection,
            })
        }
        _ => None,
    }
}

pub struct Policy<'a> {
    pub session: Session,
    pub request: Request,
    pub scene: Option<&'a Scene>,
    pub noo: Corrections,
    pub validity: Option<NooValidity>,
}

impl Policy<'_> {
    fn publish(&self, mut model: model_data_v2::Builder<'_>, status: &Status) -> Result<(), Error> {
        let Session {
            profile,
            connection,
        } = self.session;
        if connection == 0
            || !matches!(
                profile,
                Grid8Profile::Parallax420 | Grid8Profile::SpringbockNooV8Px420
            )
            || !timely(status.execution_ms)
        {
            return Ok(());
        }
        let mut link = model.reborrow().get_jetlink()?;
        link.set_grid8_profile(profile);
        link.set_grid8_connection(connection);
        let mut action = model.reborrow().get_action()?;
        action.set_parallax_session(true);
        let is_noo = profile == Grid8Profile::SpringbockNooV8Px420;
        let in_range = |x: &f32| (-0.2..=0.2).contains(x);
        if let Some(validity) = self.validity.filter(|_| is_noo) {
            action.set_noo_map_used(true);
            action.set_noo_guidance_key(validity.key);
            action.set_noo_expires_mono_time(validity.expires_ns);
            if let Some(base) = self
                .noo
                .base
                .filter(in_range)
                .filter(|_| validity.key != 0 && validity.expires_ns != 0)
            {
                action.set_noo_curvature(base);
                action.set_noo_active(true);
            }
        }
        let req = self.request;
        let Some(px) = status.parallax.filter(|px| {
            req.connection == connection
                && req.wire_mode() == Some(px.mode)
                && (px.mode != 1 || px.curvature == 0.)
                && (-3.5..=2.).contains(&px.acceleration)
                && in_range(&px.curvature)
        }) else {
            return Ok(());
        };
        if px.mode == 2 && action.reborrow_as_reader().get_noo_active() {
            if let Some(steering) = self.noo.steering.filter(in_range) {
                action.set_noo_steering_active(true);
                action.set_noo_steering_curvature(steering);
            }
        }
        action.set_parallax_mode(req.mode);
        action.set_parallax_section(req.section);
        action.set_parallax_acceleration(px.acceleration);
        action.set_parallax_curvature(px.curvature);
        action.set_parallax_should_stop(px.should_stop && !matches!(req.section, 4 | 5));
        model.set_parallax_head("V4.2.0");
        if let Some(scene) = self.scene {
            publish_scene(model.init_parallax_scene(), scene)?;
        }
        Ok(())
    }
}

/// The auxiliary head is for display only. Never overwrite planner inputs.
fn publish_scene(
    mut out: model_data_v2::parallax_scene::Builder<'_>,
    scene: &Scene,
) -> capnp::Result<()> {
    out.set_x(&scene.x[..])?;
    out.set_lane_lines_y(scene.lane_y.as_flattened())?;
    out.set_lane_line_stds(scene.lane_std.as_flattened())?;
    out.set_lane_line_probs(&scene.lane_prob[..])?;
    out.set_road_edges_y(scene.edge_y.as_flattened())?;
    out.set_road_edge_stds(scene.edge_std.as_flattened())?;
    let mut leads = out.init_leads(3);
    let times = LEAD_SECONDS.map(f32::from);
    for (i, samples) in scene.lead.iter().enumerate() {
        let mut lead = leads.reborrow().get(i as u32);
        lead.set_prob(scene.lead_prob[i]);
        lead.set_t(&times[..])?;
        lead.set_x(&samples.map(|s| s[0])[..])?;
        lead.set_y(&samples.map(|s| s[1])[..])?;
        lead.set_v(&samples.map(|s| s[2])[..])?;
        lead.set_a(&samples.map(|s| s[3])[..])?;
    }
    Ok(())
}

pub fn publication(
    messages: &mut Messages,
    status: &Status,
    fresh: bool,
    native_standby: Option<u32>,
    standby_guard: bool,
    policy: Option<Policy<'_>>,
) -> Result<(), Error> {
    let mut handoff = None;
    if let Some(frame) = native_standby
        .filter(|_| standby_guard && fresh && status.decision.source == Source::Native)
    {
        let model = messages.model.get_root_as_reader::<event::Reader>()?;
        let driving = messages.driving.get_root_as_reader::<event::Reader>()?;
        if let (event::ModelV2(m), event::DrivingModelData(d)) = (model.which()?, driving.which()?)
        {
            if model.get_valid()
                && driving.get_valid()
                && m?.get_frame_id() == frame
                && d?.get_frame_id() == frame
            {
                handoff = Some(frame);
            }
        }
    }
    for message in [
        &mut messages.model,
        &mut messages.driving,
        &mut messages.pose,
    ] {
        let mut root = message.get_root::<event::Builder>()?;
        if !fresh {
            root.set_valid(false);
        }
        let valid = root.reborrow_as_reader().get_valid();
        match root.which()? {
            event::ModelV2(value) => {
                let mut model = value?;
                let same_frame = model.reborrow_as_reader().get_frame_id() == status.frame;
                let mut link = model.reborrow().init_jetlink();
                fill(link.reborrow(), status, handoff, standby_guard);
                if valid
                    && fresh
                    && same_frame
                    && status.validated
                    && !status.generation.is_empty()
                    && status.decision.source == Source::Jetlink
                    && status.decision.phase == Phase::Active
                {
                    if let Some(px) = policy.as_ref().filter(|_| !status.decision.loss_latched) {
                        px.publish(model, status)?;
                    } else if let Some(logits) = status
                        .lane_audit
                        .filter(|a| a.iter().all(|x| x.is_finite()))
                    {
                        let mut list = link.init_t6w5_lane_logits(7);
                        for (index, value) in (0..7).zip(logits) {
                            list.set(index, value);
                        }
                    }
                }
            }
            event::DrivingModelData(value) => {
                fill(value?.init_jetlink(), status, handoff, standby_guard)
            }
            event::CameraOdometry(_) => {}
            _ => return Err(Error::Contract("Jetlink publication topic")),
        }
    }
    Ok(())
}

/// Include publication and serialization work in the Grid8 deadline. A late
/// readout must neither be applied nor seed the following frame's history.
pub fn reject_grid8(
    messages: &mut Messages,
    readout: &mut crate::noo_v8::Readout,
    status: &Status,
) -> Result<(), Error> {
    *readout = Default::default();
    let root = messages.model.get_root::<event::Builder>()?;
    let event::ModelV2(value) = root.which()? else {
        return Err(Error::Contract("Grid8 model publication"));
    };
    let mut model = value?;
    model.set_parallax_head("");
    model.reborrow().init_parallax_scene();
    model.init_action();
    publication(messages, status, false, None, false, None)
}

/// Keep display freshness independent of Params' change-only restart flags.
pub struct ModelStatusWriter {
    path: std::path::PathBuf,
    next: f64,
    previous: Option<(bool, String, Option<&'static str>)>,
    generation: String,
    profile: Option<Profile>,
}
impl ModelStatusWriter {
    pub fn new(path: &std::path::Path) -> Self {
        Self {
            path: path.to_owned(),
            next: 0.0,
            previous: None,
            generation: String::new(),
            profile: None,
        }
    }
    pub fn update(&mut self, status: &Status, detail: &str, now: f64) -> Result<(), Error> {
        self.update_selected(
            status,
            detail,
            now,
            openpilot_jetlink::contract::SHA256,
            None,
        )
    }
    pub fn update_selected(
        &mut self,
        status: &Status,
        detail: &str,
        now: f64,
        sha256: &str,
        profile: Option<Profile>,
    ) -> Result<(), Error> {
        let active = status.decision.source == Source::Jetlink;
        let error = if active {
            String::new()
        } else {
            detail.chars().take(240).collect()
        };
        let warning = status
            .link_warning
            .filter(|warning| (0.0..LINK_WARNING_SECS).contains(&(now - warning.observed_at)));
        let current = (active, error, warning.map(|warning| warning.kind));
        if self.previous.as_ref() == Some(&current)
            && self.profile == profile
            && self.generation == status.generation
            && now < self.next
        {
            return Ok(());
        }
        openpilot_jetlink::status::write(
            &self.path,
            &serde_json::json!({
                "active":active,"updated":now,"error":current.1,"generation":status.generation,
            "ready":matches!(status.decision.phase,Phase::Ready|Phase::Active),"sha256":sha256,
            "model":openpilot_jetlink::status::model_name(sha256), "grid8_profile":profile.map(|p| p.id()),
                "frame_id":status.frame,"validated":status.validated,"link_warning":warning,
            }),
        )?;
        self.previous = Some(current);
        self.generation.clone_from(&status.generation);
        self.profile = profile;
        // Coalesce repeated warnings on the usual heartbeat, but refresh by the
        // displayed event's expiry so a newer event of the same kind isn't hidden.
        self.next = now + 1.0;
        if let Some(warning) = warning {
            self.next = self.next.min(warning.observed_at + LINK_WARNING_SECS);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::message::Builder;
    use openpilot_jetlink::transition::Decision;

    fn messages(driving_frame: u32) -> Messages {
        let mut model = Builder::new_default();
        let mut root = model.init_root::<event::Builder>();
        root.set_valid(true);
        root.init_model_v2().set_frame_id(42);
        let mut driving = Builder::new_default();
        let mut root = driving.init_root::<event::Builder>();
        root.set_valid(true);
        root.init_driving_model_data().set_frame_id(driving_frame);
        let mut pose = Builder::new_default();
        pose.init_root::<event::Builder>().init_camera_odometry();
        Messages {
            model,
            driving,
            pose,
        }
    }

    #[test]
    fn repeated_link_warnings_refresh_without_writing_on_every_frame() {
        use openpilot_jetlink::{runtime::LinkWarning, status::read_json};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model.json");
        let mut writer = ModelStatusWriter::new(&path);
        let delay = |frame_id, observed_at, ms| {
            Some(LinkWarning {
                kind: "delay",
                frame_id,
                observed_at,
                execution_ms: Some(ms),
            })
        };
        let mut status = Status {
            decision: Decision {
                source: Source::Jetlink,
                phase: Phase::Active,
                loss_latched: false,
                reset_required: false,
            },
            generation: "live-session".into(),
            handoff_mono_time: 0,
            delay_mono_time: 0,
            frame: 28178,
            execution_ms: 37.85,
            validated: true,
            link_warning: delay(28177, 20.0, 59.407),
            lane_audit: None,
            parallax: None,
        };
        writer.update(&status, "", 20.0).unwrap();
        status.link_warning = delay(28183, 20.3, 64.5);
        status.frame = 28184;
        writer.update(&status, "", 20.35).unwrap();
        let first = read_json(&path);
        assert_eq!(first["link_warning"]["frame_id"], 28177);
        assert_eq!(first["link_warning"]["execution_ms"], 59.407);
        writer.update(&status, "", 21.0).unwrap();
        let next = read_json(&path);
        assert_eq!(next["link_warning"]["frame_id"], 28183);
        assert_eq!(next["link_warning"]["execution_ms"], 64.5);

        writer.update(&status, "", 22.0).unwrap();
        status.link_warning = delay(28221, 22.2, 55.0);
        status.frame = 28222;
        writer.update(&status, "", 22.3).unwrap();
        assert_eq!(read_json(&path)["link_warning"]["frame_id"], 28221);
        writer.update(&status, "", 24.2).unwrap();
        assert!(read_json(&path)["link_warning"].is_null());
        status.generation = "new-owner".into();
        writer.update(&status, "", 24.25).unwrap();
        assert_eq!(read_json(&path)["generation"], "new-owner");
    }

    #[test]
    fn marks_only_the_valid_same_frame_native_handoff_in_both_messages() {
        let mut status = Status {
            decision: Decision {
                source: Source::Native,
                phase: Phase::Preparing,
                loss_latched: false,
                reset_required: false,
            },
            generation: "jetson".into(),
            handoff_mono_time: 900_000_000,
            delay_mono_time: 899_000_000,
            frame: 41,
            execution_ms: 48.,
            validated: false,
            link_warning: None,
            lane_audit: None,
            parallax: None,
        };
        for (source, fresh, driving_frame, handoff, expected) in [
            (Source::Native, true, 42, Some(42), true),
            (Source::Native, true, 42, None, false),
            (Source::Native, false, 42, Some(42), false),
            (Source::Native, true, 43, Some(42), false),
            (Source::Jetlink, true, 42, Some(42), false),
        ] {
            status.decision.source = source;
            let mut messages = messages(driving_frame);
            publication(&mut messages, &status, fresh, handoff, true, None).unwrap();
            let model = messages
                .model
                .get_root_as_reader::<event::Reader>()
                .unwrap();
            let driving = messages
                .driving
                .get_root_as_reader::<event::Reader>()
                .unwrap();
            let (event::ModelV2(model), event::DrivingModelData(driving)) =
                (model.which().unwrap(), driving.which().unwrap())
            else {
                panic!("model topics changed");
            };
            for wire in [
                model.unwrap().get_jetlink().unwrap(),
                driving.unwrap().get_jetlink().unwrap(),
            ] {
                assert_eq!(wire.get_native_standby(), expected);
                assert_eq!(wire.get_handoff_mono_time(), 900_000_000);
                assert_eq!(wire.get_delay_mono_time(), 899_000_000);
                assert!(wire.get_standby_guard());
                assert_eq!(wire.get_frame_id(), if expected { 42 } else { 41 });
                assert_eq!(wire.get_phase().unwrap(), "PREPARING");
            }
        }
    }

    #[test]
    fn parallax_proposals_require_the_same_requested_and_validated_frame() {
        let action = openpilot_jetlink::parallax::Action {
            mode: 2,
            acceleration: -1.5,
            curvature: 0.002,
            should_stop: true,
        };
        let status = Status {
            decision: Decision {
                source: Source::Jetlink,
                phase: Phase::Active,
                loss_latched: false,
                reset_required: false,
            },
            generation: "test".into(),
            handoff_mono_time: 0,
            delay_mono_time: 0,
            frame: 42,
            execution_ms: 31.,
            validated: true,
            link_warning: None,
            lane_audit: None,
            parallax: Some(action),
        };
        let read = |s: &Status, requested: Option<u8>, fresh| {
            let mut m = messages(42);
            let event::ModelV2(model) = m
                .model
                .get_root::<event::Builder>()
                .unwrap()
                .which()
                .unwrap()
            else {
                panic!()
            };
            model.unwrap().init_action().set_desired_acceleration(-2.);
            let policy = requested.map(|mode| Policy {
                session: Session {
                    profile: Grid8Profile::Parallax420,
                    connection: 7,
                },
                request: Request {
                    mode,
                    section: u8::from(mode == 3),
                    connection: 7,
                },
                scene: None,
                noo: Corrections::default(),
                validity: None,
            });
            publication(&mut m, s, fresh, None, false, policy).unwrap();
            let event::ModelV2(model) = m
                .model
                .get_root_as_reader::<event::Reader>()
                .unwrap()
                .which()
                .unwrap()
            else {
                panic!()
            };
            let a = model.unwrap().get_action().unwrap();
            assert_eq!(a.get_desired_acceleration(), -2.);
            if a.get_parallax_mode() != 0 {
                assert_eq!(a.get_parallax_acceleration(), action.acceleration);
                assert_eq!(a.get_parallax_curvature(), s.parallax.unwrap().curvature);
                assert!(a.get_parallax_should_stop());
            }
            (a.get_parallax_session(), a.get_parallax_mode())
        };
        assert_eq!(read(&status, None, true), (false, 0));
        assert_eq!(read(&status, Some(0), true), (true, 0));
        assert_eq!(read(&status, Some(3), true), (true, 3));
        assert_eq!(read(&status, Some(3), false), (false, 0));
        for mode in [1, 2] {
            let mut manual = status.clone();
            manual.parallax.as_mut().unwrap().mode = mode;
            if mode == 1 {
                assert_eq!(read(&manual, Some(mode), true), (true, 0));
                manual.parallax.as_mut().unwrap().curvature = 0.;
            }
            assert_eq!(read(&manual, Some(mode), true), (true, mode));
            assert_eq!(
                read(&manual, Some(3), true),
                (true, if mode == 2 { 3 } else { 0 })
            );
            assert_eq!(read(&manual, None, true), (false, 0));
            for ms in [0., -1., f64::NAN, 50., f64::INFINITY] {
                manual.execution_ms = ms;
                assert_eq!(read(&manual, Some(mode), true), (false, 0));
            }
        }
        for i in 0..10 {
            let mut bad = status.clone();
            match i {
                0 => bad.frame = 41,
                1 => bad.validated = false,
                2 => bad.decision.source = Source::Native,
                3 => bad.decision.phase = Phase::Lost,
                4 => bad.decision.loss_latched = true,
                5 => bad.execution_ms = 50.,
                6 => bad.parallax = None,
                7 => bad.parallax.as_mut().unwrap().mode = 1,
                8 => bad.parallax.as_mut().unwrap().acceleration = f32::NAN,
                _ => bad.parallax.as_mut().unwrap().curvature = 0.21,
            }
            assert_eq!(read(&bad, Some(3), true).1, 0);
        }
    }

    #[test]
    fn only_the_negotiated_profile_can_publish_an_action_or_display_scene() {
        use openpilot_jetlink::jetson_pick::{LS2_SHA, PARALLAX_SHA};
        let receipt = Some((Profile::NooV8, 8));
        for (sha, profile, reply) in [
            (LS2_SHA, Some(Profile::NooV8), receipt),
            (PARALLAX_SHA, None, None),
            (PARALLAX_SHA, None, receipt),
            (PARALLAX_SHA, Some(Profile::NooV8), None),
            (PARALLAX_SHA, Some(Profile::Px421), receipt),
            (
                PARALLAX_SHA,
                Some(Profile::NooV8),
                Some((Profile::NooV8, 0)),
            ),
        ] {
            assert_eq!(policy_session(sha, profile, reply), None);
        }
        let r2 = Profile::NooV8R2;
        assert!(policy_session(r2.model(), Some(r2), receipt).is_none());
        assert!(policy_session(PARALLAX_SHA, Some(r2), Some((r2, 8))).is_none());
        assert_eq!(
            policy_session(r2.model(), Some(r2), Some((r2, 8)))
                .unwrap()
                .profile,
            Grid8Profile::SpringbockNooV8Px420
        );
        let session = policy_session(PARALLAX_SHA, Some(Profile::NooV8), receipt).unwrap();
        assert_eq!(session.profile, Grid8Profile::SpringbockNooV8Px420);
        assert_eq!(session.profile as u8, 4);
        let px = policy_session(
            PARALLAX_SHA,
            Some(Profile::Px421),
            Some((Profile::Px421, 8)),
        )
        .unwrap();
        assert_eq!(px.profile, Grid8Profile::Parallax420);
        assert_eq!(px.profile as u8, 3);
        let scene = Scene {
            x: [0., 5., 15., 30., 50.],
            lane_y: [[1.; 5]; 4],
            lane_std: [[0.1; 5]; 4],
            lane_prob: [0.9; 4],
            edge_y: [[2.; 5]; 2],
            edge_std: [[0.2; 5]; 2],
            lead_prob: [0.8; 3],
            lead: [[[1., 2., 3., 4.]; 6]; 3],
        };
        for (section, connection, wire, valid) in [
            (1, 8, 2, true),
            (3, 8, 2, true),
            (4, 8, 1, true),
            (5, 8, 1, true),
            (4, 8, 2, false),
            (3, 8, 1, false),
            (1, 7, 2, false),
            (6, 8, 2, false),
        ] {
            let status = Status {
                decision: Decision {
                    source: Source::Jetlink,
                    phase: Phase::Active,
                    loss_latched: false,
                    reset_required: false,
                },
                generation: "live".into(),
                handoff_mono_time: 0,
                delay_mono_time: 0,
                frame: 42,
                execution_ms: 31.,
                validated: true,
                link_warning: None,
                lane_audit: None,
                parallax: Some(openpilot_jetlink::parallax::Action {
                    mode: wire,
                    acceleration: -1.,
                    curvature: if wire == 1 { 0. } else { 0.005 },
                    should_stop: true,
                }),
            };
            let mut m = messages(42);
            let policy = Policy {
                session,
                request: Request {
                    mode: 3,
                    section,
                    connection,
                },
                scene: Some(&scene),
                noo: Corrections {
                    base: Some(0.002),
                    steering: Some(0.004),
                },
                validity: Some(NooValidity {
                    key: 8,
                    expires_ns: 1_500_000_000,
                }),
            };
            publication(&mut m, &status, true, None, false, Some(policy)).unwrap();
            let event::ModelV2(Ok(model)) = m
                .model
                .get_root_as_reader::<event::Reader>()
                .unwrap()
                .which()
                .unwrap()
            else {
                panic!()
            };
            let action = model.get_action().unwrap();
            assert_eq!(Session::read(model), Some(session));
            assert!(action.get_noo_active());
            assert!(action.get_noo_map_used());
            assert_eq!(action.get_noo_curvature(), 0.002);
            assert_eq!(action.get_noo_guidance_key(), 8);
            assert_eq!(action.get_noo_expires_mono_time(), 1_500_000_000);
            assert_eq!(action.get_noo_steering_active(), valid && wire == 2);
            assert_eq!(
                action.get_noo_steering_curvature(),
                if valid && wire == 2 { 0.004 } else { 0. }
            );
            assert_eq!(action.get_desired_curvature(), 0.);
            assert_eq!(action.get_parallax_mode(), if valid { 3 } else { 0 });
            assert_eq!(
                action.get_parallax_section(),
                if valid { section } else { 0 }
            );
            assert_eq!(action.get_parallax_should_stop(), valid && wire == 2);
            assert_eq!(
                action.get_parallax_curvature(),
                if valid && wire == 2 { 0.005 } else { 0. }
            );
            assert!(!model.has_lane_lines());
            assert_eq!(model.has_parallax_scene(), valid);
            if valid {
                assert_eq!(model.get_parallax_head().unwrap().as_bytes(), b"V4.2.0");
                let display = model.get_parallax_scene().unwrap();
                assert_eq!(display.get_lane_lines_y().unwrap().len(), 20);
                let lead = display.get_leads().unwrap().get(2);
                assert_eq!(lead.get_t().unwrap().get(5), 10.);
                assert_eq!(lead.get_v().unwrap().get(5), 3.);
            }
            let mut readout = crate::noo_v8::Readout::default();
            let mut cmd = [0.; 47];
            cmd[10] = 1.;
            let sample = |frame, command| crate::noo_v8::Frame {
                connection: 8,
                frame,
                eof: 1_000_000_000 + u64::from(frame) * 50_000_000,
                speed: 10.,
                curvature: 0.02,
                route: 1,
                command,
                row: &[0.; 2066],
                steering: Some(0.015),
            };
            assert!(readout.update(Some(sample(42, &cmd))).base.is_some());
            reject_grid8(&mut m, &mut readout, &status).unwrap();
            for message in [&m.model, &m.driving, &m.pose] {
                assert!(!message
                    .get_root_as_reader::<event::Reader>()
                    .unwrap()
                    .get_valid());
            }
            let event::ModelV2(Ok(rejected)) = m
                .model
                .get_root_as_reader::<event::Reader>()
                .unwrap()
                .which()
                .unwrap()
            else {
                panic!()
            };
            assert!(Session::read(rejected).is_none());
            assert!(!rejected.get_action().unwrap().get_noo_active());
            assert_eq!(rejected.get_action().unwrap().get_parallax_mode(), 0);
            assert_eq!(
                readout.update(Some(sample(43, &[0.; 47]))),
                Corrections::default()
            );
        }
    }

    #[test]
    fn lane_audit_is_scoped_to_accepted_model_frames() {
        for (source, frame, fresh, validated, expected) in [
            (Source::Jetlink, 42, true, true, 7),
            (Source::Jetlink, 41, true, true, 0),
            (Source::Jetlink, 42, false, true, 0),
            (Source::Native, 42, true, true, 0),
            (Source::Jetlink, 42, true, false, 0),
        ] {
            let mut m = messages(42);
            let s = Status {
                decision: Decision {
                    source,
                    phase: Phase::Active,
                    loss_latched: false,
                    reset_required: false,
                },
                handoff_mono_time: 0,
                delay_mono_time: 0,
                generation: "test".into(),
                frame,
                execution_ms: 35.,
                validated,
                link_warning: None,
                lane_audit: Some([2.; 7]),
                parallax: None,
            };
            publication(&mut m, &s, fresh, None, false, None).unwrap();
            let event::ModelV2(model) = m
                .model
                .get_root_as_reader::<event::Reader>()
                .unwrap()
                .which()
                .unwrap()
            else {
                panic!()
            };
            let event::DrivingModelData(d) = m
                .driving
                .get_root_as_reader::<event::Reader>()
                .unwrap()
                .which()
                .unwrap()
            else {
                panic!()
            };
            assert_eq!(
                model
                    .unwrap()
                    .get_jetlink()
                    .unwrap()
                    .get_t6w5_lane_logits()
                    .unwrap()
                    .len(),
                expected
            );
            assert_eq!(
                d.unwrap()
                    .get_jetlink()
                    .unwrap()
                    .get_t6w5_lane_logits()
                    .unwrap()
                    .len(),
                0
            );
        }
    }
}
