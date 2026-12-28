mod context;
mod upload;
use context::{Context, Transfer};

use crate::{
    catalog, failure_log, metadata, report,
    state::{Finish, Progress},
    worker::{self, Event, Output, Selection, Settings},
    Error,
};
use openpilot_web_upload::SessionMode;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
};

fn lock<T>(value: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>, Error> {
    value
        .lock()
        .map_err(|error| Error::Runtime(error.to_string()))
}
fn source_error(error: Error) -> String {
    match error {
        Error::Http { status: 400, .. } => "Bad Request".into(),
        Error::Http { status: 404, .. } => "Not Found".into(),
        Error::Http { status: 409, .. } => "Conflict".into(),
        error => error.to_string(),
    }
}
fn pool<T: Send + 'static>(
    total: usize,
    concurrency: usize,
    action: impl Fn(usize) -> T + Send + Sync + 'static,
) -> mpsc::Receiver<(usize, T)> {
    let (sender, receiver) = mpsc::channel();
    let next = Arc::new(AtomicUsize::new(0));
    let action = Arc::new(action);
    for _ in 0..concurrency.min(total) {
        let (next, action, sender) = (next.clone(), action.clone(), sender.clone());
        thread::spawn(move || loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= total {
                break;
            }
            if sender.send((index, action(index))).is_err() {
                break;
            }
        });
    }
    receiver
}
pub(crate) fn run(
    mut settings: Settings,
    segments: Vec<String>,
    selection: Selection,
    canceled: Arc<AtomicBool>,
    output: Output,
    failure: &mut failure_log::Report,
) -> Result<Finish, Error> {
    let webdav = settings
        .private_upload
        .as_deref()
        .map(openpilot_web_upload::WebDav::load)
        .transpose()
        .map_err(openpilot_web_upload::Error::from)?
        .flatten();
    let fields = metadata::fields(&settings.metadata)?;
    let device = openpilot_web_upload::device_id(&fields)?;
    let car = settings
        .metadata
        .get("carName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("none");
    let directory = format!("{car} {device}").trim().to_owned();
    if matches!(selection, Selection::Pin(_)) {
        settings.token = openpilot_web_upload::create_default_dashcam_session(&fields)?;
    } else if webdav.is_none() && settings.token.is_empty() {
        settings.token =
            openpilot_web_upload::create_session(&settings.base_url, &fields, SessionMode::Async)?;
    }
    failure.secret(&settings.token);
    let remote = if webdav.is_some() {
        format!("routes/{directory}/")
    } else {
        format!("{}/routes/{directory}/", settings.base_url).replace('\\', "/")
    };
    let total = segments.len();
    let context = Arc::new(Context {
        settings,
        webdav,
        segments,
        selection,
        canceled,
        output,
        transfer: Mutex::new(Transfer {
            results: vec![None; total],
            ..Transfer::default()
        }),
        remote,
        device,
    });
    context.output.emit(Event::Context {
        metadata: context.settings.metadata.clone(),
        remote_base_path: context.remote.clone(),
    })?;
    context.output.emit(Event::Partial {
        results: Vec::new(),
    })?;
    context.progress(Progress {
        message: Some("Preparing upload".into()),
        current: Some(0),
        total: Some(total as i64),
        percent: Some(0.0),
        phase: Some("preparing".into()),
        phase_current: Some(0),
        phase_total: Some(total as i64),
        ..Progress::default()
    })?;
    match execute(context.clone()) {
        Ok(result) => Ok(Finish {
            ok: result["ok"] == true,
            result: Some(result),
            error: None,
            status: None,
        }),
        Err(Error::Canceled) => context.cancel_result(),
        Err(error) => Err(error),
    }
}
fn upload_concurrency(
    configured: usize,
    explicit: Option<&str>,
    hotspot: impl FnOnce() -> bool,
) -> usize {
    match explicit.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => worker::concurrency(Some(value)),
        None if hotspot() => 1,
        None => configured.clamp(1, 6),
    }
}

fn execute(context: Arc<Context>) -> Result<Value, Error> {
    context.check()?;
    let total = context.segments.len();
    let explicit = std::env::var("CARROT_WEB_UPLOAD_CONCURRENCY").ok();
    let concurrency = upload_concurrency(context.settings.concurrency, explicit.as_deref(), || {
        context.webdav.is_none()
            && openpilot_web_upload::uses_hotspot_route(&context.settings.base_url)
    });
    let prepare = context.clone();
    let receiver = pool(total, concurrency, move |index| match &prepare.selection {
        Selection::Configured(all) => {
            catalog::segment_dir(&prepare.settings.root, &prepare.segments[index])
                .and_then(|path| catalog::file_summary_scoped(&path, *all))
                .map_err(source_error)
        }
        Selection::Pin(opened) => Ok(opened[index].summary.clone()),
    });
    let mut prepared = vec![Err("segment preparation did not complete".to_owned()); total];
    let mut count = 0;
    for (index, result) in receiver {
        prepared[index] = result;
        count += 1;
        context.check()?;
        context.progress(Progress {
            message: Some(format!("Prepared {count}/{total}")),
            current: Some(count as i64),
            total: Some(total as i64),
            percent: Some(if total > 0 {
                (count as f64 / total as f64 * 8.0).round_ties_even()
            } else {
                8.0
            }),
            phase: Some("preparing".into()),
            phase_current: Some(count as i64),
            phase_total: Some(total as i64),
            ..Progress::default()
        })?;
    }
    let bytes = prepared
        .iter()
        .filter_map(|result| result.as_ref().ok())
        .flatten()
        .try_fold(0u64, |sum, file| sum.checked_add(file.size))
        .ok_or_else(|| Error::Runtime("upload size overflow".into()))?;
    context.progress(Progress {
        message: Some("Uploading files".into()),
        current: Some(0),
        total: Some(total as i64),
        percent: Some(8.0),
        phase: Some("uploading".into()),
        phase_current: Some(0),
        phase_total: Some(if bytes > 0 { bytes } else { total as u64 } as i64),
        bytes_current: Some(0),
        bytes_total: Some(bytes as i64),
        bytes_per_second: Some(0),
    })?;
    {
        let mut transfer = lock(&context.transfer)?;
        transfer.total_bytes = bytes;
        transfer.samples.push_back((worker::clock().monotonic, 0));
    }
    let upload = context.clone();
    let receiver = pool(total, concurrency, move |index| {
        upload::upload_one(&upload, index, &prepared[index])
    });
    for (_, result) in receiver {
        result?;
    }
    context.check()?;
    let results = lock(&context.transfer)?.results();
    let uploaded = results.iter().filter(|item| item["ok"] == true).count();
    let mut result = json!({"ok":uploaded==results.len(),"uploaded":uploaded,"total":results.len(),"uploadedAt":chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),"target":context.target(),"deviceId":context.device,"remoteBasePath":context.remote,"meta":context.settings.metadata,"results":results,"message":format!("{uploaded}/{} uploaded",results.len())});
    result["shareText"] = json!(report::share_text(&result));
    context.notified("Sending notification", 98.0, 0)?;
    context.check()?;
    if matches!(context.selection, Selection::Pin(_)) {
        let completion = openpilot_web_upload::send_default_dashcam_complete(
            &context.settings.token,
            &metadata::fields(&result)?,
        );
        record_original_completion(&mut result, completion);
    } else if context.webdav.is_none() {
        result["webComplete"] = openpilot_web_upload::send_complete(
            &context.settings.base_url,
            &context.settings.token,
            &metadata::fields(&result)?,
        );
    } else {
        result["storageOnly"] = json!(true);
    }
    context.notified("Sending notification", 99.0, 1)?;
    result["discord"] = metadata::send_webhook(&context.settings.webhook, &result);
    context.notified("Finalizing upload", 99.0, 2)?;
    Ok(result)
}

fn record_original_completion(result: &mut Value, completion: Value) {
    result["webComplete"] = completion;
    if result["webComplete"]["ok"] != true {
        let warning =
            "원본전송 완료 여부를 확인하지 못했습니다. 서버에 이미 저장된 파일이 있을 수 있습니다.";
        result["ok"] = json!(false);
        result["error"] = json!(warning);
        result["message"] = json!(warning);
        let report = result["shareText"].as_str().unwrap_or_default();
        result["shareText"] = json!(format!("{warning}\n\n{report}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_completion_updates_the_job_and_share_text_but_preserves_file_results() {
        let mut result = json!({
            "ok": true, "uploaded": 1, "total": 1, "results": [{"ok": true}],
            "message": "1/1 uploaded", "shareText": "route--0 OK"
        });
        let mut confirmed = result.clone();
        record_original_completion(&mut confirmed, json!({"ok":true}));
        assert_eq!(confirmed["ok"], true);
        assert_eq!(confirmed["shareText"], result["shareText"]);
        record_original_completion(&mut result, json!({"ok":false,"status":503}));
        assert_eq!(result["ok"], false);
        assert_eq!(result["webComplete"]["status"], 503);
        assert_eq!(result["error"], result["message"]);
        assert_eq!(result["results"][0]["ok"], true);
        let report = result["shareText"].as_str().unwrap();
        assert!(report.starts_with("원본전송 완료 여부를 확인하지 못했습니다."));
        assert!(report.ends_with("route--0 OK"));
    }

    #[test]
    fn web_and_pin_workers_respect_explicit_concurrency_before_route_defaults() {
        assert_eq!(upload_concurrency(3, None, || true), 1);
        assert_eq!(upload_concurrency(3, Some(""), || true), 1);
        assert_eq!(upload_concurrency(3, Some(" "), || true), 1);
        assert_eq!(upload_concurrency(4, Some(" \t"), || false), 4);
        assert_eq!(upload_concurrency(3, None, || false), 3);
        for value in ["1", "3", " 5 ", "12"] {
            assert_eq!(
                upload_concurrency(3, Some(value), || panic!()),
                worker::concurrency(Some(value))
            );
        }
    }
}
