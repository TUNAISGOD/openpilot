//! Shared by Mapbox and upload workers. Only the Mapbox GET client may replay a request.
mod connection;
mod socks;
#[cfg(test)]
mod tests;
pub mod upload;

use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream},
    path::Path,
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

const PROFILE: &str = "/data/tailscale/iphone-hotspot/profile";
const PHONE: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(172, 20, 10, 1), 9876));
const TTL: Duration = Duration::from_secs(5);

fn connections() -> Option<String> {
    let mut child = Command::new("/usr/bin/nmcli")
        .args([
            "-w",
            "2",
            "-t",
            "-f",
            "UUID,DEVICE",
            "connection",
            "show",
            "--active",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let output =
        openpilot_process_supervision::capture_output(&mut child, Duration::from_secs(3)).ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn registered(
    profile: &Path,
    active: impl FnOnce() -> Option<String>,
    probe: impl FnOnce() -> bool,
) -> bool {
    // Match the gate in carrot-server/git_config/hotspot.rs. Never probe a
    // gateway merely because it happens to have the iPhone's address.
    if !profile.is_file() {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(profile) else {
        return false;
    };
    let id = text.trim();
    id.len() == 36
        && uuid::Uuid::try_parse(id).is_ok()
        && active().is_some_and(|lines| {
            lines.lines().any(|line| {
                line.strip_suffix(":wlan0")
                    .is_some_and(|uuid| uuid.eq_ignore_ascii_case(id))
            })
        })
        && probe()
}

fn available() -> bool {
    registered(Path::new(PROFILE), connections, || {
        TcpStream::connect_timeout(&PHONE, Duration::from_millis(500)).is_ok()
    })
}

// A disconnect/reconnect can occur between the cloud API GET and its PUT.
// Do not keep a successful phone decision across a wlan0 carrier change.
fn carrier_changes() -> Option<u64> {
    std::fs::read_to_string("/sys/class/net/wlan0/carrier_changes")
        .ok()?
        .trim()
        .parse()
        .ok()
}

#[derive(Clone, Copy)]
struct Decision {
    at: Instant,
    link: Option<u64>,
    phone: bool,
}

// One check per process, including negative results. Only the check is
// serialized: concurrent downloads and uploads never hold this lock over HTTP.
#[derive(Default)]
struct Routes(Mutex<Option<Decision>>);

static ROUTES: Routes = Routes(Mutex::new(None));

pub fn transport_error(error: &ureq::Error) -> bool {
    matches!(
        error,
        ureq::Error::Io(_)
            | ureq::Error::Timeout(_)
            | ureq::Error::Protocol(_)
            | ureq::Error::ConnectionFailed
            | ureq::Error::HostNotFound
            | ureq::Error::Tls(_)
            | ureq::Error::Rustls(_)
    )
}

impl Routes {
    fn use_phone(&self, now: Instant, detect: impl FnOnce() -> bool) -> bool {
        let Ok(mut cached) = self.0.lock() else {
            return false;
        };
        let link = carrier_changes();
        if let Some(decision) = *cached {
            if decision.link == link && now.saturating_duration_since(decision.at) < TTL {
                return decision.phone;
            }
        }
        let phone = detect();
        *cached = Some(Decision {
            at: now,
            link,
            phone,
        });
        phone
    }

    fn failed(&self) {
        if let Ok(mut cached) = self.0.lock() {
            // Suppress the failed proxy immediately, including for other workers.
            *cached = Some(Decision {
                at: Instant::now(),
                link: carrier_changes(),
                phone: false,
            });
        }
    }
}

/// Keep the direct and SOCKS5H connection pools separate across Wi-Fi changes.
pub struct Client {
    direct: ureq::Agent,
    phone: Option<ureq::Agent>,
}

impl Client {
    pub fn new(direct: ureq::Agent) -> Self {
        Self {
            direct,
            phone: None,
        }
    }

    /// Include the body read in the attempt. Only transport failures may
    /// replay this GET; an HTTP status or an invalid payload is authoritative.
    pub fn request<T, E>(
        &mut self,
        send: impl FnMut(&ureq::Agent) -> Result<T, E>,
        transport_error: impl FnOnce(&E) -> bool,
    ) -> Result<T, E> {
        self.request_on(&ROUTES, available, PHONE, send, transport_error)
    }

    fn request_on<T, E>(
        &mut self,
        routes: &Routes,
        detect: impl FnOnce() -> bool,
        address: SocketAddr,
        mut send: impl FnMut(&ureq::Agent) -> Result<T, E>,
        transport_error: impl FnOnce(&E) -> bool,
    ) -> Result<T, E> {
        if routes.use_phone(Instant::now(), detect) {
            let proxy = self
                .phone
                .get_or_insert_with(|| socks::agent(self.direct.config().clone(), address));
            match send(proxy) {
                Err(error) if transport_error(&error) => routes.failed(),
                result => return result,
            }
        }
        self.phone = None;
        send(&self.direct)
    }
}
