//! Local HTTP origin and method checks.
use std::{
    convert::Infallible,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
};

use axum::{
    Extension,
    extract::{ConnectInfo, FromRequestParts, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, request::Parts},
    middleware::{self, Next},
    response::Response,
    routing::MethodRouter,
};
use carrot_protocol::ErrorCode;

use super::{RequestId, failure};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
pub(super) enum Policy {
    Read,
    Stream,
    /// A stream that the installed Cavdy HUD app may also open.
    CavdyStream,
    /// Car data that any program on the network may read, but no foreign page.
    Program,
    Maintenance,
}

/// The app identifies itself with this viewer name on both navigation sockets.
pub(super) const CAVDY: &str = "cavdy-navdy";

/// A program's socket client sends no Origin. Browsers always add one to a WebSocket
/// handshake, and pages cannot remove it or the fetch metadata. Any request
/// carrying those headers therefore stays under the same-origin rule.
fn program(request: &Request) -> bool {
    let headers = request.headers();
    let upgrades = headers
        .get("upgrade")
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"));
    upgrades
        && !headers.keys().any(|key| {
            *key == "origin" || *key == "cookie" || key.as_str().starts_with("sec-fetch-")
        })
}

fn cavdy(request: &Request) -> bool {
    program(request)
        && request.uri().query().is_some_and(|query| {
            query
                .split('&')
                .filter_map(|pair| pair.strip_prefix("client_id="))
                .eq([CAVDY])
        })
}

#[derive(Clone)]
pub struct Access {
    host: String,
    pub(super) origin: String,
    /// Any address of this device at this port, for a listener on all of them.
    any: Option<(u16, Arc<str>)>,
}

/// Only an address that a page cannot rebind, or the device's own name.
fn ours(authority: &str, port: u16, name: &str) -> bool {
    let Some((host, found)) = authority.rsplit_once(':') else {
        return false;
    };
    if found.parse() != Ok(port) {
        return false;
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        let [a, b, ..] = ip.octets();
        // 100.64.0.0/10 is where Tailscale puts its devices.
        return ip.is_private()
            || ip.is_loopback()
            || ip.is_link_local()
            || (a == 100 && b & 0xc0 == 64);
    }
    let Some(rest) = host
        .get(..name.len())
        .filter(|part| !name.is_empty() && part.eq_ignore_ascii_case(name))
    else {
        return false;
    };
    let rest = host[rest.len()..].to_ascii_lowercase();
    rest.is_empty() || rest == ".local" || (rest.starts_with('.') && rest.ends_with(".ts.net"))
}

fn single<'a>(headers: &'a HeaderMap, key: &str) -> Result<Option<&'a HeaderValue>, ErrorCode> {
    let mut values = headers.get_all(key).iter();
    let first = values.next();
    if values.next().is_some() {
        return Err(ErrorCode::Forbidden);
    }
    Ok(first)
}

impl Access {
    /// Bind to the actual listening authority. Never trust forwarded headers.
    pub fn new(bound: SocketAddr) -> Self {
        let host = bound.to_string();
        Self {
            origin: format!("http://{}", host.strip_suffix(":80").unwrap_or(&host)),
            host,
            any: None,
        }
    }

    /// For a listener on every address: the network can change without a restart.
    pub fn everywhere(bound: SocketAddr, name: &str) -> Self {
        Self {
            any: Some((bound.port(), name.trim().into())),
            ..Self::new(bound)
        }
    }

    /// For a page behind its own public name. Only that name gets an answer.
    #[cfg(target_os = "linux")]
    pub(super) fn public(host: &str) -> Self {
        Self {
            origin: format!("https://{host}"),
            host: host.to_owned(),
            any: None,
        }
    }

    /// The page may talk to this server only, over HTTP and over its sockets.
    pub(super) fn content_policy(&self, rest: &str) -> HeaderValue {
        let sockets = match self.any {
            Some((port, _)) => format!("ws://*:{port}"),
            None => self.origin.replacen("http", "ws", 1),
        };
        HeaderValue::try_from(format!("{rest}; connect-src 'self' {sockets}"))
            .expect("a listening address is plain text")
    }

    pub(super) fn guard(&self, policy: Policy, route: MethodRouter) -> MethodRouter {
        route.route_layer(middleware::from_fn_with_state(
            (self.clone(), policy),
            enforce,
        ))
    }

    /// The request names this device and comes from its own page or from a program.
    /// True if it says which page.
    pub(super) fn addressed(&self, request: &Request) -> Result<bool, ErrorCode> {
        let headers = request.headers();
        let read = matches!(*request.method(), Method::GET | Method::HEAD);
        let origin = single(headers, "origin")?;
        let host = single(headers, "host")?.and_then(|h| h.to_str().ok());
        let matches_bound = |value: &str| match &self.any {
            Some((port, name)) => ours(value, *port, name),
            None => value == self.host || self.host.strip_suffix(":80") == Some(value),
        };
        // The page and its requests always use one and the same name.
        let same = |value: &HeaderValue| match &self.any {
            Some(_) => host.is_some_and(|host| {
                value.as_bytes().strip_prefix(b"http://") == Some(host.as_bytes())
            }),
            None => value == self.origin.as_str(),
        };
        if !host.is_some_and(matches_bound)
            || request
                .uri()
                .authority()
                .is_some_and(|a| !matches_bound(a.as_str()))
            || origin.is_some_and(|value| !same(value))
            || single(headers, "sec-fetch-site")?
                .is_some_and(|site| !(site == "same-origin" || (read && site == "none")))
        {
            return Err(ErrorCode::Forbidden);
        }
        Ok(origin.is_some())
    }

    fn check(&self, policy: Policy, request: &Request) -> Result<(), ErrorCode> {
        let read = matches!(*request.method(), Method::GET | Method::HEAD);
        let origin = self.addressed(request)?;
        if !read && !origin {
            return Err(ErrorCode::Forbidden);
        }
        match policy {
            Policy::Read if read => Ok(()),
            Policy::Stream | Policy::CavdyStream | Policy::Program
                if request.method() == Method::GET && origin =>
            {
                Ok(())
            }
            Policy::CavdyStream if request.method() == Method::GET && cavdy(request) => Ok(()),
            Policy::Program if request.method() == Method::GET && program(request) => Ok(()),
            Policy::Maintenance
                if matches!(
                    *request.method(),
                    Method::POST | Method::PUT | Method::PATCH | Method::DELETE
                ) =>
            {
                Ok(())
            }
            _ => Err(ErrorCode::Forbidden),
        }
    }
}

/// True only for a direct request from an address on the device's own network.
/// A host that does not report its peers never qualifies.
pub(super) struct LocalPeer(pub(super) bool);

impl<S: Send + Sync> FromRequestParts<S> for LocalPeer {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let forwarded = ["forwarded", "x-forwarded-for"]
            .iter()
            .any(|name| parts.headers.contains_key(*name));
        let near = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .is_some_and(|ConnectInfo(peer)| match peer.ip().to_canonical() {
                IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
                IpAddr::V6(_) => false,
            });
        Ok(Self(near && !forwarded))
    }
}

async fn enforce(
    State((access, policy)): State<(Access, Policy)>,
    Extension(id): Extension<RequestId>,
    mut request: Request,
    next: Next,
) -> Response {
    if let Err(code) = access.check(policy, &request) {
        return failure(id, StatusCode::FORBIDDEN, code);
    }
    for key in ["authorization", "cookie", "proxy-authorization"] {
        request.headers_mut().remove(key);
    }
    next.run(request).await
}
