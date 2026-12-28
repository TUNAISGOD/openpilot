use super::*;
use crate::{http::*, jobs::JobStore};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
};
use tower::ServiceExt;

const HOST: &str = "192.168.0.8:7000";

/// Answers with what it was asked, or with a page.
fn previous() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let mut client = client.unwrap();
            let mut asked = Vec::new();
            let mut chunk = [0; 4096];
            while !asked.windows(4).any(|end| end == b"\r\n\r\n") {
                let count = client.read(&mut chunk).unwrap();
                asked.extend_from_slice(&chunk[..count]);
            }
            let text = String::from_utf8_lossy(&asked).into_owned();
            let (kind, body) = if text.starts_with("GET / ") {
                ("text/html", "<html><body>old</body></html>".to_owned())
            } else {
                ("text/plain", text)
            };
            write!(
                client,
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nETag: \"x\"\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    port
}

fn web(port: u16) -> axum::Router {
    let address: SocketAddr = "0.0.0.0:7000".parse().unwrap();
    router_with_sources(
        Access::everywhere(address, "comma-0123"),
        JobStore::memory(),
        None,
        SettingsRoot::read_only(std::env::temp_dir().join("carrot-front-none"), "d".into()),
        Default::default(),
        HostSources {
            tuna: Some(TunaRelay::loopback(port)),
            ..Default::default()
        },
    )
}

async fn ask(app: &axum::Router, method: &str, path: &str, headers: &[(&str, &str)]) -> Response {
    let mut request = Request::builder().method(method).uri(path);
    if !headers.iter().any(|(name, _)| *name == "host") {
        request = request.header("host", HOST);
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::empty()).unwrap();
    app.clone().oneshot(request).await.unwrap()
}

async fn text(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn an_address_of_a_program_keeps_its_method_query_and_host() {
    let app = web(previous());
    // A program sends no Origin, a page of this device sends its own.
    for (method, path, headers) in [
        ("GET", "/api/params_bulk?names=CarName", &[][..]),
        ("POST", "/api/reboot", &[]),
        (
            "POST",
            "/api/time_sync",
            &[("origin", "http://192.168.0.8:7000")],
        ),
        ("GET", "/download/params_backup.json", &[]),
        ("GET", "/api/bluetooth?a=%2F&b", &[]),
    ] {
        let response = ask(&app, method, path, headers).await;
        assert_eq!(response.status(), 200, "{path}");
        let asked = text(response).await;
        assert!(
            asked.starts_with(&format!("{method} {path} HTTP/1.1\r\n")),
            "{asked}"
        );
        assert!(asked.contains(&format!("host: {HOST}\r\n")), "{asked}");
    }
}

#[tokio::test]
async fn a_foreign_page_or_name_reaches_neither_web() {
    let app = web(previous());
    for headers in [
        &[("origin", "http://evil.example")][..],
        &[("origin", "null")],
        &[("sec-fetch-site", "cross-site")],
        &[("host", "evil.example:7000")],
        &[("host", "8.8.8.8:7000")],
    ] {
        for (method, path) in [("POST", "/api/reboot"), ("GET", "/ws/terminal")] {
            assert_eq!(ask(&app, method, path, headers).await.status(), 403);
        }
    }
}

#[tokio::test]
async fn only_a_browser_that_asked_sees_the_previous_pages() {
    let app = web(previous());
    let old = [("cookie", "a=b; carrot_web=old")];
    let page = ask(&app, "GET", "/", &old).await;
    assert!(page.headers().get("etag").is_none());
    let page = text(page).await;
    assert!(page.starts_with("<html><body>old<script>"), "{page}");
    assert!(page.contains("/?web=new") && page.ends_with("</script>\n</body></html>"));
    let asked = text(ask(&app, "GET", "/js/app.js", &old).await).await;
    assert!(asked.starts_with("GET /js/app.js ") && !asked.contains("cookie"));
    // Without the choice, and for the versioned addresses, this web answers.
    for (path, headers) in [
        ("/js/app.js", &[][..]),
        ("/js/app.js", &[("cookie", "carrot_web=new")]),
        ("/api/v1/none", &old),
    ] {
        assert_eq!(
            ask(&app, "GET", path, headers).await.status(),
            404,
            "{path}"
        );
    }
    for (path, cookie) in [("/?web=old", "carrot_web=old;"), ("/?web=new", "Max-Age=0")] {
        let response = ask(&app, "GET", path, &[]).await;
        assert_eq!(
            (response.status().as_u16(), &response.headers()["location"]),
            (303, &"/".parse().unwrap())
        );
        assert!(
            response.headers()["set-cookie"]
                .to_str()
                .unwrap()
                .contains(cookie)
        );
    }
}

#[tokio::test]
async fn this_web_answers_what_it_can_while_the_previous_one_is_down() {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let app = web(port);
    assert_eq!(ask(&app, "POST", "/api/reboot", &[]).await.status(), 502);
    assert_eq!(
        ask(&app, "GET", "/api/v1/health", &[("cookie", CHOICE)])
            .await
            .status(),
        200
    );
    // Its own version of this one exists.
    assert_ne!(
        ask(&app, "GET", "/api/carrot_navi/capabilities", &[])
            .await
            .status(),
        502
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_socket_passes_in_both_directions() {
    use axum::extract::ws::{Message as Frame, WebSocketUpgrade};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let serve = |app: axum::Router| async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(axum::serve(listener, app).into_future());
        address
    };
    let echo = axum::routing::get(|socket: WebSocketUpgrade| async {
        socket.on_upgrade(|mut socket| async move {
            while let Some(Ok(frame)) = socket.recv().await {
                if matches!(frame, Frame::Text(_) | Frame::Binary(_))
                    && socket.send(frame).await.is_err()
                {
                    break;
                }
            }
        })
    });
    let old = serve(axum::Router::new().route("/ws/terminal", echo)).await;
    let front = Front {
        access: Access::everywhere("0.0.0.0:0".parse().unwrap(), "comma-0123"),
        port: old.port(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let front = Front {
        access: Access::everywhere(address, "comma-0123"),
        ..front
    };
    let app = axum::Router::new().layer(axum::middleware::from_fn_with_state(front, pass));
    tokio::spawn(axum::serve(listener, app).into_future());
    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}/ws/terminal"))
        .await
        .unwrap();
    for size in [1, 70_000] {
        let sent = Message::binary(vec![7; size]);
        socket.send(sent.clone()).await.unwrap();
        assert_eq!(socket.next().await.unwrap().unwrap(), sent);
    }
}
