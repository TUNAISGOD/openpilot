//! On-demand export only. Never write into the catalog, cache annotated frames or
//! send a movie before both children have exited and the frame count is known.
mod stamp;

use super::{
    Dashcam,
    media::{Media, memory},
};
use carrot_platform::dashcam::{Source, SourceKind};
use carrot_protocol::{
    ErrorCode,
    dashcam::{BlackboxCamera, BlackboxDownload},
};
use cereal_bridge::recording::{self, Timeline};
use stamp::{Stamp, label};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    process::Stdio,
    sync::Arc,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::OwnedSemaphorePermit,
};

const MIB: u64 = 1024 * 1024;
pub(crate) const OUTPUT_LIMIT: u64 = 96 * MIB;

pub(crate) enum Error {
    Catalog(ErrorCode),
    Clock,
    Failed,
}

impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Failed
    }
}

pub(crate) struct Movie {
    pub file: File,
    pub name: String,
    pub size: u64,
}

// A cancelled blocking read stops at the next buffer refill. Keep its slot until it exits.
struct Log<'a>(Box<dyn Read>, &'a Arc<OwnedSemaphorePermit>);
impl Read for Log<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if Arc::strong_count(self.1) == 1 {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        self.0.read(bytes)
    }
}

fn timeline(
    source: Source,
    camera: Option<BlackboxCamera>,
    slot: &Arc<OwnedSemaphorePermit>,
) -> Option<Timeline> {
    if Arc::strong_count(slot) == 1 || source.size > 64 * MIB {
        return None;
    }
    let input = source.file.take(source.size);
    let reader: Box<dyn Read> = match source.name {
        "qlog.zst" | "rlog.zst" => {
            let mut decoder = zstd::Decoder::new(input).ok()?;
            decoder.window_log_max(24).ok()?;
            Box::new(decoder)
        }
        "qlog.bz2" | "rlog.bz2" => Box::new(bzip2::read::MultiBzDecoder::new(input)),
        "qlog" | "rlog" => Box::new(input),
        _ => return None,
    };
    recording::read(Log(reader, slot), camera)
}

fn command(path: &Path) -> Command {
    let mut cmd = Command::new("/usr/bin/nice");
    cmd.env_clear()
        .env("MALLOC_ARENA_MAX", "2")
        .arg("-n")
        .arg("15")
        .arg("/usr/bin/prlimit")
        .arg("--as=805306368")
        .arg(format!("--fsize={OUTPUT_LIMIT}"))
        .arg("--")
        .arg(path)
        .args(["-v", "error", "-threads", "1", "-max_alloc", "33554432"])
        .stderr(Stdio::null())
        .kill_on_drop(true);
    cmd
}

async fn dimensions(exe: &Path, input: &File) -> Result<(usize, usize), Error> {
    // AGNOS packages ffprobe alongside ffmpeg. Do not auto-detect a file or a protocol.
    let mut probe = command(&exe.with_file_name("ffprobe"))
        .args([
            "-max_pixels",
            "4194304",
            "-protocol_whitelist",
            "file",
            "-f",
            "hevc",
        ])
        .args([
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "csv=p=0",
        ])
        .arg("/proc/self/fd/0")
        .stdin(input.try_clone()?)
        .stdout(Stdio::piped())
        .spawn()?;
    let mut text = String::new();
    probe
        .stdout
        .take()
        .ok_or(Error::Failed)?
        .take(64)
        .read_to_string(&mut text)
        .await?;
    if text.len() >= 64 || !probe.wait().await?.success() {
        return Err(Error::Failed);
    }
    let (w, h) = text.trim().split_once(',').ok_or(Error::Failed)?;
    let w: usize = w.parse().map_err(|_| Error::Failed)?;
    let h: usize = h.parse().map_err(|_| Error::Failed)?;
    if !(320..=2560).contains(&w)
        || !(180..=1440).contains(&h)
        || !w.is_multiple_of(2)
        || !h.is_multiple_of(2)
    {
        return Err(Error::Failed);
    }
    Ok((w, h))
}

impl Media {
    pub(crate) async fn blackbox(
        &self,
        catalog: &Dashcam,
        segment: String,
        request: BlackboxDownload,
        slot: &Arc<OwnedSemaphorePermit>,
    ) -> Result<Movie, Error> {
        let (kind, camera) = match request.camera {
            BlackboxCamera::Fcamera => (SourceKind::Front, "fcamera"),
            BlackboxCamera::Ecamera => (SourceKind::Wide, "ecamera"),
        };
        let (mut sources, tail) = catalog
            .lookup(move |c| {
                let sources = c.sources(&segment)?;
                let (route, _) = segment
                    .rsplit_once("--")
                    .ok_or(carrot_platform::dashcam::Error::Invalid)?;
                // Clocks arrive every ten seconds. The short final segment can have
                // none, so also consider its predecessor. Never use an older route.
                let tail = c
                    .segments(route, 0, 2, true)?
                    .items
                    .into_iter()
                    .take_while(|last| last.segment != segment)
                    .map(|last| c.sources(&last.segment))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((sources, tail))
            })
            .await
            .map_err(Error::Catalog)?;
        let mut take = |kind| {
            let pos = sources.iter().position(|(k, _)| *k == kind)?;
            Some(sources.swap_remove(pos).1)
        };
        let video = take(kind)
            .filter(|s| s.name.ends_with(".hevc"))
            .ok_or(Error::Catalog(ErrorCode::NotFound))?;
        if video.size > 256 * MIB {
            return Err(Error::Failed);
        }
        let logs = [take(SourceKind::Qlog), take(SourceKind::Rlog)];
        let lease = slot.clone();
        let times = tokio::task::spawn_blocking(move || {
            let data = logs
                .into_iter()
                .flatten()
                .find_map(|log| timeline(log, Some(request.camera), &lease))?;
            let reference = tail.into_iter().find_map(|mut sources| {
                [SourceKind::Qlog, SourceKind::Rlog]
                    .into_iter()
                    .find_map(|kind| {
                        let i = sources.iter().position(|(k, _)| *k == kind)?;
                        timeline(sources.swap_remove(i).1, None, &lease)
                    })
            });
            if reference.is_some_and(|later| !data.agrees_with(&later)) {
                return None;
            }
            Some(data.frames)
        })
        .await
        .map_err(|_| Error::Failed)?
        .ok_or(Error::Clock)?;
        let (w, h) = dimensions(&self.executable, &video.file).await?;
        let stamp = Stamp::new(w, h, request.corner);
        let dimensions = format!("{w}x{h}");
        let common = ["-nostdin", "-xerror", "-filter_threads", "1"];
        let mut decoder = command(&self.executable)
            .args(common)
            .args([
                "-max_pixels",
                "4194304",
                "-protocol_whitelist",
                "file",
                "-f",
                "hevc",
            ])
            .args([
                "-i",
                "/proc/self/fd/0",
                "-map",
                "0:v:0",
                "-an",
                "-sn",
                "-dn",
            ])
            .args([
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "yuv420p",
                "-threads",
                "1",
            ])
            .args(["-c:v", "rawvideo", "-f", "rawvideo", "pipe:1"])
            .stdin(video.file)
            .stdout(Stdio::piped())
            .spawn()?;
        let mut frames = decoder.stdout.take().ok_or(Error::Failed)?;
        let file = memory().map_err(|_| Error::Failed)?;
        // loggerd writes 20 fps raw HEVC. Preserve every picture, using its actual SOF
        // for the label even when dropped captures cause a gap in the wall clock.
        let mut encoder = command(&self.executable)
            .args(common)
            .args([
                "-protocol_whitelist",
                "pipe",
                "-f",
                "rawvideo",
                "-pixel_format",
                "yuv420p",
            ])
            .args([
                "-video_size",
                &dimensions,
                "-framerate",
                "20",
                "-i",
                "pipe:0",
            ])
            .args([
                "-an",
                "-sn",
                "-dn",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "20",
            ])
            .args([
                "-threads", "2", "-maxrate", "10M", "-bufsize", "10M", "-pix_fmt", "yuv420p",
            ])
            .args([
                "-movflags",
                "+faststart",
                "-fs",
                &(OUTPUT_LIMIT + 1).to_string(),
            ])
            .args(["-y", "-f", "mp4", "/proc/self/fd/1"])
            .stdin(Stdio::piped())
            .stdout(file.try_clone()?)
            .spawn()?;
        let mut sink = encoder.stdin.take().ok_or(Error::Failed)?;
        let mut frame = vec![0; w * h * 3 / 2];
        let mut text = label(times[0]);
        let name = format!(
            "{}_{}_{}_blackbox.mp4",
            &text[..10],
            text[11..19].replace(':', ""),
            camera
        );
        let mut second = times[0] / 1_000_000_000;
        for ns in times {
            if ns / 1_000_000_000 != second {
                text = label(ns);
                second = ns / 1_000_000_000;
            }
            frames
                .read_exact(&mut frame)
                .await
                .map_err(|err| match err.kind() {
                    io::ErrorKind::UnexpectedEof => Error::Clock,
                    _ => Error::Failed,
                })?;
            stamp.burn(&mut frame, &text);
            sink.write_all(&frame).await?;
        }
        drop(sink);
        if frames.read(&mut [0]).await? != 0 {
            return Err(Error::Clock);
        }
        if !decoder.wait().await?.success() || !encoder.wait().await?.success() {
            return Err(Error::Failed);
        }
        let size = file.metadata()?.len();
        if !(1..=OUTPUT_LIMIT).contains(&size) {
            return Err(Error::Failed);
        }
        Ok(Movie { file, name, size })
    }
}
