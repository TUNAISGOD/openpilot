//! The new web on the public port beside the previous one on a loopback port.
//!
//! The previous web runs in both cases, because models, transfers and Git Pull belong
//! to it. If the new one keeps failing, the public port leads to the previous web
//! without restarting it, so a transfer or an update in progress survives.
use super::{delay, Server};
use crate::Error;
use std::{
    fs, io,
    io::{Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

const NEW_WEB: &str = "rust/bin/carrot-web";
/// A web that ended sooner than this did not work.
const SETTLED: Duration = Duration::from_secs(60);
const FAILURES: u32 = 3;
/// Reading the settings and binding the port on a busy boot.
const STARTUP: Duration = Duration::from_secs(20);
const PROBE: Duration = Duration::from_secs(5);
const ANSWER: Duration = Duration::from_secs(3);

/// None if this checkout has no new web.
pub(super) fn new_web(repository: &Path) -> Option<PathBuf> {
    let path = repository.join(NEW_WEB);
    let mode = fs::read_to_string("/data/params/d/CarrotWebMode").ok();
    (enabled(mode.as_deref()) && path.is_file()).then_some(path)
}

fn enabled(mode: Option<&str>) -> bool {
    mode.is_none_or(|value| value.trim() == "1")
}

/// Keeps one server alive and counts how often it failed in a row.
struct Kept {
    name: &'static str,
    server: Option<Server>,
    started: Instant,
    next: Instant,
    failures: u32,
}

impl Kept {
    fn new(name: &'static str) -> Self {
        let now = Instant::now();
        Self {
            name,
            server: None,
            started: now,
            next: now,
            failures: 0,
        }
    }

    fn tend(&mut self, interval: Duration, command: impl FnOnce() -> io::Result<Command>) {
        if let Some(server) = &mut self.server {
            match server.0.try_wait() {
                Ok(None) => return,
                Ok(Some(status)) => println!("[carrot_web] {} exited {status}", self.name),
                Err(error) => eprintln!("[carrot_web] {} was lost: {error}", self.name),
            }
            self.ended(interval);
        }
        if Instant::now() < self.next {
            return;
        }
        self.started = Instant::now();
        match command().and_then(|mut command| command.spawn()) {
            Ok(child) => {
                println!("[carrot_web] {} started, pid {}", self.name, child.id());
                self.server = Some(Server(child));
            }
            Err(error) => {
                eprintln!("[carrot_web] {} launch failed: {error}", self.name);
                self.ended(interval);
            }
        }
    }

    fn ended(&mut self, interval: Duration) {
        // Dropping also ends one that still runs.
        self.server = None;
        self.failures = if self.started.elapsed() < SETTLED {
            self.failures + 1
        } else {
            1
        };
        self.next = Instant::now() + interval;
    }

    fn stop(&mut self) {
        if let Some(server) = &mut self.server {
            let _ = server.finish(&AtomicBool::new(true));
        }
        self.server = None;
    }
}

/// The process may live while its only thread hangs.
fn answers(port: u16) -> bool {
    let ask = || -> io::Result<bool> {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let mut stream = TcpStream::connect_timeout(&address, ANSWER)?;
        stream.set_read_timeout(Some(ANSWER))?;
        stream.set_write_timeout(Some(ANSWER))?;
        write!(
            stream,
            "GET /api/v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        )?;
        let mut status = [0; 12];
        stream.read_exact(&mut status)?;
        Ok(&status == b"HTTP/1.1 200")
    };
    ask().unwrap_or(false)
}

fn one_way(mut from: TcpStream, mut to: TcpStream) {
    let _ = io::copy(&mut from, &mut to);
    let _ = to.shutdown(Shutdown::Write);
    let _ = from.shutdown(Shutdown::Read);
}

/// Leads the public port to the previous web until the watchdog stops.
fn lead(listener: &TcpListener, old: u16, stopped: &AtomicBool) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    while !stopped.load(Ordering::Relaxed) {
        let client = match listener.accept() {
            Ok((client, _)) => client,
            Err(_) => {
                thread::sleep(Duration::from_millis(25));
                continue;
            }
        };
        thread::spawn(move || -> io::Result<()> {
            client.set_nonblocking(false)?;
            client.set_nodelay(true)?;
            let server = TcpStream::connect((Ipv4Addr::LOCALHOST, old))?;
            server.set_nodelay(true)?;
            let (back, reply) = (client.try_clone()?, server.try_clone()?);
            thread::spawn(move || one_way(reply, back));
            one_way(client, server);
            Ok(())
        });
    }
    Ok(())
}

pub(super) fn run(
    repository: &Path,
    port: u16,
    old: u16,
    interval: Duration,
    stopped: &Arc<AtomicBool>,
    previous: impl Fn(&str, u16) -> io::Result<Command>,
) -> Result<(), Error> {
    let mut old_web = Kept::new("previous web");
    let mut new_web = Kept::new("new web");
    let mut probed = Instant::now();
    let mut silent = 0;
    let mut leading = None;
    while !stopped.load(Ordering::Relaxed) {
        old_web.tend(interval, || previous("127.0.0.1", old));
        if leading.is_none() {
            new_web.tend(interval, || {
                // A Git Pull may have replaced it meanwhile.
                let current = fs::canonicalize(repository)?;
                let mut command = Command::new(current.join(NEW_WEB));
                command
                    .args([
                        "tuna",
                        "--port",
                        &port.to_string(),
                        "--old",
                        &old.to_string(),
                    ])
                    .current_dir(&current)
                    .env("CARROT_WEB_WATCHDOG_PID", std::process::id().to_string())
                    .env_remove("CARROT_BOOT_LOCK_FD");
                if std::env::var_os("CARROT_WEB_CORES").is_none() {
                    command.env("CARROT_WEB_CORES", "0,1,2");
                }
                Ok(command)
            });
            if new_web.server.is_some()
                && new_web.started.elapsed() > STARTUP
                && probed.elapsed() > PROBE
            {
                silent = if answers(port) { 0 } else { silent + 1 };
                probed = Instant::now();
                if silent >= FAILURES {
                    eprintln!("[carrot_web] the new web does not answer");
                    silent = 0;
                    new_web.stop();
                    new_web.ended(interval);
                }
            }
            if new_web.failures >= FAILURES && new_web.server.is_none() {
                eprintln!(
                    "[carrot_web] the new web gave up; port {port} leads to the previous one"
                );
                let stopped = Arc::clone(stopped);
                leading = Some(thread::spawn(move || {
                    lead(
                        &TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))?,
                        old,
                        &stopped,
                    )
                }));
            }
        } else if leading
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
        {
            if let Some(Ok(Err(error))) = leading.take().map(thread::JoinHandle::join) {
                eprintln!("[carrot_web] port {port}: {error}");
            }
            // Try both again, first the new one.
            new_web.failures = 0;
        }
        delay(Duration::from_millis(200), stopped);
    }
    new_web.stop();
    old_web.stop();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn free() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    #[test]
    fn a_web_that_worked_for_a_while_starts_counting_again() {
        let mut web = Kept::new("web");
        for expected in 1..=3 {
            web.tend(Duration::ZERO, || Ok(Command::new("/no/such/program")));
            assert_eq!(web.failures, expected);
        }
        web.started = Instant::now().checked_sub(SETTLED).unwrap();
        web.ended(Duration::ZERO);
        assert_eq!(web.failures, 1);
    }

    #[test]
    fn the_public_port_leads_to_the_previous_web_and_back() {
        let previous = TcpListener::bind("127.0.0.1:0").unwrap();
        let old = previous.local_addr().unwrap().port();
        thread::spawn(move || {
            for client in previous.incoming() {
                let mut client = client.unwrap();
                let mut asked = [0; 5];
                client.read_exact(&mut asked).unwrap();
                client.write_all(&asked).unwrap();
            }
        });
        let public = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = public.local_addr().unwrap().port();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopped);
        let leading = thread::spawn(move || lead(&public, old, &stop));
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        client.write_all(b"hello").unwrap();
        let mut reply = Vec::new();
        client.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, b"hello");
        stopped.store(true, Ordering::Relaxed);
        leading.join().unwrap().unwrap();
    }

    #[test]
    fn a_checkout_without_the_new_web_changes_nothing() {
        assert!(new_web(Path::new("/no/such/checkout")).is_none());
        assert!(!answers(free()));
        assert!(enabled(None) && enabled(Some("1\n")));
        assert!(!enabled(Some("0")) && !enabled(Some("invalid")));
    }
}
