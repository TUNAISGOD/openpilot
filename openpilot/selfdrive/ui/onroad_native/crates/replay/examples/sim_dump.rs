//! 시뮬레이션 전용. 새 화면이 기록에서 정한 값을 적고, 원하면 C4 그림도 남긴다.
#![recursion_limit = "1024"]
#[path = "../../../../../carrot/vision/crates/replay/src/clock.rs"]
mod replay_clock;
use ingest::{Service, SnapshotBuilder, rlog::{self, Events, LoggedEvent}};
use model::{Device, SpeedOverrideKind as K};
use serde_json::json;
use std::{fs, io::Write, path::PathBuf};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let bytes = fs::read(&args[0]).unwrap();
    let mut events: Vec<LoggedEvent<'_>> = Events::new(&bytes).map_while(Result::ok).collect();
    let start = events.iter().find_map(|e| rlog::start(e.bytes).map(|v| (e.logged_ns, v)));
    let mut verified = rlog::VerifiedClock::default();
    events.sort_by_key(|e| e.logged_ns);
    let Some(first) = events.iter().find(|e| e.service == Some(Service::CarState)) else { return };
    let (mut now, end) = (first.logged_ns, events.last().unwrap().logged_ns);
    let mut b = SnapshotBuilder::new();
    b.inputs_mut().device = Device::C4;
    if let Some((_, start)) = start {
        b.inputs_mut().files = start.files;
    }
    let date_setting = b.inputs_mut().files.settings.show_date_time;
    let mut out = std::io::BufWriter::new(fs::File::create(&args[1]).unwrap());
    let shots: Vec<usize> =
        args.get(3).map(|s| s.split(',').map(|n| n.parse().unwrap()).collect()).unwrap_or_default();
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().join("assets");
    let library = replay::studio::Library::open(&assets).unwrap();
    let mut studio = replay::studio::Studio::new(&library, None, Device::C4, "ko").unwrap();
    let mut waiting = events.iter().peekable();
    let (mut index, mut bad) = (0usize, 0usize);
    let mut spent = std::time::Duration::ZERO;
    while now < end {
        now += 50_000_000;
        let mut latest: Vec<(Service, &LoggedEvent<'_>)> = Vec::new();
        while let Some(e) = waiting.next_if(|e| e.logged_ns < now) {
            verified.push(e);
            let Some(s) = e.service else { continue };
            latest.retain(|(k, _)| *k != s);
            latest.push((s, e));
        }
        for (s, e) in latest {
            if b.apply(s, e.bytes, now).is_err() {
                bad += 1;
            }
        }
        if let Some(clock) = verified.wall(now)
            .and_then(|ns| replay_clock::local(ns, 540)) {
            b.inputs_mut().files.settings.show_date_time = date_setting;
            b.inputs_mut().files.clock = clock;
        } else {
            b.inputs_mut().files.settings.show_date_time = 0;
        }
        let began = std::time::Instant::now();
        let s = b.snapshot(now).clone();
        if !shots.is_empty() {
            studio.compose(&s, index as f64 / 20.0, None, components::Layers::default());
        }
        spent += began.elapsed();
        if shots.contains(&index) {
            let mut canvas = raster::cpu::Canvas::default();
            studio.paint_cpu(None, &mut canvas);
            let path = PathBuf::from(format!("{}-{index:04}.png", args[2]));
            replay::studio::save_png(&path, &canvas).unwrap();
        }
        let reason = |o: &model::SpeedOverride| {
            let kind = match o.kind {
                K::Eco => 1,
                K::Slowdown => 2,
                K::VehicleNavi => 3,
                K::ExternalNavi => 4,
                K::Normal => 0,
            };
            json!([o.label.to_string(), o.speed_kph.map(|k| k.round()), kind])
        };
        let n = &s.navigation;
        let spot = s.car.blindspot;
        let row = json!({
            "raw_port": b.raw_override().as_ref().map(reason),
            "shown": n.speed_override.as_ref().map(reason),
            "second": s.tuna.as_ref().and_then(|t| t.second_reason.as_ref()).map(reason),
            "display_ms": s.tuna.as_ref().and_then(|t| t.latency_ms).map(|ms| format!("{ms:.1}")),
            "junction": n.junction.to_string(),
            "mode": s.car.driving_mode.map(|m| format!("{m:?}")),
            "set": s.car.set_speed_kph.map(|v| v.round()),
            "engaged": s.drive.engaged,
            "started": s.drive.started,
            "speed": s.car.speed_kph.round(),
            "gear": s.car.gear.as_str(),
            "navi": n.source.to_string(),
            "blinker_seen": n.indicator.as_ref().is_some_and(|i| i.text1 == "Blinker seen"),
            "blinker_blocked": s.drive.alert.as_ref().is_some_and(|a| a.system == Some(model::SystemAlert::Blindspot)),
            "bsd": [spot.left.oem || spot.left.vision, spot.right.oem || spot.right.vision],
            "cpu_pct": s.tuna.as_ref().and_then(|t| t.comma_cpu_pct),
            "jetson_ms": s.tuna.as_ref().and_then(|t| t.latency_ms).map(|v| (f64::from(v) * 10.0).round() / 10.0),
        });
        let mut row = row;
        let (c, d, r, n, p) = (&s.car, &s.drive, &s.road, &s.navigation, &s.plan);
        let more = json!({
            "lead": r.lead.map(|l| (l.distance, l.relative_speed, l.speed, format!("{:?}", l.source))),
            "lead2": r.second_lead.map(|l| l.distance),
            "lat": d.lat_active, "long": d.long_active, "state": format!("{:?}", d.state), "engageable": d.engageable,
            "alert1": d.alert.as_ref().map(|a| a.text1.clone()), "alert_sys": d.alert.as_ref().and_then(|a| a.system).map(|a| format!("{a:?}")),
            "alert_kind": d.alert.as_ref().map(|a| a.kind.clone()),
            "blink": [c.blinker.left, c.blinker.right], "brake": c.brake_lights, "bhold": c.brake_hold, "shold": c.soft_hold,
            "cc": format!("{:?}", c.carrot_cruise_state), "gap": c.gap, "steer": c.steering_angle_deg, "pressed": c.steering_pressed,
            "lost": c.lost, "changing": c.lane_changing,
            "tires": c.tires.map(|t| [t.front.left, t.front.right, t.rear.left, t.rear.right]),
            "signal": format!("{:?}", n.signal), "csignal": format!("{:?}", n.carrot_signal), "assist": n.signal_assist.map(|a| format!("{a:?}")),
            "limit": [n.speed_limits.camera_kph, n.speed_limits.camera_kind as f32, n.speed_limits.road_kph],
            "turn": n.turn.as_ref().map(|t| json!([t.turn, t.turn_distance, t.goal_distance, t.road_name, t.main_text, t.atc])),
            "lanes": n.lanes.as_ref().map(|l| l.count), "ind": n.indicator.as_ref().map(|i| json!([i.text1, i.text2, format!("{:?}", i.status)])),
            "route": n.route_active, "vnavi": n.vehicle_navi, "active": format!("{:?}", n.active_carrot), "road_name": n.road_name,
            "curve": n.curve_speed_kph, "kinds": r.lane_kinds, "lane_mode": r.lane_mode, "radar": r.radar.len(), "stop": r.stop_object,
            "path": r.path.len(), "probs": r.lane_probs, "traffic": p.traffic_state, "follow": p.follow_distance,
            "torque": s.lateral.torque, "cutin": r.cut_in.map(|x| x.distance),
            "device": s.device.map(|x| [x.cpu_temp_c, x.memory_pct, x.free_space_pct, x.voltage]), "monitor": format!("{:?}", s.monitor.state),
            "compute": s.compute.as_ref().map(|x| format!("{} {:?}", x.label, x.state)), "vision": s.vision.as_ref().map(|x| x.state.clone()),
            "gps": s.gps_fix, "rec": s.recording, "calib": r.calibration.rpy.is_some(), "now": now, "wall_ns":verified.wall(now),
        });
        row.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        writeln!(out, "{row}").unwrap();
        index += 1;
    }
    println!("frames {index} rejected {bad} us/frame {:.0}", spent.as_secs_f64() * 1e6 / index.max(1) as f64);
}
