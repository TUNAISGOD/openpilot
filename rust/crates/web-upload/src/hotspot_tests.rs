//! Upload policies over a loopback SOCKS5H gateway. The upload host does not
//! resolve locally, so a request can only succeed through the gateway.
use crate::{
    create_session, post_bytes_socket, send_complete,
    transport::{agent, Policy},
    Error, Fields, FolderUpload, Observer, Progress, SessionMode, Target, TmuxUpload, CHUNK_SIZE,
};
use openpilot_http_transport::hotspot::Hotspot;
use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap},
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

const HOST: &str = "upload.invalid";

thread_local! {
    /// The gateway for agents created on this thread. None keeps the real one.
    pub(crate) static HOTSPOT: Cell<Option<&'static Hotspot>> = const { Cell::new(None) };
}

#[derive(Default)]
struct Shared {
    statuses: Mutex<std::collections::VecDeque<u16>>,
    requests: Mutex<Vec<(String, usize)>>,
    /// Tunnels that break after this many request bytes, in order.
    cuts: Mutex<Vec<usize>>,
    tunnels: AtomicUsize,
    /// Refuse every later connection once a tunnel has been cut.
    close_after_cut: AtomicBool,
    closed: AtomicBool,
}

pub(crate) struct Fixture {
    shared: Arc<Shared>,
    pub(crate) hotspot: &'static Hotspot,
    pub(crate) base: String,
}

impl Fixture {
    pub(crate) fn new(cuts: &[usize]) -> Self {
        let shared = Arc::new(Shared {
            cuts: Mutex::new(cuts.to_vec()),
            ..Shared::default()
        });
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = server.local_addr().unwrap();
        let state = shared.clone();
        thread::spawn(move || {
            for socket in server.incoming() {
                let state = state.clone();
                thread::spawn(move || serve(socket.unwrap(), &state));
            }
        });
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        let gateway = proxy.local_addr().unwrap();
        let state = shared.clone();
        thread::spawn(move || loop {
            let (socket, _) = proxy.accept().unwrap();
            if state.closed.load(Ordering::Acquire) {
                break; // Drops the listener: the next connection is refused.
            }
            let state = state.clone();
            thread::spawn(move || {
                let _ = tunnel(socket, (gateway, origin), &state);
            });
        });
        let hotspot = Hotspot::fixture(gateway);
        HOTSPOT.set(Some(hotspot));
        Self {
            shared,
            hotspot,
            base: format!("http://{HOST}:{}", origin.port()),
        }
    }
    /// Complete requests as (request line, body length).
    pub(crate) fn requests(&self) -> Vec<(String, usize)> {
        self.shared.requests.lock().unwrap().clone()
    }
    pub(crate) fn tunnels(&self) -> usize {
        self.shared.tunnels.load(Ordering::Acquire)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        HOTSPOT.set(None);
    }
}

fn tunnel(
    mut client: TcpStream,
    (gateway, origin): (SocketAddr, SocketAddr),
    state: &Shared,
) -> io::Result<()> {
    let mut data = [0; 512];
    // The liveness probe connects and closes without a greeting.
    client.read_exact(&mut data[..3])?;
    assert_eq!(data[..3], [5, 1, 0]);
    client.write_all(&[5, 0])?;
    client.read_exact(&mut data[..5])?;
    let len = usize::from(data[4]);
    client.read_exact(&mut data[..len + 2])?;
    assert_eq!(&data[..len], HOST.as_bytes());
    let cut = {
        let mut cuts = state.cuts.lock().unwrap();
        state.tunnels.fetch_add(1, Ordering::AcqRel);
        if cuts.is_empty() {
            None
        } else {
            Some(cuts.remove(0))
        }
    };
    let mut server = TcpStream::connect(origin)?;
    client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])?;
    if let Some(limit) = cut {
        io::copy(&mut (&mut client).take(limit as u64), &mut server)?;
        server.shutdown(Shutdown::Both)?;
        if state.close_after_cut.load(Ordering::Acquire) {
            state.closed.store(true, Ordering::Release);
            while TcpStream::connect(gateway).is_ok() {}
        }
        // Unread input makes this close a reset for the uploading client.
        return Ok(());
    }
    let (mut replies, mut output) = (server.try_clone()?, client.try_clone()?);
    thread::spawn(move || {
        let _ = io::copy(&mut replies, &mut output);
        let _ = output.shutdown(Shutdown::Write);
    });
    io::copy(&mut client, &mut server)?;
    Ok(())
}

/// The body, or None if the connection ended early.
fn body(reader: &mut impl BufRead, headers: &HashMap<String, String>) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    if let Some(size) = headers.get("content-length") {
        body.resize(size.parse().unwrap(), 0);
        reader.read_exact(&mut body).ok()?;
        return Some(body);
    }
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let size = usize::from_str_radix(line.trim_end(), 16).ok()?;
        let start = body.len();
        body.resize(start + size + 2, 0);
        reader.read_exact(&mut body[start..]).ok()?;
        body.truncate(start + size);
        if size == 0 {
            return Some(body);
        }
    }
}

fn serve(mut socket: TcpStream, state: &Shared) {
    let mut reader = BufReader::new(socket.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap_or(0);
    let mut headers = HashMap::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 {
            return;
        }
        let Some((name, value)) = header.trim_end().split_once(": ") else {
            break;
        };
        headers.insert(name.to_ascii_lowercase(), value.to_owned());
    }
    let Some(body) = body(&mut reader, &headers) else {
        return; // The real receiver also discards a partial body.
    };
    let size = body.len();
    state
        .requests
        .lock()
        .unwrap()
        .push((line.trim_end().to_owned(), size));
    if line.starts_with("PUT ") {
        assert_eq!(headers["content-length"], size.to_string());
        assert_eq!(headers["x-file-size"], size.to_string());
        assert!(!headers.contains_key("transfer-encoding"));
    }
    if let Some(status) = state.statuses.lock().unwrap().pop_front() {
        let _ = write!(socket, "HTTP/1.1 {status} Error\r\nRetry-After: 1\r\nContent-Length: 4\r\nConnection: close\r\n\r\noops");
        return;
    }
    let reply = if line.contains("/session ") {
        r#"{"ok":true,"token":"issued"}"#.to_owned()
    } else {
        format!(r#"{{"ok":true,"size":{size}}}"#)
    };
    let _ = write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

fn upload(base: &str, folder: &std::path::Path, segment: &str) -> Result<bool, Error> {
    FolderUpload {
        local_folder: folder,
        directory: "device",
        remote_path: segment,
        base_url: base,
        token: "token",
        filenames: None,
    }
    .run(&mut Observer::default())
}

fn log_folder(size: usize) -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("rlog.zst"), vec![7; size]).unwrap();
    folder
}

#[test]
fn every_policy_uses_the_phone_only_for_public_hosts_on_the_hotspot() {
    let fixture = Fixture::new(&[]);
    assert!(crate::uses_hotspot_route(&fixture.base));
    for host in ["192.168.1.20", "100.85.0.1", "nas.ts.net", "localhost"] {
        assert!(!crate::uses_hotspot_route(&format!("https://{host}")));
    }
    let select = |policy, host: &str| {
        let url = url::Url::parse(&format!("https://{host}/api")).unwrap();
        let clients = agent(policy);
        let selected = clients.select(&url);
        let connect = selected.agent.config().timeouts().connect;
        (selected.via_phone, connect)
    };
    let socket = Policy::Socket(Duration::from_secs(12));
    for (policy, connect) in [
        (Policy::Total, None),
        (Policy::File, Some(Duration::from_secs(20))),
        (socket, Some(Duration::from_secs(12))),
    ] {
        assert_eq!(select(policy, HOST), (true, connect));
        for local in ["192.168.1.20", "100.85.0.1", "nas.ts.net", "localhost"] {
            assert_eq!(select(policy, local), (false, connect), "{local}");
        }
    }
    // Ordinary Wi-Fi: the real gateway check finds no registered hotspot.
    drop(fixture);
    assert!(!crate::uses_hotspot_route("https://upload.invalid"));
    assert!(!select(socket, HOST).0);
}

#[test]
fn tmux_session_and_multipart_posts_go_through_the_phone() {
    let fixture = Fixture::new(&[]);
    let token = create_session(&fixture.base, &Fields::default(), SessionMode::Sync).unwrap();
    assert_eq!(token, "issued");
    let folder = log_folder(3);
    let target = Target {
        url: format!("{}/api/v1/tmux/upload", fixture.base),
        headers: BTreeMap::from([("Authorization".into(), format!("Bearer {token}"))]),
    };
    let response = TmuxUpload {
        target: &target,
        payload: &Fields::default(),
        tmux_path: &folder.path().join("rlog.zst"),
        settings_path: None,
    }
    .post()
    .unwrap();
    assert_eq!(response.status, 200);
    let lines: Vec<_> = fixture.requests().into_iter().map(|item| item.0).collect();
    assert_eq!(
        lines,
        [
            "POST /api/v1/session HTTP/1.1",
            "POST /api/v1/tmux/upload HTTP/1.1"
        ]
    );
    assert_eq!(fixture.tunnels(), 2);
}

#[test]
fn a_cut_put_is_repeated_from_the_start_on_the_phone() {
    // One cut in the headers, one inside the body.
    for cut in [20, 2 * CHUNK_SIZE] {
        let fixture = Fixture::new(&[cut]);
        let size = 6 * CHUNK_SIZE;
        let folder = log_folder(size);
        let mut starts = 0;
        let mut progress = |event: Progress<'_>| {
            starts += usize::from(event.sent == 0);
            Ok(())
        };
        assert!(FolderUpload {
            local_folder: folder.path(),
            directory: "device",
            remote_path: "segment--0",
            base_url: &fixture.base,
            token: "token",
            filenames: None,
        }
        .run(&mut Observer {
            cancel: None,
            progress: Some(&mut progress),
        })
        .unwrap());
        assert_eq!(starts, 2);
        assert_eq!(fixture.tunnels(), 2);
        assert_eq!(fixture.hotspot.cached(), Some(true));
        let url = "PUT /api/v1/upload/device/segment--0/rlog.zst HTTP/1.1";
        assert_eq!(fixture.requests(), [(url.to_owned(), size)]);
    }
}

#[test]
fn transport_failures_allow_three_attempts_at_most() {
    let fixture = Fixture::new(&[CHUNK_SIZE; 5]);
    let folder = log_folder(6 * CHUNK_SIZE);
    let error = upload(&fixture.base, folder.path(), "segment--0").unwrap_err();
    let Error::File { source, .. } = error else {
        panic!("{error}");
    };
    assert!(matches!(*source, Error::UploadTransport(_)));
    assert_eq!(fixture.tunnels(), 3);
    assert!(fixture.requests().is_empty());
    assert_eq!(fixture.hotspot.cached(), Some(true));
}

#[test]
fn one_broken_stream_does_not_move_concurrent_workers_off_the_phone() {
    let fixture = Fixture::new(&[CHUNK_SIZE]);
    let folder = log_folder(6 * CHUNK_SIZE);
    thread::scope(|scope| {
        let workers: Vec<_> = (0..3)
            .map(|index| {
                let (fixture, folder) = (&fixture, folder.path());
                scope.spawn(move || {
                    HOTSPOT.set(Some(fixture.hotspot));
                    for round in 0..3 {
                        let segment = format!("route--{index}-{round}");
                        upload(&fixture.base, folder, &segment).unwrap();
                        assert_eq!(fixture.hotspot.cached(), Some(true));
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
    });
    assert_eq!(fixture.requests().len(), 9);
    assert_eq!(fixture.tunnels(), 10);
}

#[test]
fn a_closed_proxy_is_suppressed_for_later_requests() {
    let fixture = Fixture::new(&[CHUNK_SIZE]);
    fixture
        .shared
        .close_after_cut
        .store(true, Ordering::Release);
    let folder = log_folder(6 * CHUNK_SIZE);
    // The host has no local address, so the direct second attempt fails too.
    assert!(upload(&fixture.base, folder.path(), "segment--0").is_err());
    assert_eq!(fixture.tunnels(), 1);
    assert_eq!(fixture.hotspot.cached(), Some(false));
    let url = url::Url::parse(&fixture.base).unwrap();
    assert!(!agent(Policy::File).select(&url).via_phone);
}

#[test]
fn a_cut_post_is_never_repeated() {
    let folder = log_folder(6 * CHUNK_SIZE);
    let post: [&dyn Fn(&str) -> bool; 4] = [
        &|base| create_session(base, &Fields::default(), SessionMode::Sync).is_err(),
        &|base| create_session(base, &Fields::default(), SessionMode::Async).is_err(),
        &|base| send_complete(base, "token", &Fields::default())["ok"] == false,
        &|base| {
            let target = Target {
                url: format!("{base}/api/v1/tmux/upload"),
                headers: BTreeMap::new(),
            };
            let upload = TmuxUpload {
                target: &target,
                payload: &Fields::default(),
                tmux_path: &folder.path().join("rlog.zst"),
                settings_path: None,
            };
            upload.post().is_err()
        },
    ];
    for send in post {
        let fixture = Fixture::new(&[40]);
        assert!(send(&fixture.base));
        assert_eq!(fixture.tunnels(), 1);
        assert!(fixture.requests().is_empty());
        assert_eq!(fixture.hotspot.cached(), Some(true));
    }
    let fixture = Fixture::new(&[CHUNK_SIZE]);
    let body = vec![1; 6 * CHUNK_SIZE];
    assert!(post_bytes_socket(&fixture.base, "text/plain", body, 12).is_err());
    assert_eq!(fixture.tunnels(), 1);
}

#[test]
fn streamed_put_replays_only_transient_responses_with_fixed_length() {
    let size = CHUNK_SIZE + 13;
    let folder = log_folder(size);
    for (statuses, attempts, success) in [
        (vec![502, 503], 3, true),
        (vec![429; 3], 4, true),
        (vec![429; 4], 4, false),
        (vec![502; 3], 3, false),
        (vec![429, 502, 503], 3, false),
        (vec![502, 429, 429], 4, true),
        (vec![403], 1, false),
        (vec![404], 1, false),
    ] {
        let fixture = Fixture::new(&[]);
        *fixture.shared.statuses.lock().unwrap() = statuses.into();
        assert_eq!(
            upload(&fixture.base, folder.path(), "segment--0").is_ok(),
            success
        );
        assert_eq!(fixture.tunnels(), attempts);
        assert_eq!(fixture.requests().len(), attempts);
        assert!(fixture.requests().iter().all(|(_, bytes)| *bytes == size));
    }
}

#[test]
fn empty_put_checks_the_file_even_if_the_client_never_reads_the_body() {
    let fixture = Fixture::new(&[]);
    let folder = log_folder(0);
    let upload = FolderUpload {
        local_folder: folder.path(),
        directory: "device",
        remote_path: "segment--0",
        base_url: &fixture.base,
        token: "token",
        filenames: None,
    };
    let mut starts = 0;
    let mut progress = |event: Progress<'_>| {
        assert_eq!((event.sent, event.size, event.chunk), (0, 0, 0));
        starts += 1;
        if starts == 2 {
            std::fs::write(folder.path().join(event.filename), b"new data")?;
        }
        Ok(())
    };
    let mut observer = Observer {
        cancel: None,
        progress: Some(&mut progress),
    };
    assert!(upload.run(&mut observer).unwrap());
    let err = upload.run(&mut observer).unwrap_err();
    assert!(err.to_string().contains("upload file size changed"));
    assert_eq!(starts, 2);
    assert_eq!(fixture.tunnels(), 1);
    assert_eq!(fixture.requests().len(), 1);
    assert_eq!(fixture.requests()[0].1, 0);
}

#[test]
fn canceling_an_empty_upload_sends_nothing() {
    let fixture = Fixture::new(&[]);
    let folder = log_folder(0);
    let result = FolderUpload {
        local_folder: folder.path(),
        directory: "device",
        remote_path: "segment--0",
        base_url: &fixture.base,
        token: "token",
        filenames: None,
    }
    .run(&mut Observer {
        cancel: None,
        progress: Some(&mut |_| Err(Error::Canceled)),
    });
    assert!(matches!(result, Err(Error::Canceled)));
    assert_eq!(fixture.tunnels(), 0);
}

#[test]
fn broken_pipe_during_streaming_restarts_the_whole_file() {
    let fixture = Fixture::new(&[]);
    let folder = log_folder(2 * CHUNK_SIZE);
    let mut starts = 0;
    let mut progress = |event: Progress<'_>| {
        if event.sent == 0 {
            starts += 1;
        } else if starts == 1 {
            return Err(Error::Io(io::ErrorKind::BrokenPipe.into()));
        }
        Ok(())
    };
    FolderUpload {
        local_folder: folder.path(),
        directory: "device",
        remote_path: "segment--0",
        base_url: &fixture.base,
        token: "token",
        filenames: None,
    }
    .run(&mut Observer {
        cancel: None,
        progress: Some(&mut progress),
    })
    .unwrap();
    assert_eq!(starts, 2);
    assert_eq!(fixture.requests().len(), 1);
    assert_eq!(fixture.requests()[0].1, 2 * CHUNK_SIZE);
}
