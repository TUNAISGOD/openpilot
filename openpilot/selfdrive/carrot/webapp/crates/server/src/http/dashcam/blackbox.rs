use super::{
    ApiPath, Extension, Json, JsonRejection, LogSources, RawQuery, Response, invalid_json,
    unavailable,
};
use crate::http::{SettingsSource, failure};
use axum::http::StatusCode;
use carrot_protocol::{ErrorCode, dashcam::BlackboxDownload};
#[cfg(feature = "openapi")]
use {super::Binary, carrot_protocol::ApiError};

pub(crate) const DASHCAM_BLACKBOX: &str = "/api/v1/logs/segments/{segment}/blackbox";

#[cfg_attr(feature = "openapi", utoipa::path(post, path = DASHCAM_BLACKBOX,
    params(("segment" = String, Path)), request_body = BlackboxDownload, responses(
    (status = 200, description = "H.264 MP4 with KST date and time burned into one camera recording", body = inline(Binary), content_type = "video/mp4", headers(("Content-Disposition" = String))),
    (status = 409, description = "Offroad state cannot be confirmed", body = ApiError, content_type = "application/problem+json"),
    (status = 422, description = "Recording time or camera index unavailable", body = ApiError, content_type = "application/problem+json"),
    (status = 429, description = "Another export is running", body = ApiError, content_type = "application/problem+json"),
    (status = "default", description = "Request failed", body = ApiError, content_type = "application/problem+json")
)))]
pub(crate) async fn download_blackbox(
    ApiPath(id, segment): ApiPath,
    Extension(logs): Extension<LogSources>,
    Extension(settings): Extension<SettingsSource>,
    RawQuery(query): RawQuery,
    body: Result<Json<BlackboxDownload>, JsonRejection>,
) -> Response {
    if query.is_some() {
        return failure(id, StatusCode::BAD_REQUEST, ErrorCode::InvalidRequest);
    }
    let request = match body {
        Ok(Json(request)) => request,
        Err(err) => return invalid_json(id, err),
    };
    #[cfg(target_os = "linux")]
    return linux::download(id, segment, logs, settings, request).await;
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (logs, settings, request, segment);
        unavailable(id)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::{
        dashcam::blackbox::{Error, Movie},
        http::{RequestId, problem_with_detail, settings::request_error},
    };
    use axum::{body::Body, http::header};
    use carrot_platform::ReadError;
    use futures_util::stream::try_unfold;
    use std::{
        io::{self, Seek},
        sync::Arc,
        time::Duration,
    };
    use tokio::{
        io::AsyncReadExt,
        sync::OwnedSemaphorePermit,
        time::{sleep, timeout},
    };

    async fn parked(settings: &SettingsSource) -> bool {
        let settings = settings.clone();
        tokio::task::spawn_blocking(move || {
            let Ok(params) = settings.params() else {
                return false;
            };
            let flag = |key| params.setting_with_version(key).map(|(value, _)| value);
            flag("IsOffroad").as_deref() == Ok("1")
                && flag("IsOnroad").as_deref() == Ok("0")
                && matches!(
                    flag("IsEngaged").as_deref(),
                    Ok("0") | Err(ReadError::MissingKey)
                )
        })
        .await
        .unwrap_or(false)
    }

    fn onroad(id: RequestId) -> Response {
        problem_with_detail(
            id,
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            None,
            Some("주차 상태에서만 블랙박스 워터마크 변환이 가능합니다"),
        )
    }

    pub(super) async fn download(
        id: RequestId,
        segment: String,
        logs: LogSources,
        settings: SettingsSource,
        request: BlackboxDownload,
    ) -> Response {
        let (Some(source), Some(media)) = (logs.dashcam, logs.media) else {
            return unavailable(id);
        };
        if !parked(&settings).await {
            return onroad(id);
        }
        let Ok(slot) = media.blackbox.clone().try_acquire_owned() else {
            return failure(id, StatusCode::TOO_MANY_REQUESTS, ErrorCode::Unavailable);
        };
        let slot = Arc::new(slot);
        let guard = async {
            loop {
                sleep(Duration::from_millis(250)).await;
                if !parked(&settings).await {
                    break;
                }
            }
        };
        let export = media.blackbox(&source, segment, request, &slot);
        let result = tokio::select! {
            biased;
            () = guard => return onroad(id),
            result = timeout(Duration::from_secs(240), export) => result,
        };
        if !parked(&settings).await {
            return onroad(id);
        }
        match result {
            Ok(Ok(mut movie)) => {
                if movie.file.rewind().is_err() {
                    return unavailable(id);
                }
                attachment(movie, slot).unwrap_or_else(|_| unavailable(id))
            }
            Ok(Err(Error::Catalog(code))) => request_error(id, code),
            Ok(Err(Error::Clock)) => problem_with_detail(
                id,
                StatusCode::UNPROCESSABLE_ENTITY,
                ErrorCode::Unavailable,
                None,
                Some("녹화 시각을 확인할 수 없습니다. 구간 로그와 카메라 기록을 확인하세요."),
            ),
            Ok(Err(Error::Failed)) | Err(_) => unavailable(id),
        }
    }

    // Retain the slot until the last byte or disconnect. Slow clients cannot accumulate memfds.
    fn attachment(
        movie: Movie,
        slot: Arc<OwnedSemaphorePermit>,
    ) -> Result<Response, axum::http::Error> {
        let file = tokio::fs::File::from_std(movie.file);
        let body = Body::from_stream(try_unfold(
            (file, movie.size, slot),
            |(mut file, left, slot)| async move {
                if left == 0 {
                    return Ok::<_, io::Error>(None);
                }
                let n = left.min(64 * 1024);
                let mut bytes = vec![0; n as usize];
                file.read_exact(&mut bytes).await?;
                Ok(Some((bytes, (file, left - n, slot))))
            },
        ));
        Response::builder()
            .header(header::CONTENT_TYPE, "video/mp4")
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", movie.name),
            )
            .header(header::CONTENT_LENGTH, movie.size)
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(header::CACHE_CONTROL, "no-store")
            .body(body)
    }
}
