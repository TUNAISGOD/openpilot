use super::http_body::{body_json, decompress};
use crate::{mapbox::Client, route::RequestError};
use openpilot_http_transport::socket_timeout_agent;
use std::{
    io::Read,
    time::{Duration, Instant},
};

pub struct Response {
    pub status: u16,
    pub text: String,
    pub json: Result<serde_json::Value, RequestError>,
}

pub fn get(url: &str) -> Result<Response, RequestError> {
    get_inner(url).map_err(|error| RequestError::Transport(error.to_string()))
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(transparent)]
    Http(#[from] ureq::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("invalid compressed route response")]
    Compression,
    #[error(transparent)]
    Url(#[from] url::ParseError),
    #[error(transparent)]
    Text(#[from] openpilot_registration::Error),
    #[error("route request exceeded 30 redirects")]
    RedirectLimit,
    #[error("route response exceeds 8 MB")]
    TooLarge,
}

/// navd.py `requests.get(..., timeout=(3, 8))` and its 8 MB body limit.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const READ_TIMEOUT: Duration = Duration::from_secs(8);
const ROUTE_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BODY: u64 = 8 * 1024 * 1024;

fn get_inner(url: &str) -> Result<Response, Error> {
    let url = url::Url::parse(url)?;
    let mapbox = url.scheme() == "https" && url.host_str() == Some("api.mapbox.com");
    let config = ureq::Agent::config_builder()
        .proxy(None)
        .https_only(mapbox)
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .timeout_resolve(Some(CONNECT_TIMEOUT))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(READ_TIMEOUT))
        .timeout_recv_body(Some(READ_TIMEOUT))
        .timeout_global(Some(ROUTE_TIMEOUT))
        .max_idle_connections(0)
        .user_agent("python-requests/2.34.2")
        .build();
    let agent = socket_timeout_agent(config, READ_TIMEOUT);
    if !mapbox {
        // Custom fixture endpoints must not consult the phone.
        return fetch(&agent, url);
    }
    Client::new(agent).request(
        |agent| fetch(agent, url.clone()),
        |error| match error {
            Error::Http(error) => crate::mapbox::transport_error(error),
            Error::Io(_) => true,
            _ => false,
        },
    )
}

fn fetch(agent: &ureq::Agent, mut url: url::Url) -> Result<Response, Error> {
    let start = Instant::now();
    let mut cookies = cookie_store::CookieStore::default();
    for redirects in 0..=30 {
        // Manual redirects share a single budget, even when the peer
        // keeps returning a different Location just before its timeout.
        let left = ROUTE_TIMEOUT.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Err(Error::Http(ureq::Error::Timeout(ureq::Timeout::Global)));
        }
        let mut request = agent
            .get(url.as_str())
            .config()
            .timeout_global(Some(left))
            .build()
            .header("accept", "*/*")
            .header("accept-encoding", "gzip, deflate, br")
            .header("connection", "keep-alive");
        let mut matched = cookies.matches(&url);
        matched.retain(|cookie| cookie.secure() != Some(true) || url.scheme() == "https");
        matched.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.as_ref().len()));
        if !matched.is_empty() {
            let header = matched
                .into_iter()
                .map(|cookie| format!("{}={}", cookie.name(), cookie.value()))
                .collect::<Vec<_>>()
                .join("; ");
            request = request.header("cookie", &header);
        }
        agent.cookie_jar_lock().clear();
        let mut response = request.call()?;
        for value in response.headers().get_all("set-cookie") {
            if let Ok(value) = value.to_str() {
                if let Err(error) = cookies.parse(value, &url) {
                    eprintln!("navd: ignored invalid response cookie: {error}");
                }
            }
        }
        let status = response.status().as_u16();
        let location = response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let encoding = response
            .headers()
            .get("content-encoding")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(MAX_BODY + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BODY {
            return Err(Error::TooLarge);
        }
        bytes = decompress(bytes, &encoding, MAX_BODY).map_err(|error| match error.kind() {
            std::io::ErrorKind::FileTooLarge => Error::TooLarge,
            _ => Error::Compression,
        })?;
        if let Some(location) = location.filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308)) {
            if redirects == 30 {
                return Err(Error::RedirectLimit);
            }
            url = url.join(&location)?;
        } else {
            let text = openpilot_registration::response_text(&bytes, &content_type)?;
            let json = body_json(&bytes, &content_type, &text);
            return Ok(Response { status, text, json });
        }
    }
    Err(Error::RedirectLimit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    #[test]
    fn manual_deflate_decoding_respects_the_body_limit() {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&[7; 8192]).unwrap();
        let compressed = encoder.finish().unwrap();
        assert_eq!(
            decompress(compressed.clone(), "deflate", 8192).unwrap(),
            vec![7; 8192]
        );
        assert_eq!(
            decompress(compressed, "deflate", 8191).unwrap_err().kind(),
            std::io::ErrorKind::FileTooLarge
        );
    }

    #[test]
    fn local_fixture_uses_direct_http_and_follows_cookie_redirects() {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let uri = format!("http://{}/directions", socket.local_addr().unwrap());
        let server = thread::spawn(move || {
            for redirect in [true, false] {
                let (mut conn, _) = socket.accept().unwrap();
                conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let headers = BufReader::new(&conn)
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                if redirect {
                    assert!(headers.starts_with("GET /directions "));
                    conn.write_all(b"HTTP/1.1 302 Found\r\nLocation: /next\r\nSet-Cookie: route=test; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                } else {
                    assert!(headers.starts_with("GET /next "));
                    assert!(headers.to_lowercase().contains("cookie: route=test"));
                    conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").unwrap();
                }
            }
        });
        let response = get(&uri).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.json.unwrap(), serde_json::json!({}));
        server.join().unwrap();
    }
}
