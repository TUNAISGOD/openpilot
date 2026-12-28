//! One address for both webs of a TUNA device.
//!
//! The previous web keeps running on a loopback port. It answers every address that it
//! always had, so the phone app and other programs notice no change, and it still shows
//! its own pages in a browser that asked for them.
use super::{Access, ErrorCode, RequestId, failure};
use axum::{
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use hyper::{client::conn::http1, upgrade::OnUpgrade};
use hyper_util::rt::TokioIo;
use std::{net::Ipv4Addr, time::Duration};
use tokio::net::TcpStream;

#[cfg(test)]
mod tests;

const CONNECT: Duration = Duration::from_secs(1);
const CHOICE: &str = "carrot_web=old";
const MAX_PAGE: usize = 8 * 1024 * 1024;
/// The way back, first among the tools of the previous web.
const RETURN: &str = include_str!("front/return.html");

#[derive(Clone)]
pub(super) struct Front {
    pub access: Access,
    pub port: u16,
}

/// The addresses for programs. Pages of this web only use the versioned ones.
fn program(path: &str) -> bool {
    path == "/stream"
        || (["/api/", "/ws/", "/download/"]
            .iter()
            .any(|prefix| path.starts_with(prefix))
            // The previous web never had these.
            && !["/api/v1/", "/api/assistant/"]
                .iter()
                .any(|prefix| path.starts_with(prefix)))
}

/// Remembered per browser, so one phone never changes the web of another.
fn chosen(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .any(|pair| pair.trim() == CHOICE)
}

fn choice(request: &Request) -> Option<&'static str> {
    if request.method() != Method::GET || request.uri().path() != "/" {
        return None;
    }
    match request.uri().query()? {
        "web=old" => Some("carrot_web=old; Path=/; Max-Age=31536000; SameSite=Lax; HttpOnly"),
        "web=new" => Some("carrot_web=new; Path=/; Max-Age=0; SameSite=Lax; HttpOnly"),
        _ => None,
    }
}

pub(super) async fn pass(State(front): State<Front>, request: Request, next: Next) -> Response {
    if let Some(cookie) = choice(&request) {
        let headers = [
            (header::LOCATION, "/"),
            (header::SET_COOKIE, cookie),
            (header::CACHE_CONTROL, "no-store"),
        ];
        return (StatusCode::SEE_OTHER, headers).into_response();
    }
    let path = request.uri().path();
    let program = program(path);
    let page = !program && chosen(request.headers()) && !path.starts_with("/api/");
    if !program && !page {
        return next.run(request).await;
    }
    if front.access.addressed(&request).is_err() {
        return failure(RequestId(0), StatusCode::FORBIDDEN, ErrorCode::Forbidden);
    }
    let connect = TcpStream::connect((Ipv4Addr::LOCALHOST, front.port));
    let Ok(Ok(stream)) = tokio::time::timeout(CONNECT, connect).await else {
        // This web has its own version of some of them, and all of its pages.
        let response = next.run(request).await;
        return match response.status() {
            StatusCode::NOT_FOUND if program => gone(),
            _ => response,
        };
    };
    let result = if page && *request.method() == Method::GET && matches!(path, "/" | "/index.html")
    {
        document(request, stream).await
    } else {
        forward(request, stream).await
    };
    result.unwrap_or_else(|error| {
        eprintln!("previous web: {error}");
        gone()
    })
}

fn gone() -> Response {
    failure(
        RequestId(0),
        StatusCode::BAD_GATEWAY,
        ErrorCode::Unavailable,
    )
}

fn hop(headers: &mut HeaderMap) {
    for name in [
        header::CONNECTION,
        header::UPGRADE,
        header::TRANSFER_ENCODING,
        header::TE,
        header::TRAILER,
    ] {
        headers.remove(name);
    }
    headers.remove("keep-alive");
}

/// Passes a request on without reading it: downloads, uploads and sockets keep flowing
/// for as long as both sides want.
async fn forward(request: Request, stream: TcpStream) -> hyper::Result<Response> {
    let _ = stream.set_nodelay(true);
    let (mut parts, body) = request.into_parts();
    let client = parts
        .extensions
        .remove::<OnUpgrade>()
        .filter(|_| parts.headers.contains_key(header::UPGRADE));
    if client.is_none() {
        hop(&mut parts.headers);
    }
    parts.headers.remove(header::COOKIE);
    parts.headers.remove(header::EXPECT);
    let target = parts
        .uri
        .path_and_query()
        .map_or("/", |target| target.as_str());
    let mut upstream = hyper::Request::new(body);
    *upstream.uri_mut() = Uri::try_from(target).unwrap_or_default();
    *upstream.method_mut() = parts.method;
    *upstream.headers_mut() = parts.headers;

    let (mut send, connection) = http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection.with_upgrades());
    let mut response = send.send_request(upstream).await?;
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let server = hyper::upgrade::on(&mut response);
        tokio::spawn(async move {
            let Some(client) = client else { return };
            if let (Ok(client), Ok(server)) = tokio::join!(client, server) {
                let (mut client, mut server) = (TokioIo::new(client), TokioIo::new(server));
                let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
            }
        });
    } else {
        hop(response.headers_mut());
    }
    Ok(response.map(Body::new))
}

/// The first page of the previous web, with the way back added.
async fn document(mut request: Request, stream: TcpStream) -> hyper::Result<Response> {
    for name in [
        header::ACCEPT_ENCODING,
        header::IF_NONE_MATCH,
        header::IF_MODIFIED_SINCE,
        header::RANGE,
    ] {
        request.headers_mut().remove(name);
    }
    let response = forward(request, stream).await?;
    let html = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|value| value.as_bytes().starts_with(b"text/html"));
    if response.status() != StatusCode::OK || !html {
        return Ok(response);
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, MAX_PAGE).await else {
        return Ok(gone());
    };
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    let end = text.rfind("</body>").unwrap_or(text.len());
    text.insert_str(end, RETURN);
    for name in [
        header::CONTENT_LENGTH,
        header::ETAG,
        header::LAST_MODIFIED,
        header::ACCEPT_RANGES,
    ] {
        parts.headers.remove(name);
    }
    parts
        .headers
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(Response::from_parts(parts, Body::from(text)))
}
