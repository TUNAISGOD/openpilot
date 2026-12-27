use super::*;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
};

const ID: &str = "a1111111-2222-4333-8444-555555555555";

#[test]
fn only_a_registered_active_wlan0_may_probe() {
    assert_eq!(format!("socks5h://{PHONE}"), "socks5h://172.20.10.1:9876");
    let root = std::env::temp_dir().join(format!("navd-profile-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let profile = root.join("profile");
    let no_check = || {
        registered(
            &profile,
            || panic!("unexpected nmcli"),
            || panic!("unexpected probe"),
        )
    };
    assert!(!no_check());
    for bad in [
        "",
        "garbage",
        "a1111111222243338444555555555555",
        &format!("{ID}\n{ID}"),
    ] {
        fs::write(&profile, bad).unwrap();
        assert!(!no_check());
    }
    fs::write(&profile, format!("  {}\n", ID.to_uppercase())).unwrap();
    for lines in [
        None,
        Some(String::new()),
        Some(format!("{ID}:eth0\n")),
        Some(format!("{ID}:wlan1")),
        Some(format!("{ID}:wlan0:extra")),
        Some(format!(
            "{ID}:eth0\nb1111111-2222-4333-8444-555555555555:wlan0"
        )),
    ] {
        assert!(!registered(&profile, || lines, || panic!("wrong network")));
    }
    for reachable in [false, true] {
        assert_eq!(
            registered(
                &profile,
                || Some(format!("other:eth0\n{ID}:wlan0\n")),
                || reachable
            ),
            reachable
        );
    }
    fs::remove_file(profile).unwrap();
    fs::remove_dir(root).unwrap();
}

#[test]
fn decisions_expire_and_a_failure_immediately_suppresses_the_phone() {
    let routes = Routes::default();
    let start = Instant::now();
    assert!(!routes.use_phone(start, || false));
    assert!(
        !routes.use_phone(start + TTL - Duration::from_millis(1), || panic!(
            "nmcli spam"
        ))
    );
    assert!(routes.use_phone(start + TTL, || true));
    assert!(routes.use_phone(start + TTL, || panic!("redundant probe")));
    routes.failed();
    assert!(!routes.use_phone(Instant::now(), || panic!("failed proxy retried")));
    assert!(routes.use_phone(Instant::now() + TTL, || true));
}

#[test]
fn a_recheck_is_shared_and_never_revives_a_suppressed_proxy() {
    let routes = Routes::default();
    let failed = Instant::now();
    assert!(routes.recheck(failed, || true));
    assert!(routes.recheck(failed, || panic!("workers share one check")));
    // A later failure asks again, and a dead proxy moves every worker.
    assert!(!routes.recheck(Instant::now(), || false));
    assert!(!routes.use_phone(Instant::now(), || panic!("dead proxy probed")));
    assert!(!routes.recheck(Instant::now(), || panic!("suppressed proxy probed")));
    let Some(expired) = Instant::now().checked_sub(TTL) else {
        return;
    };
    routes.0.lock().unwrap().as_mut().unwrap().at = expired;
    assert!(routes.recheck(Instant::now(), || true));
    assert!(routes.use_phone(Instant::now(), || panic!("redundant probe")));
}

fn client() -> Client {
    let config = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(2)))
        .http_status_as_error(false)
        .build();
    Client::new(config.into())
}

fn request(socket: &mut TcpStream) -> String {
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut lines = BufReader::new(socket).lines().map(Result::unwrap);
    let line = lines.next().unwrap();
    for header in lines {
        if header.is_empty() {
            break;
        }
    }
    line
}

pub(super) fn handshake(socket: &mut TcpStream, expected: &str, port: u16) {
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut data = [0; 260];
    socket.read_exact(&mut data[..3]).unwrap();
    assert_eq!(&data[..3], &[5, 1, 0]);
    socket.write_all(&[5, 0]).unwrap();
    socket.read_exact(&mut data[..5]).unwrap();
    assert_eq!(&data[..4], &[5, 1, 0, 3]);
    let len = data[4] as usize;
    socket.read_exact(&mut data[..len + 2]).unwrap();
    assert_eq!(&data[..len], expected.as_bytes());
    assert_eq!(&data[len..len + 2], &port.to_be_bytes());
    // A domain-form bound address must be fully consumed before HTTP/TLS.
    socket.write_all(&[5, 0, 0, 3, 1, b'p', 0, 0]).unwrap();
}

#[test]
fn remote_dns_works_for_an_unresolvable_host_and_status_is_not_retried() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        handshake(&mut socket, "maps.invalid", 80);
        assert_eq!(request(&mut socket), "GET /directions HTTP/1.1");
        socket
            .write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
    });
    let routes = Routes::default();
    let response = client()
        .request_on(
            &routes,
            || true,
            address,
            |agent| agent.get("http://maps.invalid/directions").call(),
            transport_error,
        )
        .unwrap();
    assert_eq!(response.status(), 429);
    assert!(routes.use_phone(Instant::now(), || panic!("HTTP status invalidated proxy")));
    server.join().unwrap();
}

#[test]
fn a_cut_body_retries_direct_once_and_other_workers_skip_the_failed_proxy() {
    let direct = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = direct.local_addr().unwrap().port();
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = proxy.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut socket, _) = proxy.accept().unwrap();
        handshake(&mut socket, "127.0.0.1", port);
        assert_eq!(request(&mut socket), "GET /tile HTTP/1.1");
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 27\r\n\r\nshort")
            .unwrap();
        drop(socket);
        for _ in 0..2 {
            let (mut socket, _) = direct.accept().unwrap();
            assert_eq!(request(&mut socket), "GET /tile HTTP/1.1");
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
        }
    });
    let url = format!("http://127.0.0.1:{port}/tile");
    let routes = Routes::default();
    let mut calls = 0;
    let mut get = |agent: &ureq::Agent| {
        calls += 1;
        let mut body = Vec::new();
        agent
            .get(&url)
            .call()?
            .body_mut()
            .as_reader()
            .read_to_end(&mut body)?;
        Ok(body)
    };
    assert_eq!(
        client()
            .request_on(&routes, || true, address, &mut get, transport_error)
            .unwrap(),
        b"ok"
    );
    assert_eq!(
        client()
            .request_on(
                &routes,
                || panic!("proxy rechecked"),
                address,
                &mut get,
                transport_error
            )
            .unwrap(),
        b"ok"
    );
    assert_eq!(calls, 3);
    server.join().unwrap();
}

#[test]
fn a_silent_socks_peer_cannot_hold_the_worker() {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let server = thread::spawn(move || {
        let (_peer, _) = socket.accept().unwrap();
        hold.recv_timeout(Duration::from_secs(3)).unwrap();
    });
    let config = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_connect(Some(Duration::from_millis(150)))
        .build();
    let mut calls = 0;
    let routes = Routes::default();
    Client::new(config.into())
        .request_on(
            &routes,
            || true,
            address,
            |agent| {
                calls += 1;
                if calls == 1 {
                    agent.get("https://maps.invalid/tile").call()?;
                }
                Ok(())
            },
            transport_error,
        )
        .unwrap();
    release.send(()).unwrap();
    server.join().unwrap();
    assert_eq!(calls, 2);
    assert!(!routes.use_phone(Instant::now(), || panic!("unexpected probe")));
}

#[test]
fn failed_probe_and_direct_failure_do_not_loop() {
    let mut calls = 0;
    let mut get = |_: &ureq::Agent| -> Result<(), ureq::Error> {
        calls += 1;
        Err(ureq::Error::ConnectionFailed)
    };
    assert!(client()
        .request_on(
            &Routes::default(),
            || false,
            PHONE,
            &mut get,
            transport_error
        )
        .is_err());
    assert!(client()
        .request_on(
            &Routes::default(),
            || true,
            PHONE,
            &mut get,
            transport_error
        )
        .is_err());
    assert_eq!(calls, 3);
}
