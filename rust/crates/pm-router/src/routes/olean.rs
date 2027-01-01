//! Only return metadata. In particular never forward any upstream headers.
use super::{account, github, json_response};
use crate::{
    error::ApiError,
    extract::{credentials, now_seconds},
    AppState,
};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use pm_domain::olean::{Filter, Registration};
use pm_service::{
    auth::{AuthContext, ReadRoute},
    olean::{Error, OleanService},
};
use serde_json::json;

fn service(state: &AppState) -> Result<&OleanService, ApiError> {
    state
        .olean
        .as_deref()
        .ok_or_else(|| ApiError::service_unavailable("olean_cache_unconfigured"))
}

impl From<Error> for ApiError {
    fn from(err: Error) -> Self {
        match err {
            Error::Invalid => Self::bad_request("invalid_olean_snapshot"),
            Error::Forbidden => Self::forbidden("olean_cache_forbidden"),
            Error::NotFound => Self::not_found("olean_cache_not_found"),
            Error::Conflict => Self::conflict("olean_snapshot_exists"),
            Error::Unconfigured => Self::service_unavailable("olean_cache_unconfigured"),
            Error::Exhausted => Self::new(StatusCode::TOO_MANY_REQUESTS, "olean_quota_exhausted"),
            Error::Storage => Self::service_unavailable("olean_cache_storage"),
            Error::Upstream => Self::bad_gateway("olean_cache_upstream"),
        }
    }
}

async fn reader(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<AuthContext, ApiError> {
    state
        .service()
        .authorize(credentials(headers), ReadRoute::OleanCache, now_seconds())
        .await
        .map_err(ApiError::from)
}

pub async fn list(State(state): State<AppState>, request: Request) -> Response {
    list_inner(&state, request).await.into_response()
}

async fn list_inner(state: &AppState, request: Request) -> Result<Response, ApiError> {
    let auth = reader(state, request.headers()).await?;
    let Query(filter) = Query::<Filter>::try_from_uri(request.uri())
        .map_err(|_| ApiError::bad_request("invalid_olean_filter"))?;
    let rows = service(state)?.list(&auth, &filter).await?;
    Ok(json_response(&json!({"snapshots":rows})))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

pub async fn grant(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    grant_inner(&state, &id, request).await.into_response()
}

async fn grant_inner(state: &AppState, id: &str, request: Request) -> Result<Response, ApiError> {
    github::same_origin(state, &request)?;
    let headers = request.headers().clone();
    let auth = reader(state, &headers).await?;
    let _: Empty = account::read_json_body(request, 1024).await?;
    match service(state)?.grant(&auth, id).await {
        Ok(grant) => {
            // A PAT or session may have expired, been disabled or lost its role
            // during the remote requests, even if the lease is still active.
            let current = reader(state, &headers).await?;
            if current.member_id != auth.member_id
                || current.roles != auth.roles
                || current.trusted_verifier != auth.trusted_verifier
            {
                return Err(Error::Forbidden.into());
            }
            Ok(json_response(&json!(grant)))
        }
        Err(Error::Exhausted) => {
            let mut response = ApiError::from(Error::Exhausted).into_response();
            let remaining = 3600 - (now_seconds() as u64 % 3600);
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, remaining.into());
            Ok(response)
        }
        Err(err) => Err(err.into()),
    }
}

pub async fn register(State(state): State<AppState>, request: Request) -> Response {
    register_inner(&state, request).await.into_response()
}

async fn register_inner(state: &AppState, request: Request) -> Result<Response, ApiError> {
    github::same_origin(state, &request)?;
    let admin = account::authorize_admin(state, request.headers(), now_seconds()).await?;
    let entry: Registration = account::read_json_body(request, 64 * 1024).await?;
    service(state)?.register(&admin, &entry).await?;
    Ok(json_response(
        &json!({"snapshot_id":entry.snapshot.snapshot_id}),
    ))
}

pub async fn revoke(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    revoke_inner(&state, &id, request).await.into_response()
}

async fn revoke_inner(state: &AppState, id: &str, request: Request) -> Result<Response, ApiError> {
    github::same_origin(state, &request)?;
    let admin = account::authorize_admin(state, request.headers(), now_seconds()).await?;
    let _: Empty = account::read_json_body(request, 1024).await?;
    service(state)?.revoke(&admin, id).await?;
    Ok(json_response(&json!({"snapshot_id":id,"status":"revoked"})))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Access {
    olean_access: String,
}

pub async fn set_task_access(
    State(state): State<AppState>,
    Path(task): Path<String>,
    request: Request,
) -> Response {
    access_inner(&state, &task, request).await.into_response()
}

async fn access_inner(
    state: &AppState,
    task: &str,
    request: Request,
) -> Result<Response, ApiError> {
    github::same_origin(state, &request)?;
    let admin = account::authorize_admin(state, request.headers(), now_seconds()).await?;
    let Access { olean_access } = account::read_json_body(request, 1024).await?;
    service(state)?
        .set_task_access(&admin, task, &olean_access)
        .await?;
    Ok(json_response(
        &json!({"task_id":task,"olean_access":olean_access}),
    ))
}
