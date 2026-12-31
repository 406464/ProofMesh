//! `GET /api/health`.
//!
//! Anonymous readers get a `401` even when the public dashboard is enabled,
//! because the health payload carries member roles.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use pm_service::auth::ReadRoute;
use serde_json::Value;

use crate::error::ApiError;
use crate::extract::{credentials, etag_matches_headers, now_seconds};
use crate::AppState;

pub(super) fn no_store_etag_response(payload: &Value, req_headers: &HeaderMap) -> Response {
    let bytes = match serde_json::to_vec(payload) {
        Ok(bytes) => bytes,
        Err(error) => {
            return ApiError::internal("serialize_payload")
                .with_message(error.to_string())
                .into_response()
        }
    };
    let etag = crate::weak_etag(&bytes);
    let mut response = if etag_matches_headers(req_headers, &etag) {
        let mut empty = Response::new(Body::empty());
        *empty.status_mut() = StatusCode::NOT_MODIFIED;
        empty
    } else {
        let mut ok = Response::new(Body::from(bytes));
        *ok.status_mut() = StatusCode::OK;
        let ct = HeaderValue::from_static("application/json; charset=utf-8");
        ok.headers_mut().insert(header::CONTENT_TYPE, ct);
        ok
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::VARY,
        HeaderValue::from_static("Authorization, Cookie"),
    );
    let etag_val = HeaderValue::from_str(&etag).expect("valid weak etag");
    headers.insert(header::ETAG, etag_val);
    response
}

pub async fn handler(State(state): State<AppState>, request: Request) -> Response {
    let now = now_seconds();
    let credential = credentials(request.headers());
    let auth = match state
        .service()
        .authorize(credential, ReadRoute::Health, now)
        .await
    {
        Ok(auth) => auth,
        Err(error) => return ApiError::from(error).into_response(),
    };
    match state.service().health(&auth).await {
        Ok(payload) => no_store_etag_response(&payload, request.headers()),
        Err(error) => ApiError::from(error).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use serde_json::json;

    #[tokio::test]
    async fn health_etag_helper_answers_304_keeps_no_store_and_isolates_payload_changes() {
        let member_payload = json!({"ok": true, "role": "prover", "member_id": "Ada"});
        let first = no_store_etag_response(&member_payload, &HeaderMap::new());
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(first.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(first.headers()[header::VARY], "Authorization, Cookie");
        let etag_hdr = &first.headers()[header::ETAG];
        let etag = etag_hdr.to_str().unwrap().to_owned();
        assert!(etag.starts_with("W/\""));

        let mut cond = HeaderMap::new();
        let if_none_match = HeaderValue::from_str(&etag).unwrap();
        cond.insert(header::IF_NONE_MATCH, if_none_match);
        let second = no_store_etag_response(&member_payload, &cond);
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(second.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(second.headers()[header::VARY], "Authorization, Cookie");
        assert_eq!(second.headers()[header::ETAG], etag.as_str());
        let empty = second.into_body().collect().await.unwrap().to_bytes();
        assert!(empty.is_empty());

        let admin_payload = json!({"ok": true, "role": "admin", "member_id": "Ops"});
        let switched = no_store_etag_response(&admin_payload, &cond);
        assert_eq!(switched.status(), StatusCode::OK);
        assert_ne!(switched.headers()[header::ETAG], etag.as_str());
    }
}
