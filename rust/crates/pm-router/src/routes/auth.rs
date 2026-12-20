//! GitHub account read and administrator membership/role routes.
//!
//! - `POST /auth/github/account` with `{}` returns the signed-in GitHub account.
//! - `POST /api/admin/github` lists members/audit (`{}`) or changes one member's
//!   role / removes a member. Invitation, legacy-binding and device actions are
//!   retired with the identity cutover (#1016).

use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::error::ApiError;
use crate::extract::now_seconds;
use crate::routes::account::allow_attempt;
use crate::AppState;

const AUTH_JSON_LIMIT: usize = 16 * 1024;

fn rate_limited() -> Response {
    ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "too many login attempts; try again later",
    )
    .into_response()
}

fn bearer_of(request: &Request) -> String {
    request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.strip_prefix("Bearer ").unwrap_or(value).to_string())
        .unwrap_or_default()
}

pub(super) async fn read_body_json(request: Request) -> Result<Value, ApiError> {
    let bytes = to_bytes(request.into_body(), AUTH_JSON_LIMIT)
        .await
        .map_err(|_| ApiError::payload_too_large("payload_too_large"))?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&bytes).map_err(|_| ApiError::bad_request("invalid_json"))
}

pub async fn account(State(state): State<AppState>, req: Request) -> Result<Response, ApiError> {
    super::github::same_origin(&state, &req)?;
    if !allow_attempt(&state, &req) {
        return Ok(rate_limited());
    }
    let bearer = bearer_of(&req);
    let body = super::account::read_json_body::<Value>(req, 4096).await?;
    if !body.as_object().is_some_and(|object| object.is_empty()) {
        return Err(ApiError::bad_request("expected an empty object"));
    }
    let account = state
        .github_account_service()
        .github_account(&bearer, now_seconds())
        .await?;
    Ok(super::json_response(&json!(account)))
}

pub async fn manage(State(state): State<AppState>, req: Request) -> Result<Response, ApiError> {
    super::github::same_origin(&state, &req)?;
    let now = now_seconds();
    let admin = super::account::authorize_admin(&state, req.headers(), now).await?;
    let body = super::account::read_json_body(req, 4096).await?;
    let result = state
        .github_account_service()
        .manage_github(admin.member_id.as_deref().unwrap_or("host"), body, now)
        .await?;
    Ok(super::json_response(&result))
}
