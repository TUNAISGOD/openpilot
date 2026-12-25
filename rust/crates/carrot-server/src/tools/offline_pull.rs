//! A manual Git Pull without internet: the Jetson files of the release this
//! checkout already names may be on the comma (`stage_comma_cache.py`). Then
//! only the Git step is skipped. Every Jetson check stays in `jetson_pull`.
use super::{
    context::{Context, Reply},
    jetson_pull,
    pull_progress::COMMA,
    runner::{Completed, Failure},
};
use crate::{git_config::hotspot, json_fields::set, Value};

/// Shown for the comma: its update was neither checked nor staged.
pub(super) const SKIPPED: &str = "skipped";
const START: &str =
    "오프라인(GitHub 연결 불가) · 콤마4에 미리 저장된 젯슨 패키지 검증 후 USB 적용만 진행합니다.";
const REBOOT: &str = "콤마4 · 전에 준비한 업데이트는 젯슨 적용이 끝난 뒤 재부팅하면 적용됩니다.";
const DIVERGED: &str =
    "오프라인 젯슨 적용 안 함 · 이 콤마4의 커밋이 마지막으로 확인한 원격 브랜치에 없습니다.";

/// What curl and OpenSSH report when the server was not reached or the
/// connection broke. A certificate, login or missing repository is not here.
const UNREACHED: [&str; 24] = [
    "Could not resolve host:",
    "Couldn't connect to server",
    "Could not connect to server",
    "Connection refused",
    "Connection timed out",
    "Connection timeout",
    "Connection reset by peer",
    "Operation timed out",
    "Operation too slow",
    "Resolving timed out",
    "SSL connection timeout",
    "Network is unreachable",
    "Network unreachable",
    "No route to host",
    "Empty reply from server",
    "Recv failure:",
    "Send failure:",
    "Failure when receiving data from the peer",
    "transfer closed with",
    "SSL_ERROR_SYSCALL",
    "GnuTLS recv error",
    "The TLS connection was non-properly terminated",
    "Error in the pull function",
    "The requested URL returned error: 5",
];

/// Whether `prepare_pull` failed because the server could not be reached. The
/// URL in the message is not searched, only the reason after it.
pub(super) fn unreachable(output: &str) -> bool {
    output.lines().any(|line| {
        let line = line
            .strip_prefix("Git configuration repair failed: ")
            .unwrap_or(line);
        if let Some(reason) = hotspot::http_reason(line) {
            return hotspot::proxy_failure(reason)
                || UNREACHED.iter().any(|text| reason.contains(text));
        }
        // The limits in git_config for the two commands that use the network.
        let command = ["ls-remote", "fetch"]
            .iter()
            .any(|name| line.starts_with(&format!("Command '['git', '{name}', ")));
        (command && line.contains("]' timed out after "))
            || line.starts_with("ssh: Could not resolve hostname ")
            || (line.starts_with("ssh: connect to host ")
                && UNREACHED.iter().any(|text| line.contains(text)))
    })
}

async fn output(context: &Context, args: &[&str]) -> Option<String> {
    let result = context.git(args, 15, false).await.ok()?;
    (result.code == 0).then(|| result.output.trim().to_owned())
}

/// HEAD, when its Jetson release is stored completely. A partial one is only
/// mentioned in the log: the Git error stays the result.
pub(super) async fn ready(context: &Context) -> Result<Option<String>, Failure> {
    let Some(head) = output(context, &["rev-parse", "HEAD"]).await else {
        return Ok(None);
    };
    let Some((files, any)) = jetson_pull::stored(context, &head).await else {
        return Ok(None);
    };
    if files < 3 {
        if any {
            context.append(&format!(
                "\n오프라인 젯슨 적용 안 함 · 콤마4에 저장된 젯슨 파일이 {files}/3개만 검증되었습니다. PC에서 다시 저장하거나 인터넷 연결 후 시도하세요.\n"
            ))?;
        }
        return Ok(None);
    }
    // Offline the server's branch is unknown, but a commit that was never on
    // it is a Git problem that a lost connection must not hide.
    let known = [
        "--no-replace-objects",
        "merge-base",
        "--is-ancestor",
        "HEAD",
        "@{upstream}",
    ];
    if output(context, &known).await.is_none() {
        context.append(&format!("\n{DIVERGED}\n"))?;
        return Ok(None);
    }
    Ok(Some(head))
}

/// The result before the Jetson step. Nothing of the comma was updated, so
/// nothing is staged and no reboot is asked for. `waiting`: an earlier Pull
/// did stage HEAD and the comma still runs the version before it.
pub(super) fn begin(context: &Context, waiting: bool) -> Result<Reply, Failure> {
    context.append(&format!("\n{START}\n"))?;
    if waiting {
        context.append(&format!("{REBOOT}\n"))?;
    }
    context.pull_progress(COMMA, SKIPPED, 0, None);
    let done = Completed {
        code: 0,
        output: String::new(),
        streams: None,
    };
    let mut reply = context.result(done, Some(("git_result_pull_offline", Value::Null)))?;
    for (key, value) in [
        ("comma_offline", true),
        ("staged", false),
        ("reboot_required", false),
    ] {
        set(&mut reply.value, key, Value::Bool(value))?;
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://github.com/TUNAISGOD/openpilot.git/";

    fn failed(reason: &str) -> bool {
        unreachable(&format!(
            "Checking Git configuration for tuna.\nGit configuration repair failed: {reason}"
        ))
    }

    #[test]
    fn only_an_unreached_server_is_offline() {
        for reason in [
            "Could not resolve host: github.com",
            "Failed to receive SOCKS response, proxy closed connection",
            "cannot complete SOCKS5 connection to github.com. (5)",
            "Failed to connect to 172.20.10.1 port 9876 after 0 ms",
            "Failed to connect to github.com port 443 after 21 ms: Couldn't connect to server",
            "Failed to connect to github.com port 443 after 3 ms: Could not connect to server",
            "Failed to connect to github.com port 443: Connection refused",
            "Failed to connect to github.com port 443: Network is unreachable",
            "Failed to connect to github.com port 443: No route to host",
            "Failed to connect to github.com port 443: Connection timed out",
            "Resolving timed out after 300000 milliseconds",
            "Recv failure: Connection reset by peer",
            "OpenSSL SSL_connect: SSL_ERROR_SYSCALL in connection to github.com:443 ",
            "GnuTLS recv error (-110): The TLS connection was non-properly terminated.",
            "Empty reply from server",
            "The requested URL returned error: 503",
        ] {
            assert!(
                failed(&format!("fatal: unable to access '{URL}': {reason}")),
                "{reason}"
            );
        }
        for output in [
            "Command '['git', 'ls-remote', '--heads', 'tuna']' timed out after 30.0 seconds",
            "Command '['git', 'fetch', '--no-tags', '--', 'tuna', 'refs/heads/TUNA-RUST']' timed out after 180 seconds",
            "error: RPC failed; curl 28 Operation too slow. Less than 1000 bytes/sec transferred the last 60 seconds\nfatal: early EOF",
            "error: RPC failed; curl 97 cannot complete SOCKS5 connection to github.com. (1)",
            "error: RPC failed; HTTP 502 curl 22 The requested URL returned error: 502",
            "ssh: Could not resolve hostname github.com: Temporary failure in name resolution\nfatal: Could not read from remote repository.",
            "ssh: connect to host github.com port 22: Network is unreachable\nfatal: Could not read from remote repository.",
        ] {
            assert!(failed(output), "{output}");
        }
    }

    #[test]
    fn a_git_error_is_never_offline() {
        for output in [
            "",
            "Cannot fast-forward to tuna/TUNA-RUST: local HEAD is ahead, has diverged, or is beyond the shallow history limit. Local HEAD was preserved.",
            "Current Git remote is missing; select the intended repository before retrying.",
            "Select a branch with an upstream before pulling.",
            "Remote branch tuna/refs/heads/TUNA-RUST changed during fetch; retry.",
            "Command '['git', 'rev-parse', '--verify', 'HEAD']' timed out after 15.0 seconds",
            "fatal: Unable to create '/data/openpilot/.git/shallow.lock': File exists.",
            "fatal: 'tuna' does not appear to be a git repository\nfatal: Could not read from remote repository.",
            "fatal: bad object HEAD",
            "error: object file .git/objects/aa/bb is empty",
            "fatal: could not read Username for 'https://github.com': No such device or address",
            "fatal: Authentication failed for 'https://github.com/TUNAISGOD/openpilot.git/'",
            "remote: Repository not found.\nfatal: repository 'https://github.com/a/b.git/' not found",
            "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.",
            "fatal: unable to access 'https://github.com/a/b.git/': The requested URL returned error: 403",
            "fatal: unable to access 'https://github.com/a/b.git/': The requested URL returned error: 429",
            "fatal: unable to access 'https://github.com/a/b.git/': SSL certificate problem: certificate is not yet valid",
            "fatal: unable to access 'https://github.com/a/b.git/': server certificate verification failed. CAfile: none CRLfile: none",
            "fatal: unable to access 'https://github.com/a/b.git/': Could not resolve proxy: proxy.invalid",
            "fatal: unable to access 'https://github.com/a/b.git/': No authentication method was acceptable.",
            "error: RPC failed; curl 97 User was rejected by the SOCKS5 server",
            "fatal: unable to access 'https://github.com/a/b.git/': The requested URL returned error: 407",
            "fatal: cannot lock ref 'refs/remotes/origin/SOCKS5': reference already exists",
            "Remote branch tuna/curl 97 cannot complete SOCKS5 connection is unavailable.",
            // The words are in the URL or a branch name, not in the reason.
            "fatal: unable to access 'https://x/Connection refused/Could not resolve host: /': The requested URL returned error: 404",
            "Remote branch tuna/Connection timed out is unavailable.",
        ] {
            assert!(!failed(output), "{output}");
        }
    }
}
