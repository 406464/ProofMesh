use super::*;

pub(super) async fn check_roles() {
    let app = build_router(full_wired_state(&RouteGroup::ALL));

    // CoreRead: public dashboard endpoints vs authenticated read endpoints.
    for public_path in [
        "/api/runtime",
        "/api/web/bootstrap",
        "/api/cluster/live?public=1",
        "/api/models/tiers",
        "/api/site-notices",
    ] {
        assert_eq!(
            call(app.clone(), request(public_path)).await.0,
            StatusCode::OK,
            "anonymous public read {public_path}"
        );
        assert_eq!(
            call(app.clone(), request_with_token(public_path, "member"))
                .await
                .0,
            StatusCode::OK,
            "member read {public_path}"
        );
    }

    for auth_read_path in ["/api/health", "/api/tasks", "/api/tasks/demo/credits"] {
        assert_eq!(
            call(app.clone(), request(auth_read_path)).await.0,
            StatusCode::UNAUTHORIZED,
            "anonymous denied on {auth_read_path}"
        );
        assert_eq!(
            call(app.clone(), request_with_token(auth_read_path, "member"))
                .await
                .0,
            StatusCode::OK,
            "member allowed on {auth_read_path}"
        );
        assert_eq!(
            call(
                app.clone(),
                request_with_token(auth_read_path, "named-planner")
            )
            .await
            .0,
            StatusCode::OK,
            "planner allowed on {auth_read_path}"
        );
        assert_eq!(
            call(app.clone(), request_with_token(auth_read_path, "admin"))
                .await
                .0,
            StatusCode::OK,
            "admin allowed on {auth_read_path}"
        );
    }

    // CoreControl: Metrics (admin-only).
    assert_eq!(
        call(app.clone(), request("/metrics")).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(app.clone(), request_with_token("/metrics", "member"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(app.clone(), request_with_token("/metrics", "named-planner"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(app.clone(), request_with_token("/metrics", "admin"))
            .await
            .0,
        StatusCode::OK
    );

    // CoreControl: MCP (anonymous 401, verifier-only 403).
    assert_eq!(
        call(app.clone(), post_json("/mcp", None, json!({})))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(app.clone(), post_json("/mcp", Some("verifier"), json!({})))
            .await
            .0,
        StatusCode::FORBIDDEN
    );

    // CoreControl: Planner writes (planner/admin only).
    assert_eq!(
        call(app.clone(), post_json("/api/tasks", None, json!({})))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(
            app.clone(),
            post_json("/api/tasks", Some("member"), json!({}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            app.clone(),
            post_json("/api/tasks", Some("named-planner"), json!({}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            app.clone(),
            post_json("/api/tasks", Some("admin"), json!({}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    // OptionalBusiness: Projects write requires auth (anonymous 401; unwired
    // service returns 503 after authentication rather than leaking 404).
    assert_eq!(
        call(app.clone(), post_json("/api/v4/projects", None, json!({})))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(
            app.clone(),
            post_json("/api/v4/projects", Some("member"), json!({}))
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );

    // AccountAdminOptIn: AdminControl rejects anonymous (401), member (403),
    // and named planner (403); host token (`planner`) and named `admin` pass auth
    // and reach the account service.
    assert_eq!(
        call(app.clone(), request("/api/admin/tokens")).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(
            app.clone(),
            request_with_token("/api/admin/tokens", "member")
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            app.clone(),
            request_with_token("/api/admin/tokens", "named-planner")
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            app.clone(),
            request_with_token("/api/admin/tokens", "admin")
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );

    // AccountAdminOptIn: ProverAgents rejects anonymous (401) and accepts member.
    assert_eq!(
        call(app.clone(), request("/api/me/agents")).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(app.clone(), request_with_token("/api/me/agents", "member"))
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    // Self-service PAT endpoints (/api/me/tokens) reject anon (401),
    // prover-instance / verifier-only / unnamed host token (403), and accept member.
    assert_eq!(
        call(app.clone(), request("/api/me/tokens")).await.0,
        StatusCode::UNAUTHORIZED
    );
    for forbidden in ["prover-instance", "verifier", "planner"] {
        assert_eq!(
            call(app.clone(), request_with_token("/api/me/tokens", forbidden))
                .await
                .0,
            StatusCode::FORBIDDEN,
            "GET /api/me/tokens must forbid {forbidden}"
        );
    }
    assert_eq!(
        call(app.clone(), request_with_token("/api/me/tokens", "member"))
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    // POST /api/me/tokens/{token_id}/revoke additionally permits named verifier-only
    // PATs to revoke themselves during reinstall / --reauthorize.
    assert_eq!(
        call(
            app.clone(),
            post_json("/api/me/tokens/pat_1/revoke", None, json!({}))
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    for forbidden in ["prover-instance", "planner"] {
        assert_eq!(
            call(
                app.clone(),
                post_json("/api/me/tokens/pat_1/revoke", Some(forbidden), json!({}))
            )
            .await
            .0,
            StatusCode::FORBIDDEN,
            "POST /api/me/tokens/{{id}}/revoke must forbid {forbidden}"
        );
    }
    for allowed in ["member", "verifier"] {
        assert_eq!(
            call(
                app.clone(),
                post_json("/api/me/tokens/pat_1/revoke", Some(allowed), json!({}))
            )
            .await
            .0,
            StatusCode::SERVICE_UNAVAILABLE,
            "POST /api/me/tokens/{{id}}/revoke must admit {allowed}"
        );
    }
}

pub(super) async fn check_verifiers_and_admin_overview() {
    // 1. Toggle isolation: /api/verifiers lives under ClusterLive (in CORE_READ),
    // while /api/admin/overview is hidden outside AdminControl.
    let core_read_app = build_router(full_wired_state(&RouteGroup::CORE_READ));
    let (status, _, _) = call(
        core_read_app.clone(),
        request_with_token("/api/verifiers", "member"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = call(
        core_read_app,
        request_with_token("/api/admin/overview", "admin"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(json(&body)["error"], "route_not_taken_over");

    // Enabling only ClusterLive exposes GET /api/verifiers but keeps /api/admin/overview 404.
    let cluster_live_only = build_router(full_wired_state(&[RouteGroup::ClusterLive]));
    let (status, _, _) = call(
        cluster_live_only.clone(),
        request_with_token("/api/verifiers", "member"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = call(
        cluster_live_only,
        request_with_token("/api/admin/overview", "admin"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Enabling only AdminControl exposes GET /api/admin/overview but keeps /api/verifiers 404.
    let admin_only = build_router(full_wired_state(&[RouteGroup::AdminControl]));
    let (status, _, _) = call(
        admin_only.clone(),
        request_with_token("/api/verifiers", "member"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = call(
        admin_only,
        request_with_token("/api/admin/overview", "admin"),
    )
    .await;
    assert_ne!(status, StatusCode::NOT_FOUND);

    // 2. Role matrix on full router.
    let app = build_router(full_wired_state(&RouteGroup::ALL));

    // GET /api/verifiers: anonymous -> 401, prover-instance -> 403,
    // authenticated member / verifier / named-planner / host-planner / admin -> 200.
    assert_eq!(
        call(app.clone(), request("/api/verifiers")).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, _, _) = call(
        app.clone(),
        request_with_token("/api/verifiers", "prover-instance"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for token in ["member", "verifier", "named-planner", "planner", "admin"] {
        let (status, headers, body) =
            call(app.clone(), request_with_token("/api/verifiers", token)).await;
        assert_eq!(status, StatusCode::OK, "GET /api/verifiers for {token}");
        assert_eq!(json(&body)["verifier_mode"], "remote");
        let etag = headers
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .expect("ETag header on GET /api/verifiers")
            .to_owned();
        assert_eq!(
            headers.get(header::VARY).and_then(|v| v.to_str().ok()),
            Some("Authorization, Cookie")
        );

        // Conditional request hits 304 Not Modified.
        let conditional = Request::builder()
            .method("GET")
            .uri("/api/verifiers")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::IF_NONE_MATCH, etag)
            .body(Body::empty())
            .unwrap();
        let (status_304, _, body_304) = call(app.clone(), conditional).await;
        assert_eq!(status_304, StatusCode::NOT_MODIFIED);
        assert!(body_304.is_empty());
    }

    // GET /api/admin/overview: anonymous -> 401; prover-instance, member, verifier,
    // named-planner -> 403; host token ("planner") and named "admin" pass auth and
    // reach the account service (503 when unwired).
    assert_eq!(
        call(app.clone(), request("/api/admin/overview")).await.0,
        StatusCode::UNAUTHORIZED
    );
    for token in ["prover-instance", "member", "verifier", "named-planner"] {
        let (status, _, _) = call(
            app.clone(),
            request_with_token("/api/admin/overview", token),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "GET /api/admin/overview must forbid {token}"
        );
    }
    for token in ["planner", "admin"] {
        let (status, _, _) = call(
            app.clone(),
            request_with_token("/api/admin/overview", token),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "GET /api/admin/overview must authorize {token}"
        );
    }
}

struct StubSettings;

#[async_trait::async_trait]
impl SettingsControlService for StubSettings {
    fn admin_model_tiers(&self) -> Value {
        json!({"version": "v1", "models": [{"model_id": "gemini-helium", "tier": "B"}]})
    }

    async fn put_model_tier(
        &self,
        _actor: &str,
        _model_id: String,
        _tier: String,
        _aliases: Vec<String>,
        _version: String,
    ) -> Result<Value, DomainError> {
        Err(DomainError::ServiceUnavailable("stub".into()))
    }

    async fn delete_model_tier(
        &self,
        _actor: &str,
        _model_id: String,
        _version: String,
    ) -> Result<(), DomainError> {
        Err(DomainError::ServiceUnavailable("stub".into()))
    }

    async fn planner_permission(&self) -> Result<pm_domain::AdminSetting, DomainError> {
        Err(DomainError::ServiceUnavailable("stub".into()))
    }

    async fn list_settings(
        &self,
    ) -> Result<BTreeMap<String, pm_domain::AdminSetting<Value>>, DomainError> {
        Ok(BTreeMap::new())
    }

    async fn set(
        &self,
        _name: &str,
        _expected: i64,
        _value: &Value,
    ) -> Result<pm_domain::AdminSetting<Value>, DomainError> {
        Err(DomainError::ServiceUnavailable("stub".into()))
    }
}

#[tokio::test]
async fn health_and_admin_model_tiers_emit_etag_answer_304_and_isolate_auth() {
    let settings: Arc<dyn SettingsControlService> = Arc::new(StubSettings);
    let mut state = full_wired_state(&RouteGroup::ALL);
    state = state.with_settings_service(Some(settings));
    let app = build_router(state);

    // 1. GET /api/health: 200 -> 304 for same member; 401 for anonymous; 200 + new ETag on switch.
    let health_req = request_with_token("/api/health", "member");
    let (h_status, h_headers, h_body) = call(app.clone(), health_req).await;
    assert_eq!(h_status, StatusCode::OK);
    assert_eq!(header_text(&h_headers, "cache-control"), "no-store");
    assert_eq!(header_text(&h_headers, "vary"), "Authorization, Cookie");
    assert_eq!(json(&h_body)["member_id"], "Ada");
    let health_etag = header_text(&h_headers, "etag");
    assert!(health_etag.starts_with("W/\""));

    let anon_cond = Request::builder()
        .uri("/api/health")
        .header(header::IF_NONE_MATCH, health_etag.as_str())
        .body(Body::empty())
        .unwrap();
    let (anon_status, _, _) = call(app.clone(), anon_cond).await;
    assert_eq!(anon_status, StatusCode::UNAUTHORIZED);

    let member_cond = Request::builder()
        .uri("/api/health")
        .header(header::AUTHORIZATION, "Bearer member")
        .header(header::IF_NONE_MATCH, health_etag.as_str())
        .body(Body::empty())
        .unwrap();
    let (h304_status, h304_headers, h304_body) = call(app.clone(), member_cond).await;
    assert_eq!(h304_status, StatusCode::NOT_MODIFIED);
    assert_eq!(header_text(&h304_headers, "cache-control"), "no-store");
    assert_eq!(header_text(&h304_headers, "vary"), "Authorization, Cookie");
    assert_eq!(header_text(&h304_headers, "etag"), health_etag);
    assert!(h304_body.is_empty());

    let admin_cond = Request::builder()
        .uri("/api/health")
        .header(header::AUTHORIZATION, "Bearer admin")
        .header(header::IF_NONE_MATCH, health_etag.as_str())
        .body(Body::empty())
        .unwrap();
    let (sw_status, sw_headers, sw_body) = call(app.clone(), admin_cond).await;
    assert_eq!(sw_status, StatusCode::OK);
    assert_eq!(json(&sw_body)["member_id"], "Ops");
    assert_ne!(header_text(&sw_headers, "etag"), health_etag);

    // 2. GET /api/admin/model-tiers: 403 for non-admin before ETag; 200 -> 304 for admin.
    let member_tiers = Request::builder()
        .uri("/api/admin/model-tiers")
        .header(header::AUTHORIZATION, "Bearer member")
        .header(header::IF_NONE_MATCH, "*")
        .body(Body::empty())
        .unwrap();
    let (forbid_status, _, _) = call(app.clone(), member_tiers).await;
    assert_eq!(forbid_status, StatusCode::FORBIDDEN);

    let admin_tiers_req = request_with_token("/api/admin/model-tiers", "admin");
    let (mt_status, mt_headers, mt_body) = call(app.clone(), admin_tiers_req).await;
    assert_eq!(mt_status, StatusCode::OK);
    assert_eq!(header_text(&mt_headers, "cache-control"), "no-store");
    assert_eq!(header_text(&mt_headers, "vary"), "Authorization, Cookie");
    assert_eq!(json(&mt_body)["version"], "v1");
    let tiers_etag = header_text(&mt_headers, "etag");
    assert!(tiers_etag.starts_with("W/\""));

    let admin_tiers_cond = Request::builder()
        .uri("/api/admin/model-tiers")
        .header(header::AUTHORIZATION, "Bearer admin")
        .header(header::IF_NONE_MATCH, tiers_etag.as_str())
        .body(Body::empty())
        .unwrap();
    let (mt304_status, mt304_headers, mt304_body) = call(app, admin_tiers_cond).await;
    assert_eq!(mt304_status, StatusCode::NOT_MODIFIED);
    assert_eq!(header_text(&mt304_headers, "cache-control"), "no-store");
    assert_eq!(header_text(&mt304_headers, "etag"), tiers_etag);
    assert!(mt304_body.is_empty());
}
