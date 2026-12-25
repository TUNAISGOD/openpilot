//! Per-transfer routing shared by Carrot Web and recovery. Local Git commands
//! must not depend on NetworkManager or on the phone responding.
use super::Repository;
use openpilot_process_supervision::{capture_output, CaptureError, CapturedCommand};
use std::{
    ffi::OsString,
    net::{SocketAddr, TcpStream},
    path::Path,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;

const PROFILE: &str = "/data/tailscale/iphone-hotspot/profile";
pub(crate) const PROXY: &str = "socks5h://172.20.10.1:9876";
const ADDRESS: SocketAddr = SocketAddr::V4(std::net::SocketAddrV4::new(
    std::net::Ipv4Addr::new(172, 20, 10, 1),
    9876,
));

fn connections() -> Option<String> {
    let mut child = Command::new("/usr/bin/nmcli")
        .args([
            "-w",
            "2",
            "-t",
            "-f",
            "UUID,DEVICE",
            "connection",
            "show",
            "--active",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let output = capture_output(&mut child, Duration::from_secs(3)).ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn registered(
    profile: &Path,
    active: impl FnOnce() -> Option<String>,
    probe: impl FnOnce() -> bool,
) -> bool {
    if !profile.is_file() {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(profile) else {
        return false;
    };
    let id = text.trim();
    if id.len() != 36 || Uuid::try_parse(id).is_err() {
        return false;
    }
    active().is_some_and(|lines| {
        lines.lines().any(|line| {
            line.strip_suffix(":wlan0")
                .is_some_and(|uuid| uuid.eq_ignore_ascii_case(id))
        })
    }) && probe()
}

pub(crate) fn available() -> bool {
    registered(Path::new(PROFILE), connections, || {
        TcpStream::connect_timeout(&ADDRESS, Duration::from_millis(500)).is_ok()
    })
}

pub(crate) fn network(args: &[&str]) -> bool {
    matches!(args, ["ls-remote" | "fetch", ..] | ["remote", "prune", ..])
}

pub(crate) fn git_argv(args: &[&str], proxy: bool) -> Vec<OsString> {
    // CapturedCommand forwards argv, not a shell command. Limit the environment
    // change to Git and its helpers, including on the direct retry.
    if !network(args) {
        return std::iter::once("git")
            .chain(args.iter().copied())
            .map(Into::into)
            .collect();
    }
    let bypass = if proxy { "" } else { "*" };
    let mut argv = vec![
        OsString::from("/usr/bin/env"),
        format!("NO_PROXY={bypass}").into(),
        format!("no_proxy={bypass}").into(),
        "git".into(),
    ];
    if proxy {
        for key in ["http.proxy", "http.https://github.com.proxy"] {
            argv.extend(["-c".into(), format!("{key}={PROXY}").into()]);
        }
        // remote.<name>.proxy takes precedence over the HTTP settings. The
        // update commands put the remote after flags (usually after "--").
        let skip = if args[0] == "remote" { 2 } else { 1 };
        if let Some(name) = args[skip..].iter().find(|arg| !arg.starts_with('-')) {
            if name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
            {
                argv.extend(["-c".into(), format!("remote.{name}.proxy={PROXY}").into()]);
            }
        }
    }
    argv.extend(args.iter().map(OsString::from));
    argv
}

// A remote name, URL or ref may itself contain error-like words.
pub(crate) fn http_reason(line: &str) -> Option<&str> {
    line.strip_prefix("fatal: unable to access '")
        .and_then(|line| line.rsplit_once("': ").map(|(_, reason)| reason))
        .or_else(|| line.strip_prefix("error: RPC failed; "))
}

pub(crate) fn proxy_failure(reason: &str) -> bool {
    let reason = reason.strip_prefix("curl 97 ").unwrap_or(reason);
    let reason = reason.to_ascii_lowercase();
    [
        "failed to receive socks",
        "socks5 proxy handshake failed",
        "proxy handshake error",
        "proxy handshake failed",
        "received invalid version in initial socks5 response",
        "failed to connect to 172.20.10.1 port 9876",
        "failed to connect to 172.20.10.1:9876",
        "connection to proxy closed",
        "cannot complete socks5 connection",
        "can't complete socks5 connection",
        "unable to receive initial socks5 response",
    ]
    .iter()
    .any(|prefix| reason.starts_with(prefix))
}

pub(crate) fn retry_direct(output: &str) -> bool {
    output.lines().any(|line| {
        http_reason(line).is_some_and(|reason| {
            proxy_failure(reason)
                || reason.starts_with("Failed to connect to ")
                || reason.starts_with("Recv failure:")
                || reason.starts_with("Send failure:")
                || reason.starts_with("curl 7 ")
                || reason.starts_with("curl 56 ")
        })
    })
}

pub(super) fn capture(
    repository: &Repository<'_>,
    args: &[&str],
    timeout: Duration,
) -> Result<Output, CaptureError> {
    let proxy = network(args) && available();
    let start = Instant::now();
    let run = |via_proxy| {
        CapturedCommand {
            launcher: repository.launcher.into(),
            cwd: repository.directory.into(),
            argv: git_argv(args, via_proxy),
        }
        .capture(timeout.saturating_sub(start.elapsed()), repository.lock)
    };
    let output = run(proxy)?;
    if proxy && !output.status.success() && retry_direct(&String::from_utf8_lossy(&output.stderr)) {
        return run(false);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const ID: &str = "abc11111-2222-4333-8444-555555555555";

    #[test]
    fn only_probe_the_registered_active_wlan0() {
        assert_eq!(PROXY, format!("socks5h://{ADDRESS}"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profile");
        let inactive = || {
            registered(
                &path,
                || panic!("invalid profile"),
                || panic!("unexpected probe"),
            )
        };
        assert!(!inactive());
        for value in ["", "abc", "not-a-uuid", &format!("{ID}\n{ID}")] {
            fs::write(&path, value).unwrap();
            assert!(!inactive());
        }
        fs::write(&path, format!("{}\n", ID.to_uppercase())).unwrap();
        for active in [
            None,
            Some(String::new()),
            Some(format!("{ID}:eth0\n")),
            Some(format!("{ID}:wlan1\n")),
            Some(format!("{ID}:wlan0:extra\n")),
            Some(format!(
                "{ID}:eth0\n66666666-2222-4333-8444-555555555555:wlan0\n"
            )),
        ] {
            assert!(!registered(&path, || active, || panic!("wrong network")));
        }
        for reachable in [true, false] {
            let proxy = registered(
                &path,
                || Some(format!("other:eth0\n{ID}:wlan0\n")),
                || reachable,
            );
            assert_eq!(proxy, reachable);
            let argv = git_argv(&["fetch", "--depth=1", "--", "tuna", "HEAD"], proxy);
            assert_eq!(
                argv.contains(&format!("http.proxy={PROXY}").into()),
                reachable
            );
            assert_eq!(argv.contains(&"no_proxy=*".into()), !reachable);
        }
    }

    #[test]
    fn proxy_is_per_network_command_and_never_written_to_git_config() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap()
            .success());
        let config = root.join(".git/config");
        let before = fs::read(&config).unwrap();
        assert_eq!(
            git_argv(&["rev-parse", "HEAD"], false),
            ["git", "rev-parse", "HEAD"]
        );
        for args in [
            &["ls-remote", "--heads", "origin"][..],
            &[
                "ls-remote",
                "--exit-code",
                "--heads",
                "--",
                "origin",
                "refs/heads/main",
            ],
            &["fetch", "--no-tags", "--", "origin", "refs/heads/main"],
            &["fetch", "--quiet", "origin", "HEAD"],
            &["remote", "prune", "--", "origin"],
        ] {
            assert!(network(args));
            let argv = git_argv(args, true);
            for key in [
                "http.proxy",
                "http.https://github.com.proxy",
                "remote.origin.proxy",
            ] {
                assert!(argv.contains(&format!("{key}={PROXY}").into()));
            }
            assert_eq!(
                &argv[..4],
                ["/usr/bin/env", "NO_PROXY=", "no_proxy=", "git"]
            );
            assert_eq!(&argv[argv.len() - args.len()..], args);
            let output = Command::new(&argv[0])
                .args(&argv[1..argv.len() - args.len()])
                .args([
                    "config",
                    "--get-urlmatch",
                    "http.proxy",
                    "https://github.com/TUNAISGOD/openpilot.git",
                ])
                .current_dir(root)
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), PROXY);
            let direct = git_argv(args, false);
            assert_eq!(
                &direct[..4],
                ["/usr/bin/env", "NO_PROXY=*", "no_proxy=*", "git"]
            );
            assert_eq!(&direct[4..], args);
        }
        assert_eq!(fs::read(config).unwrap(), before);
    }

    #[test]
    fn only_retry_transport_errors_on_a_proxied_request() {
        for reason in [
            "Failed to receive SOCKS response, proxy closed connection",
            "cannot complete SOCKS5 connection to github.com. (5)",
            "Can't complete SOCKS5 connection to github.com. (5)",
            "Failed to connect to github.com port 443 via 172.20.10.1 after 0 ms: Could not connect to server",
            "Failed to connect to 172.20.10.1 port 9876: Connection refused",
            "Recv failure: Connection reset by peer",
        ] {
            assert!(retry_direct(&format!("fatal: unable to access 'https://github.com/a/b': {reason}")));
        }
        assert!(retry_direct(
            "error: RPC failed; curl 97 cannot complete SOCKS5 connection to github.com. (1)"
        ));
        for error in [
            "fatal: Authentication failed for 'https://github.com/a/b'",
            "fatal: unable to access 'https://github.com/a/b': SSL certificate problem: expired",
            "fatal: unable to access 'https://github.com/a/b': The requested URL returned error: 403",
            "fatal: unable to access 'https://x/Failed to connect to y': No authentication method was acceptable.",
            "fatal: cannot lock ref 'refs/remotes/origin/SOCKS5'",
            "fatal: couldn't find remote ref curl 97",
        ] {
            assert!(!retry_direct(error));
        }
    }
}
