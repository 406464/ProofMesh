//! #725 B-batch E1 (#826): server-side closeout delivery ledger routes.
//!
//! - `GET  /api/research/closeout/deliveries` (planner/admin: task scope;
//!   other members: only their own receipts)
//! - `POST /api/research/closeout/deliveries` (record a delivery receipt)
//! - `GET  /api/research/closeout/delivery-blocker` (dedup check)
//! - `POST /api/research/closeout/deliveries/decision` (peer review,
//!   repair request, dispute or author retraction)

use std::collections::BTreeSet;

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Response};
use pm_domain::research_closeout::{
    CloseoutDeliveryBlockerQuery, CloseoutDeliveryDecision, CloseoutDeliveryListQuery,
    CloseoutDeliverySubmission,
};
use pm_service::auth::{AuthContext, ReadRoute};

use crate::error::ApiError;
use crate::extract::{credentials, now_seconds, parse_pairs, query_value};
use crate::routes::json_response;
use crate::AppState;

const MAX_BODY_BYTES: usize = 64 * 1024;

async fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    now: f64,
) -> Result<AuthContext, ApiError> {
    let credential = credentials(headers);
    state
        .service()
        .authorize(credential, ReadRoute::ResearchCloseout, now)
        .await
        .map_err(ApiError::from)
}

async fn read_json(body: axum::body::Body) -> Result<Vec<u8>, ApiError> {
    axum::body::to_bytes(body, MAX_BODY_BYTES)
        .await
        .map(|bytes| bytes.to_vec())
        .map_err(|_| ApiError::payload_too_large("request too large"))
}

fn require_json_content_type(headers: &HeaderMap) -> Result<(), ApiError> {
    let media_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|raw| raw.split(';').next().unwrap_or_default().trim());
    if !media_type.is_some_and(|ct| ct.eq_ignore_ascii_case("application/json")) {
        return Err(ApiError::new(
            axum::http::StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "expected application/json",
        ));
    }
    Ok(())
}

fn bounded_query(pairs: &[(String, String)], allowed: &[&str]) -> Result<(), ApiError> {
    let mut seen = BTreeSet::new();
    for (key, _) in pairs {
        if !seen.insert(key) || !allowed.contains(&key.as_str()) {
            return Err(ApiError::bad_request("invalid closeout query"));
        }
    }
    Ok(())
}

/// `POST /api/research/closeout/deliveries`
pub async fn record_delivery(State(state): State<AppState>, request: Request) -> Response {
    let now = now_seconds();
    let auth = match authorize(&state, request.headers(), now).await {
        Ok(auth) => auth,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = require_json_content_type(request.headers()) {
        return error.into_response();
    }
    let bytes = match read_json(request.into_body()).await {
        Ok(bytes) => bytes,
        Err(error) => return error.into_response(),
    };
    let input: CloseoutDeliverySubmission = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
        Err(_) => return ApiError::bad_request("invalid delivery body").into_response(),
    };
    match state
        .service()
        .research_closeout_record_delivery(&auth, &input, now)
        .await
    {
        Ok(payload) => json_response(&payload),
        Err(error) => ApiError::from(error).into_response(),
    }
}

/// `GET /api/research/closeout/deliveries?project_id=..&task_id=..`
pub async fn list_deliveries(State(state): State<AppState>, request: Request) -> Response {
    let now = now_seconds();
    let auth = match authorize(&state, request.headers(), now).await {
        Ok(auth) => auth,
        Err(error) => return error.into_response(),
    };
    let pairs = match parse_pairs(request.uri()) {
        Ok(pairs) => pairs,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = bounded_query(&pairs, &["project_id", "task_id"]) {
        return error.into_response();
    }
    let query = CloseoutDeliveryListQuery {
        project_id: query_value(&pairs, "project_id")
            .unwrap_or_default()
            .to_string(),
        task_id: query_value(&pairs, "task_id")
            .unwrap_or_default()
            .to_string(),
    };
    match state
        .service()
        .research_closeout_list_deliveries(&auth, &query)
        .await
    {
        Ok(payload) => json_response(&payload),
        Err(error) => ApiError::from(error).into_response(),
    }
}

/// `GET /api/research/closeout/delivery-blocker?...`
pub async fn delivery_blocker(State(state): State<AppState>, request: Request) -> Response {
    let now = now_seconds();
    let auth = match authorize(&state, request.headers(), now).await {
        Ok(auth) => auth,
        Err(error) => return error.into_response(),
    };
    let pairs = match parse_pairs(request.uri()) {
        Ok(pairs) => pairs,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = bounded_query(
        &pairs,
        &[
            "project_id",
            "task_id",
            "target_version",
            "direction",
            "input_fingerprint",
            "attempt_purpose",
            "work_id",
        ],
    ) {
        return error.into_response();
    }
    let target_version =
        match query_value(&pairs, "target_version").and_then(|raw| raw.parse::<u64>().ok()) {
            Some(version) => version,
            None => {
                return ApiError::bad_request("target_version must be an unsigned integer")
                    .into_response()
            }
        };
    let work_id = match query_value(&pairs, "work_id") {
        None | Some("") => None,
        Some(raw) => match raw.parse::<u64>() {
            Ok(work) => Some(work),
            Err(_) => {
                return ApiError::bad_request("work_id must be an unsigned integer").into_response()
            }
        },
    };
    let query = CloseoutDeliveryBlockerQuery {
        project_id: query_value(&pairs, "project_id")
            .unwrap_or_default()
            .to_string(),
        task_id: query_value(&pairs, "task_id")
            .unwrap_or_default()
            .to_string(),
        target_version,
        direction: query_value(&pairs, "direction")
            .unwrap_or_default()
            .to_string(),
        input_fingerprint: query_value(&pairs, "input_fingerprint")
            .unwrap_or_default()
            .to_string(),
        attempt_purpose: query_value(&pairs, "attempt_purpose")
            .unwrap_or_default()
            .to_string(),
        work_id,
    };
    match state
        .service()
        .research_closeout_delivery_blocker(&auth, &query)
        .await
    {
        Ok(payload) => json_response(&payload),
        Err(error) => ApiError::from(error).into_response(),
    }
}

/// `POST /api/research/closeout/deliveries/decision`
pub async fn decide_delivery(State(state): State<AppState>, request: Request) -> Response {
    let now = now_seconds();
    let auth = match authorize(&state, request.headers(), now).await {
        Ok(auth) => auth,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = require_json_content_type(request.headers()) {
        return error.into_response();
    }
    let bytes = match read_json(request.into_body()).await {
        Ok(bytes) => bytes,
        Err(error) => return error.into_response(),
    };
    let input: CloseoutDeliveryDecision = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
        Err(_) => return ApiError::bad_request("invalid decision body").into_response(),
    };
    match state
        .service()
        .research_closeout_decide_delivery(&auth, &input, now)
        .await
    {
        Ok(payload) => json_response(&payload),
        Err(error) => ApiError::from(error).into_response(),
    }
}
