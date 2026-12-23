// The USB gadget also carries the SSH connection. Keep the connected backend
// alive, with no probes or inference, until the host has answered over NCM.
use super::*;
use std::io::Write;
pub const SOCKET: &str = "/data/jetson-pull/hold.sock";

/// Every model the Git Pull can hold without a switch: any Grid8 policy,
/// including a public r2, and the standard engines of the V8 host.
pub(super) fn updatable(grid8: Option<crate::px420_wire::Profile>, sha: &str) -> bool {
    match grid8 {
        Some(profile) => profile.model() == sha,
        None => crate::jetson_pick::base_id(sha).is_some(),
    }
}

pub(super) fn listener(path: &Path) -> Option<UnixListener> {
    if path != Path::new("/dev/shm/carrot-jetlink.sock")
        || !Path::new("/data/jetson-pull/enabled").is_file()
    {
        return None;
    }
    let _ = fs::remove_file(SOCKET);
    let socket = UnixListener::bind(SOCKET).ok()?;
    fs::set_permissions(SOCKET, fs::Permissions::from_mode(0o600)).ok()?;
    socket.set_nonblocking(true).ok()?;
    Some(socket)
}

pub(super) fn requested(socket: &Option<UnixListener>, generation: [u8; 16]) -> Option<UnixStream> {
    // Accept first: a drive frame then costs one empty accept, no file reads,
    // and a request that arrived onroad is refused instead of kept for later.
    let (mut stream, _) = socket.as_ref()?.accept().ok()?;
    if !crate::park::r2::update_allowed() {
        return None;
    }
    stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .ok()?;
    let mut request = [0u8; 16];
    stream.read_exact(&mut request).ok()?;
    let baseline = crate::park::r2::live_update()?;
    if request != generation || generation != baseline.generation {
        return None;
    }
    // A signed installation restarts the host on V8. No USB ownership
    // changes here. The lease socket for private replay is independent.
    crate::park::r2::arm_return(baseline).ok()?;
    Some(stream)
}

pub(super) fn hold(
    mut stream: UnixStream,
    ready: &AtomicBool,
    stop: &AtomicBool,
    parked: impl Fn() -> bool,
) -> Result<(), Error> {
    ready.store(false, Ordering::Release);
    stream.set_read_timeout(Some(Duration::from_millis(100)))?;
    let start = Instant::now();
    if parked() && !stop.load(Ordering::Acquire) {
        stream.write_all(b"H")?;
        while parked()
            && !stop.load(Ordering::Acquire)
            && start.elapsed() < Duration::from_secs(660)
        {
            match stream.read(&mut [0]) {
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue
                }
                _ => break,
            }
        }
    }
    // Force a new generation and HELLO, never resume an old driving session.
    Err(Error::Contract("Jetson maintenance ended; reconnect"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_supported_model_can_be_held_but_no_mismatched_or_unknown_one() {
        use crate::{jetson_pick as pick, px420_wire::Profile};
        for profile in Profile::ALL {
            assert!(updatable(Some(profile), profile.model()));
            assert!(!updatable(None, profile.model()));
            assert!(!updatable(Some(profile), pick::LS2_SHA));
        }
        for sha in [
            pick::LS2_SHA,
            pick::SPRINGBOK_SHA,
            pick::T6W5_SHA,
            pick::N16_SHA,
            pick::KR_V8_SHA,
        ] {
            assert!(updatable(None, sha));
        }
        assert!(!updatable(None, &"0".repeat(64)));
    }

    #[test]
    fn maintenance_holds_only_until_release_or_loss_of_park() {
        for lost in [true, false] {
            let (mut request, owner) = UnixStream::pair().unwrap();
            let parked = AtomicBool::new(true);
            let ready = AtomicBool::new(true);
            thread::scope(|s| {
                let worker = s.spawn(|| {
                    hold(owner, &ready, &AtomicBool::new(false), || {
                        parked.load(Ordering::Acquire)
                    })
                });
                let mut byte = [0];
                request.read_exact(&mut byte).unwrap();
                assert_eq!(byte, [b'H']);
                assert!(!ready.load(Ordering::Acquire));
                thread::sleep(Duration::from_millis(220));
                assert!(!worker.is_finished());
                if lost {
                    parked.store(false, Ordering::Release)
                } else {
                    drop(request)
                }
                assert!(worker.join().unwrap().is_err());
            });
        }
    }
}
