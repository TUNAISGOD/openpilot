//! Criteria shared by the parked installer, the USB owner and the private replay.
use crate::{
    jetson_pick::{LS2_ID, LS2_SHA},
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

pub fn park_status() -> (bool, &'static str) {
    if !mode_zero(fs::read_to_string("/data/params/d/JetlinkMode")) {
        return (false, MODE_BLOCKED);
    }
    super::maintenance_park_status()
}

pub fn parked() -> bool {
    park_status().0
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Baseline {
    pub id: &'static str,
    pub generation: [u8; 16],
}

// PX421 and NOO v8 share the same SHA. Both negotiated identities must agree.
pub fn verified(link: &Value, private: bool) -> Option<Baseline> {
    // An active public r2 is never a maintenance, lease or restore baseline.
    identify(link, private).filter(|b| private || b.id != NooV8R2.id())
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
        "base" if link["grid8_profile"].is_null() && link["sha256"] == LS2_SHA => LS2_ID,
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
        model["generation"] == rpc::encode_generation(self.generation)
            && model["validated"] == true
            && model["ready"] == true
            && model["sha256"] == profile.map_or(LS2_SHA, Profile::model)
            && model["grid8_profile"] == serde_json::json!(profile.map(Profile::id))
    }

    pub fn restored(self, link: &Value) -> bool {
        verified(link, false).is_some_and(|b| b.id == self.id && b.generation != self.generation)
    }
}

pub fn live() -> Option<Baseline> {
    let now = now_ns() as f64 / 1e9;
    let link = status::read_fresh(Path::new(status::LINK_STATUS), now);
    confirmed(verified(&link, false)?, now)
}

/// For the signed SSH version query only. Never arms a return or takes a lease.
pub fn live_r2_probe(link: &Value) -> Option<Baseline> {
    let b = identify(link, false).filter(|b| b.id == NooV8R2.id())?;
    confirmed(b, now_ns() as f64 / 1e9)
}

fn confirmed(b: Baseline, now: f64) -> Option<Baseline> {
    (parked()
        && b.validated(&status::read_fresh(Path::new(status::MODEL_STATUS), now))
        && parallax::return_ready(Path::new(NORMAL), b.id, false).is_ok())
    .then_some(b)
}

pub fn arm_return(baseline: Baseline) -> Result<(), crate::Error> {
    if live() != Some(baseline) {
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
    }) && crate::jetson_pick::base_choice(cache).is_ok_and(|v| v == LS2_ID)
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
        let probe = identify(&next, false).unwrap();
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

    #[test]
    fn missing_and_nonzero_modes_are_rejected() {
        assert!(mode_zero(Ok("0".into())));
        assert!(mode_zero(Ok("0\n".into())));
        assert!(!mode_zero(Err(io::ErrorKind::NotFound.into())));
        for mode in ["", "1", "2", "0x0", "off"] {
            assert!(!mode_zero(Ok(mode.into())));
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
