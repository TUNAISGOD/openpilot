//! One line per failed upload job, for diagnosis after the in-memory job is
//! gone. Best effort: a logging problem must never affect an upload.
use crate::{
    state::{Finish, Job},
    worker::Settings,
};
use regex::{Captures, Regex};
use serde_json::{json, Value};
use std::{
    fs::OpenOptions,
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::LazyLock,
};

const DEFAULT_PATH: &str = "/tmp/carrot_dashcam_upload.log";
const FILE_LIMIT: u64 = 64 * 1024;
/// Newest bytes kept when the file is full.
const KEEP: u64 = 32 * 1024;
const TEXT_LIMIT: usize = 240;
const SEGMENT_LIMIT: usize = 16;

#[derive(Default)]
pub(crate) struct Report {
    base_url: String,
    total: usize,
    secrets: Vec<String>,
}

impl Report {
    pub(crate) fn start(&mut self, settings: &Settings, total: usize) {
        self.base_url.clone_from(&settings.base_url);
        self.total = total;
        self.secret(&settings.token);
        self.secret(&settings.webhook);
    }

    /// Never write this value, even if a server repeats it in an error.
    pub(crate) fn secret(&mut self, value: &str) {
        if !value.is_empty() {
            self.secrets.push(value.to_owned());
        }
    }

    pub(crate) fn write(&self, finish: &Finish) {
        let path = std::env::var_os("CARROT_DASHCAM_UPLOAD_LOG")
            .filter(|path| !path.is_empty())
            .map_or_else(|| PathBuf::from(DEFAULT_PATH), PathBuf::from);
        let _ = append(&path, &self.line(finish));
    }

    fn line(&self, finish: &Finish) -> String {
        let result = finish.result.as_ref().unwrap_or(&Value::Null);
        let text = |value: &Value| value.as_str().map(|text| self.redact(text));
        let failed: Vec<_> = result["results"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["ok"] != true)
            .collect();
        let mut entry = json!({
            "time": chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
            "ok": finish.ok,
            "uploaded": result["uploaded"].as_u64().unwrap_or(0),
            "total": result["total"].as_u64().unwrap_or(self.total as u64),
            "target": match result["target"].as_str() {
                Some(target) => Some(target),
                None if self.base_url.contains("://") => Some("web"),
                None => None,
            },
            "base_url": host(&self.base_url),
            "error": finish
                .error
                .as_deref()
                .map(|error| self.redact(error))
                .or_else(|| text(&result["error"])),
            "failed_count": failed.len(),
            "failed": failed
                .iter()
                .take(SEGMENT_LIMIT)
                .map(|item| json!({
                    "segment": item["segment"].as_str().map(clean),
                    "error": text(&item["error"]),
                }))
                .collect::<Vec<_>>(),
        });
        if result["canceled"] == true {
            entry["canceled"] = json!(true);
        }
        let complete = &result["webComplete"];
        if complete["ok"] == false {
            entry["complete"] =
                json!({"status": complete["status"].as_u64(), "error": text(&complete["error"])});
        }
        format!("{entry}\n")
    }

    fn redact(&self, text: &str) -> String {
        static PATTERNS: LazyLock<Option<[Regex; 4]>> = LazyLock::new(|| {
            Some([
                Regex::new(r#"(?i)\b[a-z][a-z0-9+.-]*://[^\s"'<>]+"#).ok()?,
                Regex::new(r"(?i)\b(bearer|basic|jwt)\s+\S+").ok()?,
                Regex::new(
                    r#"(?i)([a-z_-]*(?:token|password|passwd|secret|authorization|signature|key))["']?\s*[=:]\s*["']?[^\s"'&,;}]+"#,
                )
                .ok()?,
                // A credential without a label. Segment and file names are shorter.
                Regex::new(r"[A-Za-z0-9_.+=~-]{32,}").ok()?,
            ])
        });
        let Some([url, scheme, field, opaque]) = &*PATTERNS else {
            return "[unavailable]".into();
        };
        let mut text = text.to_owned();
        for secret in &self.secrets {
            text = text.replace(secret.as_str(), "[redacted]");
        }
        let text = url.replace_all(&text, |found: &Captures<'_>| {
            host(&found[0]).unwrap_or_else(|| "[url]".into())
        });
        let text = scheme.replace_all(&text, "$1 [redacted]");
        let text = field.replace_all(&text, "$1=[redacted]");
        clean(&opaque.replace_all(&text, "[redacted]"))
    }
}

/// A job that ended without a result from its worker.
pub(crate) fn write_job(job: &Job) {
    let report = Report {
        base_url: job.remote_base_path.clone(),
        total: job.segments.len(),
        secrets: Vec::new(),
    };
    report.write(&Finish {
        ok: false,
        result: job.result.clone(),
        error: job.error.clone(),
        status: None,
    });
}

fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(TEXT_LIMIT)
        .collect()
}

/// Only `host[:port]`: no scheme, credentials, path or query.
fn host(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '\\', '?', '#']).next()?;
    let address = authority.rsplit('@').next()?;
    let (name, port) = match address.rsplit_once(':') {
        Some((name, port)) if !port.contains(']') => (name, port),
        _ => (address, ""),
    };
    let valid = !name.is_empty()
        && name.len() <= 253
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_[]:".contains(&byte))
        && port.len() <= 5
        && port.bytes().all(|byte| byte.is_ascii_digit());
    valid.then(|| address.to_owned())
}

fn append(path: &Path, line: &str) -> io::Result<()> {
    // /tmp is shared: never follow a link, and never wait on a pipe.
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(flags.bits().cast_signed())
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let size = metadata.len();
    let mut kept = Vec::new();
    if size + line.len() as u64 > FILE_LIMIT {
        file.seek(SeekFrom::Start(size.saturating_sub(KEEP)))?;
        (&mut file).take(KEEP).read_to_end(&mut kept)?;
        // Drop the line that the cut went through.
        let start = kept.iter().position(|byte| *byte == b'\n');
        kept.drain(..start.map_or(kept.len(), |index| index + 1));
        file.set_len(0)?;
    }
    kept.extend_from_slice(line.as_bytes());
    file.seek(SeekFrom::End(0))?;
    file.write_all(&kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn report(base_url: &str) -> Report {
        Report {
            base_url: base_url.into(),
            total: 3,
            secrets: vec!["short-pw".into()],
        }
    }

    fn finish(result: Value, error: Option<&str>) -> Finish {
        Finish {
            ok: false,
            result: Some(result),
            error: error.map(str::to_owned),
            status: None,
        }
    }

    #[test]
    fn a_failed_job_keeps_its_counts_and_segment_errors() {
        let result = json!({
            "ok": false, "uploaded": 1, "total": 2, "target": "web",
            "meta": {"serial": "private-serial"}, "remoteBasePath": "https://x/routes/",
            "webComplete": {"ok": false, "error": "timeout: connect"},
            "results": [
                {"ok": true, "segment": "route--0"},
                {"ok": false, "segment": "route--1", "error": "rlog.zst: io: Broken pipe\n(os error 32)"},
            ],
        });
        let line = report("https://lunabox.example.org:18443").line(&finish(result, None));
        assert_eq!(line.matches('\n').count(), 1);
        assert!(!line.contains("private-serial"));
        let entry: Value = serde_json::from_str(&line).unwrap();
        assert!(chrono::DateTime::parse_from_rfc3339(entry["time"].as_str().unwrap()).is_ok());
        assert_eq!(entry["ok"], false);
        assert_eq!(entry["uploaded"], 1);
        assert_eq!(entry["total"], 2);
        assert_eq!(entry["target"], "web");
        assert_eq!(entry["base_url"], "lunabox.example.org:18443");
        assert_eq!(entry["failed_count"], 1);
        assert_eq!(
            entry["failed"],
            json!([{"segment": "route--1", "error": "rlog.zst: io: Broken pipe (os error 32)"}])
        );
        assert_eq!(entry["complete"]["error"], "timeout: connect");
    }

    #[test]
    fn credentials_never_reach_the_log() {
        let token = "q7".repeat(22);
        for error in [
            "bad URL https://user:hunter2@host.example:8443/a/hunter2?token=hunter2#hunter2",
            "Authorization: Bearer hunter2",
            "authorization: basic hunter2",
            r#"{"access_token":"hunter2","ok":false}"#,
            "password=hunter2&api_key=hunter2",
            "server repeated short-pw",
            &format!("unknown session {token}"),
        ] {
            let result = json!({"results": [{"segment": "route--1", "error": error}]});
            let line = report("https://user:hunter2@host.example:8443/hunter2?key=hunter2")
                .line(&finish(result, Some(error)));
            for secret in ["hunter2", "short-pw", "user", &token] {
                assert!(!line.contains(secret), "{line}");
            }
            assert!(line.contains(r#""base_url":"host.example:8443""#), "{line}");
        }
    }

    #[test]
    fn only_a_plain_host_and_port_are_kept() {
        for (url, expected) in [
            ("https://a.example", Some("a.example")),
            ("https://[2001:db8::1]:443/x", Some("[2001:db8::1]:443")),
            ("https://[2001:db8::1]", Some("[2001:db8::1]")),
            ("https://u:p@w@a.example:1/x", Some("a.example:1")),
            ("https://name:secret", None),
            ("https://name:secret\\@a.example", None),
            ("https://", None),
            ("routes/car device/", None),
            ("", None),
        ] {
            assert_eq!(host(url).as_deref(), expected, "{url}");
        }
    }

    #[test]
    fn lines_and_the_file_stay_bounded() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("log");
        let results: Vec<_> = (0..500)
            .map(|index| json!({"segment": format!("route--{index}"), "error": "\u{1f600}\"".repeat(400)}))
            .collect();
        let line = report("").line(&finish(json!({"results": results}), Some("")));
        assert!((line.len() as u64) < KEEP);
        let entry: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(entry["failed_count"], 500);
        assert_eq!(entry["failed"].as_array().unwrap().len(), SEGMENT_LIMIT);
        let error = entry["failed"][0]["error"].as_str().unwrap();
        assert_eq!(error.chars().count(), TEXT_LIMIT);
        for index in 0..200 {
            append(&path, &format!("{{\"index\":{index},{}", &line[1..])).unwrap();
            assert!(fs::metadata(&path).unwrap().len() <= FILE_LIMIT);
        }
        let text = fs::read_to_string(&path).unwrap();
        let entries: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(entries.last().unwrap()["index"], 199);
        // A larger file from elsewhere is brought back under the limit.
        fs::write(&path, vec![b'x'; 200 * 1024]).unwrap();
        append(&path, "{}\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}\n");
    }

    #[test]
    fn unusable_paths_are_errors_without_side_effects() {
        let root = tempfile::tempdir().unwrap();
        let (target, link) = (root.path().join("target"), root.path().join("link"));
        fs::write(&target, "keep").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        for path in [root.path(), &link, Path::new("/proc/missing/log")] {
            assert!(append(path, "{}\n").is_err(), "{path:?}");
        }
        assert_eq!(fs::read_to_string(target).unwrap(), "keep");
    }
}
