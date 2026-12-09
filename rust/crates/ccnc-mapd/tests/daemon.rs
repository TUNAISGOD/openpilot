use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use ccnc_map::{activation::SERVICE, cmap};
use openpilot_cereal::{car_capnp::car_state, log_capnp::event};
use openpilot_messaging::services;
use openpilot_msgq::{Publisher, Subscriber};

struct Daemon {
    child: Child,
    queues: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.queues);
    }
}

fn now_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

fn capacity(name: &str) -> usize {
    services::lookup(name).unwrap().queue_size
}

fn event(stamp: u64, fill: impl FnOnce(event::Builder<'_>)) -> Vec<u8> {
    let mut message = capnp::message::Builder::new_default();
    let mut event = message.init_root::<event::Builder>();
    event.set_log_mono_time(stamp);
    fill(event);
    capnp::serialize::write_message_to_words(&message)
}

#[test]
fn ccnc_map_daemon_consumes_cereal_and_invalidates_a_stale_snapshot() {
    let prefix = format!("rust-probe-ccnc-map-{}-{}", std::process::id(), now_ns());
    std::env::set_var("OPENPILOT_PREFIX", &prefix);
    let queues = PathBuf::from("/dev/shm").join(format!("msgq_{prefix}"));
    fs::create_dir(&queues).unwrap();
    let mut car = Publisher::with_capacity("carState", capacity("carState")).unwrap();
    let mut model = Publisher::with_capacity("modelV2", capacity("modelV2")).unwrap();
    let mut tracks = Publisher::with_capacity("liveTracks", capacity("liveTracks")).unwrap();
    let mut pose = Publisher::with_capacity("livePose", capacity("livePose")).unwrap();
    let mut radar = Publisher::with_capacity("radarState", capacity("radarState")).unwrap();
    let mut map = Subscriber::with_capacity(SERVICE, true, capacity(SERVICE)).unwrap();

    let mut daemon = Daemon {
        child: Command::new(env!("CARGO_BIN_EXE_openpilot-ccnc-mapd"))
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
        queues,
    };

    let deadline = Instant::now() + Duration::from_secs(3);
    let first = loop {
        // The radar motion proof is accumulated at the real 20 Hz cadence.
        std::thread::sleep(Duration::from_millis(45));
        assert!(Instant::now() < deadline, "no valid display snapshot");
        assert!(
            daemon.child.try_wait().unwrap().is_none(),
            "map daemon exited"
        );
        let stamp = now_ns();
        car.send(&event(stamp, |event| {
            let mut car = event.init_car_state();
            car.set_v_ego(10.);
            car.set_can_valid(true);
            car.set_left_blindspot(true);
            car.set_gear_shifter(car_state::GearShifter::Drive);
        }))
        .unwrap();
        model
            .send(&event(stamp + 1, |event| {
                let mut model = event.init_model_v2();
                let mut probs = model.reborrow().init_lane_line_probs(4);
                for i in 0..4 {
                    probs.set(i, 1.);
                }
                let mut lines = model.init_lane_lines(4);
                for (i, y) in [-5.25, -1.75, 1.75, 5.25].into_iter().enumerate() {
                    let mut line = lines.reborrow().get(i as u32);
                    let xs = [0., 5., 10., 20., 40., 80.];
                    let mut line_x = line.reborrow().init_x(6);
                    for (j, x) in xs.into_iter().enumerate() {
                        line_x.set(j as u32, x);
                    }
                    let mut line_y = line.init_y(6);
                    for j in 0..6 {
                        line_y.set(j, y);
                    }
                }
            }))
            .unwrap();
        pose.send(&event(stamp + 2, |event| {
            let mut angular = event.init_live_pose().init_angular_velocity_device();
            angular.set_valid(true);
            angular.set_z(0.001);
        }))
        .unwrap();
        radar
            .send(&event(stamp + 3, |event| {
                let mut lead = event.init_radar_state().init_lead_one();
                lead.set_status(true);
                lead.set_d_rel(24.);
                lead.set_radar(true);
                lead.set_radar_track_id(42);
                lead.set_model_prob(0.99);
            }))
            .unwrap();
        tracks
            .send(&event(stamp + 4, |event| {
                let mut points = event.init_live_tracks().init_points(1);
                let mut point = points.reborrow().get(0);
                point.set_track_id(42);
                point.set_d_rel(24.);
                point.set_v_lead(10.);
                point.set_track_state(2);
                point.set_motion_state(2);
                point.set_measured(true);
            }))
            .unwrap();
        if let Some(bytes) = map.receive(Duration::from_millis(50)).unwrap() {
            let mut slice = bytes.as_slice();
            let message =
                capnp::serialize::read_message_from_flat_slice(&mut slice, Default::default())
                    .unwrap();
            let event = message.get_root::<event::Reader<'_>>().unwrap();
            let event::Which::CustomReserved3(value) = event.which().unwrap() else {
                panic!("wrong topic")
            };
            let value = value.unwrap();
            assert_eq!(value.get_slots().unwrap().len(), 5);
            let decoded = cmap::decode(&bytes).unwrap();
            assert_eq!(event.get_valid(), decoded.valid);
            assert_eq!(value.get_generation(), decoded.generation);
            if decoded.valid && decoded.slots[0].is_some() {
                break decoded;
            }
        }
    };
    assert!(first.slots[1..3].iter().all(Option::is_none));
    assert!(first.slots[4].is_none());
    let bsd = first.slots[3].expect("left BSD-only animation");
    assert_eq!((bsd.vid, bsd.vision), (0, 0));
    assert!((-20. ..=-10.).contains(&bsd.distance));
    assert_ne!(first.status & cmap::STATUS_REAR_ANIMATED[0], 0);
    assert_eq!(first.status & cmap::STATUS_BSD_LEFT, cmap::STATUS_BSD_LEFT);
    let expired = loop {
        assert!(Instant::now() < deadline, "map did not expire");
        if let Some(bytes) = map.receive(Duration::from_millis(50)).unwrap() {
            let value = cmap::decode(&bytes).unwrap();
            if !value.valid {
                break value;
            }
        }
    };
    assert_eq!(expired.slots, [None; 5]);
    assert_eq!(expired.radar_log_mono_time, first.radar_log_mono_time);
    assert_ne!(expired.generation, first.generation);
}
