use super::super::CruiseCarrot;
use capnp::{message, serialize};
use openpilot_cereal::{
    car_capnp::{car_params, car_state, car_state::button_event::Type as Button},
    custom_capnp::carrot_man,
    log_capnp::event,
};
use openpilot_messaging::state::State;
use openpilot_params::Params;
use tempfile::TempDir;

fn event_bytes(valid: bool, fill: impl FnOnce(event::Builder<'_>)) -> Vec<u8> {
    let mut message = message::Builder::new_default();
    let mut event = message.init_root::<event::Builder<'_>>();
    event.set_valid(valid);
    fill(event);
    serialize::write_message_to_words(&message)
}

fn external_camera(mut nav: carrot_man::Builder<'_>, limit: i32) {
    nav.set_decel_reason("cam");
    nav.set_active_carrot(3);
    nav.set_x_spd_type(8);
    nav.set_x_spd_dist(40);
    nav.set_x_spd_limit(limit);
    nav.set_desired_speed(limit);
}

fn vehicle_camera(mut nav: carrot_man::Builder<'_>, limit: i32) {
    nav.set_decel_reason("hda");
    nav.set_vehicle_navi_active(true);
    nav.set_vehicle_navi_speed(limit);
    nav.set_desired_speed(limit);
}

#[derive(Clone, Copy, Default)]
struct Driver {
    button: Option<(Button, bool)>,
    gas: bool,
    brake: bool,
    disengaged: bool,
    override_long: bool,
    no_control: bool,
    bad_can: bool,
    no_cruise: bool,
    imperial: bool,
    model: Option<f32>,
    no_model: bool,
    lead: Option<(f32, f32)>,
    no_radar: bool,
    stock_off: bool,
    standstill: bool,
    no_plan: bool,
    invalid_plan: bool,
    stop: bool,
    red: bool,
    fcw: bool,
    decel: bool,
    model_stop: bool,
    model_decel: bool,
    lead_accel: f32,
    lead_relative: f32,
    camera_distance: f32,
    school: bool,
    section: bool,
}

struct Drive {
    _root: TempDir,
    cruise: CruiseCarrot,
    state: State,
    stock_limit: f32,
    now: f64,
}

impl Drive {
    fn new(fingerprint: &str, openpilot_longitudinal: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let params = Params::open(root.path(), "d").unwrap();
        for (key, value) in [
            ("ApplyModelSpeed", "105"),
            ("AutoSpeedUptoRoadSpeedLimit", "100"),
            ("CruiseSpeedUnitBasic", "1"),
            ("CruiseSpeedUnit", "10"),
            ("CruiseButtonLongDelay", "40"),
        ] {
            params.put(key, value.as_bytes()).unwrap();
        }
        let mut message = message::Builder::new_default();
        let mut cp = message.init_root::<car_params::Builder<'_>>();
        cp.set_brand("hyundai");
        cp.set_car_fingerprint(fingerprint);
        cp.set_openpilot_longitudinal_control(openpilot_longitudinal);
        Self {
            cruise: CruiseCarrot::new(cp.into_reader(), params, root.path(), 0.).unwrap(),
            _root: root,
            state: State::new(
                &[
                    "carControl",
                    "carrotMan",
                    "longitudinalPlan",
                    "radarState",
                    "drivingModelData",
                ],
                Default::default(),
            )
            .unwrap(),
            stock_limit: 120.,
            now: 1.,
        }
    }

    fn nav(&mut self, ego: f32, driver: Driver, fill: impl FnOnce(carrot_man::Builder<'_>)) -> f64 {
        self.step(
            ego,
            driver,
            Some(event_bytes(true, |e| {
                let mut nav = e.init_carrot_man();
                nav.set_n_road_limit_speed(120);
                nav.set_desired_speed(200);
                nav.set_decel_reason("road");
                fill(nav);
            })),
        )
    }

    fn step(&mut self, ego: f32, driver: Driver, nav: Option<Vec<u8>>) -> f64 {
        let mut inputs = Vec::new();
        if !driver.no_control {
            inputs.push(event_bytes(true, |e| {
                let mut controls = e.init_car_control();
                controls.set_enabled(!driver.disengaged);
                controls.set_long_active(!driver.disengaged && !driver.override_long);
            }));
        }
        if !driver.no_plan {
            inputs.push(event_bytes(!driver.invalid_plan, |e| {
                let mut plan = e.init_longitudinal_plan();
                plan.set_x_state(self.cruise.s.x_state);
                plan.set_traffic_state(i32::from(driver.red));
                plan.set_should_stop(driver.stop);
                plan.set_fcw(driver.fcw);
                plan.set_allow_throttle(true);
                plan.set_a_target(if driver.decel { -1. } else { 0. });
            }));
        }
        if !driver.no_model {
            inputs.push(event_bytes(true, |e| {
                let mut action = e.init_driving_model_data().init_action();
                action.set_should_stop(driver.model_stop);
                action.set_desired_acceleration(if driver.model_decel { -1. } else { 0. });
                action.set_desired_velocity(driver.model.unwrap_or(120.894) / 3.6);
            }));
        }
        if !driver.no_radar {
            inputs.push(event_bytes(true, |e| {
                let mut lead = e.init_radar_state().init_lead_one();
                if let Some((distance, speed)) = driver.lead {
                    lead.set_status(true);
                    lead.set_d_rel(distance);
                    lead.set_v_lead_k(speed / 3.6);
                    lead.set_a_lead_k(driver.lead_accel);
                    lead.set_v_rel(driver.lead_relative);
                }
            }));
        }
        inputs.extend(nav);
        self.state.update(self.now, &inputs).unwrap();
        let mut message = message::Builder::new_default();
        let mut cs = message.init_root::<car_state::Builder<'_>>();
        cs.set_can_valid(!driver.bad_can);
        cs.set_speed_limit(self.stock_limit);
        cs.set_speed_limit_distance(driver.camera_distance);
        cs.set_school_zone_active(driver.school);
        cs.set_vehicle_navi_section_active(driver.section);
        cs.set_v_ego_cluster(ego / 3.6);
        cs.set_v_ego(ego / 3.6);
        cs.set_gear_shifter(car_state::GearShifter::Drive);
        cs.set_gas_pressed(driver.gas);
        cs.set_brake_pressed(driver.brake);
        cs.set_standstill(driver.standstill);
        let mut cruise = cs.reborrow().init_cruise_state();
        cruise.set_available(!driver.no_cruise);
        cruise.set_enabled(!driver.stock_off);
        if let Some((button, pressed)) = driver.button {
            let mut event = cs.reborrow().init_button_events(1).get(0);
            event.set_type(button);
            event.set_pressed(pressed);
        }
        self.cruise
            .update_at(
                cs.reborrow_as_reader(),
                &self.state,
                !driver.imperial,
                self.now,
            )
            .unwrap();
        self.cruise.project(cs.reborrow()).unwrap();
        self.now += 0.01;
        f64::from(cs.get_v_cruise())
    }

    fn tucson() -> Self {
        Self::new("HYUNDAI_TUCSON_4TH_GEN", true)
    }

    fn tick(&mut self) {
        // Feed separate 10 Hz messages during the recovery windows.
        self.now += 0.09;
    }

    fn expect_clear(&mut self, ticks: usize, driver: Driver, expected: f64) {
        for _ in 0..ticks {
            self.tick();
            assert_eq!(self.nav(52., driver, |_| {}), expected, "t={}", self.now);
        }
    }

    fn hold(&mut self, speed: f32, limit: i32) {
        self.nav(speed, Driver::default(), |_| {});
        self.nav(speed, Driver::default(), |nav| external_camera(nav, limit));
        self.nav(speed, Driver::default(), |_| {});
        assert!(matches!(
            self.cruise.s.camera_speed_hold,
            super::CameraSpeedHold::Holding { .. }
        ));
    }
}

fn button(button: Button, pressed: bool) -> Driver {
    Driver {
        button: Some((button, pressed)),
        ..Default::default()
    }
}

const KEEP_SPEED: &str = "AutoNaviKeepCruiseSpeedAfterCamera";

fn highway(mut nav: carrot_man::Builder<'_>) {
    nav.set_n_road_limit_speed(100);
}

fn camera_100(mut nav: carrot_man::Builder<'_>) {
    highway(nav.reborrow());
    // carrotMan publishes the stock camera limit after applying the factor.
    vehicle_camera(nav, 105);
}

fn approach(keep: bool, settings: &[(&str, &str)]) -> Drive {
    let mut drive = Drive::tucson();
    drive.stock_limit = 100.;
    let params = &drive.cruise.params;
    params.put_bool(KEEP_SPEED, keep).unwrap();
    params.put("AutoNaviSpeedSafetyFactor", b"105").unwrap();
    params.put("AutoRoadSpeedLimitOffset", b"-1").unwrap();
    for (key, value) in settings {
        params.put(key, value.as_bytes()).unwrap();
    }
    assert_eq!(drive.nav(114., Driver::default(), highway), 114.);
    assert_eq!(drive.nav(100., Driver::default(), camera_100), 114.);
    assert_eq!(drive.cruise.s.desired_speed, 105.);
    drive
}

#[test]
fn keep_speed_is_persistent_and_requires_an_explicit_opt_in() {
    let info = openpilot_params::metadata(KEEP_SPEED).unwrap();
    assert_eq!(info.flags, openpilot_params::PERSISTENT);
    assert_eq!(info.default, Some("0"));
    for value in [None, Some("0"), Some("2"), Some("true"), Some("1\n")] {
        let mut drive = Drive::tucson();
        drive
            .cruise
            .params
            .put("AutoRoadSpeedLimitOffset", b"-1")
            .unwrap();
        if let Some(value) = value {
            drive
                .cruise
                .params
                .put(KEEP_SPEED, value.as_bytes())
                .unwrap();
        }
        drive.nav(114., Driver::default(), highway);
        drive.nav(99., Driver::default(), camera_100);
        assert_eq!(drive.nav(99., Driver::default(), highway), 105.);
    }
}

#[test]
fn keep_speed_avoids_the_passage_drop_and_timeout_with_a_slower_lead() {
    for keep in [false, true] {
        let mut drive = approach(keep, &[]);
        // NX4 segments 42–44. The distant lead was slowing at the first
        // release. Road and high curve targets then alternated for over 30 s.
        for tick in 0..=320 {
            let (reason, target) = [("road", 200), ("vturn", 150), ("route", 191)][tick % 3];
            let driver = Driver {
                lead: Some([(96.79, 103.5), (78.4, 90.1), (98.1, 104.)][tick % 3]),
                lead_accel: -0.64,
                lead_relative: if tick == 0 { 0.99 } else { -0.8 },
                ..Default::default()
            };
            drive.tick();
            let actual = drive.nav(99., driver, |mut nav| {
                highway(nav.reborrow());
                nav.set_decel_reason(reason);
                nav.set_desired_speed(target);
            });
            assert_eq!(actual, if keep { 114. } else { 105. });
        }
        assert!(matches!(
            drive.cruise.s.camera_speed_hold,
            super::CameraSpeedHold::Holding {
                adjusted: false,
                ..
            }
        ));
        // Segment 44: the next hda cap was already in effect before its
        // matching vehicle display returned. No previous restore may leak in.
        for _ in 0..4 {
            drive.tick();
            drive.nav(92., Driver::default(), |mut nav| {
                highway(nav.reborrow());
                nav.set_decel_reason("hda");
                nav.set_desired_speed(105);
            });
            assert_eq!(drive.cruise.s.desired_speed, 105.);
        }
        assert_eq!(
            drive.nav(92., Driver::default(), camera_100),
            if keep { 114. } else { 105. }
        );
        assert_eq!(drive.cruise.s.desired_speed, 105.);
        assert_eq!(
            drive.nav(92., Driver::default(), highway),
            if keep { 114. } else { 105. }
        );
    }
}

#[test]
fn keep_speed_preserves_fractional_kph_and_mph_across_consecutive_cameras() {
    for (imperial, selected) in [(false, 109.06791), (true, 71. * 1.609344)] {
        let mut drive = approach(true, &[]);
        let driver = Driver {
            imperial,
            ..Default::default()
        };
        drive.cruise.s.v_cruise_kph = super::Number::float(selected);
        for limit in [105, 80, 100, 105] {
            drive.nav(89., driver, |mut nav| {
                highway(nav.reborrow());
                external_camera(nav, limit);
            });
            assert_eq!(drive.cruise.s.desired_speed, f64::from(limit));
            assert_eq!(drive.cruise.s.v_cruise_kph.value, selected);
        }
        drive.nav(89., driver, highway);
        assert_eq!(drive.cruise.s.v_cruise_kph.value, selected);
        assert_eq!(drive.cruise.s.v_cruise_cluster_kph.value, selected);
        drive.cruise.s._cruise_speed_max = 108.;
        assert_eq!(drive.nav(89., driver, highway), 108.);
    }
}

#[test]
fn keep_speed_does_not_treat_a_missing_or_flickering_camera_as_clear() {
    for stale in [false, true] {
        let mut drive = approach(true, &[]);
        assert_eq!(drive.nav(100., Driver::default(), highway), 114.);
        assert_eq!(drive.nav(100., Driver::default(), camera_100), 114.);
        assert_eq!(drive.cruise.s.desired_speed, 105.);
        let speed = if stale {
            drive.now += 1.1;
            drive.step(100., Driver::default(), None)
        } else {
            drive.nav(100., Driver::default(), |mut nav| {
                highway(nav.reborrow());
                nav.set_decel_reason("hda");
            })
        };
        assert_eq!(speed, 105.);
        assert!(matches!(
            drive.cruise.s.camera_speed_hold,
            super::CameraSpeedHold::Tracking {
                limit: 105.,
                restore: super::Restore::Discarded,
                ..
            }
        ));
        assert_eq!(drive.nav(100., Driver::default(), camera_100), 105.);
        for _ in 0..45 {
            drive.tick();
            assert_eq!(drive.nav(100., Driver::default(), highway), 105.);
        }
        assert_discarded(&drive);
    }
}

#[test]
fn keep_speed_yields_to_speed_buttons_commands_and_pedal_sync() {
    for (key, expected) in [(Button::AccelCruise, 115.), (Button::DecelCruise, 113.)] {
        let mut drive = approach(true, &[]);
        drive.nav(96., button(key, true), camera_100);
        assert_eq!(drive.nav(96., button(key, false), highway), expected);
        drive.nav(96., Driver::default(), camera_100);
        assert_eq!(drive.nav(96., Driver::default(), highway), expected);
    }
    let mut drive = approach(true, &[]);
    assert_eq!(
        drive.nav(98., Driver::default(), |mut nav| {
            highway(nav.reborrow());
            nav.set_carrot_cmd_index(1);
            nav.set_carrot_cmd("SPEED");
            nav.set_carrot_arg("93");
        }),
        93.
    );
    assert_eq!(drive.nav(98., Driver::default(), highway), 93.);

    let mut drive = approach(true, &[("AutoGasSyncSpeed", "1")]);
    let gas = Driver {
        gas: true,
        override_long: true,
        ..Default::default()
    };
    for _ in 0..41 {
        drive.nav(118., gas, camera_100);
    }
    assert_eq!(drive.nav(108., Driver::default(), highway), 118.);
    assert_eq!(drive.nav(108., Driver::default(), camera_100), 118.);
    assert_eq!(drive.nav(108., Driver::default(), highway), 118.);
}

#[test]
fn keep_speed_ends_with_cancel_brake_or_cruise_off() {
    for driver in [
        button(Button::Cancel, true),
        Driver {
            brake: true,
            ..Default::default()
        },
        Driver {
            disengaged: true,
            ..Default::default()
        },
        Driver {
            no_cruise: true,
            ..Default::default()
        },
    ] {
        let mut drive = approach(true, &[]);
        drive.nav(88., driver, highway);
        assert!(!drive.cruise.s.camera_speed_hold.active());
    }
}

#[test]
fn keep_speed_yields_to_stops_interlocks_and_incomplete_guidance() {
    for driver in [
        Driver {
            stock_off: true,
            ..Default::default()
        },
        Driver {
            standstill: true,
            ..Default::default()
        },
        Driver {
            fcw: true,
            ..Default::default()
        },
        Driver {
            stop: true,
            ..Default::default()
        },
        Driver {
            red: true,
            ..Default::default()
        },
        Driver {
            model_stop: true,
            ..Default::default()
        },
        Driver {
            no_plan: true,
            ..Default::default()
        },
        Driver {
            no_radar: true,
            ..Default::default()
        },
        Driver {
            camera_distance: 1.,
            ..Default::default()
        },
        Driver {
            school: true,
            ..Default::default()
        },
        Driver {
            section: true,
            ..Default::default()
        },
    ] {
        let mut drive = approach(true, &[]);
        drive.now += 0.5;
        assert_eq!(drive.nav(96., driver, highway), 105.);
        assert_discarded(&drive);
    }
}

#[test]
fn keep_speed_does_not_override_a_section_school_or_restrictive_curve() {
    for (reason, desired, section) in [
        ("hda_section", 84, true),
        ("section", 80, false),
        ("school", 30, false),
        ("road", 200, true),
        ("route", 80, false),
        ("vturn", 98, false),
        ("", 200, false),
    ] {
        let mut drive = approach(true, &[]);
        assert_eq!(
            drive.nav(96., Driver::default(), |mut nav| {
                highway(nav.reborrow());
                nav.set_vehicle_navi_section_active(section);
                nav.set_decel_reason(reason);
                nav.set_desired_speed(desired);
            }),
            105.,
            "{reason}"
        );
        assert_eq!(drive.cruise.s.desired_speed, f64::from(desired));
        assert_discarded(&drive);
        for _ in 0..40 {
            drive.tick();
            assert_eq!(drive.nav(96., Driver::default(), highway), 105.);
        }
    }
}

#[test]
fn keep_speed_accepts_a_benign_curve_on_the_clear_frame() {
    for reason in ["vturn", "route"] {
        let mut drive = approach(true, &[]);
        assert_eq!(
            drive.nav(98., Driver::default(), |mut nav| {
                highway(nav.reborrow());
                nav.set_decel_reason(reason);
                nav.set_desired_speed(150);
            }),
            114.
        );
    }
}

#[test]
fn keep_speed_requires_the_same_road_and_navigation_session() {
    for during_approach in [false, true] {
        for change in ["limit", "session", "owner", "stale"] {
            let mut drive = approach(true, &[]);
            drive.nav(98., Driver::default(), |mut nav| {
                if during_approach {
                    camera_100(nav.reborrow());
                } else {
                    highway(nav.reborrow());
                }
                match change {
                    "limit" => nav.set_n_road_limit_speed(80),
                    "session" => nav.set_navi_session_id("new"),
                    _ => {
                        nav.set_navi_owner("new");
                        nav.set_navi_control_allowed(change != "stale");
                    }
                }
            });
            assert_eq!(drive.nav(98., Driver::default(), highway), 105., "{change}");
            assert_discarded(&drive);
        }
    }
}

#[test]
fn keep_speed_respects_road_offset_and_independent_reductions() {
    for (offset, expected) in [("0", 105.), ("5", 105.), ("15", 114.)] {
        let mut drive = approach(true, &[("AutoRoadSpeedLimitOffset", offset)]);
        assert_eq!(drive.nav(99., Driver::default(), highway), expected);
    }
    for (adjust, expected) in [("0", 105.), ("50", 92.5), ("-1", 84.)] {
        let mut drive = approach(true, &[("AutoRoadSpeedAdjust", adjust)]);
        assert_eq!(
            drive.nav(99., Driver::default(), |mut nav| nav
                .set_n_road_limit_speed(80)),
            expected
        );
    }
    let mut drive = approach(true, &[]);
    drive.cruise.s.apply_model_speed = -1.;
    let slower = Driver {
        model: Some(91.),
        ..Default::default()
    };
    assert_eq!(drive.nav(98., slower, highway), 91.);
    assert_eq!(drive.nav(98., Driver::default(), highway), 91.);
}

#[test]
fn keep_speed_has_no_effect_in_either_pcm_mode() {
    for (from_pcm, expected) in [("0", 105.), ("1", 0.)] {
        let mut drive = Drive::tucson();
        drive.cruise.pcm_cruise = true;
        drive.cruise.params.put_bool(KEEP_SPEED, true).unwrap();
        drive
            .cruise
            .params
            .put("SpeedFromPCM", from_pcm.as_bytes())
            .unwrap();
        drive
            .cruise
            .params
            .put("AutoRoadSpeedLimitOffset", b"-1")
            .unwrap();
        drive.nav(114., Driver::default(), highway);
        drive.nav(99., Driver::default(), camera_100);
        assert_eq!(drive.nav(99., Driver::default(), highway), expected);
        assert!(!drive.cruise.s.keep_cruise_speed_after_camera);
    }
}

#[test]
fn keep_speed_toggle_uses_the_live_selection_without_reviving_a_saved_speed() {
    for enable in [false, true] {
        let mut drive = approach(!enable, &[]);
        drive.cruise.params.put_bool(KEEP_SPEED, enable).unwrap();
        for _ in 0..10 {
            assert_eq!(drive.nav(99., Driver::default(), camera_100), 114.);
        }
        assert_eq!(
            drive.nav(99., Driver::default(), highway),
            if enable { 114. } else { 105. }
        );
    }
    let mut drive = approach(false, &[]);
    assert_eq!(drive.nav(98., Driver::default(), highway), 105.);
    for enable in [true, false] {
        drive.cruise.params.put_bool(KEEP_SPEED, enable).unwrap();
        for _ in 0..10 {
            let driver = Driver {
                override_long: true,
                ..Default::default()
            };
            assert_eq!(drive.nav(98., driver, highway), 105.);
        }
        assert_discarded(&drive);
    }
    for _ in 0..40 {
        drive.tick();
        assert_eq!(drive.nav(98., Driver::default(), highway), 105.);
    }
}

#[test]
fn disabling_keep_after_passage_only_affects_the_next_camera() {
    let mut drive = approach(true, &[]);
    assert_eq!(drive.nav(99., Driver::default(), highway), 114.);
    drive.cruise.params.put_bool(KEEP_SPEED, false).unwrap();
    for _ in 0..10 {
        assert_eq!(drive.nav(99., Driver::default(), highway), 114.);
    }
    assert_eq!(drive.nav(99., Driver::default(), camera_100), 114.);
    assert_eq!(drive.nav(99., Driver::default(), highway), 105.);
    for _ in 0..35 {
        drive.tick();
        drive.nav(99., Driver::default(), highway);
    }
    assert_eq!(drive.cruise.s.v_cruise_kph.value, 114.);
}

#[test]
fn model_speed_up_uses_the_lower_limit_between_carrot_man_publications() {
    for (published, stock) in [(60, 30.), (30, 60.)] {
        let mut drive = Drive::tucson();
        let driver = Driver::default();
        assert_eq!(
            drive.nav(20., driver, |mut nav| nav.set_n_road_limit_speed(published)),
            20.
        );
        drive.stock_limit = stock;
        assert_eq!(drive.step(20., driver, None), 33.);
        drive.stock_limit = 60.;
        assert_eq!(
            drive.nav(20., driver, |mut nav| nav.set_n_road_limit_speed(60)),
            66.
        );
        // The positive mode only limits increases. It never lowers a previous selection.
        drive.stock_limit = 30.;
        assert_eq!(drive.step(20., driver, None), 66.);
    }
}

#[test]
fn model_speed_up_requires_a_live_source_on_all_vehicles() {
    for (active, external, expected) in [
        (0, false, 20.),
        (1, false, 66.),
        (2, false, 66.),
        (3, false, 20.),
        (4, false, 20.),
        (5, false, 20.),
        (6, false, 20.),
        (5, true, 66.),
    ] {
        let mut drive = Drive::new("KIA_EV4", true);
        drive.stock_limit = 0.;
        let driver = Driver::default();
        drive.nav(20., driver, |mut nav| {
            nav.set_n_road_limit_speed(60);
            nav.set_active_carrot(active);
            nav.set_external_route_active(external);
        });
        assert_eq!(drive.step(20., driver, None), expected);
    }
}

#[test]
fn model_speed_up_rejects_invalid_stock_and_stale_navigation() {
    let mut drive = Drive::new("KIA_EV4", true);
    let driver = Driver::default();
    drive.nav(20., driver, |_| {});
    assert_eq!(
        drive.step(
            20.,
            Driver {
                bad_can: true,
                ..driver
            },
            None
        ),
        20.
    );
    for stock in [-1., f32::INFINITY, f32::NAN] {
        drive.stock_limit = stock;
        assert_eq!(drive.step(20., driver, None), 20.);
    }
    drive.stock_limit = 60.;
    drive.now += 1.01;
    assert_eq!(drive.step(20., driver, None), 20.);
    assert_eq!(
        drive.nav(20., driver, |mut nav| nav.set_n_road_limit_speed(0)),
        20.
    );
    assert_eq!(drive.nav(20., driver, |_| {}), 66.);
}

#[test]
fn model_speed_up_cannot_rearm_across_a_missing_stock_limit_after_a_camera() {
    let mut drive = Drive::tucson();
    drive.hold(60., 60);
    drive.expect_clear(
        35,
        Driver {
            model: Some(50.),
            ..Default::default()
        },
        60.,
    );
    drive.stock_limit = 0.;
    drive.expect_clear(1, Driver::default(), 60.);
    drive.stock_limit = 120.;
    drive.expect_clear(6, Driver::default(), 60.);
}

#[test]
fn tucson_hda_passage_restores_the_selected_speed_once_after_three_seconds() {
    // NX4: the stock display stays active when the deceleration reason changes.
    let mut drive = Drive::tucson();
    let road = |mut nav: carrot_man::Builder<'_>| nav.set_n_road_limit_speed(50);
    let clear = |mut nav: carrot_man::Builder<'_>| {
        road(nav.reborrow());
        nav.set_vehicle_navi_active(true);
        nav.set_vehicle_navi_speed(52);
    };
    assert_eq!(drive.nav(60., Driver::default(), road), 60.);
    for desired in [81, 60, 55, 52] {
        assert_eq!(
            drive.nav(52., Driver::default(), |mut nav| {
                road(nav.reborrow());
                vehicle_camera(nav.reborrow(), 52);
                nav.set_desired_speed(desired);
                nav.set_x_spd_count_down(0);
            }),
            60.
        );
    }
    for tick in 0..=100 {
        drive.now = 2. + f64::from(tick) / 10.;
        let expected = if tick < 30 { 52. } else { 60. };
        assert_eq!(drive.nav(52., Driver::default(), clear), expected);
    }
    assert_eq!(drive.cruise.s.v_cruise_kph.to_string(), "60");
}

#[test]
fn input_on_the_restore_frame_keeps_the_new_driver_selection() {
    for (key, selected) in [(Button::AccelCruise, 53.), (Button::DecelCruise, 51.)] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        drive.expect_clear(29, Driver::default(), 52.);
        drive.now += 0.1;
        assert_eq!(drive.nav(52., button(key, true), |_| {}), 52.);
        assert_eq!(drive.nav(52., button(key, false), |_| {}), selected);
        drive.expect_clear(40, Driver::default(), selected);
    }

    // Even an explicit request for the current value cancels the previous one.
    let mut drive = Drive::tucson();
    drive.hold(60., 52);
    drive.expect_clear(29, Driver::default(), 52.);
    drive.tick();
    assert_eq!(
        drive.nav(52., Driver::default(), |mut nav| {
            nav.set_carrot_cmd_index(1);
            nav.set_carrot_cmd("SPEED");
            nav.set_carrot_arg("52");
        }),
        52.
    );
    drive.expect_clear(40, Driver::default(), 52.);
}

#[test]
fn pedal_sync_during_hold_cancels_the_restore() {
    let mut drive = Drive::tucson();
    drive.cruise.params.put("AutoGasSyncSpeed", b"1").unwrap();
    drive.hold(60., 52);
    let gas = Driver {
        gas: true,
        override_long: true,
        ..Default::default()
    };
    for _ in 0..40 {
        assert_eq!(drive.nav(56., gas, |_| {}), 52.);
    }
    assert_eq!(drive.nav(56., gas, |_| {}), 56.);
    drive.expect_clear(40, Driver::default(), 56.);
}

#[test]
fn restore_needs_fresh_radar_and_clear_space_for_the_selected_speed() {
    for blocked in [
        Driver {
            lead: Some((20., 38.)),
            ..Default::default()
        },
        Driver {
            lead: Some((15., 72.)),
            ..Default::default()
        },
        Driver {
            lead: Some((80., 40.)),
            ..Default::default()
        },
        Driver {
            lead: Some((f32::NAN, 70.)),
            ..Default::default()
        },
        Driver {
            no_radar: true,
            ..Default::default()
        },
    ] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        drive.expect_clear(45, blocked, 52.);
        let clear = Driver {
            lead: Some((80., 70.)),
            ..Default::default()
        };
        drive.expect_clear(30, clear, 52.);
        drive.now += 0.2;
        assert_eq!(drive.nav(52., clear, |_| {}), 60.);
    }
}

#[test]
fn missing_or_untrusted_navigation_cannot_confirm_a_passage() {
    let mut drive = Drive::tucson();
    drive.nav(60., Driver::default(), |_| {});
    drive.nav(52., Driver::default(), |nav| vehicle_camera(nav, 52));
    drive.now += 1.1;
    for _ in 0..45 {
        drive.tick();
        assert_eq!(drive.step(52., Driver::default(), None), 52.);
    }
    drive.expect_clear(29, Driver::default(), 52.);
    // Cached Clear frames, invalid camera reports and untrusted owners cannot
    // advance the window with new radar samples alone.
    for _ in 0..45 {
        drive.tick();
        assert_eq!(drive.step(52., Driver::default(), None), 52.);
    }
    for _ in 0..45 {
        drive.tick();
        assert_eq!(
            drive.nav(52., Driver::default(), |mut nav| nav
                .set_decel_reason("hda")),
            52.
        );
        assert_eq!(
            drive.nav(52., Driver::default(), |mut nav| nav
                .set_navi_owner("stale")),
            52.
        );
    }
    drive.expect_clear(30, Driver::default(), 52.);
    drive.now += 0.2;
    assert_eq!(drive.nav(52., Driver::default(), |_| {}), 60.);
}

#[test]
fn a_missing_reason_a_section_or_a_lower_navigation_target_blocks_restoration() {
    for (reason, desired, section) in [
        ("", 200, false),
        ("none", 250, false),
        ("unknown", 200, false),
        ("road", 200, true),
        ("section", 90, false),
        ("route", 55, false),
    ] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        for _ in 0..40 {
            drive.tick();
            assert_eq!(
                drive.nav(52., Driver::default(), |mut nav| {
                    nav.set_decel_reason(reason);
                    nav.set_desired_speed(desired);
                    nav.set_vehicle_navi_section_active(section);
                }),
                52.,
                "reason={reason}"
            );
        }
    }
}

#[test]
fn a_stop_or_traffic_light_does_not_count_towards_restore() {
    for (ego, x_state) in [(0., 0), (35., 3), (0., 5)] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        drive.cruise.s.x_state = x_state;
        for _ in 0..40 {
            drive.tick();
            assert_eq!(drive.nav(ego, Driver::default(), |_| {}), 52.);
        }
        drive.cruise.s.x_state = 2;
        drive.expect_clear(30, Driver::default(), 52.);
        drive.now += 0.2;
        assert_eq!(drive.nav(52., Driver::default(), |_| {}), 60.);
    }
}

#[test]
fn restore_cannot_undo_an_active_negative_model_limit() {
    let mut drive = Drive::tucson();
    drive.cruise.params.put("ApplyModelSpeed", b"-100").unwrap();
    drive.hold(60., 52);
    drive.expect_clear(
        40,
        Driver {
            model: Some(55.),
            ..Default::default()
        },
        52.,
    );
}

#[test]
fn a_control_or_can_gap_restarts_confirmation_and_cancel_discards_the_selection() {
    for gap in [
        Driver {
            bad_can: true,
            ..Default::default()
        },
        Driver {
            no_control: true,
            ..Default::default()
        },
        Driver {
            override_long: true,
            ..Default::default()
        },
    ] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        drive.expect_clear(28, Driver::default(), 52.);
        drive.now += 0.36;
        drive.expect_clear(35, gap, 52.);
        drive.expect_clear(30, Driver::default(), 52.);
    }

    for end in [
        button(Button::Cancel, true),
        Driver {
            brake: true,
            ..Default::default()
        },
        Driver {
            disengaged: true,
            ..Default::default()
        },
        Driver {
            no_cruise: true,
            ..Default::default()
        },
    ] {
        let mut drive = Drive::tucson();
        drive.cruise.params.put("ApplyModelSpeed", b"0").unwrap();
        drive.hold(60., 52);
        drive.expect_clear(29, Driver::default(), 52.);
        drive.tick();
        assert_eq!(drive.nav(52., end, |_| {}), 52.);
        assert!(!drive.cruise.s.camera_speed_hold.active());
        drive.expect_clear(40, Driver::default(), 52.);
    }
}

#[test]
fn a_repeat_restarts_the_window_but_cannot_reapply_a_restored_cap() {
    let mut drive = Drive::tucson();
    drive.hold(60., 52);
    drive.expect_clear(29, Driver::default(), 52.);
    drive.tick();
    assert_eq!(
        drive.nav(52., Driver::default(), |nav| vehicle_camera(nav, 52)),
        52.
    );
    drive.expect_clear(30, Driver::default(), 52.);
    drive.now += 0.2;
    assert_eq!(drive.nav(52., Driver::default(), |_| {}), 60.);
    for _ in 0..2 {
        assert_eq!(
            drive.nav(52., Driver::default(), |nav| external_camera(nav, 52)),
            60.
        );
        drive.expect_clear(40, Driver::default(), 60.);
    }

    assert_eq!(
        drive.nav(52., Driver::default(), |nav| vehicle_camera(nav, 42)),
        60.
    );
    assert_eq!(drive.nav(42., Driver::default(), |_| {}), 42.);
    drive.expect_clear(29, Driver::default(), 42.);
    drive.now += 0.2;
    drive.expect_clear(10, Driver::default(), 60.);
}

#[test]
fn a_new_camera_during_hold_only_restores_its_own_reduction() {
    let mut drive = Drive::tucson();
    drive.hold(60., 52);
    drive.expect_clear(29, Driver::default(), 52.);
    drive.tick();
    assert_eq!(
        drive.nav(52., Driver::default(), |nav| vehicle_camera(nav, 42)),
        52.
    );
    drive.expect_clear(30, Driver::default(), 42.);
    drive.now += 0.2;
    drive.expect_clear(40, Driver::default(), 52.);
}

#[test]
fn a_road_or_navigation_session_change_discards_the_saved_speed() {
    for new_session in [true, false] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        drive.expect_clear(29, Driver::default(), 52.);
        for _ in 0..40 {
            drive.tick();
            assert_eq!(
                drive.nav(52., Driver::default(), |mut nav| {
                    if new_session {
                        nav.set_navi_session_id("other");
                    } else {
                        nav.set_n_road_limit_speed(50);
                    }
                }),
                52.
            );
        }
        drive.expect_clear(40, Driver::default(), 52.);
    }
}

#[test]
fn no_restore_without_a_camera_reduction_or_when_pcm_supplies_speed() {
    for speed in [50., 52.] {
        let mut drive = Drive::tucson();
        drive.hold(speed, 52);
        drive.expect_clear(40, Driver::default(), f64::from(speed));
    }
    for (fingerprint, long, pcm, from_pcm, expected) in [
        ("KIA_EV4", true, false, "0", 60.),
        ("HYUNDAI_TUCSON_4TH_GEN", false, false, "0", 60.),
        ("HYUNDAI_TUCSON_4TH_GEN", true, true, "1", 0.),
        ("HYUNDAI_TUCSON_4TH_GEN", true, true, "0", 52.),
    ] {
        let mut drive = Drive::new(fingerprint, long);
        drive.cruise.pcm_cruise = pcm;
        drive
            .cruise
            .params
            .put("SpeedFromPCM", from_pcm.as_bytes())
            .unwrap();
        drive.cruise.params.put("ApplyModelSpeed", b"0").unwrap();
        drive.nav(60., Driver::default(), |_| {});
        drive.nav(52., Driver::default(), |nav| vehicle_camera(nav, 52));
        drive.expect_clear(40, Driver::default(), expected);
    }
}

#[test]
fn imperial_restore_preserves_the_fractional_setting_and_respects_the_maximum() {
    for maximum in [58., 161.] {
        let mut drive = Drive::tucson();
        drive.cruise.params.put("ApplyModelSpeed", b"0").unwrap();
        let mph = Driver {
            imperial: true,
            ..Default::default()
        };
        drive.nav(60., mph, |_| {});
        for pressed in [true, false] {
            drive.nav(
                60.,
                Driver {
                    imperial: true,
                    ..button(Button::AccelCruise, pressed)
                },
                |_| {},
            );
        }
        let selected = drive.cruise.s.v_cruise_kph;
        assert_eq!(selected.value, 38. * 1.609344);
        drive.nav(52., mph, |nav| vehicle_camera(nav, 52));
        assert_eq!(drive.nav(52., mph, |_| {}), 52.);
        drive.cruise.s._cruise_speed_max = maximum;
        drive.expect_clear(29, mph, 52.);
        drive.now += 0.2;
        drive.tick();
        drive.nav(52., mph, |_| {});
        let expected = selected.clip(5., maximum);
        assert_eq!(
            drive.cruise.s.v_cruise_kph.to_string(),
            expected.to_string()
        );
    }
}

#[test]
fn a_pedal_tap_without_a_speed_request_keeps_the_camera_limit() {
    for tap_frame in 0..3 {
        let mut drive = Drive::tucson();
        drive.cruise.params.put("AutoGasSyncSpeed", b"0").unwrap();
        drive.cruise.params.put("AutoGasTokSpeed", b"160").unwrap();
        drive.nav(135., Driver::default(), |_| {});
        for frame in 0..5 {
            let speed = drive.nav(
                125.,
                Driver {
                    gas: frame == tap_frame,
                    ..Default::default()
                },
                |nav| {
                    if frame == 0 || frame == 3 {
                        external_camera(nav, 126);
                    }
                },
            );
            assert_eq!(speed, if frame == 0 { 135. } else { 126. });
            assert!(matches!(
                drive.cruise.s.camera_speed_hold,
                super::CameraSpeedHold::Tracking {
                    adjusted: false,
                    ..
                } | super::CameraSpeedHold::Holding {
                    adjusted: false,
                    ..
                }
            ));
        }
    }
}

#[test]
fn pedal_sync_on_and_after_passage_compares_ego_speed_to_the_previous_setting() {
    for (ego, after_passage) in [(130., false), (140., false), (130., true)] {
        let mut drive = Drive::tucson();
        drive.cruise.params.put("AutoGasSyncSpeed", b"1").unwrap();
        drive.nav(135., Driver::default(), |_| {});
        for frame in 0..40 {
            assert_eq!(
                drive.nav(
                    ego,
                    Driver {
                        gas: true,
                        override_long: frame != 0 && !(after_passage && frame == 39),
                        ..Default::default()
                    },
                    |nav| {
                        if !(after_passage && frame == 39) {
                            external_camera(nav, 126);
                        }
                    }
                ),
                if after_passage && frame == 39 {
                    126.
                } else {
                    135.
                }
            );
        }
        let synced = after_passage || ego > 135.;
        let expected = if synced { ego as f64 } else { 126. };
        assert_eq!(
            drive.nav(
                ego,
                Driver {
                    gas: true,
                    ..Default::default()
                },
                |_| {}
            ),
            expected
        );
        assert!(matches!(
            drive.cruise.s.camera_speed_hold,
            super::CameraSpeedHold::Holding { adjusted, .. } if adjusted == synced
        ));
        drive.nav(124., Driver::default(), |nav| external_camera(nav, 126));
        assert_eq!(drive.nav(124., Driver::default(), |_| {}), expected);
    }
}

#[test]
fn driver_increment_survives_external_to_vehicle_camera_handoff_and_passage() {
    let mut drive = Drive::tucson();
    assert_eq!(drive.nav(125., Driver::default(), |_| {}), 125.);
    assert_eq!(
        drive.nav(125., button(Button::AccelCruise, true), |mut nav| {
            external_camera(nav.reborrow(), 126);
            nav.set_decel_reason("road");
            nav.set_desired_speed(200);
        }),
        125.
    );
    assert_eq!(
        drive.step(125., button(Button::AccelCruise, false), None),
        126.
    );
    assert_eq!(
        drive.nav(124., Driver::default(), |mut nav| {
            nav.set_decel_reason("hda");
            nav.set_desired_speed(126);
        }),
        126.
    );
    assert_eq!(
        drive.nav(124., Driver::default(), |nav| vehicle_camera(nav, 126)),
        126.
    );
    assert_eq!(
        drive.nav(124., Driver::default(), |mut nav| {
            nav.set_decel_reason("route");
            nav.set_desired_speed(95);
        }),
        126.
    );
    assert_eq!(drive.cruise.s.desired_speed, 95.);
    assert_eq!(
        drive.step(124., button(Button::DecelCruise, true), None),
        126.
    );
    assert_eq!(
        drive.step(124., button(Button::DecelCruise, false), None),
        125.
    );
    assert_eq!(drive.nav(124., Driver::default(), |_| {}), 125.);
}

#[test]
fn a_driver_selected_speed_is_preserved_when_the_camera_limit_ends() {
    let mut drive = Drive::tucson();
    drive.nav(126., Driver::default(), |_| {});
    drive.nav(125., button(Button::AccelCruise, true), |nav| {
        external_camera(nav, 126);
    });
    assert_eq!(
        drive.step(125., button(Button::AccelCruise, false), None),
        127.
    );
    assert_eq!(drive.nav(125., Driver::default(), |_| {}), 127.);
    assert_eq!(
        drive.nav(124., Driver::default(), |nav| vehicle_camera(nav, 126)),
        127.
    );
    assert_eq!(drive.nav(124., Driver::default(), |_| {}), 127.);
}

#[test]
fn stale_navigation_preserves_the_last_camera_limit_and_a_second_camera_can_reduce_it() {
    let mut drive = Drive::tucson();
    assert_eq!(drive.nav(135., Driver::default(), |_| {}), 135.);
    assert_eq!(
        drive.nav(130., Driver::default(), |nav| external_camera(nav, 126)),
        135.
    );
    drive.now += 1.01;
    assert_eq!(drive.step(124., Driver::default(), None), 126.);
    assert_eq!(
        drive.nav(124., Driver::default(), |nav| vehicle_camera(nav, 126)),
        126.
    );
    assert_eq!(drive.nav(124., Driver::default(), |_| {}), 126.);
    assert_eq!(
        drive.nav(110., Driver::default(), |nav| external_camera(nav, 100)),
        126.
    );
    assert_eq!(
        drive.nav(100., Driver::default(), |nav| external_camera(nav, 110)),
        100.
    );
    assert_eq!(drive.nav(100., Driver::default(), |_| {}), 100.);
}

#[test]
fn a_speed_change_on_pedal_release_survives_camera_passage_until_braking() {
    let mut drive = Drive::tucson();
    drive.cruise.params.put("AutoGasSyncSpeed", b"0").unwrap();
    drive.cruise.params.put("AutoGasTokSpeed", b"80").unwrap();
    assert_eq!(drive.nav(105., Driver::default(), |_| {}), 105.);
    assert_eq!(
        drive.nav(105., Driver::default(), |nav| external_camera(nav, 100)),
        105.
    );
    assert_eq!(
        drive.step(
            105.,
            Driver {
                gas: true,
                override_long: true,
                ..Default::default()
            },
            None
        ),
        105.
    );
    assert!(drive.cruise.s.camera_speed_hold.active());
    assert_eq!(drive.nav(105., Driver::default(), |_| {}), 110.);
    assert_eq!(
        drive.nav(104., Driver::default(), |nav| external_camera(nav, 100)),
        110.
    );
    assert_eq!(drive.nav(104., Driver::default(), |_| {}), 110.);
    assert_eq!(
        drive.step(
            104.,
            Driver {
                brake: true,
                ..Default::default()
            },
            None,
        ),
        110.
    );
    assert!(!drive.cruise.s.camera_speed_hold.active());
}

#[test]
fn invalid_can_and_stale_controls_preserve_a_driver_increment() {
    let mut drive = Drive::tucson();
    drive.nav(125., Driver::default(), |_| {});
    drive.nav(124., button(Button::AccelCruise, true), |nav| {
        external_camera(nav, 126)
    });
    assert_eq!(
        drive.step(124., button(Button::AccelCruise, false), None),
        126.
    );
    assert_eq!(
        drive.nav(
            124.,
            Driver {
                bad_can: true,
                ..Default::default()
            },
            |_| {}
        ),
        126.
    );
    drive.now += 0.36;
    assert_eq!(
        drive.nav(
            124.,
            Driver {
                no_control: true,
                ..Default::default()
            },
            |_| {}
        ),
        126.
    );
    assert_eq!(
        drive.nav(124., Driver::default(), |nav| vehicle_camera(nav, 126)),
        126.
    );
    assert_eq!(drive.nav(124., Driver::default(), |_| {}), 126.);
    assert_eq!(drive.step(124., button(Button::Cancel, true), None), 126.);
    assert!(!drive.cruise.s.camera_speed_hold.active());

    drive.nav(124., Driver::default(), |nav| vehicle_camera(nav, 126));
    drive.nav(
        124.,
        Driver {
            disengaged: true,
            ..Default::default()
        },
        |_| {},
    );
    assert!(!drive.cruise.s.camera_speed_hold.active());
}

#[test]
fn camera_recognition_does_not_adopt_the_speed_of_a_slow_lead() {
    let mut drive = Drive::tucson();
    drive.nav(124., Driver::default(), |_| {});
    assert_eq!(
        drive.nav(
            82.,
            Driver {
                lead: Some((45., 81.)),
                ..Default::default()
            },
            |nav| {
                external_camera(nav, 100);
            }
        ),
        124.
    );
    assert_eq!(drive.nav(82., Driver::default(), |_| {}), 100.);
}

#[test]
fn the_same_automatic_request_stays_blocked_and_a_new_model_request_can_increase_speed() {
    let mut drive = Drive::tucson();
    drive.hold(126., 126);
    for _ in 0..600 {
        drive.tick();
        assert_eq!(drive.nav(124., Driver::default(), |_| {}), 126.);
    }
    // The model briefly dips when the planner releases the cap.
    for _ in 0..20 {
        drive.tick();
        assert_eq!(
            drive.nav(
                124.,
                Driver {
                    model: Some(114.),
                    ..Default::default()
                },
                |_| {}
            ),
            126.
        );
    }
    for _ in 0..50 {
        drive.tick();
        assert_eq!(drive.nav(124., Driver::default(), |_| {}), 126.);
    }
    for _ in 0..35 {
        drive.tick();
        assert_eq!(
            drive.nav(
                124.,
                Driver {
                    model: Some(105.),
                    ..Default::default()
                },
                |_| {}
            ),
            126.
        );
    }
    drive.tick();
    assert_eq!(
        drive.nav(
            124.,
            Driver {
                model: Some(124.),
                ..Default::default()
            },
            |_| {}
        ),
        126.
    );
    let mut speed = 126.;
    for _ in 0..5 {
        drive.tick();
        speed = drive.nav(
            124.,
            Driver {
                model: Some(124.),
                ..Default::default()
            },
            |_| {},
        );
    }
    assert!((speed - 130.2).abs() < 1e-4);
}

#[test]
fn the_negative_model_mode_can_raise_speed_after_its_target_fell_and_rose() {
    for road in [0, 120] {
        let mut drive = Drive::tucson();
        drive.cruise.params.put("ApplyModelSpeed", b"-100").unwrap();
        drive.hold(126., 126);
        let set_road = |mut nav: carrot_man::Builder<'_>| nav.set_n_road_limit_speed(road);
        for _ in 0..35 {
            drive.tick();
            let speed = drive.nav(
                95.,
                Driver {
                    model: Some(95.),
                    ..Default::default()
                },
                set_road,
            );
            assert!((speed - 95.).abs() < 1e-4);
        }
        let mut speed = 95.;
        for _ in 0..5 {
            drive.tick();
            speed = drive.nav(
                95.,
                Driver {
                    model: Some(105.),
                    ..Default::default()
                },
                set_road,
            );
        }
        assert!((speed - 105.).abs() < 1e-4);
    }
}

#[test]
fn a_fresh_new_lead_request_rearms_independently_of_the_model() {
    let mut drive = Drive::tucson();
    drive.hold(105., 126);
    for _ in 0..50 {
        drive.tick();
        let speed = drive.nav(
            105.,
            Driver {
                lead: Some((40., 118.)),
                ..Default::default()
            },
            |_| {},
        );
        assert_eq!(speed, 105.);
    }
    for _ in 0..35 {
        drive.tick();
        assert_eq!(drive.nav(105., Driver::default(), |_| {}), 105.);
    }
    let mut speed = 105.;
    for _ in 0..8 {
        drive.tick();
        speed = drive.nav(
            105.,
            Driver {
                lead: Some((40., 118.)),
                ..Default::default()
            },
            |_| {},
        );
    }
    assert_eq!(speed, 120.);
}

#[test]
fn a_new_road_limit_requires_fresh_consistent_messages_and_replays_its_edge() {
    let mut drive = Drive::tucson();
    drive
        .cruise
        .params
        .put("AutoRoadSpeedAdjust", b"-100")
        .unwrap();
    drive.hold(105., 100);
    // Source changes, malformed limits and repeated copies of one message
    // cannot stand in for a new road limit.
    for road in [130, 0, 999, 120] {
        drive.tick();
        assert_eq!(
            drive.nav(100., Driver::default(), |mut nav| nav
                .set_n_road_limit_speed(road)),
            100.
        );
    }
    drive.nav(100., Driver::default(), |mut nav| {
        nav.set_n_road_limit_speed(130)
    });
    for _ in 0..45 {
        drive.tick();
        assert_eq!(drive.step(100., Driver::default(), None), 100.);
    }
    for _ in 0..40 {
        drive.tick();
        assert_eq!(
            drive.nav(100., Driver::default(), |mut nav| {
                nav.set_n_road_limit_speed(130);
                nav.set_navi_owner("naver_v1");
                nav.set_navi_control_allowed(false);
            }),
            100.
        );
    }
    for frame in 0..40 {
        drive.tick();
        assert_eq!(
            drive.nav(100., Driver::default(), |mut nav| {
                nav.set_n_road_limit_speed(130);
                nav.set_navi_owner("naver_v1");
                nav.set_navi_control_allowed(true);
                nav.set_navi_session_id(if frame % 2 == 0 { "one" } else { "two" });
            }),
            100.
        );
    }
    for _ in 0..40 {
        drive.tick();
        assert_eq!(
            drive.nav(100., Driver::default(), |mut nav| {
                nav.set_n_road_limit_speed(130);
                nav.set_navi_owner("naver_v1");
                nav.set_navi_control_allowed(true);
                nav.set_navi_owner_age_ms(1200);
            }),
            100.
        );
    }
    let mut speed = 100.;
    for frame in 0..35 {
        drive.tick();
        speed = drive.nav(100., Driver::default(), |mut nav| {
            nav.set_n_road_limit_speed(130)
        });
        if frame < 29 {
            assert_eq!(speed, 100.);
        }
    }
    assert_eq!(speed, 130.);
}

#[test]
fn a_nav_handoff_only_sets_a_baseline_and_a_road_increase_rebases_model_recovery() {
    let mut drive = Drive::tucson();
    for (key, value) in [
        ("AutoRoadSpeedAdjust", "-100"),
        ("AutoRoadSpeedLimitOffset", "3"),
        ("AutoSpeedUptoRoadSpeedLimit", "110"),
        ("ApplyModelSpeed", "-100"),
    ] {
        drive.cruise.params.put(key, value.as_bytes()).unwrap();
    }
    let source = |mut nav: carrot_man::Builder<'_>, owner, session, road| {
        nav.set_navi_owner(owner);
        nav.set_navi_session_id(session);
        nav.set_navi_control_allowed(true);
        nav.set_n_road_limit_speed(road);
    };
    let driver = |model| Driver {
        model: Some(model),
        lead: Some((40., 150.)),
        ..Default::default()
    };
    drive.nav(105., driver(150.), |nav| {
        source(nav, "naver_v1", "one", 120)
    });
    drive.nav(105., driver(150.), |mut nav| {
        source(nav.reborrow(), "naver_v1", "one", 120);
        external_camera(nav, 100);
    });
    // The first change replaces only the session. The second changes only the owner.
    for (owner, road) in [("naver_v1", 138), ("external", 140)] {
        for _ in 0..40 {
            drive.tick();
            assert_eq!(
                drive.nav(100., driver(150.), |nav| source(nav, owner, "two", road)),
                100.
            );
        }
    }

    let new_limit = |nav: carrot_man::Builder<'_>| source(nav, "external", "two", 145);
    let mut speed = 100.;
    for frame in 0..35 {
        drive.tick();
        speed = drive.nav(100., driver(150.), new_limit);
        if frame < 30 {
            assert_eq!(speed, 100.);
        }
    }
    assert_eq!(speed, 148.);
    for _ in 0..40 {
        drive.tick();
        assert_eq!(drive.nav(148., driver(150.), new_limit), 148.);
    }
    // This quiet request is below the applied speed, above both the road
    // limit and the camera limit, and still requires a new increase to rearm.
    for _ in 0..35 {
        drive.tick();
        assert!((drive.nav(147., driver(147.), new_limit) - 147.).abs() < 1e-4);
    }
    for _ in 0..5 {
        drive.tick();
        speed = drive.nav(147., driver(153.), new_limit);
    }
    assert!((speed - 153.).abs() < 1e-4);
}

#[test]
fn invalid_and_stale_model_and_radar_samples_do_not_rearm_requests() {
    let mut drive = Drive::tucson();
    drive.hold(105., 126);
    drive.nav(
        105.,
        Driver {
            model: Some(96.),
            ..Default::default()
        },
        |_| {},
    );
    for _ in 0..40 {
        drive.tick();
        assert_eq!(
            drive.nav(
                105.,
                Driver {
                    no_model: true,
                    no_radar: true,
                    ..Default::default()
                },
                |_| {}
            ),
            105.
        );
    }
    for _ in 0..35 {
        drive.tick();
        assert_eq!(
            drive.nav(
                105.,
                Driver {
                    model: Some(f32::NAN),
                    lead: Some((f32::NAN, 80.)),
                    ..Default::default()
                },
                |_| {}
            ),
            105.
        );
    }
    for _ in 0..20 {
        drive.tick();
        assert_eq!(
            drive.nav(
                105.,
                Driver {
                    lead: Some((40., 118.)),
                    ..Default::default()
                },
                |_| {}
            ),
            105.
        );
    }
}

#[test]
fn explicit_speed_commands_apply_during_camera_tracking_and_hold() {
    let mut drive = Drive::tucson();
    drive.nav(105., Driver::default(), |_| {});
    let command = |mut nav: carrot_man::Builder<'_>, index, arg| {
        nav.set_carrot_cmd_index(index);
        nav.set_carrot_cmd("SPEED");
        nav.set_carrot_arg(arg);
    };
    assert!(
        (drive.nav(105., Driver::default(), |mut nav| {
            external_camera(nav.reborrow(), 126);
            command(nav, 1, "UP");
        }) - 126.9387)
            .abs()
            < 1e-4
    );
    assert!(
        (drive.nav(105., Driver::default(), |nav| command(nav, 2, "DOWN")) - 116.9387).abs() < 1e-4
    );
    assert_eq!(
        drive.nav(105., Driver::default(), |nav| command(nav, 3, "111")),
        111.
    );
    assert_eq!(
        drive.nav(105., Driver::default(), |nav| command(nav, 3, "120")),
        111.
    );
    assert_eq!(
        drive.nav(105., Driver::default(), |nav| command(nav, 4, "NaN")),
        111.
    );
    assert_eq!(
        drive.nav(105., Driver::default(), |nav| command(nav, 5, "250")),
        111.
    );
    assert_eq!(
        drive.nav(
            105.,
            Driver {
                bad_can: true,
                ..Default::default()
            },
            |nav| command(nav, 6, "UP")
        ),
        111.
    );
    assert_eq!(
        drive.nav(105., Driver::default(), |nav| command(nav, 7, "199")),
        161.
    );
}

#[test]
fn the_hold_ignores_other_vehicles_and_untrusted_or_non_camera_navigation() {
    for (fingerprint, openpilot_longitudinal) in
        [("KIA_EV4", true), ("HYUNDAI_TUCSON_4TH_GEN", false)]
    {
        let mut drive = Drive::new(fingerprint, openpilot_longitudinal);
        drive.nav(105., Driver::default(), |_| {});
        assert!(drive.nav(105., Driver::default(), |nav| external_camera(nav, 126)) > 126.);
    }

    let mut drive = Drive::tucson();
    drive.nav(105., Driver::default(), |_| {});
    assert!(
        drive.nav(105., Driver::default(), |mut nav| {
            vehicle_camera(nav.reborrow(), 120);
            nav.set_active_carrot(4);
            nav.set_vehicle_navi_section_active(true);
        }) > 126.
    );
    assert!(
        drive.nav(105., Driver::default(), |mut nav| {
            external_camera(nav.reborrow(), 126);
            nav.set_x_spd_type(22);
        }) > 126.
    );
    assert!(
        drive.nav(105., Driver::default(), |mut nav| {
            external_camera(nav.reborrow(), 126);
            nav.set_desired_speed(251);
        }) > 126.
    );
    drive.step(
        105.,
        Driver::default(),
        Some(event_bytes(false, |e| {
            external_camera(e.init_carrot_man(), 100)
        })),
    );
    assert!(!drive.cruise.s.camera_speed_hold.active());
}

#[test]
fn camera_restore_waits_for_normal_guidance_even_with_a_high_target() {
    for reason in [
        "route",
        "vturn",
        "gap",
        "atc",
        "atc2",
        "hda_curve",
        "hda_ramp",
        "stock_turn",
        "stock_ramp",
        "hda_bump",
        "bump",
        "school",
        "gas",
        "hda_section",
        "section",
        "police",
        "waze",
    ] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        for _ in 0..40 {
            drive.tick();
            assert_eq!(
                drive.nav(52., Driver::default(), |mut nav| nav
                    .set_decel_reason(reason)),
                52.,
                "{reason}"
            );
        }
        drive.expect_clear(30, Driver::default(), 52.);
        drive.now += 0.2;
        drive.expect_clear(1, Driver::default(), 60.);
    }
}

#[test]
fn camera_restore_checks_hazards_masked_by_a_road_target() {
    for active in [3, 4, 5, 6] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        for _ in 0..40 {
            drive.tick();
            assert_eq!(
                drive.nav(52., Driver::default(), |mut nav| nav
                    .set_active_carrot(active)),
                52.,
                "active={active}"
            );
        }
    }
}

#[test]
fn camera_restore_checks_the_live_stop_plan_and_model() {
    for blocked in [
        Driver {
            no_plan: true,
            ..Default::default()
        },
        Driver {
            invalid_plan: true,
            ..Default::default()
        },
        Driver {
            stop: true,
            ..Default::default()
        },
        Driver {
            red: true,
            ..Default::default()
        },
        Driver {
            fcw: true,
            ..Default::default()
        },
        Driver {
            decel: true,
            ..Default::default()
        },
        Driver {
            no_model: true,
            ..Default::default()
        },
        Driver {
            model_stop: true,
            ..Default::default()
        },
        Driver {
            model_decel: true,
            ..Default::default()
        },
        Driver {
            standstill: true,
            ..Default::default()
        },
    ] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        drive.expect_clear(45, blocked, 52.);
        drive.expect_clear(30, Driver::default(), 52.);
        drive.now += 0.2;
        drive.expect_clear(1, Driver::default(), 60.);
    }
}

#[test]
fn camera_restore_does_not_race_signal_stop_preparation() {
    for state in [4, 6, 99] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        drive.cruise.s.x_state = state;
        drive.expect_clear(40, Driver::default(), 52.);
    }
}

#[test]
fn camera_restore_rejects_a_braking_or_closing_distant_lead_and_late_cut_in() {
    for (distance, accel, closing) in [
        (80., -2., 0.),
        (65., f32::NAN, 0.),
        (70., 0., -2.),
        (64.9, 0., 0.),
    ] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        drive.expect_clear(28, Driver::default(), 52.);
        drive.expect_clear(
            8,
            Driver {
                lead: Some((distance, 75.)),
                lead_accel: accel,
                lead_relative: closing,
                ..Default::default()
            },
            52.,
        );
        drive.expect_clear(30, Driver::default(), 52.);
        drive.now += 0.2;
        drive.expect_clear(
            1,
            Driver {
                lead: Some((65., 75.)),
                ..Default::default()
            },
            60.,
        );
    }
}

#[test]
fn camera_restore_discards_an_interrupted_stock_cruise_session() {
    for before_clear in [false, true] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        drive.expect_clear(28, Driver::default(), 52.);
        let off = Driver {
            stock_off: true,
            ..Default::default()
        };
        if before_clear {
            drive.nav(52., off, |nav| vehicle_camera(nav, 52));
        } else {
            drive.nav(52., off, |_| {});
        }
        drive.expect_clear(45, Driver::default(), 52.);
    }
}

#[test]
fn camera_restore_cannot_outlive_a_transient_context_change_during_tracking() {
    for repeat in [true, false] {
        for change_owner in [true, false] {
            let mut drive = Drive::tucson();
            drive.nav(60., Driver::default(), |_| {});
            drive.nav(52., Driver::default(), |nav| external_camera(nav, 52));
            if repeat {
                drive.nav(52., Driver::default(), |_| {});
            }
            drive.nav(52., Driver::default(), |mut nav| {
                if change_owner {
                    nav.set_navi_session_id("changed");
                } else {
                    nav.set_n_road_limit_speed(80);
                }
                vehicle_camera(nav, 52);
            });
            drive.nav(52., Driver::default(), |nav| vehicle_camera(nav, 52));
            drive.expect_clear(45, Driver::default(), 52.);
        }
    }
}

#[test]
fn camera_restore_does_not_credit_cached_guidance_after_a_block() {
    let mut drive = Drive::tucson();
    drive.hold(60., 52);
    for _ in 0..20 {
        drive.tick();
        drive.nav(52., Driver::default(), |mut nav| nav.set_desired_speed(55));
    }
    drive.expect_clear(27, Driver::default(), 52.);
    for _ in 0..6 {
        drive.tick();
        assert_eq!(drive.step(52., Driver::default(), None), 52.);
    }
    drive.expect_clear(1, Driver::default(), 60.);
}

#[test]
fn camera_restore_uses_source_time_at_twenty_hz_on_a_hundred_hz_loop() {
    let mut drive = Drive::tucson();
    drive.hold(60., 52);
    drive.nav(52., Driver::default(), |nav| vehicle_camera(nav, 52));
    for frame in 0..=360 {
        drive.now = 10. + f64::from(frame) / 100.;
        let speed = if frame % 5 == 0 {
            drive.nav(52., Driver::default(), |_| {})
        } else {
            drive.step(
                52.,
                Driver {
                    no_model: true,
                    no_radar: true,
                    no_plan: true,
                    ..Default::default()
                },
                None,
            )
        };
        assert_eq!(speed, if frame < 300 { 52. } else { 60. }, "frame {frame}");
    }
}

#[test]
fn camera_restore_restarts_after_a_turn_or_gas_without_speed_sync() {
    for gas in [false, true] {
        let mut drive = Drive::tucson();
        drive.cruise.params.put("AutoGasSyncSpeed", b"0").unwrap();
        drive.cruise.params.put("AutoGasTokSpeed", b"160").unwrap();
        drive.hold(60., 52);
        drive.expect_clear(29, Driver::default(), 52.);
        for _ in 0..5 {
            drive.tick();
            assert_eq!(
                drive.nav(
                    52.,
                    Driver {
                        gas,
                        ..Default::default()
                    },
                    |mut nav| {
                        if !gas {
                            nav.set_atc_type("turn left");
                        }
                    }
                ),
                52.
            );
        }
        drive.expect_clear(30, Driver::default(), 52.);
        drive.now += 0.2;
        drive.expect_clear(1, Driver::default(), 60.);
    }
}

#[test]
fn camera_restore_discards_a_changed_set_speed_during_navigation_loss() {
    let mut drive = Drive::tucson();
    drive.nav(60., Driver::default(), |_| {});
    drive.nav(52., Driver::default(), |nav| vehicle_camera(nav, 52));
    drive.now += 1.2;
    assert_eq!(drive.step(52., Driver::default(), None), 52.);
    // A separate reduction, then a return to the cap, cannot revive 60.
    drive.cruise.s.v_cruise_kph = super::Number::int(50.);
    assert_eq!(drive.step(52., Driver::default(), None), 50.);
    drive.cruise.s.v_cruise_kph = super::Number::int(52.);
    drive.expect_clear(45, Driver::default(), 52.);
}

fn assert_discarded(drive: &Drive) {
    assert!(matches!(
        drive.cruise.s.camera_speed_hold,
        super::CameraSpeedHold::Holding {
            adjusted: false,
            restore: super::Restore::Discarded,
            ..
        }
    ));
}

#[test]
fn camera_restore_must_finish_before_thirty_seconds_including_lead_wait() {
    for end in [299, 300, 301] {
        let mut drive = Drive::tucson();
        drive.nav(60., Driver::default(), |_| {});
        drive.nav(52., Driver::default(), |nav| vehicle_camera(nav, 52));
        for tick in 0..=end {
            drive.now = 10. + f64::from(tick) / 10.;
            let driver = Driver {
                lead: (tick < end - 30).then_some((20., 40.)),
                ..Default::default()
            };
            let expected = if tick == end && end < 300 { 60. } else { 52. };
            assert_eq!(
                drive.nav(48.7, driver, |_| {}),
                expected,
                "tick {tick} end {end}"
            );
        }
        if end >= 300 {
            assert_discarded(&drive);
            drive.expect_clear(40, Driver::default(), 52.);
        }
    }
}

#[test]
fn camera_restore_expires_while_stopped_even_if_restart_speed_is_close() {
    for restart in [10., 52.] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        let stopped = Driver {
            standstill: true,
            stop: true,
            ..Default::default()
        };
        for _ in 0..600 {
            drive.tick();
            assert_eq!(drive.nav(0., stopped, |_| {}), 52.);
        }
        assert_discarded(&drive);
        for _ in 0..40 {
            drive.tick();
            assert_eq!(drive.nav(restart, Driver::default(), |_| {}), 52.);
        }
    }
}

#[test]
fn camera_restore_deadline_survives_repeated_limits_and_missing_inputs() {
    for repeat in [false, true] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        drive.now += 25.;
        if repeat {
            drive.nav(52., Driver::default(), |nav| vehicle_camera(nav, 52));
        }
        drive.now += 5.;
        assert_eq!(
            drive.step(
                52.,
                Driver {
                    override_long: true,
                    ..Default::default()
                },
                None
            ),
            52.
        );
        assert!(matches!(
            drive.cruise.s.camera_speed_hold,
            super::CameraSpeedHold::Tracking {
                restore: super::Restore::Discarded,
                ..
            } | super::CameraSpeedHold::Holding {
                restore: super::Restore::Discarded,
                ..
            }
        ));
        drive.expect_clear(40, Driver::default(), 52.);
        assert_discarded(&drive);
    }
}

#[test]
fn camera_restore_clock_starts_at_clear_not_at_an_unavailable_sample() {
    let mut drive = Drive::tucson();
    drive.nav(60., Driver::default(), |_| {});
    drive.nav(52., Driver::default(), |nav| vehicle_camera(nav, 52));
    drive.now += 1.1;
    assert_eq!(drive.step(52., Driver::default(), None), 52.);
    drive.now += 31.;
    drive.expect_clear(30, Driver::default(), 52.);
    drive.now += 0.2;
    drive.expect_clear(1, Driver::default(), 60.);
}

#[test]
fn camera_restore_returns_the_selection_regardless_of_the_gap_to_ego() {
    for (selected, road, limit, ego) in [
        (90., 50, 50, 52.),
        (60., 50, 52, 48.7),
        (161., 30, 30, 30.),
        (120., 50, 52, 52.),
        (60., 50, 52, 10.),
    ] {
        let mut drive = Drive::tucson();
        let normal = Driver {
            model: Some(limit as f32),
            ..Default::default()
        };
        let guidance = |mut nav: carrot_man::Builder<'_>| nav.set_n_road_limit_speed(road);
        assert_eq!(drive.nav(selected, normal, guidance), f64::from(selected));
        drive.nav(ego, normal, |mut nav| {
            guidance(nav.reborrow());
            vehicle_camera(nav, limit);
        });
        for tick in 0..=40 {
            drive.now = 2. + f64::from(tick) / 10.;
            let expected = if tick < 30 {
                f64::from(limit)
            } else {
                f64::from(selected)
            };
            assert_eq!(
                drive.nav(ego, normal, guidance),
                expected,
                "selected {selected}, ego {ego}, tick {tick}"
            );
        }
    }
}

#[test]
fn camera_restore_requires_motion_but_can_resume_at_a_crawl_before_expiry() {
    for restart in [0.6, 10.] {
        let mut drive = Drive::tucson();
        drive.hold(60., 52);
        for _ in 0..40 {
            drive.tick();
            assert_eq!(
                drive.nav(
                    0.,
                    Driver {
                        standstill: true,
                        ..Default::default()
                    },
                    |_| {}
                ),
                52.
            );
        }
        // At 0.4 km/h the rounded cluster speed still reads zero.
        for _ in 0..40 {
            drive.tick();
            assert_eq!(drive.nav(0.4, Driver::default(), |_| {}), 52.);
        }
        for tick in 0..=40 {
            drive.now = 10. + f64::from(tick) / 10.;
            assert_eq!(
                drive.nav(restart, Driver::default(), |_| {}),
                if tick < 30 { 52. } else { 60. }
            );
        }
    }
}

#[test]
fn camera_restore_expiry_blocks_repeats_but_a_new_limit_can_save_again() {
    let mut drive = Drive::tucson();
    drive.hold(60., 52);
    drive.now += 30.;
    drive.expect_clear(40, Driver::default(), 52.);
    assert_discarded(&drive);
    drive.nav(52., Driver::default(), |nav| vehicle_camera(nav, 52));
    drive.expect_clear(40, Driver::default(), 52.);
    assert_discarded(&drive);

    // A new camera can undo its own 52 -> 42 reduction, never the expired 60.
    drive.nav(52., Driver::default(), |nav| external_camera(nav, 42));
    drive.expect_clear(30, Driver::default(), 42.);
    drive.now += 0.2;
    drive.expect_clear(40, Driver::default(), 52.);
}

#[test]
fn camera_restore_near_expiry_still_yields_to_driver_and_session_changes() {
    for manual in [false, true] {
        let mut drive = Drive::tucson();
        drive.hold(90., 50);
        drive.now += 26.7;
        drive.expect_clear(30, Driver::default(), 50.);
        drive.tick();
        if manual {
            assert_eq!(
                drive.nav(52., button(Button::AccelCruise, true), |_| {}),
                50.
            );
            assert_eq!(
                drive.nav(52., button(Button::AccelCruise, false), |_| {}),
                51.
            );
            drive.expect_clear(40, Driver::default(), 51.);
        } else {
            assert_eq!(
                drive.nav(52., Driver::default(), |mut nav| nav
                    .set_navi_session_id("changed")),
                50.
            );
            assert_discarded(&drive);
            drive.expect_clear(40, Driver::default(), 50.);
        }
    }
}
