//! The managed Jetlink owner supervises this one-shot controller. Its
//! generation-bound lease ends on EOF, missed heartbeats, park loss or timeout.
use super::{replay, Check, Latency, R2};
use openpilot_jetlink::{
    jetson_pick::{self, LS2_ID},
    now_ns, parallax,
    park::{
        self,
        r2::{self, Baseline, CACHE, ROOT},
    },
    px420_wire::Profile,
    rpc::{encode_generation, ProxyClient},
    status,
};
use std::{
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::Path,
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(50);

pub fn require_park() -> Check<()> {
    if !r2::parked() {
        return Err("fresh Park, standstill, disengagement and JetlinkMode=0 required".into());
    }
    Ok(())
}

pub fn wait_park() -> Check<()> {
    park::spawn();
    let until = Instant::now() + Duration::from_secs(3);
    while !r2::parked() && Instant::now() < until {
        thread::sleep(POLL);
    }
    require_park()
}

pub fn stage(id: &str) -> Check<()> {
    wait_park()?;
    let _lock = r2::operation_lock()?;
    let baseline = r2::live()
        .filter(|b| b.id == id)
        .ok_or("unverified live baseline")?;
    let source = Path::new(r2::NORMAL).join("orin-model");
    if !source.symlink_metadata()?.is_file() || source.metadata()?.len() > 256 {
        return Err("existing LS2 fallback required".into());
    }
    // Never copy approval, current generation, fault state or control inputs.
    let preference = fs::read_to_string(source)?;
    let root = Path::new(ROOT);
    fs::DirBuilder::new().mode(0o700).create(root)?;
    let cache = Path::new(CACHE);
    fs::DirBuilder::new().mode(0o700).create(cache)?;
    fs::write(cache.join("orin-model"), preference)?;
    if id == LS2_ID {
        parallax::save(cache, false, r2::parked())?;
    } else {
        parallax::save_grid8(cache, id, r2::parked())?;
    }
    if !r2::private_cache(id) || r2::live() != Some(baseline) {
        return Err("baseline changed during staging".into());
    }
    let generation = encode_generation(baseline.generation);
    fs::write(root.join("generation"), &generation)?;
    fs::write(root.join("baseline"), id)?;
    println!("staged={id} generation={generation}");
    Ok(())
}

fn link() -> serde_json::Value {
    status::read_fresh(
        &Path::new(ROOT).join("carrot-jetlink.json"),
        now_ns() as f64 / 1e9,
    )
}

fn peer(target: &str, previous: [u8; 16], mut lease: &UnixStream) -> Check<ProxyClient> {
    let until = Instant::now() + Duration::from_secs(90);
    while Instant::now() < until {
        require_park()?;
        if !matches!(lease.read(&mut [0]), Err(e) if e.kind() == io::ErrorKind::WouldBlock) {
            return Err("supervised lease lost".into());
        }
        let state = link();
        if let Some(b) =
            r2::verified(&state, true).filter(|b| b.id == target && b.generation != previous)
        {
            if let Ok(proxy) = ProxyClient::connect(Path::new(r2::SOCKET)) {
                if proxy.jetson_peer
                    && proxy.session.grid8 == Profile::from_id(target)
                    && proxy.session.spec.sha256 == state["sha256"]
                    && proxy.generation == b.generation
                {
                    require_park()?;
                    return Ok(proxy);
                }
            }
        }
        thread::sleep(POLL);
    }
    Err(format!("no fresh isolated USB HELLO for {target}").into())
}

fn acquire(original: Baseline) -> Check<UnixStream> {
    let mut first = [0];
    io::stdin().read_exact(&mut first)?;
    if first != *b"+" {
        return Err("expected SSH heartbeat".into());
    }
    require_park()?;
    let mut lease = UnixStream::connect(r2::LEASE)?;
    lease.set_read_timeout(Some(Duration::from_secs(3)))?;
    lease.write_all(&original.generation)?;
    let mut ack = [0];
    lease.read_exact(&mut ack)?;
    if ack != *b"A" {
        return Err("no supervised handover".into());
    }
    lease.set_nonblocking(true)?;
    let mut remote = lease.try_clone()?;
    thread::spawn(move || {
        let mut byte = [0];
        while io::stdin().read_exact(&mut byte).is_ok() && byte == *b"+" {
            if remote.write_all(&byte).is_err() {
                break;
            }
        }
        let _ = remote.shutdown(Shutdown::Both);
    });
    Ok(lease)
}

fn restore(original: Baseline) -> Check<()> {
    let until = Instant::now() + Duration::from_secs(120);
    while Instant::now() < until {
        require_park()?;
        if let Some(live) =
            r2::live().filter(|b| b.id == original.id && b.generation != original.generation)
        {
            println!(
                "restored={} fresh_generation={}",
                live.id,
                encode_generation(live.generation)
            );
            return Ok(());
        }
        thread::sleep(POLL);
    }
    Err("unverified production recovery, keep parked".into())
}

pub fn run(data: &[u8], latency: &mut Latency) -> Check<()> {
    wait_park()?;
    let _lock = r2::operation_lock()?;
    let root = Path::new(ROOT);
    let original = r2::live().ok_or("unknown live baseline")?;
    if fs::read_to_string(root.join("baseline"))? != original.id
        || fs::read_to_string(root.join("generation"))? != encode_generation(original.generation)
        || !r2::private_cache(original.id)
    {
        return Err("stale staging or mismatched baseline".into());
    }
    let public = status::read_fresh(Path::new(status::LINK_STATUS), now_ns() as f64 / 1e9);
    if r2::verified(&public, false) != Some(original)
        || jetson_pick::grid8_blocked_reason(&public, r2::parked(), R2.id()).is_some()
    {
        return Err("r2 unavailable on verified production USB".into());
    }
    let mut lease = acquire(original)?;
    let result = (|| {
        let generation = peer(original.id, original.generation, &lease)?.generation;
        if let Some(reason) = jetson_pick::grid8_blocked_reason(&link(), r2::parked(), R2.id()) {
            return Err(reason.into());
        }
        parallax::save_grid8(Path::new(CACHE), R2.id(), r2::parked())?;
        let mut proxy = peer(R2.id(), generation, &lease)?;
        let result = replay(data, Some(&mut proxy), latency);
        proxy.close();
        result
    })();
    // Explicit acknowledgement distinguishes a completed run from a guard
    // expiry during the last frame. Shutdown also closes the heartbeat clone.
    let release = (|| -> io::Result<bool> {
        lease.set_nonblocking(false)?;
        lease.write_all(b"D")?;
        let mut ack = [0];
        lease.read_exact(&mut ack)?;
        Ok(ack == *b"D")
    })();
    let _ = lease.shutdown(Shutdown::Both);
    restore(original)?;
    result?;
    if !release? {
        return Err("invalid lease completion".into());
    }
    Ok(())
}
