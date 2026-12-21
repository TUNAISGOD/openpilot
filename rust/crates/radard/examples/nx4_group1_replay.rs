//! Read-only A/B replay. Each segment starts cold and needs its own CarParams.
//! Both controllers receive exactly the same time-aligned input.
#[cfg(not(target_arch = "x86_64"))]
fn main() {
    eprintln!("NX4 Group 1 replay requires x86_64");
    std::process::exit(2);
}

#[cfg(target_arch = "x86_64")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use openpilot_cereal::log_capnp::event;
    use openpilot_radard::{
        controller::{Controller, Input, Options},
        wire,
    };
    use serde_json::json;
    let mut args = std::env::args_os().skip(1);
    let mut first = args.next();
    let legacy = first.as_deref() == Some(std::ffi::OsStr::new("--legacy"));
    if legacy {
        if !cfg!(feature = "radar-648-replay") {
            return Err("--legacy requires radar-648-replay".into());
        }
        first = args.next();
    }
    let mode = match first.as_deref().and_then(|s| s.to_str()) {
        Some("1") => 1,
        Some("3") => 3,
        _ => return Err("expected mode 1 or 3 followed by rlog.zst".into()),
    };
    let file = args.next().ok_or("missing rlog.zst")?;
    if args.next().is_some() {
        return Err("one segment per process".into());
    }
    let mut reader = zstd::Decoder::new(std::io::Cursor::new(std::fs::read(file)?))?;
    let (mut ego, mut yaw, mut radar_time, mut points) = (None, 0., 0_u64, Vec::new());
    let mut delay = None;
    let mut pose_ns = 0;
    let mut pitch_rad = None;
    let mut warning = false;
    let mut inputs = Vec::new();
    let mut skipped = 0;
    let mut restart = false;
    let mut front = 0_u64;
    let mut unreported = 0_u64;
    while let Some(m) = capnp::serialize::try_read_message(&mut reader, Default::default())? {
        let ev = m.get_root::<event::Reader>()?;
        let now = ev.get_log_mono_time();
        match ev.which() {
            Ok(event::CarParams(cp)) => {
                let cp = cp?;
                if !nx4_group1(
                    cp.get_brand()?.to_str()?,
                    cp.get_car_fingerprint()?.to_str()?,
                    cp.get_flags(),
                    cp.get_ext_flags(),
                ) {
                    return Err("not a Tucson NX4 Group 1 segment".into());
                }
                delay = Some(f64::from(cp.get_radar_delay()).max(0.));
            }
            Ok(event::CarState(c)) => {
                let car = c?;
                warning = car.get_can_timeout() || car.get_stock_fcw() || car.get_stock_aeb();
                let speed = f64::from(car.get_v_ego());
                ego = (ev.get_valid() && car.get_can_valid() && speed.is_finite())
                    .then_some((now, speed));
                restart |= ego.is_none();
            }
            Ok(event::LivePose(x)) => {
                let p = x?;
                pitch_rad = p
                    .get_orientation_n_e_d()
                    .ok()
                    .and_then(|o| (ev.get_valid() && o.get_valid()).then(|| f64::from(o.get_y())));
                let a = p.get_angular_velocity_device()?;
                pose_ns = if ev.get_valid()
                    && p.get_inputs_o_k()
                    && p.get_sensors_o_k()
                    && a.get_valid()
                    && a.get_z().is_finite()
                {
                    now
                } else {
                    0
                };
                yaw = wire::yaw(p)?;
            }
            Ok(event::LiveTracks(x)) => {
                let radar = x?;
                let errors = radar.get_errors()?;
                if !ev.get_valid()
                    || errors.get_can_error()
                    || errors.get_radar_fault()
                    || errors.get_wrong_config()
                    || errors.get_radar_unavailable_temporary()
                {
                    radar_time = 0;
                    restart = true;
                    continue;
                }
                radar_time = now;
                points = wire::points(radar)?;
                for p in points
                    .iter()
                    .filter(|p| radar_time != 0 && p.measured && p.source == "frontRadar")
                {
                    front += 1;
                    unreported += u64::from(p.radar_track_state == 0);
                }
            }
            Ok(event::ModelV2(x)) => {
                let Some((car_time, v_ego)) = ego else {
                    restart = true;
                    skipped += 1;
                    continue;
                };
                if !ev.get_valid()
                    || now.abs_diff(car_time) > 100_000_000
                    || radar_time == 0
                    || now.abs_diff(radar_time) > 150_000_000
                {
                    restart = true;
                    skipped += 1;
                    continue;
                }
                let model = x?;
                let t = match model.get_timestamp_eof() {
                    0 => now,
                    v => v,
                };
                inputs.push((
                    std::mem::take(&mut restart),
                    radar_time,
                    pitch_rad,
                    !warning
                        && !model.get_meta()?.get_hard_brake_predicted()
                        && [car_time, pose_ns, radar_time]
                            .into_iter()
                            .all(|ns| ns > 0 && now.abs_diff(ns) <= 100_000_000),
                    Input {
                        time_s: t as f64 * 1e-9,
                        v_ego,
                        points: points.clone(),
                        model: wire::model(model)?,
                        yaw_rate_rad_s: yaw,
                        radar_to_model_time_s: t as f64 * 1e-9 - radar_time as f64 * 1e-9,
                    },
                ));
            }
            _ => {}
        }
    }
    let opts = Options {
        enable_radar_tracks: mode,
        production_live_tracks: true,
        front_radar_measurement_delay_s: delay.ok_or("no CarParams")?,
        ..Options::default()
    };
    if inputs.is_empty() {
        return Err("no valid radar/model pairs".into());
    }
    let mut base: Controller = Controller::new(opts);
    let mut trial: Controller = Controller::new(opts);
    let mut gate = openpilot_radard::controller::group1::Group1::default();
    #[cfg(feature = "radar-648-replay")]
    trial.primary_matcher.set_nx4_group1_replay(legacy);
    let mut fills = 0_u32;
    let (mut trusted, mut shields, mut blocked, mut changed, mut lost, mut farther) =
        (0, 0, 0, 0, 0, 0);
    let mut events = Vec::new();
    let mut secondary_changes = 0_u32;
    let mut fcw_changes = 0_u32;
    let mut stopped_frames = 0_u32;
    let mut fast_closing_frames = 0_u32;
    for (restart, ts, pitch_rad, healthy, input) in &inputs {
        if *restart {
            base = Controller::new(opts);
            trial = Controller::new(opts);
            gate = Default::default();
            #[cfg(feature = "radar-648-replay")]
            trial.primary_matcher.set_nx4_group1_replay(legacy);
        }
        let a = base.update(input)?;
        let (b, (trust, shield, block)) = if legacy {
            #[cfg(feature = "radar-648-replay")]
            {
                trial.primary_matcher.group1_radar_sample(*ts);
                (
                    trial.update(input)?,
                    trial.primary_matcher.group1_diagnostics(),
                )
            }
            #[cfg(not(feature = "radar-648-replay"))]
            unreachable!()
        } else {
            let output =
                gate.update_with_pitch(&mut trial, input, healthy.then_some(*ts), *pitch_rad)?;
            fills += u32::from(gate.filled);
            (output, (gate.trusted(), false, false))
        };
        trusted += u32::from(trust);
        shields += u32::from(shield);
        blocked += u32::from(block);
        let old = a.lead_one.filter(|l| l.status);
        let new = b.lead_one.filter(|l| l.status);
        let differs = serde_json::to_vec(&old)? != serde_json::to_vec(&new)?;
        let secondary_diff = serde_json::to_vec(&(a.lead_two, a.lead_cutin_risk))?
            != serde_json::to_vec(&(b.lead_two, b.lead_cutin_risk))?;
        secondary_changes += u32::from(secondary_diff);
        fcw_changes += u32::from(old.is_some_and(|x| x.fcw) != new.is_some_and(|x| x.fcw));
        stopped_frames += u32::from(old.is_some_and(|x| x.v_lead.abs() <= 1.5) && input.v_ego > 4.);
        fast_closing_frames += u32::from(old.is_some_and(|x| x.v_rel < -5.));
        changed += u32::from(differs);
        lost += u32::from(old.is_some() && new.is_none());
        farther += u32::from(old.zip(new).is_some_and(|(a, b)| b.d_rel > a.d_rel + 0.1));
        if shield || block || differs || secondary_diff {
            events.push(json!({
                "time": input.time_s, "ego": input.v_ego,
                "vision": input.model.primary_vision(),
                "shield": shield, "blocked": block,
                "before": old, "after": new, "secondary_changed": secondary_diff
            }));
        }
    }
    println!(
        "{}",
        json!({
            "legacy":legacy, "fills": fills, "mode": mode, "frames": inputs.len(), "skipped": skipped,
            "front": front, "zero_state": unreported,
            "trusted": trusted, "shield": shields, "blocked": blocked,
            "changed": changed, "lost": lost, "farther": farther,
            "secondary_changes": secondary_changes, "fcw_changes": fcw_changes,
            "stopped_frames": stopped_frames, "fast_closing_frames": fast_closing_frames,
            "events": events
        })
    );
    Ok(())
}

#[cfg(target_arch = "x86_64")]
fn nx4_group1(brand: &str, car: &str, flags: u32, ext: u32) -> bool {
    openpilot_radard::controller::group1::eligible(brand, car, flags, ext, 1)
}

#[cfg(all(test, target_arch = "x86_64", feature = "radar-648-replay"))]
#[test]
fn reject_other_decoders() {
    let nx4 = "HYUNDAI_TUCSON_4TH_GEN";
    assert!(nx4_group1("hyundai", nx4, 0x2408, 0x410484));
    assert!(!nx4_group1("hyundai", nx4, 0x2408, 0x410484 | (1 << 17)));
    assert!(!nx4_group1("hyundai", nx4, 0x2408, 0));
    assert!(!nx4_group1("hyundai", nx4, 0, 0x410484));
    assert!(!nx4_group1("hyundai", "OTHER", 0x2408, 0x410484));
}

#[cfg(all(test, target_arch = "x86_64", feature = "radar-648-replay"))]
#[test]
fn group1_reflector_full_controller() {
    replay_scene(false, false);
}

#[cfg(all(test, target_arch = "x86_64", feature = "radar-648-replay"))]
#[test]
fn group1_does_not_hide_a_stop_when_the_moving_car_disappears() {
    replay_scene(true, true);
}

#[cfg(all(test, target_arch = "x86_64", feature = "radar-648-replay"))]
#[test]
fn group1_ambiguous_stop_cannot_be_deferred_beyond_three_frames() {
    // Identical observations for three frames, but the nearer return is real.
    // This explicitly measures the cost of the gate, not a safe stopping margin.
    replay_scene(false, true);
}

#[cfg(all(test, target_arch = "x86_64", feature = "radar-648-replay"))]
fn replay_scene(cut_out: bool, persistent: bool) {
    use openpilot_radard::{
        controller::{Controller, Input, Options},
        model::{Model, ModelLead, Position},
        point::{Point, TrackId},
    };
    // Synthetic counterpart of the tunnel regression, using only Group 1
    // state 0. The moving car has a constant 40 m gap. The reflector is
    // stationary, so its distance falls 1 m per 50 ms tick at 20 m/s.
    let options = Options {
        enable_radar_tracks: 1,
        production_live_tracks: true,
        ..Default::default()
    };
    let mut base: Controller = Controller::new(options);
    let mut trial: Controller = Controller::new(options);
    trial.primary_matcher.set_nx4_group1_replay(true);
    let mut blocked = 0;
    for tick in 0..=24_u64 {
        let jump = (20..23).contains(&tick) || (persistent && tick >= 20);
        let d = 40. - tick as f64;
        let point = |id, dist, velocity| Point {
            source: "frontRadar".into(),
            track_id: TrackId(id),
            measured: true,
            d_rel: dist,
            v_rel: velocity - 20.,
            v_lead: velocity,
            radar_track_state: 0,
            ..Default::default()
        };
        let ts = 1_000_000_000 + tick * 50_000_000;
        let input = Input {
            time_s: ts as f64 * 1e-9,
            v_ego: 20.,
            yaw_rate_rad_s: 0.,
            radar_to_model_time_s: 0.,
            points: if cut_out && tick >= 20 {
                vec![point(42, d, 0.)]
            } else {
                vec![point(38, 40., 20.), point(42, d, 0.)]
            },
            model: Model {
                position: Position {
                    x: (0..100).map(|x| f64::from(x * 2)).collect(),
                    y: vec![0.; 100],
                },
                velocity: vec![20.],
                lane_change_state: "off".into(),
                leads: vec![ModelLead {
                    probability: 0.98,
                    x: Some(vec![1.52 + if jump { d } else { 40. }]),
                    y: Some(vec![0.]),
                    v: Some(vec![if jump { 3.8 } else { 20. }]),
                    a: Some(vec![0.]),
                    x_std: Some(vec![2.]),
                    y_std: Some(vec![0.5]),
                    v_std: Some(vec![1.5]),
                }],
                ..Default::default()
            },
        };
        trial.primary_matcher.group1_radar_sample(ts);
        let before = base.update(&input).unwrap().lead_one;
        let lead = trial.update(&input).unwrap().lead_one;
        let (_, _, did_block) = trial.primary_matcher.group1_diagnostics();
        blocked += usize::from(did_block);
        let id = |lead: Option<openpilot_radard::Lead>| {
            lead.filter(|l| l.status).map(|l| l.radar_track_id)
        };
        if jump {
            assert_eq!(id(before), Some(42), "baseline tick {tick}");
            assert_eq!(
                id(lead),
                Some(if cut_out || tick >= 23 { 42 } else { 38 }),
                "trial tick {tick}"
            );
        }
    }
    assert_eq!(blocked, if cut_out { 0 } else { 3 });
}
