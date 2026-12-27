use super::*;
use crate::hotspot::tests::handshake;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
};

fn config() -> Config {
    Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
}

#[test]
fn local_upload_destinations_skip_detection_even_with_a_hotspot() {
    let clients = UploadAgent::new(config().new_agent(), std::convert::identity);
    for host in [
        "localhost",
        "LOCALHOST.",
        "nas.localhost",
        "nas",
        "NAS.LOCAL.",
        "home.lan",
        "camera.localdomain",
        "files.home.arpa",
        "host.tail123.ts.net",
        "nas.internal",
        "0.0.0.0",
        "127.255.255.255",
        "127.1",
        "0x7f000001",
        "2130706433",
        "10.0.1.2",
        "172.16.0.1",
        "172.20.10.1",
        "172.31.255.255",
        "192.168.0.2",
        "100.64.0.0",
        "100.127.255.255",
        "169.254.1.1",
        "[::1]",
        "[::]",
        "[fc00::1]",
        "[fd7a:115c:a1e0::1]",
        "[fe80::1]",
        "[febf::1]",
        "[::ffff:192.168.1.2]",
        "[::ffff:100.64.11.22]",
        "[::ffff:127.0.0.1]",
        "[ff02::1]",
        "[64:ff9b::192.168.1.2]",
        "[64:ff9b:1::1.244.80.141]",
    ] {
        let url = Url::parse(&format!("https://{host}:9876/route")).unwrap();
        let selected = clients.select_if(&url, || panic!("unexpected phone probe for {host}"));
        assert!(!selected.via_phone, "{host}");
        assert!(std::ptr::eq(selected.agent, &clients.direct));
    }
}

#[test]
fn only_public_destinations_on_the_registered_network_use_the_phone() {
    let clients = UploadAgent::new(config().new_agent(), std::convert::identity);
    for host in [
        "100.63.255.255",
        "100.128.0.0",
        "172.15.255.255",
        "172.32.0.0",
        "[2606:4700:4700::1111]",
        "upload.example.org",
        "notlocal.example.org",
        "files.local.example.org",
    ] {
        let url = Url::parse(&format!("https://{host}/logs")).unwrap();
        assert!(public_host(&url), "{host}");
        assert!(!clients.select_if(&url, || false).via_phone);
        assert!(
            !UploadAgent::direct(config().new_agent())
                .select_if(&url, || panic!("direct-only policy"))
                .via_phone
        );
        if url.domain().is_none() {
            assert!(clients.select_if(&url, || true).via_phone);
        }
    }
}

#[test]
fn nat64_addresses_follow_the_embedded_ipv4_address() {
    for ip in [
        "64:ff9b::1f4:508d",
        "64:ff9b::14bc:5d25",
        "64:ff9b::14c8:f5f7",
        "64:ff9b::100.63.255.255",
        "64:ff9b::172.32.0.0",
    ] {
        assert!(public_ip(ip.parse().unwrap()), "{ip}");
    }
    for ip in [
        "64:ff9b::0.0.0.0",
        "64:ff9b::10.0.0.1",
        "64:ff9b::100.64.0.1",
        "64:ff9b::127.0.0.1",
        "64:ff9b::169.254.1.1",
        "64:ff9b::172.20.10.1",
        "64:ff9b::192.168.1.2",
        "64:ff9b::198.18.0.1",
        "64:ff9b::224.0.0.1",
        "64:ff9b::240.0.0.1",
        "64:ff9b::255.255.255.255",
        // RFC 8215 local-use prefix and bits outside the well-known /96.
        "64:ff9b:1::1.244.80.141",
        "64:ff9b:0:1::1.244.80.141",
        "64:ff9b::1:1.244.80.141",
        "64:ff9a::1.244.80.141",
    ] {
        assert!(!public_ip(ip.parse().unwrap()), "{ip}");
    }
}

#[test]
fn dns64_answers_are_local_only_when_the_ipv4_address_is() {
    let clients = UploadAgent::new(config().new_agent(), std::convert::identity);
    for (host, v4, v6) in [
        (
            "lunabox.myqnapcloud.com",
            "1.244.80.141",
            "64:ff9b::1f4:508d",
        ),
        ("api.commadotai.com", "20.188.93.37", "64:ff9b::14bc:5d25"),
    ] {
        let answer = [v4, v6].map(|ip| SocketAddr::new(ip.parse().unwrap(), 443));
        assert!(!any_local(&answer), "{host}");
        let url = Url::parse(&format!("https://{host}/api")).unwrap();
        assert!(public_host(&url), "{host}");
        // Ordinary Wi-Fi: the inactive hotspot check decides before any DNS query.
        let selected = clients.select_if(&url, || false);
        assert!(!selected.via_phone, "{host}");
        assert!(std::ptr::eq(selected.agent, &clients.direct));
    }
    // A split-DNS LAN answer still wins, with or without its DNS64 companion.
    for answer in [
        &["192.168.1.2", "64:ff9b::192.168.1.2"][..],
        &["64:ff9b::192.168.1.2"],
        &["1.244.80.141", "64:ff9b::10.0.0.1"],
    ] {
        let answer: Vec<_> = answer
            .iter()
            .map(|ip| SocketAddr::new(ip.parse().unwrap(), 443))
            .collect();
        assert!(any_local(&answer), "{answer:?}");
    }
}

// Exercise the connector alone with a loopback origin and gateway. The public
// route selector (tested above) deliberately never proxies a loopback URI.
fn via_fixture(proxy: &TcpListener) -> Agent {
    Agent::with_parts(
        config(),
        PhoneConnector(Box::new(std::convert::identity)),
        Gateway(proxy.local_addr().unwrap()),
    )
}

fn read_request(socket: &mut TcpStream) -> BufReader<&mut TcpStream> {
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut reader = BufReader::new(socket);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
    }
    assert!(headers.starts_with("PUT /log HTTP/1.1\r\n"));
    reader
}

#[test]
fn rejected_handshake_falls_back_before_the_first_reader_byte() {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let direct = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = direct.local_addr().unwrap();
    let agent = via_fixture(&proxy);
    let (tx, rx) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        let (mut peer, _) = proxy.accept().unwrap();
        let mut auth = [0u8; 3];
        peer.read_exact(&mut auth).unwrap();
        assert_eq!(auth, [5, 1, 0]);
        tx.send(()).unwrap();
        peer.write_all(&[5, 255]).unwrap();
        let (mut peer, _) = direct.accept().unwrap();
        let mut bytes = vec![0; 192 * 1024];
        read_request(&mut peer).read_exact(&mut bytes).unwrap();
        assert!(bytes.iter().all(|byte| *byte == 42));
        peer.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
    });
    struct Once {
        ready: Option<std::sync::mpsc::Receiver<()>>,
        source: io::Take<io::Repeat>,
    }
    impl Read for Once {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if let Some(ready) = self.ready.take() {
                ready
                    .try_recv()
                    .expect("upload body consumed before SOCKS failure");
            }
            self.source.read(buf)
        }
    }
    let mut stream = Once {
        ready: Some(rx),
        source: io::repeat(42).take(192 * 1024),
    };
    let response = agent
        .put(format!("http://{addr}/log"))
        .header("content-length", "196608")
        .send(ureq::SendBody::from_reader(&mut stream))
        .unwrap();
    assert_eq!(response.status(), 201);
    assert_eq!(stream.source.limit(), 0);
    server.join().unwrap();
}

#[test]
fn mid_request_drop_never_opens_a_direct_connection() {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let direct = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = direct.local_addr().unwrap();
    let agent = via_fixture(&proxy);
    let server = thread::spawn(move || {
        let (mut peer, _) = proxy.accept().unwrap();
        handshake(&mut peer, "127.0.0.1", addr.port());
        let mut prefix = [0; 4096];
        read_request(&mut peer).read_exact(&mut prefix).unwrap();
        assert_eq!(prefix, [7; 4096]);
    });
    let mut stream = io::repeat(7).take(8 * 1024 * 1024);
    assert!(agent
        .put(format!("http://{addr}/log"))
        .header("content-length", "8388608")
        .send(ureq::SendBody::from_reader(&mut stream))
        .is_err());
    server.join().unwrap();
    direct.set_nonblocking(true).unwrap();
    assert_eq!(
        direct.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}
