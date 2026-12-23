//! Criteria shared by the parked installer, the USB owner and the private replay.
use crate::{
    jetson_pick::{base_choice, base_id, base_sha, LS2_ID},
    now_ns, parallax,
    px420_wire::Profile::{self, NooV8, NooV8R2, Px421},
    rpc, status,
};
use serde_json::Value;
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub const ROOT: &str = "/dev/shm/nx4-r2-check";
pub const CACHE: &str = "/dev/shm/nx4-r2-check/cache";
pub const SOCKET: &str = "/dev/shm/nx4-r2-check/owner.sock";
pub const LEASE: &str = "/data/jetson-pull/r2-lease.sock";
pub const NORMAL: &str = "/data/jetlink";

pub fn operation_lock() -> io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open("/data/jetson-pull/operation.lock")?;
    file.try_lock()?;
    Ok(file)
}

pub const MODE_BLOCKED: &str = "JetlinkMode!=0";

fn mode_zero(mode: io::Result<String>) -> bool {
    mode.is_ok_and(|mode| matches!(mode.as_str(), "0" | "0\n"))
}

fn mode() -> io::Result<String> {
    fs::read_to_string("/data/params/d/JetlinkMode")
}

fn with_mode_zero(
    mode: io::Result<String>,
    park: impl FnOnce() -> (bool, &'static str),
) -> (bool, &'static str) {
    if mode_zero(mode) {
        park()
    } else {
        (false, MODE_BLOCKED)
    }
}

/// Strictly in Park, for the private replay and its lease.
pub fn park_status() -> (bool, &'static str) {
    with_mode_zero(mode(), super::maintenance_park_status)
}

pub fn parked() -> bool {
    park_status().0
}

/// For a Jetson update and its HOLD: in Park, or offroad.
pub fn update_status() -> (bool, &'static str) {
    with_mode_zero(mode(), super::update_park_status)
}

pub fn update_allowed() -> bool {
    update_status().0
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Baseline {
    pub id: &'static str,
    pub generation: [u8; 16],
}

// PX421 and NOO v8 share the same SHA. Both negotiated identities must agree.
pub fn verified(link: &Value, private: bool) -> Option<Baseline> {
    // The private replay and its lease only return to the paired LS2 setup.
    // An active public r2 is never their baseline.
    identify(link, private).filter(|b| match Profile::from_id(b.id) {
        Some(NooV8R2) => private,
        Some(_) => true,
        None => b.id == LS2_ID,
    })
}

/// The model a parked Git Pull holds and expects back. Any model this client
/// can identify qualifies, so the driver never has to switch first.
pub fn update_baseline(link: &Value) -> Option<Baseline> {
    identify(link, false)
}

fn identify(link: &Value, private: bool) -> Option<Baseline> {
    if link["state"] != "ready"
        || link["transport"] != "usb"
        || link["peer"]["protocol"] != 2
        || link["peer"]["carrot_host"] != "jetson"
        || link["orin_nx4_local"] != true
        || link["orin_hello_error"] != false
        || link["severity"] == "error"
        || link["telemetry"]["carrot_health"]["severity"] != "ok"
        || (link["isolated_r2_check"] == true) != private
    {
        return None;
    }
    let id = match link["orin_nx4_mode"].as_str()? {
        "base" if link["grid8_profile"].is_null() => base_id(link["sha256"].as_str()?)?,
        mode => {
            let profile = Profile::from_id(mode)?;
            if !matches!(profile, Px421 | NooV8 | NooV8R2)
                || link["grid8_profile"] != profile.id()
                || link["sha256"] != profile.model()
            {
                return None;
            }
            profile.id()
        }
    };
    let generation = rpc::generation(link["generation"].as_str()?).ok()?;
    (generation != [0; 16] && link["generation"] == rpc::encode_generation(generation))
        .then_some(Baseline { id, generation })
}

impl Baseline {
    fn validated(self, model: &Value) -> bool {
        let profile = Profile::from_id(self.id);
        let sha = profile.map(Profile::model).or_else(|| base_sha(self.id));
        sha.is_some()
            && model["sha256"].as_str() == sha
            && model["generation"] == rpc::encode_generation(self.generation)
            && model["validated"] == true
            && model["ready"] == true
            && model["grid8_profile"] == serde_json::json!(profile.map(Profile::id))
    }

    /// modeld confirms the running model, but it exists only onroad. Offroad
    /// its report is absent, and the owner's ready link, which follows real
    /// warmup frames of this model, has to do. A fresh report still counts.
    fn served(self, model: &Value, park: (bool, &'static str)) -> bool {
        let absent = model.as_object().is_some_and(serde_json::Map::is_empty);
        park.0 && (self.validated(model) || (park.1 == super::OFFROAD && absent))
    }

    pub fn restored(self, link: &Value) -> bool {
        update_baseline(link).is_some_and(|b| b.id == self.id && b.generation != self.generation)
    }

    /// A new release can stop offering the updated Grid8 policy to this
    /// client. The host then stays on the saved base model. A policy that is
    /// still offered will be switched back to, so that is not a fallback yet.
    fn replaced_by(self, link: &Value) -> Option<Baseline> {
        let id = Profile::from_id(self.id)?.id();
        let offered = link["orin_grid8_ready"].as_array()?;
        update_baseline(link).filter(|b| {
            Profile::from_id(b.id).is_none()
                && b.generation != self.generation
                && offered.iter().all(|v| v != id)
        })
    }

    /// The saved base model answers frames in place of this Grid8 baseline.
    /// The saved Grid8 choice may remain, so it is not compared here.
    pub fn fell_back(self, link: &Value) -> bool {
        self.replaced_by(link).is_some_and(|b| {
            b.served(&model_status(), update_status())
                && base_choice(Path::new(NORMAL)).is_ok_and(|v| v == b.id)
        })
    }
}

fn model_status() -> Value {
    status::read_fresh(Path::new(status::MODEL_STATUS), now_ns() as f64 / 1e9)
}

fn link_status() -> Value {
    status::read_fresh(Path::new(status::LINK_STATUS), now_ns() as f64 / 1e9)
}

/// The private replay's baseline. It also requires LS2 as the saved base.
pub fn live() -> Option<Baseline> {
    confirmed(verified(&link_status(), false)?, park_status())
        .filter(|_| base_choice(Path::new(NORMAL)).is_ok_and(|v| v == LS2_ID))
}

/// The Git Pull's baseline, for its transfer, HOLD and reconnection checks.
pub fn live_update() -> Option<Baseline> {
    confirmed(update_baseline(&link_status())?, update_status())
}

fn confirmed(b: Baseline, park: (bool, &'static str)) -> Option<Baseline> {
    (b.served(&model_status(), park)
        && parallax::return_ready(Path::new(NORMAL), b.id, false).is_ok())
    .then_some(b)
}

pub fn arm_return(baseline: Baseline) -> Result<(), crate::Error> {
    if live_update() != Some(baseline) {
        return Err(crate::Error::Contract("parked baseline changed"));
    }
    parallax::return_ready(Path::new(NORMAL), baseline.id, true)
}

pub fn private_cache(id: &str) -> bool {
    let root = Path::new(ROOT);
    let cache = Path::new(CACHE);
    [root, cache].iter().all(|dir| {
        dir.canonicalize().is_ok_and(|path| path == *dir)
            && dir.metadata().is_ok_and(|m| {
                m.is_dir()
                    && m.permissions().mode() & 0o077 == 0
                    && m.uid() == rustix::process::geteuid().as_raw()
            })
    }) && base_choice(cache).is_ok_and(|v| v == LS2_ID)
        && parallax::boot_profile(cache).requested_id == Profile::from_id(id).map(Profile::id)
        && matches!(
            id,
            LS2_ID | crate::jetson_pick::NOO_V8_ID | crate::jetson_pick::PARALLAX421_ID
        )
}

// Only the normal, flock-owning daemon listens. A stale socket or staging
// directory cannot request another lease after a restart.
pub fn listener() -> Option<UnixListener> {
    if !Path::new("/data/jetson-pull/enabled").is_file() {
        return None;
    }
    let _ = fs::remove_file(LEASE);
    let listener = UnixListener::bind(LEASE).ok()?;
    fs::set_permissions(LEASE, fs::Permissions::from_mode(0o600)).ok()?;
    listener.set_nonblocking(true).ok()?;
    Some(listener)
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn private_parked() -> bool {
    ACTIVE.load(Ordering::Acquire) && parked()
}

pub struct Lease {
    pub original: Baseline,
    watcher: Option<thread::JoinHandle<()>>,
}

impl Lease {
    pub fn accept(listener: &UnixListener, generation: [u8; 16]) -> Option<Self> {
        let (mut stream, _) = listener.accept().ok()?;
        if rustix::net::sockopt::socket_peercred(&stream).ok()?.uid != rustix::process::geteuid() {
            return None;
        }
        stream
            .set_read_timeout(Some(Duration::from_millis(50)))
            .ok()?;
        let mut request = [0; 16];
        stream.read_exact(&mut request).ok()?;
        let original = live()?;
        if generation != request
            || request != original.generation
            || fs::read_to_string(Path::new(ROOT).join("baseline")).ok()? != original.id
            || fs::read_to_string(Path::new(ROOT).join("generation")).ok()?
                != rpc::encode_generation(generation)
            || !private_cache(original.id)
        {
            return None;
        }
        arm_return(original).ok()?;
        if !parked() {
            return None;
        }
        stream.write_all(b"A").ok()?;
        ACTIVE.store(true, Ordering::Release);
        let mut lease = Self {
            original,
            watcher: None,
        };
        lease.watcher = Some(
            thread::Builder::new()
                .name("r2-lease".into())
                .spawn(move || {
                    monitor(
                        stream,
                        Duration::from_secs(120),
                        Duration::from_secs(3),
                        private_parked,
                    );
                    ACTIVE.store(false, Ordering::Release);
                })
                .ok()?,
        );
        Some(lease)
    }

    pub fn active(&self) -> bool {
        self.watcher.as_ref().is_some_and(|w| !w.is_finished()) && private_parked()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
    }
}

// One '+' per second from the SSH client. EOF covers a killed controller;
// the heartbeat also covers a half-open SSH connection. Neither can extend
// the hard deadline. Park/mode loss is latched, even during gadget setup.
fn monitor(mut stream: UnixStream, limit: Duration, silence: Duration, safe: impl Fn() -> bool) {
    let start = Instant::now();
    let mut last = start;
    while start.elapsed() < limit && last.elapsed() < silence && safe() {
        let mut byte = [0];
        match stream.read(&mut byte) {
            Ok(1) if byte == *b"+" && last.elapsed() < silence => last = Instant::now(),
            Ok(1)
                if byte == *b"D"
                    && start.elapsed() < limit
                    && last.elapsed() < silence
                    && safe() =>
            {
                let _ = stream.write_all(b"D");
                break;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) => {}
            _ => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn noo() -> Value {
        json!({"state":"ready", "transport":"usb","peer":{"protocol":2,"carrot_host":"jetson"},
            "orin_nx4_local":true, "orin_hello_error":false,
            "telemetry":{"carrot_health":{"severity":"ok"}},
            "generation":rpc::encode_generation([1;16]),
            "sha256":"74830595ed4276e9b897b3a38bb214f93fa58e684e1d1ccd3ee47241813e8be9",
            "grid8_profile":"springbock_noo_v8", "orin_nx4_mode":"springbock_noo_v8"})
    }

    #[test]
    fn recovery_requires_a_new_generation_and_the_same_profile_even_for_a_shared_hash() {
        let original = verified(&noo(), false).unwrap();
        assert_eq!(original.id, "springbock_noo_v8");
        assert!(!original.restored(&noo()));
        let mut model = json!({"generation":rpc::encode_generation(original.generation),
            "validated":true, "ready":true, "sha256":NooV8.model(), "grid8_profile":NooV8.id()});
        assert!(original.validated(&model));
        model["grid8_profile"] = Px421.id().into();
        assert!(!original.validated(&model));
        let mut next = noo();
        next["generation"] = rpc::encode_generation([2; 16]).into();
        assert!(original.restored(&next));
        for (field, value) in [
            ("sha256", json!("0".repeat(64))),
            ("generation", json!("0".repeat(32))),
            ("generation", json!("broken")),
            ("grid8_profile", json!(Px421.id())),
            ("orin_nx4_mode", json!("unknown")),
            ("isolated_r2_check", json!(true)),
            ("transport", json!("ios")),
            ("orin_hello_error", json!(true)),
            ("orin_nx4_local", json!(false)),
        ] {
            let mut bad = next.clone();
            bad[field] = value;
            assert!(verified(&bad, false).is_none(), "{field}");
        }
        next["grid8_profile"] = Px421.id().into();
        next["orin_nx4_mode"] = Px421.id().into();
        assert!(!original.restored(&next));
        next["grid8_profile"] = NooV8R2.id().into();
        next["orin_nx4_mode"] = NooV8R2.id().into();
        next["sha256"] = NooV8R2.model().into();
        assert!(verified(&next, false).is_none());
        let probe = update_baseline(&next).unwrap();
        assert_eq!(probe.id, NooV8R2.id());
        model["grid8_profile"] = NooV8R2.id().into();
        model["sha256"] = NooV8R2.model().into();
        assert!(!probe.validated(&model));
        model["generation"] = next["generation"].clone();
        assert!(probe.validated(&model));
        let mut wrong_sha = next.clone();
        wrong_sha["sha256"] = NooV8.model().into();
        assert!(identify(&wrong_sha, false).is_none());
        next["isolated_r2_check"] = true.into();
        assert!(identify(&next, false).is_none());
        assert_eq!(verified(&next, true).unwrap().id, NooV8R2.id());
    }

    fn base(sha: &str, generation: [u8; 16]) -> Value {
        let mut link = noo();
        link["orin_nx4_mode"] = "base".into();
        link["grid8_profile"] = Value::Null;
        link["sha256"] = sha.into();
        link["generation"] = rpc::encode_generation(generation).into();
        link
    }

    fn grid8(profile: Profile, generation: [u8; 16]) -> Value {
        let mut link = base(profile.model(), generation);
        link["orin_nx4_mode"] = profile.id().into();
        link["grid8_profile"] = profile.id().into();
        link
    }

    #[test]
    fn every_model_is_an_update_baseline_but_only_the_paired_set_is_private() {
        let ids = [
            LS2_ID,
            "springbok-1-0",
            "n16-kr-t6w5",
            "n16",
            "n16-kr-v8",
            "default",
        ];
        for id in ids {
            let sha = base_sha(id).unwrap();
            let original = update_baseline(&base(sha, [1; 16])).unwrap();
            assert_eq!(original.id, id);
            assert_eq!(verified(&base(sha, [1; 16]), false).is_some(), id == LS2_ID);
            let mut model = json!({"generation":rpc::encode_generation([1; 16]), "validated":true,
                "ready":true, "sha256":sha, "grid8_profile":null});
            assert!(original.validated(&model));
            for (key, bad) in [
                ("validated", json!(false)),
                ("ready", json!(false)),
                ("sha256", Value::Null),
                ("sha256", NooV8R2.model().into()),
                ("grid8_profile", NooV8R2.id().into()),
            ] {
                let mut other = model.clone();
                other[key] = bad;
                assert!(!original.validated(&other), "{id} {key}");
            }
            model["generation"] = rpc::encode_generation([2; 16]).into();
            assert!(!original.validated(&model));
            // Same model, new connection. Any other base model is not it.
            assert!(!original.restored(&base(sha, [1; 16])));
            for other in ids {
                let next = base(base_sha(other).unwrap(), [2; 16]);
                assert_eq!(original.restored(&next), other == id);
                assert!(original.replaced_by(&next).is_none());
            }
        }
        for profile in Profile::ALL {
            let original = update_baseline(&grid8(profile, [1; 16])).unwrap();
            assert_eq!(original.id, profile.id());
            assert!(original.restored(&grid8(profile, [2; 16])));
            assert!(!original.restored(&grid8(profile, [1; 16])));
            assert_eq!(
                verified(&grid8(profile, [1; 16]), false).is_some(),
                profile != NooV8R2
            );
        }
        for bad in [json!("0".repeat(64)), Value::Null, json!(1)] {
            let mut link = base("", [1; 16]);
            link["sha256"] = bad;
            assert!(update_baseline(&link).is_none());
        }
        let mut private = base(base_sha(LS2_ID).unwrap(), [1; 16]);
        private["isolated_r2_check"] = true.into();
        assert!(update_baseline(&private).is_none());
    }

    #[test]
    fn a_base_model_replaces_grid8_only_when_the_new_release_no_longer_offers_it() {
        for profile in Profile::ALL {
            let original = update_baseline(&grid8(profile, [1; 16])).unwrap();
            for id in [LS2_ID, "springbok-1-0", "default"] {
                let mut next = base(base_sha(id).unwrap(), [2; 16]);
                // No inventory was reported at all: nothing is concluded.
                assert!(original.replaced_by(&next).is_none());
                next["orin_grid8_ready"] = json!([profile.id()]);
                assert!(original.replaced_by(&next).is_none());
                next["orin_grid8_ready"] = json!([]);
                assert_eq!(original.replaced_by(&next).unwrap().id, id);
                assert!(!original.restored(&next));
                next["generation"] = rpc::encode_generation([1; 16]).into();
                assert!(original.replaced_by(&next).is_none());
                next["generation"] = rpc::encode_generation([2; 16]).into();
                next["orin_hello_error"] = true.into();
                assert!(original.replaced_by(&next).is_none());
            }
            for other in Profile::ALL {
                let mut next = grid8(other, [2; 16]);
                next["orin_grid8_ready"] = json!([]);
                assert!(original.replaced_by(&next).is_none());
            }
        }
    }

    #[test]
    fn missing_and_nonzero_modes_are_rejected() {
        assert!(mode_zero(Ok("0".into())));
        assert!(mode_zero(Ok("0\n".into())));
        assert!(!mode_zero(Err(io::ErrorKind::NotFound.into())));
        for mode in ["", "1", "2", "0x0", "off"] {
            assert!(!mode_zero(Ok(mode.into())));
        }
    }

    type Car = (Instant, bool, bool, f32);

    /// Both rules over real parameter files and the watcher's last messages:
    /// (strict Park, Jetson update).
    fn rules(
        params: [Option<&str>; 3],
        car: Option<Car>,
        selfdrive: Option<(Instant, bool)>,
    ) -> [(bool, &'static str); 2] {
        use super::super::{offroad_in, Maintenance, Seen};
        let dir = tempfile::tempdir().unwrap();
        for (name, value) in ["IsOffroad", "IsOnroad", "JetlinkMode"]
            .into_iter()
            .zip(params)
        {
            if let Some(value) = value {
                fs::write(dir.path().join(name), value).unwrap();
            }
        }
        let now = Instant::now();
        let seen = Seen { car, selfdrive };
        let state = Maintenance {
            strict: seen,
            heard: seen,
            watched: Some(now),
        };
        let mode = || fs::read_to_string(dir.path().join("JetlinkMode"));
        [
            with_mode_zero(mode(), || {
                let reason = state.strict.reason(now);
                (reason == "OK", reason)
            }),
            with_mode_zero(mode(), || state.update_status(now, offroad_in(dir.path()))),
        ]
    }

    const NO_CAR: &str = "carState 없음/무효";
    const OFF: [Option<&str>; 3] = [Some("1"), Some("0"), Some("0")];
    const ON: [Option<&str>; 3] = [Some("0"), Some("1"), Some("0")];

    #[test]
    fn offroad_without_vehicle_state_allows_only_the_update() {
        let [strict, update] = rules(OFF, None, None);
        assert_eq!(strict, (false, NO_CAR));
        assert_eq!(update, (true, super::super::OFFROAD));
        // The bench has no IsOnroad file before the first ignition.
        assert!(rules([Some("1"), None, Some("0")], None, None)[1].0);
        // The last messages of a finished drive are no longer evidence.
        let old = Instant::now() - Duration::from_secs(1);
        let drive = rules(OFF, Some((old, false, false, 20.0)), Some((old, true)));
        assert!(!drive[0].0 && drive[1].0);
    }

    #[test]
    fn a_nonzero_or_missing_mode_blocks_offroad_and_parked() {
        let now = Instant::now();
        for mode in [Some("1"), Some("2"), Some(""), None] {
            for [offroad, onroad, _] in [OFF, ON] {
                for car in [None, Some((now, true, true, 0.0))] {
                    let selfdrive = car.map(|_| (now, false));
                    assert_eq!(
                        rules([offroad, onroad, mode], car, selfdrive),
                        [(false, MODE_BLOCKED); 2]
                    );
                }
            }
        }
    }

    #[test]
    fn fresh_movement_or_assistance_blocks_even_offroad() {
        let now = Instant::now();
        let still = Some((now, true, true, 0.0));
        for (car, engaged, reason) in [
            (Some((now, false, true, 0.0)), None, "P단 아님"),
            (Some((now, true, false, 0.0)), None, "standstill=false"),
            (Some((now, true, true, 0.01)), None, "|vEgo|>=0.01"),
            (Some((now, true, true, -3.0)), None, "|vEgo|>=0.01"),
            (Some((now, true, true, f32::NAN)), None, "|vEgo|>=0.01"),
            (Some((now, false, false, 15.0)), Some(true), "P단 아님"),
            (still, Some(true), "주행 보조 활성"),
            (None, Some(true), "주행 보조 활성"),
        ] {
            let update = rules(OFF, car, engaged.map(|on| (now, on)))[1];
            assert_eq!(update, (false, reason));
        }
    }

    #[test]
    fn onroad_or_unknown_ignition_without_vehicle_state_fails_closed() {
        for (offroad, onroad) in [
            (Some("0"), Some("1")),
            (Some("0"), Some("0")),
            (Some("0"), None),
            // Written one after the other when the ignition turns on.
            (Some("1"), Some("1")),
            (None, None),
            (None, Some("0")),
            (Some(""), Some("0")),
            (Some("true"), Some("0")),
        ] {
            let both = rules([offroad, onroad, Some("0")], None, None);
            assert_eq!(both, [(false, NO_CAR); 2], "{offroad:?} {onroad:?}");
        }
    }

    #[test]
    fn onroad_with_late_vehicle_state_fails_closed() {
        let now = Instant::now();
        let old = now - Duration::from_millis(500);
        let car = |at| Some((at, true, true, 0.0));
        for params in [
            ON,
            [Some("0"), None, Some("0")],
            [Some("1"), Some("1"), Some("0")],
        ] {
            let late = rules(params, car(old), Some((now, false)));
            assert_eq!(late, [(false, "carState 지연(>=500ms)"); 2]);
            let late = rules(params, car(now), Some((old, false)));
            assert_eq!(late, [(false, "selfdriveState 지연(>=500ms)"); 2]);
            let missing = rules(params, car(now), None);
            assert_eq!(missing, [(false, "selfdriveState 없음/무효"); 2]);
        }
    }

    #[test]
    fn onroad_in_park_stays_allowed_by_both_rules() {
        let now = Instant::now();
        let parked = rules(ON, Some((now, true, true, 0.0)), Some((now, false)));
        assert_eq!(parked, [(true, "OK"); 2]);
        for bad in [(false, true, 0.0), (true, false, 0.0), (true, true, 0.5)] {
            let car = Some((now, bad.0, bad.1, bad.2));
            assert!(rules(ON, car, Some((now, false))).iter().all(|r| !r.0));
        }
    }

    #[test]
    fn only_offroad_does_without_modelds_report() {
        const OFFROAD: (bool, &str) = (true, super::super::OFFROAD);
        const PARKED: (bool, &str) = (true, "OK");
        for link in [
            base(base_sha(LS2_ID).unwrap(), [1; 16]),
            base(base_sha("springbok-1-0").unwrap(), [1; 16]),
            grid8(Px421, [1; 16]),
            grid8(NooV8R2, [1; 16]),
        ] {
            let b = update_baseline(&link).unwrap();
            let profile = Profile::from_id(b.id).map(Profile::id);
            let good = json!({"generation":rpc::encode_generation([1; 16]), "validated":true,
                "ready":true, "sha256":link["sha256"], "grid8_profile":profile});
            for park in [OFFROAD, PARKED] {
                assert!(b.served(&good, park));
                assert!(!b.served(&good, (false, park.1)));
                // modeld still runs and does not confirm this session.
                for (key, bad) in [
                    ("ready", json!(false)),
                    ("validated", json!(false)),
                    ("generation", json!(rpc::encode_generation([2; 16]))),
                ] {
                    let mut model = good.clone();
                    model[key] = bad;
                    assert!(!b.served(&model, park), "{} {key}", b.id);
                }
                assert!(!b.served(&Value::Null, park));
            }
            assert!(b.served(&json!({}), OFFROAD));
            assert!(!b.served(&json!({}), PARKED));
            assert!(!b.served(&json!({}), (false, NO_CAR)));
        }
    }

    fn pair() -> (UnixStream, UnixStream) {
        let (owner, controller) = UnixStream::pair().unwrap();
        owner
            .set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        (owner, controller)
    }

    #[test]
    fn lease_expires_even_with_an_open_controller_or_a_half_open_ssh_link() {
        let short = Duration::from_millis(30);
        let long = Duration::from_secs(2);
        for (limit, silence) in [(short, long), (long, short)] {
            let (owner, mut controller) = pair();
            controller.write_all(b"+").unwrap();
            let now = Instant::now();
            monitor(owner, limit, silence, || true);
            assert!((short..long).contains(&now.elapsed()));
            assert_eq!(controller.read(&mut [0]).unwrap(), 0);
        }
    }

    #[test]
    fn completed_lease_acks_only_while_parked() {
        let (owner, mut controller) = pair();
        controller.write_all(b"+D").unwrap();
        monitor(
            owner,
            Duration::from_secs(5),
            Duration::from_secs(3),
            || true,
        );
        let mut reply = vec![];
        controller.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, b"D");
    }

    #[test]
    fn park_loss_revokes_a_live_lease() {
        let (owner, mut controller) = pair();
        let safe = AtomicBool::new(true);
        thread::scope(|scope| {
            let guard = scope.spawn(|| {
                monitor(
                    owner,
                    Duration::from_secs(5),
                    Duration::from_secs(3),
                    || safe.load(Ordering::Acquire),
                )
            });
            controller.write_all(b"+").unwrap();
            thread::sleep(Duration::from_millis(20));
            assert!(!guard.is_finished());
            safe.store(false, Ordering::Release);
            controller
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            assert_eq!(controller.read(&mut [0]).unwrap(), 0);
            guard.join().unwrap();
        });
    }

    #[test]
    fn sigkill_releases_controller_fd_without_waiting_for_timeout() {
        use std::{
            os::fd::OwnedFd,
            process::{Command, Stdio},
        };
        let (owner, controller) = pair();
        let mut child = Command::new("sleep")
            .arg("10")
            .stdin(Stdio::from(OwnedFd::from(controller)))
            .spawn()
            .unwrap();
        let guard = thread::spawn(move || {
            monitor(
                owner,
                Duration::from_secs(5),
                Duration::from_secs(3),
                || true,
            )
        });
        thread::sleep(Duration::from_millis(20));
        assert!(!guard.is_finished());
        let now = Instant::now();
        child.kill().unwrap();
        child.wait().unwrap();
        guard.join().unwrap();
        assert!(now.elapsed() < Duration::from_secs(1));
    }
}
