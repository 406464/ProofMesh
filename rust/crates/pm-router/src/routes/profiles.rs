//! Member settings and the separately allowlisted contributor view.
use super::{account::read_json_body, github::same_origin, json_response, live::load_leaderboard};
use crate::{
    extract::{credentials, now_seconds},
    traffic::Query,
    ApiError, AppState, RouteGroup,
};
use axum::{
    extract::{Path, Request, State},
    http::{header, HeaderValue, Method},
    response::{IntoResponse, Response},
};
use pm_domain::profiles::ProfileUpdate;
use pm_service::auth::ReadRoute;
use serde_json::{json, Value};

fn profile_response(state: &AppState, mut payload: Value) -> Response {
    state.service().redact_value(&mut payload);
    let mut response = json_response(&payload);
    response.headers_mut().insert(
        header::VARY,
        HeaderValue::from_static("Authorization, Cookie"),
    );
    response
}

pub async fn mine(State(state): State<AppState>, request: Request) -> Result<Response, ApiError> {
    if !matches!(*request.method(), Method::GET | Method::HEAD | Method::PUT) {
        return Ok(crate::route_not_taken_over());
    }
    let auth = state
        .service()
        .authorize(
            credentials(request.headers()),
            ReadRoute::Leaderboard,
            now_seconds(),
        )
        .await?;
    if auth.member_id.is_none() {
        return Err(ApiError::forbidden("named_member_required"));
    }
    let profiles = state
        .profiles()
        .ok_or_else(|| ApiError::not_found("route_not_taken_over"))?;
    let tasks = state.routes().contains(&RouteGroup::Tasks);
    let settings = if request.method() == Method::PUT {
        same_origin(&state, &request)?;
        let update: ProfileUpdate = read_json_body(request, 16 * 1024).await?;
        profiles.save(&auth, update, tasks).await?
    } else {
        profiles.mine(&auth, tasks).await?
    };
    Ok(profile_response(&state, json!(settings)))
}

pub async fn visitor(
    State(state): State<AppState>,
    Path(member): Path<String>,
    request: Request,
) -> Response {
    let now = now_seconds();
    let auth = match state
        .service()
        .authorize(credentials(request.headers()), ReadRoute::Leaderboard, now)
        .await
    {
        Ok(auth) => auth,
        Err(err) => return ApiError::from(err).into_response(),
    };
    if let Some(response) = state
        .traffic
        .preflight(request.method(), &auth, Query::BOARD)
    {
        return response;
    }
    let Some(profiles) = state.profiles() else {
        return crate::route_not_taken_over();
    };
    let result = profiles
        .visitor(
            &auth,
            &member,
            state.routes().contains(&RouteGroup::Tasks),
            now,
            load_leaderboard(&state, now, false, None),
        )
        .await;
    match result {
        Ok(view) => state.traffic.apply(
            request.method(),
            &auth,
            Query::BOARD,
            profile_response(&state, view),
        ),
        Err(err) => ApiError::from(err).into_response(),
    }
}
