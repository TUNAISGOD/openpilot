//! Upload retries are confined to the connector, before ureq writes HTTP headers
//! or reads a SendBody. Each manual redirect selects the route again.
use super::{connection, socks::Gateway, Hotspot, HOTSPOT};
use crate::{socket_timeout_agent, SocketTimeout};
use std::{
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::{Duration, Instant},
};
use ureq::{
    config::Config,
    unversioned::{
        resolver::{DefaultResolver, Resolver},
        transport::{ConnectionDetails, Connector, NextTimeout, Transport},
    },
    Agent, Error,
};
use url::{Host, Url};

fn public_v4(ip: Ipv4Addr) -> bool {
    !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_multicast()
        && !matches!(
            ip.octets(),
            [0 | 240..=255, ..] | [100, 64..=127, ..] | [198, 18..=19, ..]
        )
}

// DNS64 on the iPhone hotspot adds an RFC 6052 address for an IPv4-only host.
// Classify the embedded IPv4 address. RFC 8215 64:ff9b:1::/48 stays local.
fn nat64_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let [0x64, 0xff9b, 0, 0, 0, 0, ..] = ip.segments() else {
        return None;
    };
    let [.., a, b, c, d] = ip.octets();
    Some(Ipv4Addr::new(a, b, c, d))
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4().or_else(|| nat64_v4(v6)) {
            Some(v4) => public_v4(v4),
            // Globally routed IPv6 unicast. Excludes ULA, link-local and multicast.
            None => (v6.segments()[0] & 0xe000) == 0x2000,
        },
    }
}

fn public_host(url: &Url) -> bool {
    match url.host() {
        None => false,
        Some(Host::Ipv4(ip)) => public_v4(ip),
        Some(Host::Ipv6(ip)) => public_ip(ip.into()),
        Some(Host::Domain(domain)) => {
            // The URL parser has already normalized case, IDNA and numeric addresses.
            let name = domain.trim_end_matches('.');
            name.contains('.')
                && ![
                    "localhost",
                    "local",
                    "localdomain",
                    "lan",
                    "home",
                    "internal",
                    "home.arpa",
                    "ts.net",
                ]
                .iter()
                .any(|suffix| {
                    name == *suffix
                        || name
                            .strip_suffix(suffix)
                            .is_some_and(|prefix| prefix.ends_with('.'))
                })
        }
    }
}

// Split DNS can put an ordinary-looking FQDN on the LAN or tailnet. A known
// local answer always wins. If local DNS is blocked, leave resolution to SOCKS5H.
fn local_answer(url: &Url, config: &Config) -> bool {
    if url.domain().is_none() {
        return false;
    }
    let Ok(uri) = url.as_str().parse() else {
        return true;
    };
    let timeout = NextTimeout {
        after: Duration::from_millis(500).into(),
        reason: ureq::Timeout::Resolve,
    };
    DefaultResolver::default()
        .resolve(&uri, config, timeout)
        .is_ok_and(|addresses| any_local(&addresses))
}

fn any_local(addresses: &[SocketAddr]) -> bool {
    addresses.iter().any(|addr| !public_ip(addr.ip()))
}

/// The existing direct agents retain their own resolver, cookies and timeouts.
pub struct UploadAgent {
    direct: Agent,
    phone: Option<Agent>,
    hotspot: &'static Hotspot,
}

impl UploadAgent {
    pub fn direct(direct: Agent) -> Self {
        Self {
            direct,
            phone: None,
            hotspot: &HOTSPOT,
        }
    }

    pub fn new(
        direct: Agent,
        wrap: impl Fn(Box<dyn Transport>) -> Box<dyn Transport> + Send + Sync + 'static,
    ) -> Self {
        Self::on(&HOTSPOT, direct, wrap)
    }

    pub fn on(
        hotspot: &'static Hotspot,
        direct: Agent,
        wrap: impl Fn(Box<dyn Transport>) -> Box<dyn Transport> + Send + Sync + 'static,
    ) -> Self {
        let phone = Agent::with_parts(
            direct.config().clone(),
            PhoneConnector {
                wrap: Box::new(wrap),
                hotspot,
            },
            Gateway(hotspot.address),
        );
        Self {
            direct,
            phone: Some(phone),
            hotspot,
        }
    }

    pub fn socket_timeout(config: Config, timeout: Duration) -> Self {
        Self::new(socket_timeout_agent(config, timeout), move |inner| {
            Box::new(SocketTimeout { inner, timeout })
        })
    }

    pub fn select(&self, url: &Url) -> Selected<'_> {
        self.select_if(url, || self.hotspot.active())
    }

    fn select_if(&self, url: &Url, active: impl FnOnce() -> bool) -> Selected<'_> {
        let phone = self
            .phone
            .as_ref()
            .filter(|_| public_host(url) && active() && !local_answer(url, self.direct.config()));
        Selected {
            agent: phone.unwrap_or(&self.direct),
            via_phone: phone.is_some(),
            hotspot: self.hotspot,
        }
    }
}

pub struct Selected<'a> {
    pub agent: &'a Agent,
    pub via_phone: bool,
    hotspot: &'static Hotspot,
}
impl Selected<'_> {
    /// Call after a failed request. Later requests leave the phone only if its
    /// proxy is gone. Never replays the body.
    pub fn failed(&self) {
        if self.via_phone {
            self.hotspot.still_active();
        }
    }
}

pub fn direct(
    details: &ConnectionDetails<'_>,
    deadline: Option<Instant>,
) -> Result<Option<Box<dyn Transport>>, Error> {
    connection::connect(details, deadline, None, None)
}

type Wrapper = dyn Fn(Box<dyn Transport>) -> Box<dyn Transport> + Send + Sync;
struct PhoneConnector {
    wrap: Box<Wrapper>,
    hotspot: &'static Hotspot,
}
impl fmt::Debug for PhoneConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PhoneConnector")
    }
}

impl Connector for PhoneConnector {
    type Out = Box<dyn Transport>;
    fn connect(
        &self,
        details: &ConnectionDetails<'_>,
        _: Option<()>,
    ) -> Result<Option<Self::Out>, Error> {
        let deadline = Instant::now().checked_add(*details.timeout.after);
        let mut greeted = false;
        let phone = connection::connect(details, deadline, None, Some(&mut greeted));
        let transport = match phone {
            Ok(transport) => transport,
            Err(error) => {
                // The proxy answered, so the remote side failed. Direct traffic can be
                // blocked on the hotspot and would only use up the caller's deadline.
                // Without time left, the caller's `failed` checks the proxy instead.
                if greeted
                    && (connection::remaining(deadline, details.timeout).is_err()
                        || self.hotspot.still_active())
                {
                    return Err(error);
                }
                self.hotspot.routes.failed();
                let timeout = connection::remaining(deadline, details.timeout)?;
                let addresses =
                    DefaultResolver::default().resolve(details.uri, details.config, timeout)?;
                connection::connect(details, deadline, Some(addresses), None)?
            }
        };
        Ok(transport.map(&self.wrap))
    }
}

#[cfg(test)]
mod tests;
