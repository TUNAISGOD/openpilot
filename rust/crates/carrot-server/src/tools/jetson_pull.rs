//! Optional paired NX4 companion to a manually staged Git Pull.
//! No URLs, commands, keys or destinations are accepted from the web request.
use super::context::Context;
use openpilot_jetlink::{jetson_pick::LS2_SHA, park};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{net::Ipv4Addr, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

const ROOT: &str = "/data/jetson-pull";
const SPEC: &str = "tools/jetlink/nx4_ccnc/jetson-release.json";
const V1: &str = include_str!("../../../../../tools/jetlink/nx4_ccnc/jetson-release.json");
const PARK: &str = "젯슨 보류 · P단 정차 및 주행 보조 해제를 확인한 뒤 Git Pull을 다시 실행하세요.";
const BASE: &str =
    "젯슨 보류 · LS2 Nav v2 A0와 CCNC가 USB에서 준비된 뒤 Git Pull을 다시 실행하세요.";
const FAIL: &str = "젯슨 업데이트 미확인 · 재부팅 전 젯슨 연결과 서비스 상태를 확인하세요.";
const INVALID: &str = "젯슨 보류 · 배포 목록 또는 서명 형식 오류";
const PACKAGE: &str = "젯슨 보류 · 설치 파일 다운로드 또는 SHA-256 검증 실패";
type Check<T> = Result<T, &'static str>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    name: String,
    size: u64,
    sha256: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    target: String,
    serial: i32,
    files: [Asset; 3],
}

pub(super) fn paired() -> bool {
    Path::new(ROOT).join("enabled").is_file()
}

fn parse(raw: &str) -> Check<Release> {
    if !raw.is_ascii() || raw.len() > 2048 || raw.contains(['\r', '\n']) {
        return Err(INVALID);
    }
    let r: Release = serde_json::from_str(raw).map_err(|_| INVALID)?;
    if r.target != "nx4-jetson-grid8-v2" || r.serial < 1 || (r.serial == 1 && raw != V1.trim()) {
        return Err(INVALID);
    }
    let version = r.files[1]
        .name
        .strip_prefix("nx4-parallax-px")
        .and_then(|s| s.strip_suffix(".tar.gz"))
        .ok_or(INVALID)?;
    if !(3..=6).contains(&version.len())
        || !version.bytes().all(|b| b.is_ascii_digit())
        || r.files[0].name != "grid8-timing.tar"
        || r.files[2].name != format!("nx4-noo-px{version}.tar.gz")
    {
        return Err(INVALID);
    }
    for (file, max) in r.files.iter().zip([2, 512, 512]) {
        if file.size == 0
            || file.size > max * 1024 * 1024
            || file.sha256.len() != 64
            || !file
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(INVALID);
        }
    }
    Ok(r)
}

fn reason(message: &str) -> &'static str {
    match message {
        "ERROR space" => "젯슨 저장 공간 부족 · 전송 후 2 GiB 이상이 필요합니다.",
        "ERROR usb" => BASE,
        "ERROR ls2" => BASE,
        "ERROR park" => PARK,
        "ERROR release-key" | "ERROR signature" | "ERROR serial" | "ERROR manifest" => {
            "젯슨이 서명 또는 배포 버전을 승인하지 않았습니다. 이전 버전으로 덮어쓰지 않습니다."
        }
        "ERROR recovery" => "젯슨 복구 실패 · 주행 보조를 사용하지 말고 서비스 상태를 점검하세요.",
        _ => FAIL,
    }
}
fn usb(link: &serde_json::Value) -> Check<Ipv4Addr> {
    let health = &link["telemetry"]["carrot_health"];
    if link["state"] != "ready"
        || link["transport"] != "usb"
        || link["orin_nx4_local"] != true
        || link["orin_nx4_mode"] != "base"
        || link["sha256"] != LS2_SHA
        || link["orin_hello_error"] == true
        || link["severity"] == "error"
        || health["severity"] == "error"
    {
        return Err(BASE);
    }
    health["addresses"]
        .as_array()
        .ok_or(BASE)?
        .iter()
        .filter_map(|e| e["address"].as_str()?.parse::<Ipv4Addr>().ok())
        .find(|ip| matches!(ip.octets(), [192, 168, 60, 2..=254]))
        .ok_or(BASE)
}
fn peer() -> Check<Ipv4Addr> {
    usb(&crate::egpu_library::fresh_jetlink_status())
}

async fn verified(path: &Path, a: &Asset) -> Check<tokio::fs::File> {
    use tokio::io::AsyncSeekExt;
    let mut f = tokio::fs::File::open(path).await.map_err(|_| PACKAGE)?;
    let meta = f.metadata().await.map_err(|_| PACKAGE)?;
    if !meta.is_file() || meta.len() != a.size {
        return Err(PACKAGE);
    }
    let mut h = Sha256::new();
    let mut buf = vec![0; 65536];
    let mut remaining = a.size;
    while remaining > 0 {
        let n = remaining.min(buf.len() as u64) as usize;
        f.read_exact(&mut buf[..n]).await.map_err(|_| PACKAGE)?;
        h.update(&buf[..n]);
        remaining -= n as u64;
    }
    if hex::encode(h.finalize()) != a.sha256 {
        return Err(PACKAGE);
    }
    f.rewind().await.map_err(|_| PACKAGE)?;
    Ok(f)
}

async fn asset(a: &Asset, serial: i32) -> Check<tokio::fs::File> {
    let dir = Path::new(ROOT).join("cache");
    let path = dir.join(&a.sha256);
    if let Ok(f) = verified(&path, a).await {
        return Ok(f);
    }
    // Keep space for the staged comma package and its rollback. Downloads
    // live only for this operation. The operator-seeded cache is read-only.
    let space = rustix::fs::statvfs(&dir).map_err(|_| PACKAGE)?;
    if space.f_bavail.saturating_mul(space.f_frsize) < a.size + (1 << 30) {
        return Err("콤마4 저장 공간 부족 · 다운로드 후 1 GiB 이상이 필요합니다.");
    }
    let tmp = dir.join("download.part");
    let url = format!(
        "https://github.com/TUNAISGOD/openpilot/releases/download/nx4-jetson-{serial}/{}",
        a.name
    );
    let status = Command::new("/usr/bin/curl")
        .kill_on_drop(true)
        .args([
            "-q",
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            "240",
            "--max-filesize",
            &a.size.to_string(),
            "-o",
        ])
        .arg(&tmp)
        .arg(url)
        .status()
        .await
        .map_err(|_| PACKAGE)?;
    if !status.success() {
        return Err(PACKAGE);
    }
    let file = verified(&tmp, a).await?;
    tokio::fs::remove_file(tmp).await.map_err(|_| PACKAGE)?;
    Ok(file)
}

async fn line(reader: &mut (impl tokio::io::AsyncRead + Unpin)) -> Check<String> {
    let mut line = String::new();
    for _ in 0..128 {
        match reader.read_u8().await.map_err(|_| FAIL)? {
            b'\n' => return Ok(line),
            b @ 32..=126 => line.push(b as char),
            _ => return Err(FAIL),
        }
    }
    Err(FAIL)
}

async fn install(ctx: &Context, raw: &str, sig: &str, r: Release) -> Check<&'static str> {
    let ip = peer()?;
    let mut files = Vec::new();
    // Probe before downloading. A missing local cache on an up-to-date pair is normal.
    for attempt in 0..2 {
        if peer()? != ip {
            return Err(BASE);
        }
        let mut child = Command::new("/usr/bin/ssh")
            .kill_on_drop(true)
            .args([
                "-F",
                "/dev/null",
                "-T",
                "-b",
                "192.168.60.1",
                "-oBatchMode=yes",
                "-oIdentitiesOnly=yes",
                "-oIdentityAgent=none",
                "-oStrictHostKeyChecking=yes",
                "-oHostKeyAlias=nx4-jetson",
                "-oGlobalKnownHostsFile=/dev/null",
                "-oUserKnownHostsFile=/data/jetson-pull/known_hosts",
                "-oConnectTimeout=6",
                "-oServerAliveInterval=3",
                "-oServerAliveCountMax=2",
                "-i",
                "/data/jetson-pull/id_ed25519",
            ])
            .arg(format!("jetlink@{ip}"))
            .arg(if r.serial == 1 {
                "nx4-pull-v1"
            } else {
                "nx4-pull-v2"
            })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|_| FAIL)?;
        let mut tx = child.stdin.take().ok_or(FAIL)?;
        let mut rx = BufReader::new(child.stdout.take().ok_or(FAIL)?);
        if r.serial > 1 {
            tx.write_all(format!("{raw}\n{sig}\n").as_bytes())
                .await
                .map_err(|_| FAIL)?;
        }
        let first = timeout(Duration::from_secs(60), line(&mut rx))
            .await
            .map_err(|_| FAIL)??;
        if first == "ALREADY" && child.wait().await.map_err(|_| FAIL)?.success() {
            return Ok("젯슨은 이미 최신 버전입니다.");
        }
        if first != "READY" {
            return Err(reason(&first));
        }
        if attempt == 0 {
            drop(tx);
            timeout(Duration::from_secs(10), child.wait())
                .await
                .map_err(|_| FAIL)?
                .map_err(|_| FAIL)?;
            for a in &r.files {
                ctx.append(&format!("Jetson · {} 검증 중\n", a.name))
                    .map_err(|_| FAIL)?;
                files.push(asset(a, r.serial).await?);
            }
            continue;
        }
        ctx.append("Jetson · USB 전송 및 설치 중, P단과 전원을 유지하세요.\n")
            .map_err(|_| FAIL)?;
        for (f, a) in files.iter_mut().zip(&r.files) {
            if tokio::io::copy(&mut f.take(a.size), &mut tx)
                .await
                .map_err(|_| FAIL)?
                != a.size
            {
                return Err(FAIL);
            }
        }
        let mut held: Option<tokio::net::UnixStream> = None;
        loop {
            match timeout(Duration::from_secs(90), line(&mut rx))
                .await
                .map_err(|_| FAIL)??
                .as_str()
            {
                "PARKED?" => {
                    if let Some(lease) = &held {
                        if !matches!(lease.try_read(&mut [0]), Err(e) if e.kind()==std::io::ErrorKind::WouldBlock)
                        {
                            return Err(FAIL);
                        }
                    } else {
                        let link = crate::egpu_library::fresh_jetlink_status();
                        if usb(&link)? != ip {
                            return Err(BASE);
                        }
                        let generation = openpilot_jetlink::rpc::generation(
                            link["generation"].as_str().ok_or(BASE)?,
                        )
                        .map_err(|_| BASE)?;
                        let mut lease = tokio::net::UnixStream::connect(
                            openpilot_jetlink::owner::maintenance::SOCKET,
                        )
                        .await
                        .map_err(|_| BASE)?;
                        lease.write_all(&generation).await.map_err(|_| FAIL)?;
                        if timeout(Duration::from_secs(2), lease.read_u8())
                            .await
                            .map_err(|_| FAIL)?
                            .map_err(|_| FAIL)?
                            != b'H'
                        {
                            return Err(FAIL);
                        }
                        held = Some(lease);
                    }
                    if !park::maintenance_parked() {
                        return Err(PARK);
                    }
                    tx.write_all(b"PARKED\n").await.map_err(|_| FAIL)?;
                }
                "ALREADY" if held.is_none() => {
                    drop(tx);
                    if child.wait().await.map_err(|_| FAIL)?.success() {
                        return Ok("젯슨은 이미 최신 버전입니다.");
                    }
                    return Err(FAIL);
                }
                "UPDATED" if held.is_some() => {
                    drop(tx);
                    if !child.wait().await.map_err(|_| FAIL)?.success() {
                        return Err(FAIL);
                    }
                    drop(held);
                    // The pre-stop snapshot is accepted for three seconds.
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    for _ in 0..45 {
                        if peer().is_ok() {
                            return Ok("젯슨 업데이트 완료 · LS2 및 CCNC 연결을 확인했습니다.");
                        }
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    return Err(FAIL);
                }
                other => return Err(reason(other)),
            }
        }
    }
    Err(FAIL)
}

pub(super) async fn run(ctx: &Context, target: &str) -> Check<&'static str> {
    if !park::maintenance_parked() {
        return Err(PARK);
    }
    if target.len() != 40
        || !target
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(INVALID);
    }
    let branch = ctx
        .git(&["branch", "--show-current"], 10, false)
        .await
        .map_err(|_| INVALID)?;
    if branch.code != 0 || branch.output.trim() != "TUNA-RUST" {
        return Err(INVALID);
    }
    let read = |suffix: &'static str| async move {
        let result = ctx
            .git(&["show", &format!("{target}:{SPEC}{suffix}")], 15, false)
            .await
            .map_err(|_| INVALID)?;
        if result.code != 0 {
            return Err(INVALID);
        }
        Ok(result.output.trim_end().to_string())
    };
    let raw = read("").await?;
    let release = parse(&raw)?;
    let mut sig = String::new();
    if release.serial > 1 {
        sig = read(".sig").await?;
        if sig.len() != 128
            || !sig
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(INVALID);
        }
    }
    let work = timeout(Duration::from_secs(1200), install(ctx, &raw, &sig, release));
    tokio::pin!(work);
    loop {
        if *ctx.runner.stopped.borrow() || !park::maintenance_parked() {
            return Err(PARK);
        }
        tokio::select! {
            result=&mut work=>return result.map_err(|_|FAIL)?,
            _=tokio::time::sleep(Duration::from_millis(100))=>{}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn paired_release_rejects_substitutions_and_unsafe_paths() {
        let v1 = V1.trim();
        assert_eq!(parse(v1).unwrap().serial, 1);
        assert!(parse(&v1.replace("81920", "128")).is_err());
        let v2 = v1.replace("\"serial\":1", "\"serial\":2");
        assert_eq!(parse(&v2).unwrap().serial, 2);
        for b in [
            v2.replace("81920", "0"),
            v2.replace("81920", "2097153"),
            v2.replace("grid8-timing.tar", "../grid8-timing.tar"),
            v2.replace("parallax-px420", "parallax-px421"),
            v2.replace("nx4-jetson-grid8-v2", "other"),
            v2.replace("px420", "px4/0"),
            format!("{v2}\n"),
        ] {
            assert!(parse(&b).is_err())
        }
    }
    #[test]
    fn requires_ccnc_ls2_and_usb_endpoint() {
        let good = json!({"state":"ready","transport":"usb","orin_nx4_local":true,"orin_nx4_mode":"base","sha256":LS2_SHA,"telemetry":{"carrot_health":{"addresses":[{"address":"10.1.2.3"},{"address":"192.168.60.34"}]}}});
        assert_eq!(usb(&good).unwrap().octets(), [192, 168, 60, 34]);
        for k in [
            "state",
            "transport",
            "orin_nx4_local",
            "orin_nx4_mode",
            "sha256",
            "telemetry",
        ] {
            let mut bad = good.clone();
            bad[k] = serde_json::Value::Null;
            assert!(usb(&bad).is_err());
        }
        for address in [
            "192.168.60.1",
            "192.168.60.255",
            "-oProxyCommand",
            "10.0.0.1",
        ] {
            let mut bad = good.clone();
            bad["telemetry"]["carrot_health"]["addresses"][1]["address"] = json!(address);
            assert!(usb(&bad).is_err());
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn checks_bytes_length_digest_and_response_framing() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tools/jetson_pull.rs");
        let path = path.as_path();
        let data = std::fs::read(path).unwrap();
        let mut a = Asset {
            name: String::new(),
            size: data.len() as u64,
            sha256: hex::encode(Sha256::digest(&data)),
        };
        assert!(verified(path, &a).await.is_ok());
        a.size += 1;
        assert!(verified(path, &a).await.is_err());
        a.size -= 1;
        a.sha256 = "0".repeat(64);
        assert!(verified(path, &a).await.is_err());
        let mut b = &b"READY\nPARKED?\nUPDATED\n"[..];
        for expected in ["READY", "PARKED?", "UPDATED"] {
            assert_eq!(line(&mut b).await.unwrap(), expected)
        }
        assert!(line(&mut b).await.is_err());
        assert!(line(&mut &[65u8; 129][..]).await.is_err());
    }
}
