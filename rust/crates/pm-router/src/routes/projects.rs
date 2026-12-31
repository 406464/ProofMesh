//! Opt-in project pilot. Never forward project bodies or member credentials
//! to the v3 fallback, including for unknown paths and disabled deployments.

mod extractors;
mod handlers;
mod listing;

use self::handlers::{
    bind, claim, create_project, create_work, delivery, dispatch_guard,
    force_release_dispatch_guard, knowledge_entry, project, record_knowledge, record_settlement,
    release_dispatch_guard, review, roster, submit, work,
};
use self::listing::{list_deliveries, list_knowledge, list_projects, list_work};
use crate::{
    traffic::{Principal, Query, Traffic},
    ApiError, AppState,
};
use axum::{
    body::Body,
    extract::DefaultBodyLimit,
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use pm_domain::{projects::ProjectAction, DomainError};
use pm_service::{auth::AuthContext, projects::ProjectApi};
use std::sync::Arc;

pub(crate) fn router(enabled: bool) -> Router<AppState> {
    let app = Router::new().fallback(|| async { ApiError::not_found("project_route_not_found") });
    if !enabled {
        return app;
    }
    app.route("/", get(list_projects).post(create_project))
        .route("/{project}", get(project))
        .route("/{project}/benches/{bench}", put(bind))
        .route("/{project}/work", get(list_work).post(create_work))
        .route("/{project}/work/{work}", get(work))
        .route("/{project}/work/{work}/claim", post(claim))
        .route(
            "/{project}/work/{work}/dispatch-guard",
            post(dispatch_guard),
        )
        .route(
            "/{project}/work/{work}/dispatch-guard/release",
            post(release_dispatch_guard),
        )
        .route(
            "/{project}/work/{work}/dispatch-guard/force-release",
            post(force_release_dispatch_guard),
        )
        .route("/{project}/work/{work}/deliveries", post(submit))
        .route("/{project}/deliveries", get(list_deliveries))
        .route("/{project}/deliveries/{delivery}", get(delivery))
        .route("/{project}/deliveries/{delivery}/review", post(review))
        .route(
            "/{project}/knowledge",
            get(list_knowledge).post(record_knowledge),
        )
        .route("/{project}/knowledge/{entry}", get(knowledge_entry))
        .route("/{project}/roster", get(roster))
        .route("/{project}/settlements", post(record_settlement))
        .layer(DefaultBodyLimit::max(128 * 1024))
}

struct Caller {
    auth: AuthContext,
    api: Arc<dyn ProjectApi>,
    method: Method,
    headers: HeaderMap,
    allow_etag: bool,
    traffic: Arc<Traffic>,
    principal: Principal,
}

struct PlannerCaller(Caller);

struct AdminCaller(Caller);

struct Reader(Caller);

/// Host-admin-only GET extractor (used by `GET /{project}/roster` so only host
/// admins can resolve project member GitHub IDs/logins; `SEAM-05`).
struct AdminReader(Caller);

struct Input<T>(T);

fn public_error(error: DomainError) -> ApiError {
    match error {
        DomainError::Internal(_) => ApiError::internal("internal_error"),
        DomainError::ServiceUnavailable(code) if code == "host_maintenance" => {
            ApiError::service_unavailable("host_maintenance")
        }
        DomainError::ServiceUnavailable(_) => {
            ApiError::service_unavailable("project_service_unavailable")
        }
        other => other.into(),
    }
}

type Reply = Result<Response, ApiError>;

fn json_etag_response(data: &serde_json::Value, req_headers: &HeaderMap) -> Reply {
    let Ok(bytes) = serde_json::to_vec(data) else {
        return Err(ApiError::internal("serialize_payload"));
    };
    let etag = crate::weak_etag(&bytes);
    let mut response = if crate::extract::etag_matches_headers(req_headers, &etag) {
        let mut empty = Response::new(Body::empty());
        *empty.status_mut() = StatusCode::NOT_MODIFIED;
        empty
    } else {
        let mut ok = Response::new(Body::from(bytes));
        *ok.status_mut() = StatusCode::OK;
        let content_type = HeaderValue::from_static("application/json; charset=utf-8");
        ok.headers_mut().insert(header::CONTENT_TYPE, content_type);
        ok
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let value = HeaderValue::from_str(&etag).expect("valid weak etag");
    headers.insert(header::ETAG, value);
    Ok(response)
}

impl Caller {
    async fn run(self, project: &str, action: ProjectAction) -> Reply {
        if matches!(self.method, Method::GET | Method::HEAD) && action.is_read() {
            if let Some(response) =
                self.traffic
                    .preflight(&self.method, self.principal.clone(), Query::PROJECTS)
            {
                return Ok(response);
            }
        }
        let data = self
            .api
            .execute(&self.auth, project, action)
            .await
            .map_err(public_error)?;
        self.respond(data)
    }

    fn respond(self, data: serde_json::Value) -> Reply {
        if matches!(self.method, Method::GET | Method::HEAD) {
            let mut response = if self.allow_etag {
                json_etag_response(&data, &self.headers)?
            } else {
                ([(header::CACHE_CONTROL, "no-store")], Json(data)).into_response()
            };
            response.headers_mut().insert(
                header::VARY,
                HeaderValue::from_static("Authorization, Cookie"),
            );
            Ok(self
                .traffic
                .apply(&self.method, self.principal, Query::PROJECTS, response))
        } else {
            Ok(([(header::CACHE_CONTROL, "no-store")], Json(data)).into_response())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    #[tokio::test]
    async fn project_reads_emit_weak_etag_and_answer_304_while_preserving_no_store() {
        let payload = serde_json::json!({"items": [{"project_id": "demo"}], "next_after": null});
        let first = json_etag_response(&payload, &HeaderMap::new()).unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(first.headers()[header::CACHE_CONTROL], "no-store");
        let etag_val = &first.headers()[header::ETAG];
        let etag = etag_val.to_str().unwrap().to_owned();
        assert!(etag.starts_with("W/\""));

        let mut conditional = HeaderMap::new();
        let if_none_match = HeaderValue::from_str(&etag).unwrap();
        conditional.insert(header::IF_NONE_MATCH, if_none_match);
        let second = json_etag_response(&payload, &conditional).unwrap();
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(second.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(second.headers()[header::ETAG], etag.as_str());
        let body = second.into_body().collect().await.unwrap().to_bytes();
        assert!(body.is_empty());
    }
}
