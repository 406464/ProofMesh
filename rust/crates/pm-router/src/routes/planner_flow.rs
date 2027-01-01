//! Planner self-service and feedback. Account and administrator routes are
//! enabled independently; none of these handlers accepts an instance token.

use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use http_body::Body as _;
use pm_domain::planner_flow::{
    Audit, MemberTicketsQuery, NewTicket, QueueQuery, QuotaOverride, Resolution,
};
use pm_service::planner_flow::PlannerFlow;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use super::account::{
    authorize_admin, authorize_member, authorize_token_owner, read_json_body, read_json_bytes,
    ADMIN_JSON_LIMIT,
};
use super::github::same_origin;
use super::json_response;
use crate::{now_seconds, route_not_taken_over, ApiError, AppState};

async fn unsupported() -> Response {
    route_not_taken_over()
}

pub(crate) fn member_routes() -> Router<AppState> {
    Router::new()
        .route("/api/me/planner/apply", post(apply).fallback(unsupported))
        .route("/api/me/planner/status", get(status).fallback(unsupported))
        .route(
            "/api/me/feedback",
            get(list).post(submit).fallback(unsupported),
        )
}

pub(crate) fn admin_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/admin/planner/audit",
            post(audit).fallback(unsupported),
        )
        .route(
            "/api/admin/members/{member_id}/quota",
            post(quota).fallback(unsupported),
        )
        .route("/api/admin/feedback", get(queue).fallback(unsupported))
        .route(
            "/api/admin/feedback/{ticket_id}/resolve",
            post(resolve).fallback(unsupported),
        )
}

fn flow(state: &AppState) -> Result<&PlannerFlow, ApiError> {
    state
        .planner_flow
        .as_deref()
        .ok_or_else(|| ApiError::not_found("route_not_taken_over"))
}

async fn member(state: &AppState, headers: &HeaderMap) -> Result<String, ApiError> {
    // Named verifier accounts may use personal feedback and see their status,
    // but applying for Planner still requires the normal member endpoint.
    authorize_token_owner(state, headers, now_seconds())
        .await?
        .member_id
        .ok_or_else(|| ApiError::forbidden("named_member_required"))
}

async fn admin(state: &AppState, headers: &HeaderMap) -> Result<String, ApiError> {
    Ok(authorize_admin(state, headers, now_seconds())
        .await?
        .member_id
        .unwrap_or_else(|| "admin".to_owned()))
}

async fn read_form<T: DeserializeOwned>(request: Request) -> Result<T, ApiError> {
    let bytes = read_json_bytes(request, ADMIN_JSON_LIMIT).await?;
    // Serde structs also accept positional sequences. Reject e.g. [null]
    // instead of treating it as an explicit request to clear a member quota.
    // Decode directly into T so duplicate fields remain errors.
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(ApiError::bad_request("expected_json_object"));
    }
    serde_json::from_slice(&bytes).map_err(|_| ApiError::bad_request("invalid_json"))
}

async fn validate_apply(request: Request) -> Result<(), ApiError> {
    // Allow an empty POST or {}; the caller cannot select the target member.
    if request.body().size_hint().exact() == Some(0) {
        return Ok(());
    }
    if read_json_body::<Value>(request, 4096).await? != json!({}) {
        return Err(ApiError::bad_request("unexpected_apply_fields"));
    }
    Ok(())
}

async fn apply(State(state): State<AppState>, request: Request) -> Result<Response, ApiError> {
    same_origin(&state, &request)?;
    let member = authorize_member(&state, request.headers(), now_seconds())
        .await?
        .member_id
        .ok_or_else(|| ApiError::forbidden("named_member_required"))?;
    validate_apply(request).await?;
    Ok(json_response(
        &flow(&state)?.apply(&member, now_seconds()).await?,
    ))
}

async fn status(State(state): State<AppState>, request: Request) -> Result<Response, ApiError> {
    let member = member(&state, request.headers()).await?;
    Ok(json_response(&flow(&state)?.status(&member).await?))
}

async fn submit(State(state): State<AppState>, request: Request) -> Result<Response, ApiError> {
    same_origin(&state, &request)?;
    let member = member(&state, request.headers()).await?;
    let form: NewTicket = read_form(request).await?;
    let ticket = flow(&state)?.submit(&member, &form, now_seconds()).await?;
    let mut response = json_response(&ticket);
    if response.status().is_success() {
        *response.status_mut() = StatusCode::CREATED;
    }
    Ok(response)
}

async fn list(State(state): State<AppState>, request: Request) -> Result<Response, ApiError> {
    let member = member(&state, request.headers()).await?;
    let query = feedback_query::<MemberTicketsQuery>(request.uri())?;
    Ok(json_response(&flow(&state)?.list(&member, &query).await?))
}

async fn audit(State(state): State<AppState>, request: Request) -> Result<Response, ApiError> {
    same_origin(&state, &request)?;
    let actor = admin(&state, request.headers()).await?;
    let form: Audit = read_form(request).await?;
    Ok(json_response(
        &flow(&state)?.audit(&actor, &form, now_seconds()).await?,
    ))
}

async fn quota(
    State(state): State<AppState>,
    Path(member_id): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    same_origin(&state, &request)?;
    let actor = admin(&state, request.headers()).await?;
    let form: QuotaOverride = read_form(request).await?;
    let result = flow(&state)?
        .quota(&actor, &member_id, &form, now_seconds())
        .await?;
    Ok(json_response(&result))
}

fn feedback_query<T: DeserializeOwned>(uri: &Uri) -> Result<T, ApiError> {
    Query::<T>::try_from_uri(uri)
        .map(|Query(query)| query)
        .map_err(|_| ApiError::bad_request("invalid_query_parameter"))
}

async fn queue(State(state): State<AppState>, request: Request) -> Result<Response, ApiError> {
    authorize_admin(&state, request.headers(), now_seconds()).await?;
    let query = feedback_query::<QueueQuery>(request.uri())?;
    Ok(json_response(&flow(&state)?.queue(&query).await?))
}

async fn resolve(
    State(state): State<AppState>,
    Path(ticket_id): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    same_origin(&state, &request)?;
    let actor = admin(&state, request.headers()).await?;
    let form: Resolution = read_form(request).await?;
    let result = flow(&state)?
        .resolve(&actor, &ticket_id, &form, now_seconds())
        .await?;
    Ok(json_response(&result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::header;

    fn post_json(body: &'static str) -> Request {
        axum::http::Request::post("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap()
    }

    #[tokio::test]
    async fn apply_cannot_target_another_member() {
        validate_apply(axum::http::Request::post("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        validate_apply(post_json("{}")).await.unwrap();
        for body in [r#"{"member_id":"another"}"#, "[]", "null"] {
            let error = validate_apply(post_json(body)).await.unwrap_err();
            assert_eq!(error.status(), StatusCode::BAD_REQUEST);
        }
    }

    #[tokio::test]
    async fn empty_quota_payload_does_not_clear_override() {
        let read = |body| read_form::<QuotaOverride>(post_json(body));
        for body in [
            "{}",
            "[null]",
            r#"{"hourly_task_limit":2,"expected_profile_version":null}"#,
            r#"{"hourly_task_limit":2,"expected_profile_version":-1}"#,
            r#"{"hourly_task_limit":1,"hourly_task_limit":null}"#,
        ] {
            assert!(read(body).await.is_err());
        }
        assert_eq!(
            read(r#"{"hourly_task_limit":null}"#)
                .await
                .unwrap()
                .hourly_task_limit,
            None
        );
        assert_eq!(
            read(r#"{"hourly_task_limit":0}"#)
                .await
                .unwrap()
                .hourly_task_limit,
            Some(0)
        );
    }

    #[test]
    fn queue_paging_is_independent_and_rejects_ambiguous_filters() {
        let read = |uri| feedback_query::<QueueQuery>(&Uri::from_static(uri));
        let q = read("/?status=pending&limit=7&planner_offset=4").unwrap();
        assert_eq!(q.status.as_deref(), Some("pending"));
        assert_eq!(
            (q.limit, q.offset, q.planner_limit, q.planner_offset),
            (7, 0, 50, 4)
        );
        assert!(read("/?limit=1&limit=2").is_err());
        assert!(read("/?status=pending&status=resolved").is_err());
        assert!(read("/?offset=none").is_err());
    }
}
