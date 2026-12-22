// The USB gadget also carries the SSH connection. Keep the connected backend
// alive, with no probes or inference, until the host has answered over NCM.
use super::*;
use std::io::Write;
pub const SOCKET: &str = "/data/jetson-pull/hold.sock";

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
    let socket = socket.as_ref()?;
    if !crate::park::in_park() {
        return None;
    }
    let (mut stream, _) = socket.accept().ok()?;
    stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .ok()?;
    let mut request = [0u8; 16];
    stream.read_exact(&mut request).ok()?;
    let baseline = crate::park::r2::live()?;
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
