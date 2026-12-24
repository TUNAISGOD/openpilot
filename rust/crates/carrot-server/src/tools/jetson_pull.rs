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
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

const ROOT: &str = "/data/jetson-pull";
const SPEC: &str = "tools/jetlink/nx4_ccnc/jetson-release.json";
const IPHONE_HOTSPOT_PROFILE: &str = "/data/tailscale/iphone-hotspot/profile";
const IPHONE_HOTSPOT_PROXY: &str = "socks5h://172.20.10.1:9876";
// The original unsigned set is immutable even when SPEC advances to a signed release.
const V1: &str =
    include_str!("../../../../../tools/jetlink/nx4_ccnc/pull_update/initial-release.json");
const PARK: &str =
    "젯슨 보류 · P단 정차와 주행 보조 해제(또는 시동 꺼짐·차량 분리) 및 JetlinkMode 0를 확인한 뒤 Git Pull을 다시 실행하세요.";
const PARK_DOWNLOADED: &str =
    "젯슨 파일 다운로드·검증 완료 · 설치 보류. P단 정차와 주행 보조 해제 후 또는 시동이 꺼진 상태에서 이어하기 / 재시도를 누르세요.";
const USB_DOWNLOADED: &str =
    "젯슨 파일 다운로드·검증 완료 · USB 대기. 젯슨 / CCNC USB 연결이 준비되면 이어하기 / 재시도를 누르세요. 파일은 다시 받지 않습니다.";
const MODE_DOWNLOADED: &str =
    "젯슨 파일 다운로드·검증 완료 · 설치 보류. P단 정차 또는 시동 꺼짐 상태에서 JetlinkMode를 0으로 바꾼 뒤 이어하기 / 재시도를 누르세요. 파일은 다시 받지 않습니다.";
const NEEDS_DOWNLOAD: &str = "NEEDS_DOWNLOAD";
// Display only: notice kinds and reasons, translated by pull_progress.js.
const USB_PENDING: &str = "usb_pending";
const PARK_LOST: &str = "park_lost";
const USB_REASON: &str = "젯슨 / CCNC USB 대기 중";
const RECEIVER_REASON: &str = "젯슨 수신기 업데이트 필요";
const DRIVING_REASON: &str = "운행 중 시작";
const PARK_BLIP: &str = "정차 조건 일시 해제";
// Files are on the comma and verified. The USB transfer starts from here.
const DOWNLOADED: u64 = 55;
const BASE: &str =
    "젯슨 보류 · 검증된 기존 모델과 CCNC가 USB에서 준비된 뒤 Git Pull을 다시 실행하세요.";
// Only a receiver from before the no-switch update answers `ERROR ls2`.
const OLD_RECEIVER: &str =
    "젯슨 설치 보류 · 젯슨 수신기가 이전 버전이라 현재 모델에서는 설치할 수 없습니다. 관리자가 젯슨 수신기를 한 번 업데이트하거나, P단 정차 중 LS2 Nav v2 A0로 변경하고 CCNC 연결 후 이어하기 / 재시도를 누르세요. 파일은 다시 받지 않습니다.";
const NO_ENGINE: &str =
    "젯슨 설치 보류 · 젯슨의 기본 모델 기록이 없거나 손상되었습니다. P단 정차 중 LS2 Nav v2 A0로 한 번 연결한 뒤 다시 시도하세요.";
const RESTORED: &str = "젯슨 업데이트 완료 · 기존 모델 및 CCNC의 새 USB 연결을 확인했습니다.";
const NOO_RETIRED: &str =
    "젯슨 업데이트 완료 · 기본 모델과 CCNC 연결을 확인했습니다. r2는 주차 중 모델 선택에서 직접 선택하세요.";
const ON_BASE: &str =
    "젯슨 업데이트 완료 · 사용하던 모델이 새 버전으로 바뀌어 저장된 기본 모델로 연결했습니다. 콤마4를 재부팅한 뒤 주차 중 모델 선택에서 다시 선택하세요.";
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
        PARK | PARK_DOWNLOADED | MODE_DOWNLOADED | USB_DOWNLOADED | BASE | OLD_RECEIVER
        | NO_ENGINE => ("deferred", message),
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

#[cfg(not(test))]
fn root() -> PathBuf {
    ROOT.into()
}
#[cfg(test)]
thread_local! {
    pub(super) static TEST_ROOT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
fn root() -> PathBuf {
    TEST_ROOT
        .with_borrow(Clone::clone)
        .unwrap_or_else(|| ROOT.into())
}

pub(super) fn paired() -> bool {
    root().join("enabled").is_file()
}

/// First serial and exact part sizes of an r2 release.
fn r2_parts(version: &str) -> Option<(i32, [u64; 2])> {
    match version {
        "42102" => Some((3, [395_003_414; 2])),
        // The second part ends with the PX weights: 3,276,662 bytes, or
        // 4,656,038 bytes from V4.2.14 on.
        "42902" => Some((4, [395_003_414, 398_280_076])),
        "421102" => Some((5, [395_003_414, 398_280_076])),
        "421202" => Some((6, [395_003_414, 398_280_076])),
        "421402" => Some((7, [395_003_414, 399_659_452])),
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
        "ERROR ls2" => OLD_RECEIVER,
        "ERROR engine" => NO_ENGINE,
        "ERROR park" => PARK,
        "ERROR release-key" | "ERROR signature" | "ERROR serial" | "ERROR manifest" => {
            "젯슨이 서명 또는 배포 버전을 승인하지 않았습니다. 이전 버전으로 덮어쓰지 않습니다."
        }
        "ERROR recovery" => "젯슨 복구 실패 · 주행 보조를 사용하지 말고 서비스 상태를 점검하세요.",
        _ => FAIL,
    }
}
/// The active model is never switched for an update. The receiver stops and
/// restarts the same V8 host under every model.
fn usb(link: &serde_json::Value) -> Check<(r2::Baseline, Ipv4Addr)> {
    let baseline = r2::update_baseline(link).ok_or(BASE)?;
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

fn peer() -> Check<(r2::Baseline, Ipv4Addr)> {
    if !r2::update_allowed() {
        return Err(PARK);
    }
    let session = usb(&crate::egpu_library::fresh_jetlink_status())?;
    if r2::live_update() != Some(session.0) {
        return Err(BASE);
    }
    Ok(session)
}

/// A standard engine is loaded with the host. A Grid8 policy starts on V8,
/// switches back over another USB session and repeats its parked warmup.
fn reconnect_seconds(original: r2::Baseline) -> u32 {
    if original.id == jetson_pick::LS2_ID {
        90
    } else {
        180
    }
}

fn reconnected(
    original: r2::Baseline,
    r2_ready: bool,
    restored: bool,
    on_base: bool,
) -> Option<&'static str> {
    match (restored, on_base) {
        (true, _) => Some(RESTORED),
        // The r2 release retires split NOO. Offer r2, but never select it.
        (false, true) if r2_ready && original.id == jetson_pick::NOO_V8_ID => Some(NOO_RETIRED),
        (false, true) => Some(ON_BASE),
        (false, false) => None,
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

/// One file may take this long in one Pull. A later Pull goes on from there.
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(3600);
/// Fewer new bytes than this count as an attempt without progress.
const PROGRESS: u64 = 1 << 20;
const STALLS: u32 = 3;

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Resume,
    Restart,
    Stop,
}

/// What follows a failed curl run that left `now` bytes of `before`. A slow or
/// dropped link goes on from the partial file while data still arrives.
fn after_failure(code: Option<i32>, before: u64, now: u64, stalls: &mut u32) -> Next {
    match code {
        // Retry from zero only when the server refuses to resume the transfer.
        Some(33 | 36) if before > 0 => Next::Restart,
        // Resolve, connect, partial file, timeout, TLS, empty reply, send,
        // receive, HTTP/2 stream, SOCKS proxy handshake.
        Some(6 | 7 | 18 | 28 | 35 | 52 | 55 | 56 | 92 | 97) => {
            if now >= before.saturating_add(PROGRESS) {
                *stalls = 0;
            } else {
                *stalls += 1;
            }
            if *stalls < STALLS {
                Next::Resume
            } else {
                Next::Stop
            }
        }
        _ => Next::Stop,
    }
}

/// Downloads stay below [`DOWNLOADED`]. From there on Park is mandatory.
fn download_percent(bytes: u64, total: u64) -> u64 {
    5 + scaled(bytes, total, DOWNLOADED - 6)
}

fn iphone_profile_active(profile: uuid::Uuid, connections: &str) -> bool {
    connections.lines().any(|line| {
        line.split_once(':').is_some_and(|(uuid, device)| {
            device == "wlan0" && uuid::Uuid::try_parse(uuid).is_ok_and(|uuid| uuid == profile)
        })
    })
}

async fn iphone_hotspot_active() -> bool {
    let Ok(profile) = tokio::fs::read_to_string(IPHONE_HOTSPOT_PROFILE).await else {
        return false;
    };
    let Ok(profile) = uuid::Uuid::try_parse(profile.trim()) else {
        return false;
    };
    let mut nmcli = Command::new("/usr/bin/nmcli");
    nmcli.kill_on_drop(true).args([
        "-w",
        "2",
        "-t",
        "-f",
        "UUID,DEVICE",
        "connection",
        "show",
        "--active",
    ]);
    let Ok(Ok(output)) = timeout(Duration::from_secs(3), nmcli.output()).await else {
        return false;
    };
    output.status.success()
        && std::str::from_utf8(&output.stdout)
            .is_ok_and(|connections| iphone_profile_active(profile, connections))
}

fn asset_curl(iphone_hotspot: bool) -> Command {
    let mut curl = Command::new("/usr/bin/curl");
    curl.arg("-q");
    if iphone_hotspot {
        curl.args(["--proxy", IPHONE_HOTSPOT_PROXY, "--noproxy", ""]);
    }
    curl
}

async fn asset(
    ctx: &Context,
    a: &Asset,
    serial: i32,
    prepared: u64,
    total: u64,
) -> Check<tokio::fs::File> {
    let dir = root().join("cache");
    let path = dir.join(&a.sha256);
    let start = download_percent(prepared, total);
    let end = download_percent(prepared + a.size, total);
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
    let started = Instant::now();
    let mut stalls = 0;
    let mut restarted = false;
    // A failed run can still have received the last byte.
    while existing < a.size {
        let resume = existing > 0;
        let progress = |bytes| {
            let percent = start + scaled(bytes, a.size, (end - start) * 9 / 10);
            let counts = (prepared + bytes.min(a.size), total);
            ctx.pull_progress(JETSON, "downloading", percent, Some(counts));
        };
        progress(existing);
        let mut curl = asset_curl(iphone_hotspot_active().await);
        curl.args([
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
        let before = existing;
        existing = partial_size(&tmp, a.size).await?;
        let detail = code.map_or_else(|| "signal".to_string(), |c| c.to_string());
        match after_failure(code, before, existing, &mut stalls) {
            Next::Restart if !restarted => {
                restarted = true;
                if existing > 0 {
                    tokio::fs::remove_file(&tmp).await.map_err(|_| PACKAGE)?;
                }
                existing = 0;
                continue;
            }
            Next::Resume if started.elapsed() < DOWNLOAD_LIMIT => {
                let _ = ctx.append(&format!(
                    "Jetson · {} 연결 끊김(curl 종료 {detail}), {:.1}/{:.1} MB부터 이어받는 중\n",
                    a.name,
                    existing as f64 / 1e6,
                    a.size as f64 / 1e6
                ));
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            _ => {}
        }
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

/// An installed release needs its files no longer. Any other file stays: a PC
/// may already have stored the next release.
async fn forget(dir: &Path, installed: &[Asset]) {
    for a in installed {
        for name in [a.sha256.clone(), format!("{}.part", a.sha256)] {
            let _ = tokio::fs::remove_file(dir.join(name)).await;
        }
    }
}

/// How many files of the release in `target` are stored and verified, and
/// whether anything of it is stored at all. Never uses the network. `None`:
/// `target` has no usable release list.
pub(super) async fn stored(ctx: &Context, target: &str) -> Option<(usize, bool)> {
    let (_, release, _) = manifest(ctx, target).await.ok()?;
    let dir = root().join("cache");
    if !tokio::fs::symlink_metadata(&dir)
        .await
        .is_ok_and(|m| m.is_dir())
    {
        return Some((0, false));
    }
    let (mut ready, mut any) = (0, false);
    for a in &release.files {
        if *ctx.runner.stopped.borrow() {
            return None;
        }
        // asset() also takes a complete file that was not renamed yet.
        for name in [a.sha256.clone(), format!("{}.part", a.sha256)] {
            let path = dir.join(name);
            any |= path.exists();
            if verified(&path, a).await.is_ok() {
                ready += 1;
                break;
            }
        }
    }
    Some((ready, any))
}

/// Sizes of the opened files of the release in `target`.
#[cfg(test)]
pub(super) async fn prepared(ctx: &Context, target: &str) -> Check<Vec<u64>> {
    let (_, release, _) = manifest(ctx, target).await?;
    let mut sizes = Vec::new();
    for file in prepare_all(ctx, &release).await? {
        sizes.push(file.metadata().await.map_err(|_| PACKAGE)?.len());
    }
    Ok(sizes)
}

async fn prepare_all(ctx: &Context, r: &Release) -> Check<Vec<tokio::fs::File>> {
    let dir = root().join("cache");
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

/// The USB owner answers `H` only for this exact live, parked session. It then
/// sends no more frames and never resumes the session.
async fn hold(socket: &Path, generation: [u8; 16]) -> Check<tokio::net::UnixStream> {
    let mut lease = tokio::net::UnixStream::connect(socket)
        .await
        .map_err(|_| BASE)?;
    lease.write_all(&generation).await.map_err(|_| FAIL)?;
    match timeout(Duration::from_secs(2), lease.read_u8()).await {
        Ok(Ok(b'H')) => Ok(lease),
        _ => Err(FAIL),
    }
}

/// The owner closes the lease when Park is lost or its own limit expires.
fn still_held(lease: &tokio::net::UnixStream) -> Check<()> {
    match lease.try_read(&mut [0]) {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(()),
        _ => Err(FAIL),
    }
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
    let (original, ip) = peer()?;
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
        if peer()? != (original, ip) {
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
        if attempt == 0 {
            drop(tx);
            timeout(Duration::from_secs(10), child.wait())
                .await
                .map_err(|_| FAIL)?
                .map_err(|_| FAIL)?;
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
            ctx.append("Jetson · USB 전송 및 설치 중, P단(또는 시동 꺼짐)과 전원을 유지하세요.\n")
                .map_err(|_| FAIL)?;
        }
        let mut sent = 0;
        if let Source::Pull(ctx) = source {
            ctx.pull_progress(JETSON, "transferring", DOWNLOADED, Some((0, total)));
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
                        DOWNLOADED + scaled(sent, total, 30),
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
                        still_held(lease)?;
                    } else {
                        unchanged()?;
                        let socket = Path::new(openpilot_jetlink::owner::maintenance::SOCKET);
                        held = Some(hold(socket, original.generation).await?);
                        *entered_hold = true;
                    }
                    if !r2::update_allowed() {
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
                    for _ in 0..reconnect_seconds(original) {
                        let state = crate::egpu_library::fresh_jetlink_status();
                        let r2_ready = jetson_pick::grid8_blocked_reason(
                            &state,
                            r2::update_allowed(),
                            jetson_pick::R2_ID,
                        )
                        .is_none();
                        // A release this version knows must also offer r2.
                        if usb(&state).is_ok() && (r2_ready || !signed_r2) {
                            let restored = original.restored(&state)
                                && r2::live_update() == r2::update_baseline(&state);
                            let on_base = original.fell_back(&state);
                            if let Some(message) =
                                reconnected(original, r2_ready, restored, on_base)
                            {
                                return Ok(("done", message));
                            }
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

/// The release list of the commit, as signed, and its signature.
async fn manifest(ctx: &Context, target: &str) -> Check<(String, Release, String)> {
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
    Ok((raw, release, sig))
}

async fn run_checked(
    ctx: &Context,
    target: &str,
    started_parked: bool,
    updated: &mut bool,
) -> Check<Outcome> {
    let (raw, release, sig) = manifest(ctx, target).await?;
    let live = Live {
        ctx,
        raw: &raw,
        sig: &sig,
        release: &release,
    };
    let result = flow(&live, started_parked, updated).await;
    if result.is_ok() {
        forget(&root().join("cache"), &release.files).await;
    }
    result
}

/// What [`flow`] needs from the vehicle, the USB link and the network.
trait Steps {
    type Files;
    fn park(&self) -> (bool, &'static str);
    fn stopped(&self) -> bool;
    fn log(&self, line: &str);
    fn note(&self, notice: Option<&'static str>, reason: Option<&'static str>);
    /// Shows [`DOWNLOADED`] with the verified size, before a deferral.
    fn downloaded(&self);
    /// Asks the paired receiver for its version. Never transfers a file.
    async fn probe(&self, hold: &mut bool, updated: &mut bool) -> Check<Outcome>;
    async fn download(&self) -> Check<Self::Files>;
    async fn install(
        &self,
        files: &mut Self::Files,
        hold: &mut bool,
        updated: &mut bool,
    ) -> Check<Outcome>;
}

struct Live<'a> {
    ctx: &'a Context,
    raw: &'a str,
    sig: &'a str,
    release: &'a Release,
}

impl Steps for Live<'_> {
    type Files = Vec<tokio::fs::File>;

    fn park(&self) -> (bool, &'static str) {
        r2::update_status()
    }

    fn stopped(&self) -> bool {
        *self.ctx.runner.stopped.borrow()
    }

    fn log(&self, line: &str) {
        let _ = self.ctx.append(line);
    }

    fn note(&self, notice: Option<&'static str>, reason: Option<&'static str>) {
        self.ctx.pull_note(notice, reason);
    }

    fn downloaded(&self) {
        let total = self.release.files.iter().map(|a| a.size).sum::<u64>();
        self.ctx
            .pull_progress(JETSON, "waiting", DOWNLOADED, Some((total, total)));
    }

    async fn probe(&self, hold: &mut bool, updated: &mut bool) -> Check<Outcome> {
        let source = Source::Pull(self.ctx);
        supervise(
            source,
            self.raw,
            self.sig,
            self.release,
            None,
            hold,
            updated,
        )
        .await
    }

    async fn download(&self) -> Check<Self::Files> {
        prepare_all(self.ctx, self.release).await
    }

    async fn install(
        &self,
        files: &mut Self::Files,
        hold: &mut bool,
        updated: &mut bool,
    ) -> Check<Outcome> {
        let source = Source::Pull(self.ctx);
        supervise(
            source,
            self.raw,
            self.sig,
            self.release,
            Some(files),
            hold,
            updated,
        )
        .await
    }
}

type Note = (Option<&'static str>, Option<&'static str>);

/// Why an install may not start now. Park can be back when this is read.
fn park_note(started_parked: bool, (parked, reason): (bool, &'static str)) -> Note {
    match (started_parked, parked) {
        // JetlinkMode is a setting. Park itself was not lost.
        _ if reason == r2::MODE_BLOCKED => (None, Some(reason)),
        (true, true) => (Some(PARK_LOST), Some(PARK_BLIP)),
        (true, false) => (Some(PARK_LOST), Some(reason)),
        (false, true) => (None, Some(DRIVING_REASON)),
        (false, false) => (None, Some(reason)),
    }
}

/// The files are ready but the install is refused: what has to change first.
fn downloaded_message(reason: &str) -> &'static str {
    if reason == r2::MODE_BLOCKED {
        MODE_DOWNLOADED
    } else {
        PARK_DOWNLOADED
    }
}

/// Downloads outside the 100 ms park-cancel loop, so moving or single-wheel
/// speed jitter never aborts HTTPS. Park changes only update the notice.
async fn download_with_notice<S: Steps>(
    steps: &S,
    started_parked: bool,
    usb_pending: bool,
) -> Check<S::Files> {
    let current = || {
        let park = steps.park();
        if !installation_allowed(started_parked, park.0) {
            park_note(started_parked, park)
        } else if usb_pending {
            (Some(USB_PENDING), Some(USB_REASON))
        } else {
            (None, None)
        }
    };
    let mut shown = current();
    steps.note(shown.0, shown.1);
    let work = steps.download();
    tokio::pin!(work);
    loop {
        tokio::select! {
            biased;
            result = &mut work => return result,
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                let next = current();
                if next != shown {
                    steps.note(next.0, next.1);
                    shown = next;
                }
            }
        }
    }
}

async fn flow<S: Steps>(steps: &S, started_parked: bool, updated: &mut bool) -> Check<Outcome> {
    let refused = || {
        steps.log("Jetson 보류 사유: JetlinkMode!=0\n");
        steps.note(None, Some(r2::MODE_BLOCKED));
        Err(PARK)
    };
    // Phase A: If parked, probe first to avoid downloading when already current.
    // While driving (or if JetlinkMode != 0 is checked first), never touch USB.
    let (parked, start_reason) = steps.park();
    if start_reason == r2::MODE_BLOCKED {
        return refused();
    }
    let mut entered_hold = false;
    let mut usb_pending = false;
    let mut outdated = false;
    if installation_allowed(started_parked, parked) {
        match steps.probe(&mut entered_hold, updated).await {
            Err(NEEDS_DOWNLOAD) => outdated = true,
            Err(PARK) if !steps.stopped() => {
                let (_, reason) = steps.park();
                if reason == r2::MODE_BLOCKED {
                    return refused();
                }
                steps.log(&format!(
                    "Jetson · 확인 중 정차 조건 해제({reason}) — 파일 다운로드·검증만 먼저 진행합니다.\n"
                ));
            }
            // The Jetson is still booting or in its USB handshake. Only this case
            // downloads ahead: INVALID or a receiver refusal would not improve
            // by waiting.
            Err(BASE) if !steps.stopped() => {
                if steps.park().1 == r2::MODE_BLOCKED {
                    return refused();
                }
                usb_pending = true;
                steps.log("Jetson · USB 연결 준비 대기 — 파일 다운로드·검증을 먼저 진행합니다.\n");
            }
            result => return result,
        }
    } else {
        steps.log(&format!(
            "Jetson · 정차 조건 미충족(시작 시 정차: {started_parked}, 현재: {start_reason}) — 파일 다운로드·검증만 먼저 진행합니다.\n"
        ));
    }
    let mut files = download_with_notice(steps, started_parked, usb_pending).await?;
    // Never auto-start USB transfer/service restart for a Pull started while driving.
    let park = steps.park();
    if !installation_allowed(started_parked, park.0) {
        steps.log(&format!(
            "Jetson · 다운로드·검증 완료, 수동 정차 설치 대기(시작 시 정차: {started_parked}, 현재: {})\n",
            park.1
        ));
        let (notice, reason) = park_note(started_parked, park);
        steps.note(notice, reason);
        steps.downloaded();
        return Err(downloaded_message(park.1));
    }
    // If the first probe got no answer, ask before sending: a current Jetson
    // needs nothing.
    let result = if outdated {
        Err(NEEDS_DOWNLOAD)
    } else {
        steps.probe(&mut entered_hold, updated).await
    };
    // Phase B: USB transfer, GPU probe, service restart remain strictly parked-only.
    let result = if result == Err(NEEDS_DOWNLOAD) {
        steps.note(None, None);
        steps.install(&mut files, &mut entered_hold, updated).await
    } else {
        result
    };
    match result {
        Ok(_) => steps.note(None, None),
        Err(PARK) if !*updated => {
            let park = steps.park();
            // A server shutdown also ends here, with Park still held.
            if !steps.stopped() {
                let (notice, reason) = park_note(started_parked, park);
                steps.note(notice, reason);
            }
            if entered_hold {
                steps.log(&format!(
                    "Jetson 보류 사유(유지 잠금 진입 후): {}\n",
                    park.1
                ));
            } else {
                steps.log(&format!("Jetson 보류 사유: {}\n", park.1));
                steps.downloaded();
                return Err(downloaded_message(park.1));
            }
        }
        Err(BASE) if !*updated && !entered_hold => {
            steps.log("Jetson · 다운로드·검증 완료, USB 연결 준비 대기\n");
            steps.note(Some(USB_PENDING), Some(USB_REASON));
            steps.downloaded();
            return Err(USB_DOWNLOADED);
        }
        // Refused before HOLD, so the service never stopped. Files are kept.
        Err(OLD_RECEIVER) if !*updated && !entered_hold => {
            steps.log("Jetson 보류 사유: 젯슨 수신기가 이전 버전(ERROR ls2)\n");
            steps.note(None, Some(RECEIVER_REASON));
            steps.downloaded();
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
        if stopped() || !r2::update_allowed() {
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
// It starts only strictly in Park, then follows the same rule as a Git Pull.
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

    #[test]
    fn iphone_hotspot_proxy_requires_the_registered_wifi_profile() {
        let profile = uuid::Uuid::try_parse("11111111-2222-4333-8444-555555555555").unwrap();
        let hotspot = format!("{profile}:wlan0\n");
        let other_wifi = format!("{profile}:eth0\n66666666-2222-4333-8444-555555555555:wlan0\n");
        assert!(iphone_profile_active(profile, &hotspot));
        assert!(!iphone_profile_active(profile, &other_wifi));
        assert!(!iphone_profile_active(profile, ""));

        let through_proxy = asset_curl(iphone_profile_active(profile, &hotspot));
        assert_eq!(
            through_proxy.as_std().get_args().collect::<Vec<_>>(),
            ["-q", "--proxy", IPHONE_HOTSPOT_PROXY, "--noproxy", ""]
        );
        let direct = asset_curl(iphone_profile_active(profile, &other_wifi));
        assert_eq!(direct.as_std().get_args().collect::<Vec<_>>(), ["-q"]);
    }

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

    type Park = (bool, &'static str);
    const OK: Park = (true, "OK");
    const DRIVE: Park = (false, "P단 아님");
    const OFFROAD: Park = (true, openpilot_jetlink::park::OFFROAD);
    const NO_STATE: Park = (false, "carState 없음/무효");

    /// Scripted steps over a real job record. `park` is what flow() sees next,
    /// and the last value stays.
    struct Script {
        job: std::cell::RefCell<crate::Value>,
        calls: std::cell::RefCell<Vec<&'static str>>,
        park: std::cell::RefCell<Vec<Park>>,
        probes: std::cell::RefCell<Vec<Check<Outcome>>>,
        // Result, park afterwards, whether HOLD was entered, whether UPDATED arrived.
        install: (Check<Outcome>, Park, bool, bool),
        // Park during and after the download.
        moved: Option<Park>,
        download: Check<()>,
        stopped: bool,
    }

    const DONE: Outcome = ("done", "설치 완료");

    impl Script {
        fn new(probes: &[Check<Outcome>]) -> Self {
            let mut job = crate::Value::object([]);
            super::super::pull_progress::start(&mut job, true).unwrap();
            Self {
                job: job.into(),
                calls: Vec::new().into(),
                park: vec![OK].into(),
                probes: probes.to_vec().into(),
                install: (Ok(DONE), OK, true, true),
                moved: None,
                download: Ok(()),
                stopped: false,
            }
        }

        fn progress(&self, phase: &str, percent: u64) {
            let mut job = self.job.borrow_mut();
            super::super::pull_progress::update(&mut job, JETSON, phase, percent, None).unwrap();
        }

        async fn run(&self, started: Park) -> Outcome {
            super::super::pull_progress::started(&mut self.job.borrow_mut(), started.0, started.1)
                .unwrap();
            let mut updated = false;
            let result = flow(self, started.0, &mut updated).await;
            let outcome = result.unwrap_or_else(|message| failure(message, updated));
            self.progress(outcome.0, 100);
            outcome
        }

        #[track_caller]
        fn shows(
            &self,
            phase: &str,
            percent: u64,
            mode: &str,
            notice: Option<&str>,
            reason: Option<&str>,
        ) {
            let job = self.job.borrow();
            let j = job.get(JETSON);
            assert!(j.get("phase").text_eq(phase), "{j:?}");
            assert!(j.get("percent").number_eq(percent as i64), "{j:?}");
            assert!(j.get("start_mode").text_eq(mode), "{j:?}");
            for (key, value) in [("notice", notice), ("reason", reason)] {
                match value {
                    Some(value) => assert!(j.get(key).text_eq(value), "{key} {j:?}"),
                    None => assert!(matches!(j.get(key), crate::Value::Null), "{key} {j:?}"),
                }
            }
        }
    }

    impl Steps for Script {
        type Files = ();
        fn park(&self) -> Park {
            let mut park = self.park.borrow_mut();
            if park.len() > 1 {
                park.remove(0)
            } else {
                park[0]
            }
        }
        fn stopped(&self) -> bool {
            self.stopped
        }
        fn log(&self, _: &str) {}
        fn note(&self, notice: Option<&'static str>, reason: Option<&'static str>) {
            super::super::pull_progress::note(&mut self.job.borrow_mut(), notice, reason).unwrap();
        }
        fn downloaded(&self) {
            self.progress("waiting", DOWNLOADED);
        }
        async fn probe(&self, _: &mut bool, _: &mut bool) -> Check<Outcome> {
            self.calls.borrow_mut().push("probe");
            self.probes.borrow_mut().remove(0)
        }
        async fn download(&self) -> Check<()> {
            self.calls.borrow_mut().push("download");
            self.progress("downloading", 24);
            if let Some(park) = self.moved {
                *self.park.borrow_mut() = vec![park];
            }
            // Long enough for the once-a-second notice check.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            self.calls.borrow_mut().push(
                if self
                    .job
                    .borrow()
                    .get(JETSON)
                    .get("notice")
                    .text_eq(PARK_LOST)
                {
                    "park_lost"
                } else if self
                    .job
                    .borrow()
                    .get(JETSON)
                    .get("notice")
                    .text_eq(USB_PENDING)
                {
                    "usb_pending"
                } else {
                    "no notice"
                },
            );
            self.progress("verifying", download_percent(1, 1));
            self.download
        }
        async fn install(&self, _: &mut (), hold: &mut bool, updated: &mut bool) -> Check<Outcome> {
            // Phase B never starts without Park, and shows no stale notice.
            assert!(self.park().0);
            assert!(matches!(
                self.job.borrow().get(JETSON).get("notice"),
                crate::Value::Null
            ));
            self.calls.borrow_mut().push("install");
            self.progress("transferring", 70);
            let (result, park, entered, done) = self.install;
            (*hold, *updated) = (entered, done);
            *self.park.borrow_mut() = vec![park];
            result
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn usb_handshake_at_one_percent_downloads_first_then_installs_when_ready() {
        let s = Script::new(&[Err(BASE), Err(NEEDS_DOWNLOAD)]);
        assert_eq!(s.run(OK).await, DONE);
        assert_eq!(
            *s.calls.borrow(),
            ["probe", "download", "usb_pending", "probe", "install"]
        );
        s.shows("done", 100, "parked", None, None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn usb_still_absent_after_the_download_is_deferred_without_any_transfer() {
        let s = Script::new(&[Err(BASE), Err(BASE)]);
        assert_eq!(s.run(OK).await, ("deferred", USB_DOWNLOADED));
        assert_eq!(
            *s.calls.borrow(),
            ["probe", "download", "usb_pending", "probe"]
        );
        s.shows(
            "deferred",
            55,
            "parked",
            Some("usb_pending"),
            Some("젯슨 / CCNC USB 대기 중"),
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn predownload_asks_the_version_again_before_sending() {
        let s = Script::new(&[Err(BASE), Ok(CURRENT)]);
        assert_eq!(s.run(OK).await, CURRENT);
        s.shows("current", 100, "parked", None, None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_old_receiver_defers_with_its_own_remedy_and_keeps_the_files() {
        // The old receiver refuses after the USB transfer and before HOLD.
        let old = reason("ERROR ls2");
        assert_eq!(old, OLD_RECEIVER);
        assert!(old.contains("수신기") && old.contains("LS2 Nav v2 A0"));
        let mut s = Script::new(&[Err(NEEDS_DOWNLOAD)]);
        s.install = (Err(old), OK, false, false);
        assert_eq!(s.run(OK).await, ("deferred", OLD_RECEIVER));
        assert_eq!(
            *s.calls.borrow(),
            ["probe", "download", "no notice", "install"]
        );
        s.shows("deferred", 55, "parked", None, Some(RECEIVER_REASON));
        // Never shown as a plain wait once HOLD or UPDATED was reached.
        for (hold, done, outcome) in [
            (true, false, ("deferred", OLD_RECEIVER)),
            (true, true, ("unknown", FAIL)),
        ] {
            let mut s = Script::new(&[Err(NEEDS_DOWNLOAD)]);
            s.install = (Err(old), OK, hold, done);
            assert_eq!(s.run(OK).await, outcome);
            s.shows(outcome.0, 70, "parked", None, None);
        }
        // The new receiver reports only an unusable record of the base engine.
        let mut s = Script::new(&[Err(NEEDS_DOWNLOAD)]);
        s.install = (Err(reason("ERROR engine")), OK, false, false);
        assert_eq!(s.run(OK).await, ("deferred", NO_ENGINE));
        s.shows("deferred", 70, "parked", None, None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_pull_started_while_driving_never_reaches_usb_even_after_parking() {
        for (moved, reason) in [(OK, DRIVING_REASON), (DRIVE, "P단 아님")] {
            let mut s = Script::new(&[]);
            s.park = vec![DRIVE].into();
            s.moved = Some(moved);
            assert_eq!(s.run(DRIVE).await, ("deferred", PARK_DOWNLOADED));
            assert_eq!(*s.calls.borrow(), ["download", "no notice"]);
            s.shows("deferred", 55, "driving", None, Some(reason));
        }
        // Parked before the Jetson step, but the Pull itself began in D.
        let s = Script::new(&[]);
        assert_eq!(s.run(DRIVE).await, ("deferred", PARK_DOWNLOADED));
        assert_eq!(*s.calls.borrow(), ["download", "no notice"]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn losing_park_during_the_download_is_shown_and_defers_the_install() {
        for probe in [Err(NEEDS_DOWNLOAD), Err(BASE), Err(PARK)] {
            for lost in [DRIVE, (false, "|vEgo|>=0.01"), (false, "주행 보조 활성")] {
                let mut s = Script::new(&[probe]);
                s.moved = Some(lost);
                assert_eq!(s.run(OK).await, ("deferred", PARK_DOWNLOADED));
                assert_eq!(*s.calls.borrow(), ["probe", "download", "park_lost"]);
                s.shows("deferred", 55, "parked", Some("park_lost"), Some(lost.1));
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn park_blip_during_the_first_probe_asks_the_version_again() {
        let s = Script::new(&[Err(PARK), Err(NEEDS_DOWNLOAD)]);
        assert_eq!(s.run(OK).await, DONE);
        assert_eq!(
            *s.calls.borrow(),
            ["probe", "download", "no notice", "probe", "install"]
        );
        let s = Script::new(&[Err(PARK), Ok(CURRENT)]);
        assert_eq!(s.run(OK).await, CURRENT);
        assert!(!s.calls.borrow().contains(&"install"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn park_or_usb_lost_before_hold_returns_to_55_and_after_hold_does_not() {
        for (error, park, message, notice, reason) in [
            (PARK, DRIVE, PARK_DOWNLOADED, "park_lost", "P단 아님"),
            (PARK, OK, PARK_DOWNLOADED, "park_lost", PARK_BLIP),
            (BASE, OK, USB_DOWNLOADED, "usb_pending", USB_REASON),
        ] {
            let mut s = Script::new(&[Err(NEEDS_DOWNLOAD)]);
            s.install = (Err(error), park, false, false);
            assert_eq!(s.run(OK).await, ("deferred", message));
            s.shows("deferred", 55, "parked", Some(notice), Some(reason));
        }
        let mut s = Script::new(&[Err(NEEDS_DOWNLOAD)]);
        s.install = (Err(PARK), DRIVE, true, false);
        assert_eq!(s.run(OK).await, ("deferred", PARK));
        s.shows(
            "deferred",
            70,
            "parked",
            Some("park_lost"),
            Some("P단 아님"),
        );
        s.install = (Err(PARK), DRIVE, true, true);
        *s.park.borrow_mut() = vec![OK];
        *s.probes.borrow_mut() = vec![Err(NEEDS_DOWNLOAD)];
        assert_eq!(s.run(OK).await, ("unknown", FAIL));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn jetlink_mode_blocks_download_and_install_even_when_changed_during_the_probe() {
        const MODE: Park = (false, r2::MODE_BLOCKED);
        for started in [OK, MODE] {
            let mut s = Script::new(&[]);
            s.park = vec![MODE].into();
            assert_eq!(s.run(started).await, ("deferred", PARK));
            assert!(s.calls.borrow().is_empty());
        }
        for probe in [Err(PARK), Err(BASE)] {
            let mut s = Script::new(&[probe]);
            s.park = vec![OK, MODE].into();
            assert_eq!(s.run(OK).await, ("deferred", PARK));
            assert_eq!(*s.calls.borrow(), ["probe"]);
            s.shows("deferred", 0, "parked", None, Some("JetlinkMode!=0"));
        }
        // Changed during the download: the files stay, the install is refused.
        for (started, mode) in [(OK, "parked"), (DRIVE, "driving")] {
            let mut s = Script::new(&[Err(BASE)]);
            s.park = vec![started].into();
            s.moved = Some(MODE);
            assert_eq!(s.run(started).await, ("deferred", MODE_DOWNLOADED));
            assert!(!s.calls.borrow().contains(&"install"));
            assert_eq!(*s.calls.borrow().last().unwrap(), "no notice");
            s.shows("deferred", 55, mode, None, Some(r2::MODE_BLOCKED));
        }
        // Changed between the download and HOLD, then after HOLD.
        for (entered, percent, message) in [(false, 55, MODE_DOWNLOADED), (true, 70, PARK)] {
            let mut s = Script::new(&[Err(NEEDS_DOWNLOAD)]);
            s.install = (Err(PARK), MODE, entered, false);
            assert_eq!(s.run(OK).await, ("deferred", message));
            s.shows("deferred", percent, "parked", None, Some(r2::MODE_BLOCKED));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_start_without_vehicle_state_only_downloads_and_is_not_called_driving() {
        for (moved, reason) in [(OK, DRIVING_REASON), (NO_STATE, NO_STATE.1)] {
            let mut s = Script::new(&[]);
            s.park = vec![NO_STATE].into();
            s.moved = Some(moved);
            assert_eq!(s.run(NO_STATE).await, ("deferred", PARK_DOWNLOADED));
            assert_eq!(*s.calls.borrow(), ["download", "no notice"]);
            s.shows("deferred", 55, "unknown", None, Some(reason));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_offroad_start_installs_and_is_called_neither_parked_nor_driving() {
        let mut s = Script::new(&[Err(NEEDS_DOWNLOAD)]);
        s.park = vec![OFFROAD].into();
        s.install.1 = OFFROAD;
        assert_eq!(s.run(OFFROAD).await, DONE);
        assert_eq!(
            *s.calls.borrow(),
            ["probe", "download", "no notice", "install"]
        );
        s.shows("done", 100, "offroad", None, None);
        // The ignition went off or on in P meanwhile. Both are safe.
        for (started, moved, mode) in [(OK, OFFROAD, "parked"), (OFFROAD, OK, "offroad")] {
            let mut s = Script::new(&[Err(NEEDS_DOWNLOAD)]);
            s.park = vec![started].into();
            s.moved = Some(moved);
            assert_eq!(s.run(started).await, DONE);
            s.shows("done", 100, mode, None, None);
        }
        // Without the Jetson the files wait, as in Park.
        let s = Script::new(&[Err(BASE), Err(BASE)]);
        *s.park.borrow_mut() = vec![OFFROAD];
        assert_eq!(s.run(OFFROAD).await, ("deferred", USB_DOWNLOADED));
        s.shows(
            "deferred",
            55,
            "offroad",
            Some(USB_PENDING),
            Some(USB_REASON),
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_ignition_or_mode_change_stops_an_offroad_install() {
        for lost in [NO_STATE, DRIVE] {
            let mut s = Script::new(&[Err(NEEDS_DOWNLOAD)]);
            s.park = vec![OFFROAD].into();
            s.moved = Some(lost);
            assert_eq!(s.run(OFFROAD).await, ("deferred", PARK_DOWNLOADED));
            assert!(!s.calls.borrow().contains(&"install"));
            s.shows("deferred", 55, "offroad", Some(PARK_LOST), Some(lost.1));
        }
        for (hold, percent, message) in [(false, 55, PARK_DOWNLOADED), (true, 70, PARK)] {
            let mut s = Script::new(&[Err(NEEDS_DOWNLOAD)]);
            s.park = vec![OFFROAD].into();
            s.install = (Err(PARK), NO_STATE, hold, false);
            assert_eq!(s.run(OFFROAD).await, ("deferred", message));
            let reason = Some(NO_STATE.1);
            s.shows("deferred", percent, "offroad", Some(PARK_LOST), reason);
        }
        const MODE: Park = (false, r2::MODE_BLOCKED);
        let mut s = Script::new(&[]);
        s.park = vec![MODE].into();
        assert_eq!(s.run(MODE).await, ("deferred", PARK));
        assert!(s.calls.borrow().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn only_a_missing_usb_baseline_downloads_ahead() {
        for (error, phase) in [
            (OLD_RECEIVER, "deferred"),
            (INVALID, "failed"),
            (FAIL, "failed"),
            (reason("ERROR signature"), "failed"),
            (reason("ERROR space"), "failed"),
        ] {
            let s = Script::new(&[Err(error)]);
            assert_eq!(s.run(OK).await, (phase, error));
            assert_eq!(*s.calls.borrow(), ["probe"]);
        }
        // A server shutdown must not start a new download either.
        for error in [PARK, BASE] {
            let mut s = Script::new(&[Err(error)]);
            s.stopped = true;
            assert_eq!(s.run(OK).await, ("deferred", error));
            assert_eq!(*s.calls.borrow(), ["probe"]);
        }
        let mut s = Script::new(&[Err(BASE)]);
        s.download = Err(PACKAGE);
        assert_eq!(s.run(OK).await, ("failed", PACKAGE));
        assert!(!s.calls.borrow().contains(&"install"));
        s.shows(
            "failed",
            54,
            "parked",
            Some("usb_pending"),
            Some(USB_REASON),
        );
    }

    #[test]
    fn downloads_stay_below_the_parked_only_range() {
        assert_eq!(download_percent(0, 793), 5);
        assert_eq!(download_percent(793, 793), 54);
        assert!(download_percent(u64::MAX, 1) < DOWNLOADED);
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
        // Installed: its files go, the next release stored by a PC stays.
        let next = [&stale, &dir.path().join("e".repeat(64))];
        for path in next {
            std::fs::write(path, bytes).unwrap();
        }
        std::fs::write(&tmp, bytes).unwrap();
        forget(dir.path(), std::slice::from_ref(&asset)).await;
        assert!(!path.exists() && !tmp.exists());
        assert!(next.iter().all(|path| path.exists()));
        prune_cache(dir.path(), &[]).await;
        assert!(!next.iter().any(|path| path.exists()));
        assert_eq!(std::fs::read(&other).unwrap(), bytes);
    }

    #[test]
    fn a_slow_or_dropped_download_goes_on_while_data_arrives() {
        const MB: u64 = 1_000_000;
        // 395 MB at 100 kB/s: ten minutes end each run, none of them stalls.
        let (mut size, mut runs, mut stalls) = (0, 0, 0);
        while size < 395 * MB {
            let now = size + 60 * MB;
            assert_eq!(
                after_failure(Some(28), size, now, &mut stalls),
                Next::Resume
            );
            (size, runs) = (now, runs + 1);
        }
        assert_eq!((runs, stalls), (7, 0));
        // Drops without data end the Pull, and new data starts the count again.
        for code in [6, 7, 18, 28, 35, 52, 55, 56, 92, 97] {
            let mut stalls = 0;
            let mut next = |now| after_failure(Some(code), 5 * MB, now, &mut stalls);
            assert_eq!(next(5 * MB), Next::Resume);
            assert_eq!(next(5 * MB + 9), Next::Resume);
            assert_eq!(next(7 * MB), Next::Resume);
            assert_eq!(next(5 * MB), Next::Resume);
            assert_eq!(next(5 * MB), Next::Resume);
            assert_eq!(next(5 * MB), Next::Stop);
        }
        // A refused resume, then an answer that waiting does not change.
        for code in [33, 36] {
            assert_eq!(after_failure(Some(code), MB, MB, &mut 0), Next::Restart);
            assert_eq!(after_failure(Some(code), 0, 0, &mut 0), Next::Stop);
        }
        for code in [None, Some(22), Some(23), Some(60), Some(63)] {
            assert_eq!(after_failure(code, 0, 9 * MB, &mut 0), Next::Stop);
        }
    }

    #[test]
    fn distinguishes_prerequisites_from_transfer_or_install_errors() {
        for issue in [
            PARK,
            PARK_DOWNLOADED,
            USB_DOWNLOADED,
            BASE,
            reason("ERROR park"),
            reason("ERROR usb"),
            reason("ERROR ls2"),
            reason("ERROR engine"),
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
        for issue in [
            PARK,
            PARK_DOWNLOADED,
            USB_DOWNLOADED,
            BASE,
            FAIL,
            OLD_RECEIVER,
            NO_ENGINE,
        ] {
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
    fn px429_to_px4214_releases_require_exact_parts_and_their_serial() {
        for (version, serial, second) in [
            ("px42902", 4, 398_280_076),
            ("px421102", 5, 398_280_076),
            ("px421202", 6, 398_280_076),
            ("px421402", 7, 399_659_452),
        ] {
            check_weighted_release(version, serial, second);
        }
        // The staged list is the signed serial 8 release.
        let raw = include_str!("../../../../../tools/jetlink/nx4_ccnc/jetson-release.json");
        let release = parse(raw).unwrap();
        assert_eq!(release.serial, 8);
        assert_eq!(release.files[2].name, "nx4-noo-px421402.tar.gz");
        assert!(signed_r2(&release));
    }

    fn check_weighted_release(version: &str, serial: i32, second: i64) {
        let mut data: serde_json::Value = serde_json::from_str(V1).unwrap();
        data["serial"] = serial.into();
        for (i, size) in [(1, 395_003_414), (2, second)] {
            let part = &mut data["files"][i];
            part["name"] = part["name"]
                .as_str()
                .unwrap()
                .replace("px420", version)
                .into();
            part["size"] = size.into();
        }
        assert!(signed_r2(&parse(&data.to_string()).unwrap()));
        for (path, bad) in [
            ("/serial", i64::from(serial) - 1),
            ("/files/1/size", second),
            ("/files/2/size", 395_003_414),
            // The weights size of the other generation.
            ("/files/2/size", 398_280_076 + 399_659_452 - second),
            ("/files/2/size", second + 1),
        ] {
            let mut data = data.clone();
            *data.pointer_mut(path).unwrap() = bad.into();
            assert!(parse(&data.to_string()).is_err(), "{path} {bad}");
        }
        assert!(!signed_r2(&parse(V1.trim()).unwrap()));
    }

    fn link(id: &str, sha: &str, generation: &str) -> serde_json::Value {
        let grid8 = [
            jetson_pick::PARALLAX421_ID,
            jetson_pick::NOO_V8_ID,
            jetson_pick::R2_ID,
        ]
        .contains(&id);
        json!({"state":"ready","transport":"usb","peer":{"protocol":2,"carrot_host":"jetson"},
          "generation":generation,"orin_hello_error":false,"orin_nx4_local":true,
          "orin_nx4_mode":if grid8 {id} else {"base"},
          "grid8_profile":if grid8 {json!(id)} else {serde_json::Value::Null},"sha256":sha,
          "telemetry":{"carrot_health":{"severity":"ok","addresses":[{"address":"10.1.2.3"},{"address":"192.168.60.34"}]}}})
    }

    const FIRST: &str = "0123456789abcdef0123456789abcdef";
    const SECOND: &str = "1123456789abcdef0123456789abcdef";
    const MODELS: [(&str, &str); 8] = [
        (jetson_pick::LS2_ID, jetson_pick::LS2_SHA),
        (jetson_pick::SPRINGBOK_ID, jetson_pick::SPRINGBOK_SHA),
        (jetson_pick::T6W5_ID, jetson_pick::T6W5_SHA),
        ("n16", jetson_pick::N16_SHA),
        ("n16-kr-v8", jetson_pick::KR_V8_SHA),
        (jetson_pick::PARALLAX421_ID, jetson_pick::PARALLAX_SHA),
        (jetson_pick::NOO_V8_ID, jetson_pick::PARALLAX_SHA),
        (jetson_pick::R2_ID, jetson_pick::R2_SHA),
    ];

    #[test]
    fn every_active_model_is_an_update_baseline_without_a_switch() {
        for (id, sha) in MODELS {
            let good = link(id, sha, FIRST);
            let (original, ip) = usb(&good).unwrap();
            assert_eq!((original.id, ip.octets()), (id, [192, 168, 60, 34]));
            for k in [
                "state",
                "transport",
                "peer",
                "generation",
                "orin_hello_error",
                "orin_nx4_local",
                "orin_nx4_mode",
                "sha256",
                "telemetry",
            ] {
                let mut bad = good.clone();
                bad[k] = serde_json::Value::Null;
                assert_eq!(usb(&bad), Err(BASE), "{id} {k}");
            }
            for (k, bad) in [
                ("sha256", json!("0".repeat(64))),
                ("generation", json!("0".repeat(32))),
                ("isolated_r2_check", json!(true)),
                ("severity", json!("error")),
                ("grid8_profile", json!("other")),
            ] {
                let mut other = good.clone();
                other[k] = bad;
                assert_eq!(usb(&other), Err(BASE), "{id} {k}");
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
    }

    #[test]
    fn reconnection_needs_a_new_session_of_the_same_model() {
        for (id, sha) in MODELS {
            let original = usb(&link(id, sha, FIRST)).unwrap().0;
            for (other, sha) in MODELS {
                assert!(!original.restored(&link(other, sha, FIRST)));
                let next = original.restored(&link(other, sha, SECOND));
                assert_eq!(next, other == id, "{id} {other}");
            }
            let seconds = if id == jetson_pick::LS2_ID { 90 } else { 180 };
            assert_eq!(reconnect_seconds(original), seconds);
        }
    }

    #[test]
    fn a_base_connection_after_the_update_is_reported_as_such() {
        for (id, sha) in MODELS {
            let original = usb(&link(id, sha, FIRST)).unwrap().0;
            for ready in [false, true] {
                assert_eq!(reconnected(original, ready, false, false), None);
                assert_eq!(reconnected(original, ready, true, false), Some(RESTORED));
                let expected = if ready && id == jetson_pick::NOO_V8_ID {
                    NOO_RETIRED
                } else {
                    ON_BASE
                };
                assert_eq!(reconnected(original, ready, false, true), Some(expected));
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_refused_or_released_hold_aborts_before_or_during_the_install() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hold.sock");
        assert_eq!(hold(&path, [7; 16]).await.err(), Some(BASE));
        let owner = tokio::net::UnixListener::bind(&path).unwrap();
        // A changed session or lost Park closes the request without `H`.
        for reply in [&b""[..], b"A", b"H"] {
            let answer = async {
                let (mut stream, _) = owner.accept().await.unwrap();
                let mut request = [0; 16];
                stream.read_exact(&mut request).await.unwrap();
                assert_eq!(request, [7; 16]);
                stream.write_all(reply).await.unwrap();
                (reply == b"H").then_some(stream)
            };
            let (lease, kept) = tokio::join!(hold(&path, [7; 16]), answer);
            if reply != b"H" {
                assert_eq!(lease.err(), Some(FAIL));
                continue;
            }
            let lease = lease.unwrap();
            assert_eq!(still_held(&lease), Ok(()));
            drop(kept);
            lease.readable().await.unwrap();
            assert_eq!(still_held(&lease), Err(FAIL));
        }
    }

    // No vehicle state exists here. The saved files alone never allow USB.
    #[test]
    fn without_a_fresh_parked_state_there_is_no_peer() {
        assert_eq!(peer(), Err(PARK));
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
