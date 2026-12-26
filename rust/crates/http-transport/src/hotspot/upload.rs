//! Upload retries are confined to the connector, before ureq writes HTTP headers
//! or reads a SendBody. Each manual redirect selects the route again.
use super::{available, connection, socks::Gateway, PHONE, ROUTES};
use crate::{socket_timeout_agent, SocketTimeout};
use std::{
    fmt,
    net::{IpAddr, Ipv4Addr},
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

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4() {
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
        .is_ok_and(|addresses| addresses.iter().any(|addr| !public_ip(addr.ip())))
}

/// The existing direct agents retain their own resolver, cookies and timeouts.
pub struct UploadAgent {
    direct: Agent,
    phone: Option<Agent>,
}

impl UploadAgent {
    pub fn direct(direct: Agent) -> Self {
        Self {
            direct,
            phone: None,
        }
    }

    pub fn new(
        direct: Agent,
        wrap: impl Fn(Box<dyn Transport>) -> Box<dyn Transport> + Send + Sync + 'static,
    ) -> Self {
        let phone = Agent::with_parts(
            direct.config().clone(),
            PhoneConnector(Box::new(wrap)),
            Gateway(PHONE),
        );
        Self {
            direct,
            phone: Some(phone),
        }
    }

    pub fn socket_timeout(config: Config, timeout: Duration) -> Self {
        Self::new(socket_timeout_agent(config, timeout), move |inner| {
            Box::new(SocketTimeout { inner, timeout })
        })
    }

    pub fn select(&self, url: &Url) -> Selected<'_> {
        self.select_if(url, || ROUTES.use_phone(Instant::now(), available))
    }

    fn select_if(&self, url: &Url, active: impl FnOnce() -> bool) -> Selected<'_> {
        let phone = self
            .phone
            .as_ref()
            .filter(|_| public_host(url) && active() && !local_answer(url, self.direct.config()));
        Selected {
            agent: phone.unwrap_or(&self.direct),
            via_phone: phone.is_some(),
        }
    }
}

pub struct Selected<'a> {
    pub agent: &'a Agent,
    pub via_phone: bool,
}
impl Selected<'_> {
    /// A dropped tunnel affects subsequent requests only. Never replay the body.
    pub fn failed(&self) {
        if self.via_phone {
            ROUTES.failed();
        }
    }
}

pub fn direct(
    details: &ConnectionDetails<'_>,
    deadline: Option<Instant>,
) -> Result<Option<Box<dyn Transport>>, Error> {
    connection::connect(details, deadline, None, false)
}

type Wrapper = dyn Fn(Box<dyn Transport>) -> Box<dyn Transport> + Send + Sync;
struct PhoneConnector(Box<Wrapper>);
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
        let transport = match connection::connect(details, deadline, None, true) {
            Ok(transport) => transport,
            Err(_) => {
                ROUTES.failed();
                let timeout = connection::remaining(deadline, details.timeout)?;
                let addresses =
                    DefaultResolver::default().resolve(details.uri, details.config, timeout)?;
                connection::connect(details, deadline, Some(addresses), false)?
            }
        };
        Ok(transport.map(&self.0))
    }
}

#[cfg(test)]
mod tests;
