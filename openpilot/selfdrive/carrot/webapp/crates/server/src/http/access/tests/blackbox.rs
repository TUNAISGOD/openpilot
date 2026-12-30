use super::*;
use crate::{
    http::{Dashcam, HostSources, SettingsRoot, router_with_sources},
    jobs::JobStore,
};
use std::{fs, os::unix::fs::symlink, path::PathBuf};

const SEGMENT: &str = "00000010--0000000001--3";
const EXPORT: &str = "/api/v1/logs/segments/00000010--0000000001--3/blackbox";
const FRONT: &str = r#"{"camera":"fcamera","corner":"bottom_right"}"#;

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> (Fixture, Router) {
    let root = std::env::temp_dir().join(format!("cw-blackbox-{}", getrandom::u64().unwrap()));
    let segment = root.join(SEGMENT);
    fs::create_dir_all(&segment).unwrap();
    fs::create_dir(root.join("d")).unwrap();
    fs::write(segment.join("fcamera.hevc"), b"original").unwrap();
    fs::write(segment.join("ecamera.ts"), b"transport").unwrap();
    fs::write(segment.join("rlog"), b"bad clock").unwrap();
    let app = router_with_sources(
        access(),
        JobStore::memory(),
        None,
        SettingsRoot::read_only(root.clone(), "d".into()),
        Default::default(),
        HostSources {
            dashcam: Some(Dashcam::new(root.clone())),
            ffmpeg: Some("/missing/ffmpeg".into()),
            ..Default::default()
        },
    );
    (Fixture(root), app)
}

fn export(path: &str, body: &str) -> Request {
    let mut req = request(Method::POST, path);
    req.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    *req.body_mut() = Body::from(body.to_owned());
    req
}

#[tokio::test]
async fn onroad_or_unknown_blocks_only_blackbox() {
    let (f, app) = fixture();
    let put = |key: &str, v: &str| fs::write(f.0.join("d").join(key), v).unwrap();
    for (key, value) in [
        ("IsOnroad", "1"),
        ("IsOffroad", "1"),
        ("IsOnroad", "bad"),
        ("IsEngaged", "1"),
        ("IsOnroad", "0"),
    ] {
        put(key, value);
        let response = app.clone().oneshot(export(EXPORT, FRONT)).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let data: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
        assert_eq!(
            data["detail"],
            "주차 상태에서만 블랙박스 워터마크 변환이 가능합니다"
        );
        let original = request(
            Method::GET,
            &format!("/api/v1/logs/segments/{SEGMENT}/sources/front"),
        );
        let response = app.clone().oneshot(original).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), 1024).await.unwrap(),
            "original"
        );
    }
    put("IsEngaged", "0");
    let response = app.oneshot(export(EXPORT, FRONT)).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn only_explicit_same_origin_camera_and_corner_on_a_pinned_hevc_file() {
    let (f, app) = fixture();
    fs::write(f.0.join("d/IsOffroad"), "1").unwrap();
    fs::write(f.0.join("d/IsOnroad"), "0").unwrap();
    let mut foreign = export(EXPORT, FRONT);
    foreign.headers_mut().remove(header::ORIGIN);
    send(&app, foreign, StatusCode::FORBIDDEN).await;
    for body in [
        r#"{"camera":"dcamera","corner":"top_left"}"#,
        r#"{"camera":"fcamera","corner":"bottom_left"}"#,
        r#"{"camera":"fcamera","corner":"top_right","args":"-y"}"#,
        r#"{"camera":"../fcamera","corner":"top_right"}"#,
        r#"{"camera":"ecamera"}"#,
    ] {
        send(&app, export(EXPORT, body), StatusCode::BAD_REQUEST).await;
    }
    send(
        &app,
        export("/api/v1/logs/segments/..%2Frlog/blackbox", FRONT),
        StatusCode::BAD_REQUEST,
    )
    .await;
    send(
        &app,
        export(&format!("{EXPORT}?args=x"), FRONT),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let wide = r#"{"camera":"ecamera","corner":"top_left"}"#;
    send(&app, export(EXPORT, wide), StatusCode::NOT_FOUND).await;
    symlink("fcamera.hevc", f.0.join(SEGMENT).join("ecamera.hevc")).unwrap();
    send(&app, export(EXPORT, wide), StatusCode::NOT_FOUND).await;
}
