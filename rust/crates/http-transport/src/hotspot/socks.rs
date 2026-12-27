//! ureq 3.4.2's optional socks crate isn't in the offline build. Insert
//! only the SOCKS5H negotiation between ureq's own TCP and rustls layers.
use std::{
    io::{self, Read, Write},
    net::SocketAddr,
    time::{Duration, Instant},
};
use ureq::{
    config::Config,
    http::Uri,
    unversioned::{
        resolver::{ResolvedSocketAddrs, Resolver},
        transport::{
            ConnectionDetails, Connector, NextTimeout, RustlsConnector, TcpConnector, Transport,
            TransportAdapter,
        },
    },
    Agent, Error, Timeout,
};

pub(super) fn agent(config: Config, phone: SocketAddr) -> Agent {
    let connector = TcpConnector::default()
        .chain(Socks5h)
        .chain(RustlsConnector::default());
    Agent::with_parts(config, connector, Gateway(phone))
}

// TCP connects exclusively to the phone. Keep the URI intact for remote
// DNS, the HTTP Host header, SNI and normal certificate verification.
// The greeting is answered on the phone itself, so a suspended proxy app must not
// delay the direct fallback. CONNECT also waits for cellular DNS and the server.
const GREETING: Duration = Duration::from_secs(3);
const NEGOTIATION: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub(super) struct Gateway(pub(super) SocketAddr);

impl Resolver for Gateway {
    fn resolve(&self, _: &Uri, _: &Config, _: NextTimeout) -> Result<ResolvedSocketAddrs, Error> {
        let mut addresses = self.empty();
        addresses.push(self.0);
        Ok(addresses)
    }
}

#[derive(Debug)]
pub(super) struct Socks5h;

impl<T: Transport> Connector<T> for Socks5h {
    type Out = T;

    fn connect(
        &self,
        details: &ConnectionDetails<'_>,
        chained: Option<T>,
    ) -> Result<Option<T>, Error> {
        negotiate(details, chained, &mut false)
    }
}

/// `greeted` tells the caller that the proxy itself works: a later error
/// belongs to the remote connection.
pub(super) fn negotiate<T: Transport>(
    details: &ConnectionDetails<'_>,
    chained: Option<T>,
    greeted: &mut bool,
) -> Result<Option<T>, Error> {
    let mut stream =
        TransportAdapter::new(chained.ok_or_else(|| io::Error::other("missing SOCKS socket"))?);
    let host = details.uri.host().ok_or(Error::HostNotFound)?.as_bytes();
    let len = u8::try_from(host.len()).map_err(|_| Error::HostNotFound)?;
    let port = details
        .uri
        .port_u16()
        .unwrap_or(if details.needs_tls() { 443 } else { 80 });
    let limit = (*details.timeout.after).min(NEGOTIATION);
    let started = Instant::now();
    let deadline = started + limit;
    let greeting = started + limit.min(GREETING);
    stream.set_timeout(remaining(greeting)?);
    stream.write_all(&[5, 1, 0])?; // no authentication
    let mut reply = [0u8; 257];
    receive(&mut stream, &mut reply[..2], greeting)?;
    if reply[..2] != [5, 0] {
        return Err(io::Error::other("SOCKS authentication refused").into());
    }
    *greeted = true;
    let mut connect = vec![5, 1, 0, 3, len]; // CONNECT by domain name
    connect.extend_from_slice(host);
    connect.extend_from_slice(&port.to_be_bytes());
    stream.set_timeout(remaining(deadline)?);
    stream.write_all(&connect)?;
    receive(&mut stream, &mut reply[..4], deadline)?;
    if reply[..3] != [5, 0, 0] {
        return Err(io::Error::other("SOCKS CONNECT failed").into());
    }
    let size = match reply[3] {
        1 => 4,
        4 => 16,
        3 => {
            receive(&mut stream, &mut reply[..1], deadline)?;
            usize::from(reply[0])
        }
        _ => return Err(io::Error::other("invalid SOCKS address type").into()),
    };
    receive(&mut stream, &mut reply[..size + 2], deadline)?;
    Ok(Some(stream.into_inner()))
}

fn remaining(deadline: Instant) -> Result<NextTimeout, Error> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(Error::Timeout(Timeout::Connect));
    }
    Ok(NextTimeout {
        after: left.into(),
        reason: Timeout::Connect,
    })
}

fn receive<T: Transport>(
    stream: &mut TransportAdapter<T>,
    mut buf: &mut [u8],
    deadline: Instant,
) -> Result<(), Error> {
    while !buf.is_empty() {
        stream.set_timeout(remaining(deadline)?);
        let n = stream.read(buf)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short SOCKS reply").into());
        }
        buf = &mut buf[n..];
    }
    Ok(())
}
