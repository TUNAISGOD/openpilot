//! The part of a TUNA device that the previous web keeps doing: models, Git Pull for
//! both devices, log transfers and the stock navigation map.
//!
//! Both servers run side by side. One of them has to own every long operation, so
//! this one refuses its own version of them. front.rs passes the requests on.
use super::VisionRelay;
use axum::{
    body::Bytes,
    extract::Request,
    http::{Method, StatusCode},
    middleware::Next,
    response::Response,
};
use std::time::Duration;

#[cfg(test)]
mod tests;

/// Drawing the map of a long route takes a while.
const TIMEOUT: Duration = Duration::from_secs(20);

/// What a client may expect in place of the reserved operations.
pub const FEATURES: &[&str] = &["tuna_models", "tuna_update", "tuna_upload", "tuna_switch"];
/// Two owners of one of these would overwrite each other's work.
pub const RESERVED: &[&str] = &[
    "select_model",
    "retry_model",
    "apply_update",
    "submit_update",
    "save_update_remote",
    "preview_log_upload",
    "start_log_upload",
    "retry_log_upload",
];

/// The other server of this device, always over loopback.
#[derive(Clone)]
pub struct TunaRelay(VisionRelay);

impl TunaRelay {
    pub fn loopback(port: u16) -> Self {
        let mut relay = VisionRelay::loopback(port);
        relay.timeout = TIMEOUT;
        Self(relay)
    }

    pub(super) fn port(&self) -> u16 {
        self.0.port()
    }

    /// The route of the stock navigation, with the reason why there is none.
    /// None if the other server did not answer in its own words.
    pub(super) async fn map(self, query: &str) -> Option<Response> {
        // Only forward the badge query or the two camera controls. Never relay arbitrary query
        // strings into the other service.
        let mut path = String::from("navigation/map.png");
        if query == "input=1" {
            path.push_str("?input=1");
        } else if query.split('&').any(|part| part == "follow=1") {
            path.push_str("?follow=1");
            if let Some(bg) = query.split('&').find_map(|part| part.strip_prefix("bg="))
                && (1..=64).contains(&bg.len())
                && bg
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            {
                path.push_str("&bg=");
                path.push_str(bg);
            }
        }
        let response = self.0.forward(Method::GET, path, Bytes::new()).await;
        response
            .headers()
            .contains_key("x-nav-map-status")
            .then_some(response)
    }
}

/// Hiding an operation is not enough: a page from before the switch still knows it.
pub(super) async fn reserve(request: Request, next: Next) -> Response {
    let taken = super::operation(request.method(), request.uri().path())
        .is_some_and(|name| RESERVED.contains(&name));
    if taken {
        let id = request.extensions().get::<super::RequestId>().copied();
        return super::failure(
            id.unwrap_or(super::RequestId(0)),
            StatusCode::CONFLICT,
            carrot_protocol::ErrorCode::Conflict,
        );
    }
    next.run(request).await
}
