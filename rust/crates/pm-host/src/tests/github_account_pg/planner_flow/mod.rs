//! Host + PostgreSQL, with synthetic sessions and no external GitHub requests.
mod device;
mod disabled_feedback;
mod feedback;
mod leases;
mod quota;
mod revisions;

use super::{
    build_host_router_with_github, expect, json, migrated_pool, sha256_bearer, spawn, with_schema,
    Arc, Client, HostConfig, PgPoolConfig, PgPoolHandle, RequestBuilder, TestGitHubApi, Value,
};

const ORIGIN: &str = "https://host.test";
const APPLY: &str = "/api/me/planner/apply";
const STATUS: &str = "/api/me/planner/status";
const AUDIT: &str = "/api/admin/planner/audit";

struct Fixture {
    pool: PgPoolHandle,
    client: Client,
    url: String,
    web: String,
    admin: String,
}

impl Fixture {
    async fn new(mut config: HostConfig, db: PgPoolConfig) -> Self {
        use pm_router::RouteGroup::*;
        let pool = migrated_pool(db).await;
        config.github_login = true;
        config.open_registration = true;
        config.github_origin = Some(ORIGIN.into());
        config.github_client_id = Some("fixture".into());
        config.github_client_secret = Some("fixture".into());
        config.routes.extend([
            Health,
            Runtime,
            Tasks,
            Planner,
            Mcp,
            ProverAgents,
            AdminControl,
        ]);
        let api = Arc::new(TestGitHubApi {
            id: 1,
            login: "octo".into(),
        });
        let url = spawn(build_host_router_with_github(&config, api).await.unwrap()).await;
        let client = Client::builder().no_proxy().build().unwrap();
        let web = format!("pm_web_{}", "o".repeat(43));
        let admin = format!("pm_web_{}", "a".repeat(43));
        sqlx::query(
            r#"INSERT INTO github_members(github_id,login,member_id,roles,joined_at) VALUES
            (1,'octo','Octo','["draft_verifier","prover"]',1),
            (2,'admin','Admin','["admin"]',1)"#,
        )
        .execute(pool.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO github_sessions(session_hash,github_id,login,expires_at) VALUES
             ($1,1,'octo',$3),($2,2,'admin',$3)",
        )
        .bind(sha256_bearer(&web))
        .bind(sha256_bearer(&admin))
        .bind(pm_router::now_seconds() + 600.0)
        .execute(pool.pool())
        .await
        .unwrap();
        Self {
            pool,
            client,
            url,
            web,
            admin,
        }
    }

    fn get(&self, path: &str, token: &str) -> RequestBuilder {
        self.client
            .get(format!("{}{path}", self.url))
            .bearer_auth(token)
    }

    fn post(&self, path: &str, token: &str, body: Value) -> RequestBuilder {
        self.client
            .post(format!("{}{path}", self.url))
            .bearer_auth(token)
            .header("origin", ORIGIN)
            .json(&body)
    }

    async fn pat(&self, role: &str) -> String {
        let body = json!({"label":format!("test-{role}"),"roles":[role]});
        let result = expect(self.post("/api/me/tokens", &self.web, body), 201).await;
        result["token"].as_str().unwrap().to_owned()
    }
}

#[tokio::test]
async fn planner_feedback_pg16() {
    with_schema(|config, db| async move {
        let f = Fixture::new(config, db).await;
        feedback::check(&f).await;
        f.pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn planner_quota_pg16() {
    with_schema(|config, db| async move {
        let f = Fixture::new(config, db).await;
        quota::check(&f).await;
        f.pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn planner_profile_pg16() {
    with_schema(|config, db| async move {
        let f = Fixture::new(config, db).await;
        for path in ["/api/runtime", "/api/web/bootstrap"] {
            let metadata = expect(f.get(path, &f.web), 200).await;
            let capabilities = metadata["capabilities"].as_array().unwrap();
            for flag in ["planner_flow", "planner_flow_admin"] {
                assert!(capabilities.contains(&json!(flag)), "{path} missing {flag}");
            }
        }
        assert_eq!(
            expect(f.get(STATUS, &f.web), 200).await["is_planner"],
            false
        );
        expect(
            f.client
                .post(format!("{}{APPLY}", f.url))
                .header("cookie", format!("__Host-proofmesh_session={}", f.web))
                .header("origin", "https://other.test")
                .json(&json!({})),
            403,
        )
        .await;
        expect(f.post(APPLY, &f.web, json!({"member_id":"Admin"})), 400).await;
        let (a, b) = tokio::join!(
            expect(f.post(APPLY, &f.web, json!({})), 200),
            expect(f.post(APPLY, &f.web, json!({})), 200)
        );
        for applied in [a, b] {
            assert_eq!(applied["audit_status"], "provisional");
            assert_eq!(applied["hourly_task_limit"], 2);
            assert_eq!(applied["is_custom_limit"], false);
            assert_eq!(applied["mcp_server"], "proofmesh-planner");
            assert_eq!(applied["feedback_url"], "/account?tab=feedback");
            let roles = applied["roles"].as_array().unwrap();
            assert_eq!(
                roles
                    .iter()
                    .filter(|r| r.as_str() == Some("planner"))
                    .count(),
                1
            );
            assert!(roles.contains(&json!("draft_verifier")));
        }
        let queue = expect(f.get("/api/admin/feedback", &f.admin), 200).await;
        assert_eq!(queue["planner_total"], 1);
        let pending = &queue["provisional_planners"][0];
        assert_eq!(pending["member_id"], "Octo");
        assert!(pending.get("low_quality_split_count").is_some());
        check_reflector_risk(&f, pending).await;

        let approve = json!({"member_id":"Octo","action":"approve"});
        expect(f.post(AUDIT, &f.web, approve.clone()), 403).await;
        expect(f.post(AUDIT, &f.admin, approve), 200).await;
        // Applying again cannot demote an approved planner to provisional.
        assert_eq!(
            expect(f.post(APPLY, &f.web, json!({})), 200).await["audit_status"],
            "approved"
        );
        let queue = expect(f.get("/api/admin/feedback", &f.admin), 200).await;
        assert_eq!(queue["planner_total"], 0);
        check_revocation(&f).await;
        device::check(&f).await;
        f.pool.close().await;
    })
    .await;
}

async fn check_reflector_risk(f: &Fixture, pending: &Value) {
    let installed: bool = sqlx::query_scalar(
        "SELECT to_regclass(format('%I.member_reflector_rejections',current_schema())) IS NOT NULL",
    )
    .fetch_one(f.pool.pool())
    .await
    .unwrap();
    let expected = if installed { json!(0) } else { Value::Null };
    assert_eq!(pending.get("reflector_rejection_count"), Some(&expected));
    // This test has a disposable, private schema. Retain a sibling #1475 view
    // if present, then model two reasons returned for the same account.
    if installed {
        sqlx::query("ALTER VIEW member_reflector_rejections RENAME TO fixture_retained_rejections")
            .execute(f.pool.pool())
            .await
            .unwrap();
    }
    sqlx::query("CREATE VIEW member_reflector_rejections AS
        SELECT * FROM (VALUES ('Octo',2::bigint),('OCTO',3),('Other',11)) t(member_id,rejection_count)")
        .execute(f.pool.pool()).await.unwrap();
    let queue = expect(f.get("/api/admin/feedback", &f.admin), 200).await;
    let rows = queue["provisional_planners"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["reflector_rejection_count"], 5);
    let personal = expect(f.get(STATUS, &f.web), 200).await;
    assert!(personal.get("reflector_rejection_count").is_none());
}

async fn check_revocation(f: &Fixture) {
    let planner = f.pat("planner").await;
    let prover = f.pat("prover").await;
    let grant = expect(
        f.client
            .post(format!("{}/auth/github/device/start", f.url))
            .json(&json!({"roles":["planner"]})),
        200,
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let result = expect(
        f.client
            .post(format!("{}/auth/github/device/poll", f.url))
            .json(&json!({"device_code":grant["device_code"]})),
        200,
    )
    .await;
    let device_pat = result["issued"]["planner"]["token"].as_str().unwrap();
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});
    for token in [&planner[..], device_pat, &prover[..]] {
        expect(f.post("/mcp", token, list.clone()), 200).await;
    }
    let before = pm_router::now_seconds();
    let revoked = expect(
        f.post(
            AUDIT,
            &f.admin,
            json!({"member_id":"octo","action":"revoke"}),
        ),
        200,
    )
    .await;
    assert_eq!(revoked["revoked_tokens"], 2);
    assert_eq!(revoked["audit_status"], "revoked");
    assert_eq!(revoked["is_planner"], false);
    let until = revoked["cooldown_until"].as_f64().unwrap();
    assert!((before..=pm_router::now_seconds() + 1.0).contains(&(until - 72.0 * 3600.0)));
    for token in [&planner[..], device_pat] {
        expect(f.post("/mcp", token, list.clone()), 401).await;
    }
    expect(f.post("/mcp", &prover, list), 200).await;
    let cooldown = expect(f.post(APPLY, &f.web, json!({})), 403).await;
    assert_eq!(cooldown["error"], "PLANNER_APPLY_COOLDOWN");
    assert_eq!(cooldown["cooldown_until"], revoked["cooldown_until"]);
    // No duplicate grants and no extra writes from rejected requests.
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM member_planner_audit WHERE member_id='Octo' ORDER BY action",
    )
    .fetch_all(f.pool.pool())
    .await
    .unwrap();
    assert_eq!(actions, ["apply", "approve", "revoke"]);
}

#[tokio::test]
async fn planner_legacy_role_editor_pg16() {
    with_schema(|config, db| async move {
        let f = Fixture::new(config, db).await;
        let change = |roles: Value| {
            f.post(
                "/api/admin/github",
                &f.admin,
                json!({"action":"roles","github_id":1,"roles":roles}),
            )
        };
        expect(f.post(APPLY, &f.web, json!({})), 200).await;
        let old_pat = f.pat("planner").await;
        // Removing only a verifier grant must not sign off on the pending Planner.
        expect(change(json!(["planner"])), 200).await;
        let current = expect(f.get(STATUS, &f.web), 200).await;
        assert_eq!(current["audit_status"], "provisional");
        expect(change(json!(["member"])), 200).await;
        let denial = expect(f.post(APPLY, &f.web, json!({})), 403).await;
        assert_eq!(denial["error"], "PLANNER_APPLY_COOLDOWN");
        let queue = expect(f.get("/api/admin/feedback", &f.admin), 200).await;
        assert_eq!(queue["planner_total"], 0);
        expect(change(json!(["maintainer"])), 200).await;
        let restored = expect(f.get(STATUS, &f.web), 200).await;
        assert_eq!(restored["audit_status"], "approved");
        assert_eq!(restored.get("cooldown_until"), Some(&Value::Null));
        // Restoring membership must not reactivate previously revoked credentials.
        expect(f.get(STATUS, &old_pat), 401).await;
        let decisions: Vec<String> = sqlx::query_scalar(
            "SELECT action FROM member_planner_audit WHERE member_id='Octo'
             AND actor='Admin' AND detail->>'source'='admin/github' ORDER BY audit_id",
        )
        .fetch_all(f.pool.pool())
        .await
        .unwrap();
        assert_eq!(decisions, ["revoke", "approve"]);
        f.pool.close().await;
    })
    .await;
}
