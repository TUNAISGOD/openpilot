//! Optional paired NX4 companion to a manually staged Git Pull.
//! No URLs, commands, keys or destinations are accepted from the web request.
use super::{
    context::Context,
    pull_progress::{observe, scaled, JETSON},
};
use openpilot_jetlink::{jetson_pick, park::r2};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    net::Ipv4Addr,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

const ROOT: &str = "/data/jetson-pull";
const SPEC: &str = "tools/jetlink/nx4_ccnc/jetson-release.json";
// The original unsigned set is immutable even when SPEC advances to a signed release.
const V1: &str =
    include_str!("../../../../../tools/jetlink/nx4_ccnc/pull_update/initial-release.json");
const PARK: &str =
    "젯슨 보류 · P단 정차, 주행 보조 해제 및 JetlinkMode 0를 확인한 뒤 Git Pull을 다시 실행하세요.";
const PARK_DOWNLOADED: &str =
    "젯슨 파일 다운로드·검증 완료 · 설치 보류. P단 정차와 주행 보조 해제 후 이어하기 / 재시도를 누르세요.";
const NEEDS_DOWNLOAD: &str = "NEEDS_DOWNLOAD";
const BASE: &str =
    "젯슨 보류 · 검증된 기존 모델과 CCNC가 USB에서 준비된 뒤 Git Pull을 다시 실행하세요.";
const NEED_LS2: &str =
    "젯슨 설치 보류 · P단 정차 중 LS2 Nav v2 A0로 변경하고 CCNC 연결 후 다시 시도하세요.";
const FAIL: &str = "젯슨 업데이트 미확인 · 재부팅 전 젯슨 연결과 서비스 상태를 확인하세요.";
const INVALID: &str = "젯슨 보류 · 배포 목록 또는 서명 형식 오류";
const PACKAGE: &str = "젯슨 보류 · 설치 파일 다운로드 또는 SHA-256 검증 실패";
type Check<T> = Result<T, &'static str>;
type Outcome = (&'static str, &'static str);
const CURRENT: Outcome = ("current", "젯슨은 이미 최신 버전입니다.");

fn failure(message: &'static str, updated: bool) -> Outcome {
    // Once the receiver has committed, losing Park or USB cannot defer that install.
    if updated {
        return ("unknown", FAIL);
    }
    match message {
        PARK | PARK_DOWNLOADED | BASE | NEED_LS2 => ("deferred", message),
        _ => ("failed", message),
    }
}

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

/// First serial and exact part sizes of an r2 release.
fn r2_parts(version: &str) -> Option<(i32, [u64; 2])> {
    match version {
        "42102" => Some((3, [395_003_414; 2])),
        // The second part ends with the 3,276,662-byte PX V4.2.9 weights.
        "42902" => Some((4, [395_003_414, 398_280_076])),
        _ => None,
    }
}

fn signed_r2(r: &Release) -> bool {
    r.files[1]
        .name
        .strip_prefix("nx4-parallax-px")
        .and_then(|s| s.strip_suffix(".tar.gz"))
        .and_then(r2_parts)
        .is_some_and(|(serial, _)| r.serial >= serial)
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
    // These retain the paired v2 receiver's three-slot envelope. The last
    // two assets are ordered halves of one plan, never standalone archives.
    if let Some((serial, sizes)) = r2_parts(version) {
        if r.serial < serial || [r.files[1].size, r.files[2].size] != sizes {
            return Err(INVALID);
        }
    }
    if version == "421" {
        // The deployed receiver requires matching suffixes. Only standalone
        // Parallax changes, even if a different NOO archive was signed.
        let initial: Release = serde_json::from_str(V1).map_err(|_| INVALID)?;
        if r.files[2].size != initial.files[2].size || r.files[2].sha256 != initial.files[2].sha256
        {
            return Err(INVALID);
        }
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
fn usb(link: &serde_json::Value, signed_r2: bool) -> Check<(r2::Baseline, Ipv4Addr)> {
    let baseline = r2::verified(link, false).ok_or(BASE)?;
    // Only r2 releases handle a live PX baseline (including retired split NOO).
    // Earlier upgrades still require an active LS2 session.
    if !signed_r2 && baseline.id != jetson_pick::LS2_ID {
        return Err(BASE);
    }
    Ok((baseline, usb_ip(link)?))
}

fn usb_ip(link: &serde_json::Value) -> Check<Ipv4Addr> {
    link["telemetry"]["carrot_health"]["addresses"]
        .as_array()
        .ok_or(BASE)?
        .iter()
        .filter_map(|e| e["address"].as_str()?.parse::<Ipv4Addr>().ok())
        .find(|ip| matches!(ip.octets(), [192, 168, 60, 2..=254]))
        .ok_or(BASE)
}

fn peer(signed_r2: bool, probe: bool) -> Check<(r2::Baseline, Ipv4Addr)> {
    if !r2::parked() {
        return Err(PARK);
    }
    let link = crate::egpu_library::fresh_jetlink_status();
    if signed_r2 && probe && link["orin_nx4_mode"] == jetson_pick::R2_ID {
        return Ok((r2::live_r2_probe(&link).ok_or(BASE)?, usb_ip(&link)?));
    }
    let session = usb(&link, signed_r2)?;
    if r2::live() != Some(session.0) {
        return Err(BASE);
    }
    Ok(session)
}

fn after_install(original: r2::Baseline, signed_r2: bool) -> r2::Baseline {
    if signed_r2 && original.id == jetson_pick::NOO_V8_ID {
        r2::Baseline {
            id: jetson_pick::LS2_ID,
            ..original
        }
    } else {
        original
    }
}

async fn verified(path: &Path, a: &Asset) -> Check<tokio::fs::File> {
    use tokio::io::AsyncSeekExt;
    let mut f = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .await
        .map_err(|_| PACKAGE)?;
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

async fn partial_size(tmp: &Path, size: u64) -> Check<u64> {
    match tokio::fs::symlink_metadata(tmp).await {
        Ok(m) if m.is_file() && m.nlink() == 1 && m.len() <= size => Ok(m.len()),
        Ok(_) => tokio::fs::remove_file(tmp)
            .await
            .map(|()| 0)
            .map_err(|_| PACKAGE),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(_) => Err(PACKAGE),
    }
}

async fn cache_verified(tmp: &Path, path: &Path, file: &tokio::fs::File) -> Check<()> {
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .await
        .map_err(|_| PACKAGE)?;
    tokio::fs::rename(tmp, path).await.map_err(|_| PACKAGE)
}

async fn download_status(
    command: &mut Command,
    path: &Path,
    mut stopped: tokio::sync::watch::Receiver<bool>,
    progress: impl FnMut(u64),
) -> Check<std::process::ExitStatus> {
    if *stopped.borrow_and_update() {
        return Err(PACKAGE);
    }
    command.kill_on_drop(true);
    tokio::select! {
        biased;
        _ = stopped.changed() => Err(PACKAGE),
        result = observe(path, command.status(), progress) => result.map_err(|_| PACKAGE),
    }
}

async fn asset(
    ctx: &Context,
    a: &Asset,
    serial: i32,
    prepared: u64,
    total: u64,
) -> Check<tokio::fs::File> {
    let dir = Path::new(ROOT).join("cache");
    let path = dir.join(&a.sha256);
    let start = 5 + scaled(prepared, total, 50);
    let end = 5 + scaled(prepared + a.size, total, 50);
    ctx.pull_progress(JETSON, "verifying", start, None);
    if let Ok(f) = verified(&path, a).await {
        ctx.pull_progress(JETSON, "verifying", end, None);
        return Ok(f);
    }
    // A previous pull may have stopped between the last byte and the rename.
    let tmp = dir.join(format!("{}.part", a.sha256));
    let mut existing = partial_size(&tmp, a.size).await?;
    if existing == a.size {
        if let Ok(file) = verified(&tmp, a).await {
            cache_verified(&tmp, &path, &file).await?;
            ctx.pull_progress(JETSON, "verifying", end, None);
            return Ok(file);
        }
        tokio::fs::remove_file(&tmp).await.map_err(|_| PACKAGE)?;
        existing = 0;
    }
    let space = rustix::fs::statvfs(&dir).map_err(|_| PACKAGE)?;
    let needed = a.size.saturating_sub(existing) + (1 << 30);
    if space.f_bavail.saturating_mul(space.f_frsize) < needed {
        return Err("콤마4 저장 공간 부족 · 다운로드 후 1 GiB 이상이 필요합니다.");
    }
    let url = format!(
        "https://github.com/TUNAISGOD/openpilot/releases/download/nx4-jetson-{serial}/{}",
        a.name
    );
    loop {
        let resume = existing > 0;
        let progress = |bytes| {
            let percent = start + scaled(bytes, a.size, (end - start) * 9 / 10);
            ctx.pull_progress(JETSON, "downloading", percent, Some((bytes, a.size)));
        };
        progress(existing);
        let mut curl = Command::new("/usr/bin/curl");
        curl.args([
            "-q",
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--speed-time",
            "60",
            "--speed-limit",
            "10240",
            "--max-time",
            "600",
            "--max-filesize",
            &a.size.to_string(),
        ]);
        if resume {
            curl.args(["-C", "-"]);
        }
        curl.arg("-o").arg(&tmp).arg(&url);
        let status = download_status(&mut curl, &tmp, ctx.runner.stopped.clone(), progress).await?;
        if status.success() {
            break;
        }
        let code = status.code();
        // Retry from zero only when the server refuses to resume the transfer.
        if resume && matches!(code, Some(33 | 36)) {
            tokio::fs::remove_file(&tmp).await.map_err(|_| PACKAGE)?;
            existing = 0;
            continue;
        }
        let detail = code.map_or_else(|| "signal".to_string(), |c| c.to_string());
        let _ = ctx.append(&format!(
            "Jetson · {} 다운로드 실패(curl 종료 {detail}), 다음 재시도 시 이어받기\n",
            a.name
        ));
        return Err(PACKAGE);
    }
    ctx.pull_progress(JETSON, "verifying", start + (end - start) * 9 / 10, None);
    let Ok(file) = verified(&tmp, a).await else {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(PACKAGE);
    };
    cache_verified(&tmp, &path, &file).await?;
    ctx.pull_progress(JETSON, "verifying", end, None);
    Ok(file)
}

async fn prune_cache(dir: &Path, keep: &[Asset]) {
    if !tokio::fs::symlink_metadata(dir)
        .await
        .is_ok_and(|m| m.is_dir())
    {
        return;
    }
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let sha = name.strip_suffix(".part").unwrap_or(name);
        let owned = name == "download.part"
            || (sha.len() == 64
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        if owned && !keep.iter().any(|a| a.sha256 == sha) {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

async fn prepare_all(ctx: &Context, r: &Release) -> Check<Vec<tokio::fs::File>> {
    let dir = Path::new(ROOT).join("cache");
    tokio::fs::create_dir_all(&dir).await.map_err(|_| PACKAGE)?;
    if !tokio::fs::symlink_metadata(&dir)
        .await
        .is_ok_and(|m| m.is_dir())
    {
        return Err(PACKAGE);
    }
    prune_cache(&dir, &r.files).await;
    let total = r.files.iter().map(|a| a.size).sum::<u64>();
    let mut prepared = 0;
    let mut files = Vec::with_capacity(r.files.len());
    for a in &r.files {
        if *ctx.runner.stopped.borrow() {
            return Err(PACKAGE);
        }
        ctx.append(&format!("Jetson · {} 다운로드/검증 중\n", a.name))
            .map_err(|_| FAIL)?;
        files.push(asset(ctx, a, r.serial, prepared, total).await?);
        prepared += a.size;
    }
    Ok(files)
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

#[derive(Clone, Copy)]
enum Source<'a> {
    Pull(&'a Context),
    Parked(&'a Path, &'a str),
}

async fn install(
    source: Source<'_>,
    raw: &str,
    sig: &str,
    r: &Release,
    prepared_files: Option<&mut Vec<tokio::fs::File>>,
    entered_hold: &mut bool,
    updated: &mut bool,
) -> Check<Outcome> {
    let _lock = r2::operation_lock().map_err(|_| FAIL)?;
    let signed_r2 = signed_r2(r);
    let probe = matches!(source, Source::Pull(_)) && prepared_files.is_none();
    let (original, ip) = peer(signed_r2, probe)?;
    if let Source::Parked(_, expected) = source {
        if !signed_r2 || original.id != expected {
            return Err(BASE);
        }
    }
    let progress = |phase: &str, percent| {
        if let Source::Pull(ctx) = source {
            ctx.pull_progress(JETSON, phase, percent, None);
        }
    };
    let unchanged = || {
        if peer(signed_r2, probe)? != (original, ip) {
            return Err(BASE);
        }
        Ok(())
    };
    let total = r.files.iter().map(|a| a.size).sum::<u64>();
    let mut local_files = Vec::new();
    let files = prepared_files.unwrap_or(&mut local_files);
    let start_attempt = if files.len() == r.files.len() { 1 } else { 0 };
    // Probe before downloading. A missing local cache on an up-to-date pair is normal.
    for attempt in start_attempt..2 {
        unchanged()?;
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
            unchanged()?;
            return Ok(CURRENT);
        }
        if first != "READY" {
            return Err(reason(&first));
        }
        // Public r2 may confirm ALREADY, never transfer bytes or enter HOLD.
        if attempt == 0 || original.id == jetson_pick::R2_ID {
            drop(tx);
            timeout(Duration::from_secs(10), child.wait())
                .await
                .map_err(|_| FAIL)?
                .map_err(|_| FAIL)?;
            if original.id == jetson_pick::R2_ID {
                return Err(NEED_LS2);
            }
            match source {
                Source::Pull(_) => return Err(NEEDS_DOWNLOAD),
                Source::Parked(folder, _) => {
                    for a in &r.files {
                        files.push(verified(&folder.join(&a.name), a).await?);
                    }
                }
            }
            continue;
        }
        if let Source::Pull(ctx) = source {
            ctx.append("Jetson · USB 전송 및 설치 중, P단과 전원을 유지하세요.\n")
                .map_err(|_| FAIL)?;
        }
        let mut sent = 0;
        if let Source::Pull(ctx) = source {
            ctx.pull_progress(JETSON, "transferring", 55, Some((0, total)));
        }
        for (f, a) in files.iter_mut().zip(&r.files) {
            let mut remaining = a.size;
            while remaining > 0 {
                unchanged()?;
                let chunk = remaining.min(2 * 1024 * 1024);
                if tokio::io::copy(&mut (&mut *f).take(chunk), &mut tx)
                    .await
                    .map_err(|_| FAIL)?
                    != chunk
                {
                    return Err(FAIL);
                }
                remaining -= chunk;
                sent += chunk;
                if let Source::Pull(ctx) = source {
                    ctx.pull_progress(
                        JETSON,
                        "transferring",
                        55 + scaled(sent, total, 30),
                        Some((sent, total)),
                    );
                }
            }
        }
        progress("verifying", 85);
        let mut held: Option<tokio::net::UnixStream> = None;
        loop {
            match timeout(Duration::from_secs(90), line(&mut rx))
                .await
                .map_err(|_| FAIL)??
                .as_str()
            {
                "PARKED?" => {
                    let first_check = held.is_none();
                    if let Some(lease) = &held {
                        if !matches!(lease.try_read(&mut [0]), Err(e) if e.kind()==std::io::ErrorKind::WouldBlock)
                        {
                            return Err(FAIL);
                        }
                    } else {
                        unchanged()?;
                        let generation = original.generation;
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
                        *entered_hold = true;
                    }
                    if !r2::parked() {
                        return Err(PARK);
                    }
                    tx.write_all(b"PARKED\n").await.map_err(|_| FAIL)?;
                    if first_check {
                        progress("installing", 88);
                    }
                }
                "ALREADY" if held.is_none() => {
                    drop(tx);
                    if child.wait().await.map_err(|_| FAIL)?.success() {
                        unchanged()?;
                        return Ok(CURRENT);
                    }
                    return Err(FAIL);
                }
                "UPDATED" if held.is_some() => {
                    *updated = true;
                    drop(tx);
                    progress("reconnecting", 95);
                    if !child.wait().await.map_err(|_| FAIL)?.success() {
                        return Err(FAIL);
                    }
                    drop(held);
                    // The pre-stop snapshot is accepted for three seconds.
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    for _ in 0..90 {
                        let state = crate::egpu_library::fresh_jetlink_status();
                        if after_install(original, signed_r2).restored(&state)
                            && usb(&state, signed_r2).is_ok()
                            && r2::live() == r2::verified(&state, false)
                            && (!signed_r2
                                || jetson_pick::grid8_blocked_reason(
                                    &state,
                                    r2::parked(),
                                    jetson_pick::R2_ID,
                                )
                                .is_none())
                        {
                            let message = if original.id == jetson_pick::NOO_V8_ID {
                                "젯슨 업데이트 완료 · LS2와 CCNC 연결을 확인했습니다. r2는 주차 중 모델 선택에서 직접 선택하세요."
                            } else {
                                "젯슨 업데이트 완료 · 기존 모델 및 CCNC의 새 USB 연결을 확인했습니다."
                            };
                            return Ok(("done", message));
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

pub(super) async fn run(
    ctx: &Context,
    target: &str,
    started_parked: bool,
) -> Result<Outcome, Outcome> {
    let mut updated = false;
    let result = run_checked(ctx, target, started_parked, &mut updated).await;
    result.map_err(|message| failure(message, updated))
}

fn installation_allowed(started_parked: bool, parked_now: bool) -> bool {
    started_parked && parked_now
}

async fn run_checked(
    ctx: &Context,
    target: &str,
    started_parked: bool,
    updated: &mut bool,
) -> Check<Outcome> {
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
    // Phase A: If parked, probe first to avoid downloading when already current.
    // While driving (or if JetlinkMode != 0 is checked first), never touch USB.
    let (parked, start_reason) = r2::park_status();
    if start_reason == r2::MODE_BLOCKED {
        let _ = ctx.append("Jetson 보류 사유: JetlinkMode!=0\n");
        return Err(PARK);
    }
    let mut entered_hold = false;
    if installation_allowed(started_parked, parked) {
        match supervise(
            Source::Pull(ctx),
            &raw,
            &sig,
            &release,
            None,
            &mut entered_hold,
            updated,
        )
        .await
        {
            Ok(outcome) => {
                prune_cache(&Path::new(ROOT).join("cache"), &[]).await;
                return Ok(outcome);
            }
            Err(NEEDS_DOWNLOAD) => {}
            Err(PARK) if !*ctx.runner.stopped.borrow() => {
                let (_, reason) = r2::park_status();
                let _ = ctx.append(&format!(
                    "Jetson · 확인 중 정차 조건 해제({reason}) — 파일 다운로드·검증만 먼저 진행합니다.\n"
                ));
            }
            Err(err) => return Err(err),
        }
    } else {
        let _ = ctx.append(&format!(
            "Jetson · 정차 조건 미충족(시작 시 정차: {started_parked}, 현재: {start_reason}) — 파일 다운로드·검증만 먼저 진행합니다.\n"
        ));
    }
    // Phase A download runs outside the 100 ms park-cancel loop so moving or
    // single-wheel speed jitter never aborts HTTPS downloads.
    let mut files = prepare_all(ctx, &release).await?;
    // Never auto-start USB transfer/service restart for a Pull started while driving.
    let (parked_now, reason_now) = r2::park_status();
    if !installation_allowed(started_parked, parked_now) {
        let _ = ctx.append(&format!(
            "Jetson · 다운로드·검증 완료, 수동 정차 설치 대기(시작 시 정차: {started_parked}, 현재: {reason_now})\n"
        ));
        return Err(PARK_DOWNLOADED);
    }
    // Phase B: USB transfer, GPU probe, service restart remain strictly parked-only.
    let result = supervise(
        Source::Pull(ctx),
        &raw,
        &sig,
        &release,
        Some(&mut files),
        &mut entered_hold,
        updated,
    )
    .await;
    match &result {
        Ok(_) => prune_cache(&Path::new(ROOT).join("cache"), &[]).await,
        Err(PARK) if !*updated && !entered_hold => {
            let (_, reason) = r2::park_status();
            let _ = ctx.append(&format!("Jetson 보류 사유: {reason}\n"));
            return Err(PARK_DOWNLOADED);
        }
        Err(PARK) if !*updated && entered_hold => {
            let (_, reason) = r2::park_status();
            let _ = ctx.append(&format!("Jetson 보류 사유(유지 잠금 진입 후): {reason}\n"));
        }
        _ => {}
    }
    result
}

async fn supervise(
    source: Source<'_>,
    raw: &str,
    sig: &str,
    release: &Release,
    files: Option<&mut Vec<tokio::fs::File>>,
    entered_hold: &mut bool,
    updated: &mut bool,
) -> Check<Outcome> {
    let stopped = || matches!(source, Source::Pull(ctx) if *ctx.runner.stopped.borrow());
    let work = timeout(
        Duration::from_secs(1200),
        install(source, raw, sig, release, files, entered_hold, updated),
    );
    tokio::pin!(work);
    loop {
        if stopped() || !r2::parked() {
            return Err(PARK);
        }
        tokio::select! {
            result=&mut work=>return result.map_err(|_|FAIL)?,
            _=tokio::time::sleep(Duration::from_millis(100))=>{}
        }
    }
}

// Explicit local example only. No Git target, web endpoint, fallback download
// or receipt override. The paired receiver verifies the signature before READY.
pub async fn install_parked_r2(folder: &Path, expected: &str) -> Check<Outcome> {
    if !paired() || !r2::parked() {
        return Err(PARK);
    }
    let raw = std::fs::read_to_string(folder.join("jetson-release.json")).map_err(|_| INVALID)?;
    let sig =
        std::fs::read_to_string(folder.join("jetson-release.json.sig")).map_err(|_| INVALID)?;
    let sig = sig.trim_end();
    let release = parse(&raw)?;
    if sig.len() != 128
        || !sig
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(INVALID);
    }
    let mut updated = false;
    let mut entered_hold = false;
    let result = supervise(
        Source::Parked(folder, expected),
        &raw,
        sig,
        &release,
        None,
        &mut entered_hold,
        &mut updated,
    )
    .await;
    result.map_err(|e| failure(e, updated).1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[tokio::test(flavor = "current_thread")]
    async fn shutdown_interrupts_download_and_keeps_partial_bytes() {
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.part");
        std::fs::write(&path, b"partial").unwrap();
        let mut command = Command::new("/bin/sleep");
        command.arg("60");
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            stop.send_replace(true);
        };
        let download = download_status(&mut command, &path, stopped.clone(), |_| {});
        let (result, ()) = tokio::join!(timeout(Duration::from_secs(2), download), cancel);
        assert_eq!(result.unwrap(), Err(PACKAGE));
        assert_eq!(std::fs::read(&path).unwrap(), b"partial");
        let mut never = Command::new("/bin/true");
        assert_eq!(
            download_status(&mut never, &path, stopped, |_| {}).await,
            Err(PACKAGE)
        );
    }

    #[test]
    fn driving_pull_cannot_auto_install_even_after_parking() {
        assert!(!installation_allowed(false, true));
        assert!(!installation_allowed(false, false));
        assert!(!installation_allowed(true, false));
        assert!(installation_allowed(true, true));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cache_reuses_verified_handle_rejects_links_and_only_prunes_owned_files() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = b"ready";
        let asset = Asset {
            name: "fixture".into(),
            size: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(bytes)),
        };
        let path = dir.path().join(&asset.sha256);
        let tmp = path.with_extension("part");
        let other = dir.path().join("keep");
        std::fs::write(&other, bytes).unwrap();
        std::os::unix::fs::symlink(&other, &tmp).unwrap();
        assert!(verified(&tmp, &asset).await.is_err());
        assert_eq!(partial_size(&tmp, asset.size).await.unwrap(), 0);
        assert!(!tmp.is_symlink());
        std::fs::write(&tmp, b"oversized").unwrap();
        assert_eq!(partial_size(&tmp, asset.size).await.unwrap(), 0);
        std::fs::write(&tmp, &bytes[..2]).unwrap();
        assert_eq!(partial_size(&tmp, asset.size).await.unwrap(), 2);
        let stale = dir.path().join(format!("{}.part", "f".repeat(64)));
        std::fs::write(&stale, bytes).unwrap();
        prune_cache(dir.path(), std::slice::from_ref(&asset)).await;
        assert!(!stale.exists() && tmp.exists());
        std::fs::write(&tmp, bytes).unwrap();
        let mut file = verified(&tmp, &asset).await.unwrap();
        cache_verified(&tmp, &path, &file).await.unwrap();
        assert!(!tmp.exists() && path.exists());
        let mut data = Vec::new();
        file.read_to_end(&mut data).await.unwrap();
        assert_eq!(data, bytes);
        prune_cache(dir.path(), &[]).await;
        assert!(!path.exists());
        assert_eq!(std::fs::read(&other).unwrap(), bytes);
    }

    #[test]
    fn distinguishes_prerequisites_from_transfer_or_install_errors() {
        for issue in [
            PARK,
            PARK_DOWNLOADED,
            BASE,
            reason("ERROR park"),
            reason("ERROR usb"),
        ] {
            assert_eq!(failure(issue, false), ("deferred", issue));
        }
        for issue in [
            PACKAGE,
            INVALID,
            FAIL,
            reason("ERROR signature"),
            reason("ERROR recovery"),
        ] {
            assert_eq!(failure(issue, false), ("failed", issue));
        }
    }

    #[test]
    fn losing_park_after_updated_is_unconfirmed_instead_of_deferred() {
        for issue in [PARK, PARK_DOWNLOADED, BASE, FAIL] {
            assert_eq!(failure(issue, true), ("unknown", FAIL));
        }
    }

    #[test]
    fn paired_release_rejects_substitutions_and_unsafe_paths() {
        let v1 = V1.trim();
        assert_eq!(parse(v1).unwrap().serial, 1);
        let candidate = include_str!(
            "../../../../../tools/jetlink/nx4_ccnc/px421/jetson-release.unsigned.json"
        );
        let release = parse(candidate.trim()).unwrap();
        assert_eq!(release.serial, 2);
        assert_eq!(release.files[1].name, "nx4-parallax-px421.tar.gz");
        assert_eq!(release.files[2].name, "nx4-noo-px421.tar.gz");
        let initial_noo = &parse(v1).unwrap().files[2];
        assert_eq!(release.files[2].size, initial_noo.size);
        assert_eq!(release.files[2].sha256, initial_noo.sha256);
        assert!(parse(&candidate.replace(&initial_noo.sha256, &"a".repeat(64))).is_err());
        assert!(parse(&candidate.trim().replace("\"serial\":2", "\"serial\":1")).is_err());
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
    fn r2_paired_transfer_requires_both_half_slots_and_a_new_serial() {
        let mut data: serde_json::Value = serde_json::from_str(V1).unwrap();
        data["serial"] = 3.into();
        for i in 1..=2 {
            let part = &mut data["files"][i];
            part["name"] = part["name"]
                .as_str()
                .unwrap()
                .replace("px420", "px42102")
                .into();
            part["size"] = 395_003_414.into();
        }
        assert!(parse(&data.to_string()).is_ok());
        data["serial"] = 2.into();
        assert!(parse(&data.to_string()).is_err());
        data["serial"] = 3.into();
        for size in [395_003_413, 395_003_415, 790_006_828] {
            data["files"][2]["size"] = size.into();
            assert!(parse(&data.to_string()).is_err());
        }
    }

    #[test]
    fn px429_release_requires_exact_parts_and_serial_4() {
        let mut data: serde_json::Value = serde_json::from_str(V1).unwrap();
        data["serial"] = 4.into();
        for (i, size) in [(1, 395_003_414), (2, 398_280_076)] {
            let part = &mut data["files"][i];
            part["name"] = part["name"]
                .as_str()
                .unwrap()
                .replace("px420", "px42902")
                .into();
            part["size"] = size.into();
        }
        assert!(signed_r2(&parse(&data.to_string()).unwrap()));
        for (path, bad) in [
            ("/serial", 3),
            ("/files/1/size", 398_280_076),
            ("/files/2/size", 395_003_414),
            ("/files/2/size", 398_280_077),
        ] {
            let mut data = data.clone();
            *data.pointer_mut(path).unwrap() = bad.into();
            assert!(parse(&data.to_string()).is_err(), "{path} {bad}");
        }
        assert!(!signed_r2(&parse(V1.trim()).unwrap()));
    }

    #[test]
    fn r2_is_not_a_transfer_baseline_even_for_a_signed_release() {
        let link = json!({"state":"ready","transport":"usb","peer":{"protocol":2,"carrot_host":"jetson"},
          "generation":"0123456789abcdef0123456789abcdef","orin_hello_error":false,
          "orin_nx4_local":true,"orin_nx4_mode":jetson_pick::R2_ID,"sha256":jetson_pick::R2_SHA,
          "grid8_profile":jetson_pick::R2_ID,
          "telemetry":{"carrot_health":{"severity":"ok","addresses":[{"address":"192.168.60.34"}]}}});
        assert_eq!(usb_ip(&link).unwrap().octets(), [192, 168, 60, 34]);
        assert_eq!(usb(&link, true), Err(BASE));
        assert_eq!(usb(&link, false), Err(BASE));
        assert_eq!(failure(NEED_LS2, false), ("deferred", NEED_LS2));
    }

    #[test]
    fn requires_ccnc_ls2_and_usb_endpoint() {
        let good = json!({"state":"ready","transport":"usb","peer":{"protocol":2,"carrot_host":"jetson"},
          "generation":"0123456789abcdef0123456789abcdef","orin_hello_error":false,
          "orin_nx4_local":true,"orin_nx4_mode":"base","sha256":jetson_pick::LS2_SHA,
          "telemetry":{"carrot_health":{"severity":"ok","addresses":[{"address":"10.1.2.3"},{"address":"192.168.60.34"}]}}});
        assert_eq!(usb(&good, false).unwrap().1.octets(), [192, 168, 60, 34]);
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
            assert!(usb(&bad, false).is_err());
        }
        for id in [jetson_pick::NOO_V8_ID, jetson_pick::PARALLAX421_ID] {
            let mut grid = good.clone();
            grid["orin_nx4_mode"] = id.into();
            grid["grid8_profile"] = id.into();
            grid["sha256"] = jetson_pick::PARALLAX_SHA.into();
            assert_eq!(usb(&grid, true).unwrap().0.id, id);
            assert!(usb(&grid, false).is_err());
            let original = usb(&grid, true).unwrap().0;
            let next = after_install(original, true);
            assert!(!next.restored(&good));
            let mut fresh = good.clone();
            fresh["generation"] = "1123456789abcdef0123456789abcdef".into();
            assert_eq!(next.restored(&fresh), id == jetson_pick::NOO_V8_ID);
            assert_eq!(after_install(original, false), original);
            grid["sha256"] = "0".repeat(64).into();
            assert!(usb(&grid, true).is_err());
        }
        for address in [
            "192.168.60.1",
            "192.168.60.255",
            "-oProxyCommand",
            "10.0.0.1",
        ] {
            let mut bad = good.clone();
            bad["telemetry"]["carrot_health"]["addresses"][1]["address"] = json!(address);
            assert!(usb(&bad, false).is_err());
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
