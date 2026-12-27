//! Runs the real worker against a closed loopback port.
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    net::TcpListener,
    path::Path,
    process::{Command, Stdio},
};

fn run_worker(root: &Path, log: &Path) -> (u16, Value) {
    let segment = "00000001--0123456789--0";
    fs::create_dir_all(root.join(segment)).unwrap();
    fs::write(root.join(segment).join("rlog.zst"), b"log").unwrap();
    let port = {
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        closed.local_addr().unwrap().port()
    };
    let launch = json!({
        "parent_pid": std::process::id(), "root": root, "id": "test", "segments": [segment],
        "settings": {
            "root": root, "token": "configured-secret", "webhook": "", "concurrency": 1,
            "base_url": format!("http://user:url-secret@127.0.0.1:{port}"),
            "metadata": {"deviceId": "test_device", "carName": "car"},
        },
    });
    let mut worker = Command::new(env!("CARGO_BIN_EXE_openpilot-dashcam-upload"))
        .arg("--worker")
        .env("CARROT_DASHCAM_UPLOAD_LOG", log)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut control = worker.stdin.take().unwrap();
    writeln!(control, "{launch}").unwrap();
    let output = worker.wait_with_output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let finish: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    assert_eq!(finish["event"], "finish");
    (port, finish["patch"].clone())
}

#[test]
fn a_failed_job_leaves_one_line_without_credentials() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("upload.log");
    let (port, patch) = run_worker(root.path(), &log);
    assert_eq!(patch["ok"], false);
    let text = fs::read_to_string(&log).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(!text.contains("secret"), "{text}");
    let entry: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(entry["base_url"], format!("127.0.0.1:{port}"));
    assert_eq!(
        (&entry["uploaded"], &entry["total"]),
        (&json!(0), &json!(1))
    );
    assert_eq!(entry["failed"][0]["segment"], "00000001--0123456789--0");
    let error = entry["failed"][0]["error"].as_str().unwrap();
    assert!(error.starts_with("rlog.zst: "), "{error}");
}

#[test]
fn an_unwritable_log_does_not_change_the_job_result() {
    let root = tempfile::tempdir().unwrap();
    let (_, patch) = run_worker(root.path(), root.path());
    assert_eq!(patch["ok"], false);
    assert_eq!(patch["result"]["total"], 1);
}
