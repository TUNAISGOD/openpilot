use super::*;
use crate::{http::*, jobs::JobStore};
use axum::body::{Body, to_bytes};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::mpsc::{Receiver, channel},
};
use tower::ServiceExt;

const HOST: &str = "192.168.0.8:7070";

/// Answers every request with one reply and reports what it was asked.
fn upstream(
    status: &'static str,
    headers: &'static str,
    body: &'static str,
) -> (u16, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (send, receive) = channel();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let mut client = BufReader::new(client.unwrap());
            let (mut head, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                if client.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                if head.is_empty() {
                    head = line.trim().trim_end_matches(" HTTP/1.1").to_owned();
                }
            }
            let mut sent = vec![0; length];
            client.read_exact(&mut sent).unwrap();
            let _ = send.send(
                format!("{head} {}", String::from_utf8(sent).unwrap())
                    .trim()
                    .to_owned(),
            );
            let _ = write!(
                client.get_mut(),
                "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (port, receive)
}

fn web(port: Option<u16>) -> axum::Router {
    let sources = HostSources {
        tuna: port.map(TunaRelay::loopback),
        write_models: true,
        ..Default::default()
    };
    let root = std::env::temp_dir().join("carrot-tuna-none");
    router_with_sources(
        Access::everywhere("0.0.0.0:7070".parse().unwrap(), "comma-0123"),
        JobStore::memory(),
        None,
        SettingsRoot::read_only(root, "d".into()),
        Default::default(),
        sources,
    )
}

async fn ask(
    app: &axum::Router,
    method: &str,
    path: &str,
    body: &str,
) -> (u16, String, Option<String>) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST)
        .header("origin", format!("http://{HOST}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let map = response
        .headers()
        .get("x-nav-map-status")
        .map(|v| v.to_str().unwrap().to_owned());
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&body).into_owned(), map)
}

#[tokio::test]
async fn listed_requests_keep_their_path_body_and_answer() {
    let (port, asked) = upstream(
        "409 Conflict",
        "Content-Type: application/json\r\n",
        r#"{"ok":false,"error":"orin_park_required"}"#,
    );
    let app = web(Some(port));
    for (method, path, body) in [
        ("GET", "/api/egpu/model", ""),
        (
            "POST",
            "/api/egpu/model/library",
            r#"{"action":"orin_nx4_r2","model":"springbock_noo_v8_r2"}"#,
        ),
        ("POST", "/api/tools/start", r#"{"action":"git_pull"}"#),
        ("GET", "/api/tools/job?id=ab12-_", ""),
        ("GET", "/api/tools/jobs", ""),
        (
            "POST",
            "/api/dashcam/upload/pin-start",
            r#"{"segments":["a--0"]}"#,
        ),
        ("GET", "/api/dashcam/upload/job?id=7", ""),
    ] {
        let (status, reply, _) = ask(&app, method, path, body).await;
        // The code decides which message the page shows, so it has to survive.
        assert_eq!(
            (status, reply.contains("orin_park_required")),
            (409, true),
            "{path}"
        );
        assert_eq!(
            asked.recv().unwrap(),
            format!("{method} {path} {body}").trim()
        );
    }
}

#[tokio::test]
async fn an_operation_of_the_other_server_is_neither_offered_nor_run_here() {
    let (port, _asked) = upstream("200 OK", "", "");
    let (beside, alone) = (web(Some(port)), web(None));
    let features = |reply: String| -> Vec<String> {
        serde_json::from_value(
            serde_json::from_str::<Value>(&reply).unwrap()["supported_features"].clone(),
        )
        .unwrap()
    };
    let offered = features(ask(&beside, "GET", "/api/v1/capabilities", "").await.1);
    assert!(
        FEATURES
            .iter()
            .all(|name| offered.iter().any(|f| f == name))
    );
    assert!(
        !RESERVED
            .iter()
            .any(|name| offered.iter().any(|f| f == name))
    );
    let offered = features(ask(&alone, "GET", "/api/v1/capabilities", "").await.1);
    assert!(
        !FEATURES
            .iter()
            .any(|name| offered.iter().any(|f| f == name))
    );
    // Every reserved name is a real operation of this version.
    let mut left: Vec<_> = RESERVED.to_vec();
    for (method, path) in [
        ("PATCH", "/api/v1/system/models"),
        ("POST", "/api/v1/system/models/retry"),
        ("POST", "/api/v1/system/update/apply"),
        ("POST", "/api/v1/system/update/jobs"),
        ("POST", "/api/v1/system/update/remotes"),
        ("POST", "/api/v1/logs/upload/preview"),
        ("POST", "/api/v1/logs/upload"),
        ("POST", "/api/v1/logs/upload/42/retry"),
    ] {
        let name = super::super::operation(&method.parse().unwrap(), path).unwrap();
        left.retain(|item| *item != name);
        assert_eq!(ask(&beside, method, path, "{}").await.0, 409, "{path}");
        assert_ne!(ask(&alone, method, path, "{}").await.0, 409, "{path}");
    }
    assert!(left.is_empty(), "{left:?}");
    // Reading the same addresses still works as before.
    assert_ne!(
        ask(&beside, "GET", "/api/v1/system/models", "").await.0,
        409
    );
    assert_eq!(ask(&alone, "GET", "/api/egpu/model", "").await.0, 404);
}

#[tokio::test]
async fn the_map_of_the_stock_route_is_shown_with_its_reason() {
    let path = "/api/v1/navigation/preview";
    let path = if ask(&web(None), "GET", path, "").await.0 == 404 {
        NAVIGATION_PREVIEW
    } else {
        path
    };
    let (port, asked) = upstream(
        "200 OK",
        "Content-Type: image/png\r\nX-Nav-Map-Status: ready\r\n",
        "png",
    );
    let (status, body, map) = ask(&web(Some(port)), "GET", path, "").await;
    assert_eq!(
        (status, body.as_str(), map.as_deref()),
        (200, "png", Some("ready"))
    );
    assert_eq!(asked.recv().unwrap(), "GET /api/navigation/map.png");
    let (port, _asked) = upstream("204 No Content", "X-Nav-Map-Status: route_match\r\n", "");
    let (status, _, map) = ask(&web(Some(port)), "GET", path, "").await;
    assert_eq!((status, map.as_deref()), (204, Some("route_match")));
    // A stopped server leaves the preview of the map service.
    let gone = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let expected = ask(&web(None), "GET", path, "").await;
    assert_eq!(ask(&web(Some(gone)), "GET", path, "").await.0, expected.0);
}

#[tokio::test]
async fn follow_forwards_only_a_bounded_background_id_and_snapshot_headers() {
    let (port, asked) = upstream(
        "200 OK",
        "Content-Type: application/json\r\nX-Nav-Map-Status: ready\r\nX-Nav-Map-Guidance: {\"noo\":true}\r\n",
        r#"{"id":"3-456"}"#,
    );
    let app = web(Some(port));
    for (query, expected) in [
        ("?bg=3-456&follow=1&unrelated=x", "?follow=1&bg=3-456"),
        ("?follow=1&bg=../bad", "?follow=1"),
        ("?bg=abc&follow=0", ""),
        ("?input=1", "?input=1"),
        ("?input=1&other=abc", ""),
    ] {
        let request = Request::builder()
            .uri(format!("{NAVIGATION_PREVIEW}{query}"))
            .header("host", HOST)
            .header("origin", format!("http://{HOST}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["x-nav-map-guidance"], r#"{"noo":true}"#);
        assert_eq!(response.headers()["content-type"], "application/json");
        assert_eq!(
            asked.recv().unwrap(),
            format!("GET /api/navigation/map.png{expected}")
        );
    }
}

#[tokio::test]
async fn every_own_address_works_and_a_foreign_page_does_not() {
    let app = web(None);
    let request = |host: &str, origin: &str| {
        let mut request = Request::builder()
            .uri("/api/v1/health")
            .header("host", host);
        if !origin.is_empty() {
            request = request.header("origin", origin);
        }
        app.clone().oneshot(request.body(Body::empty()).unwrap())
    };
    for host in [
        "192.168.60.42:7070",
        "172.20.10.2:7070",
        "100.64.0.5:7070",
        "127.0.0.1:7070",
        "comma-0123:7070",
        "COMMA-0123.local:7070",
        "comma-0123.tail1.ts.net:7070",
    ] {
        assert_eq!(request(host, "").await.unwrap().status(), 200, "{host}");
        assert_eq!(
            request(host, &format!("http://{host}"))
                .await
                .unwrap()
                .status(),
            200,
            "{host}"
        );
    }
    for (host, origin) in [
        ("8.8.8.8:7070", ""),
        ("192.168.60.42:7000", ""),
        ("192.168.60.42", ""),
        ("evil.example:7070", ""),
        ("comma-0123.evil.example:7070", ""),
        ("comma-01234:7070", ""),
        ("100.128.0.1:7070", ""),
        ("192.168.60.42:7070", "http://192.168.60.42:7000"),
        ("192.168.60.42:7070", "http://evil.example:7070"),
        ("192.168.60.42:7070", "https://192.168.60.42:7070"),
    ] {
        assert_eq!(
            request(host, origin).await.unwrap().status(),
            403,
            "{host} {origin}"
        );
    }
}
