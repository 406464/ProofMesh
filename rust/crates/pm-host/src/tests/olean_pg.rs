//! Host and primary database contract. Private grants with no token exercise
//! the unconfigured branch after authorization, without contacting GitHub.
use super::{build_host_router, lookup, run_with_pg_pool, spawn, HostConfig};
use pm_data::{OleanRepository, PgRepositories};
use reqwest::{Client, RequestBuilder};
use serde_json::{json, Value};

const ADMIN: &str = "test_admin_olean_1462_abcdef_123456";
const MEMBER: &str = "test_member_olean_1462_abcdef_123456";
const OTHER: &str = "test_other_olean_1462_abcdef_123456";
const DRAFT: &str = "test_draft_olean_1462_abcdef_123456";
const TRUSTED: &str = "test_trusted_olean_1462_abcdef_123456";
const OWNER: &str = "test_owner_olean_1462_abcdef_123456";
const CO: &str = "test_co_olean_1462_abcdef_123456";
const THIRD: &str = "test_third_olean_1462_abcdef_123456";
const HOST: &str = "test_host_olean_1462_abcdef_123456";

fn entry(id: &str) -> Value {
    json!({
        "snapshot_id":id, "scope_kind":"task","task_id":"demo","project_id":null,"merge_version":1,
        "toolchain":"leanprover/lean4:v4.36.0","lake_manifest_sha256":"a".repeat(64),
        "env_fingerprint_sha256":"b".repeat(64),"slice":"allowlist","module_count":1,
        "total_bytes":34,"visibility":"private","github_repo":"ProofMesh-org/proofmesh-olean-cache",
        "release_tag":"v1","assets":[{"asset_id":42,"asset_name":"part-0001.olean.tar.gz",
        "size_bytes":32,"sha256":"c".repeat(64)},{"asset_id":43,
        "asset_name":"olean-manifest.v1.json","size_bytes":2,"sha256":"d".repeat(64)}]
    })
}

async fn check(request: RequestBuilder, status: u16) -> Value {
    let response = request.send().await.unwrap();
    for value in response.headers().values() {
        assert!(!value
            .to_str()
            .unwrap_or_default()
            .contains("test_only_credential"));
    }
    let actual = response.status().as_u16();
    assert_eq!(response.headers()["cache-control"], "no-store");
    if actual == 429 {
        assert!(
            response.headers()["retry-after"]
                .to_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
                > 0
        );
    }
    let body = response.json::<Value>().await.unwrap();
    assert!(!body.to_string().contains("test_only_credential"));
    assert_eq!(actual, status, "{body}");
    body
}

#[tokio::test]
async fn olean_pg_rbac_and_quota() {
    run_with_pg_pool("pm_olean", contract).await;
}

#[tokio::test]
async fn olean_cancelled_quota_wait_does_not_debit_after_unlock() {
    use std::time::Duration;
    run_with_pg_pool("pm_olean_cancel", |pool, mut db| async move {
        let mut blocker = pool.begin_read_write().await.unwrap();
        sqlx::query(
            "INSERT INTO olean_cache_grant_quota (member_id,window_hour,tickets)
             VALUES ('waiting',0,1)",
        )
        .execute(&mut *blocker)
        .await
        .unwrap();
        // Reuse the waiter's only connection so the check cannot race a late write.
        db.max_connections = 1;
        let waiter = pm_data::PgPoolHandle::connect(&db).await.unwrap();
        let repo = PgRepositories::new(waiter.clone());
        let blocked = async {
            loop {
                if sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT FROM pg_locks
                     WHERE NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))",
                )
                .fetch_one(&mut *blocker)
                .await
                .unwrap()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        // Drop the reservation exactly while the UPSERT is blocked, as a timeout does.
        tokio::select! {
            result = repo.reserve_ticket("waiting", 1) => panic!("unexpected result: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(5), blocked) => {
                result.expect("reservation did not reach the quota row");
            }
        }
        blocker.rollback().await.unwrap();
        let charged: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM olean_cache_grant_quota WHERE member_id='waiting')",
        )
        .fetch_one(waiter.pool())
        .await
        .unwrap();
        assert!(!charged, "cancelled UPSERT must not commit after unlock");
        assert!(repo.reserve_ticket("waiting", 1).await.unwrap());
        waiter.close().await;
    })
    .await;
}

async fn contract(pool: pm_data::PgPoolHandle, db: pm_data::PgPoolConfig) {
    sqlx::raw_sql(
            "INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend,owner_planner,co_planners)
             VALUES ('demo','Demo','P','[]','lean','Plan','[\"Co\"]');
             INSERT INTO pm_projects(project_id,title,owner_id,members) VALUES ('proj','test','Plan',ARRAY['Ada',NULL]);"
        ).execute(pool.pool()).await.unwrap();
    let tokens=format!("Ops:{ADMIN}:admin;Ada:{MEMBER}:prover;Bob:{OTHER}:prover;Plan:{OWNER}:planner;Co:{CO}:planner;Third:{THIRD}:planner;D:{DRAFT}:draft_verifier;V:{TRUSTED}:trusted_verifier");
    let cfg = HostConfig::from_lookup(lookup(&[
        ("PROOFMESH_DATABASE_URL", &db.dsn),
        ("PROOFMESH_RUST_PG_SCHEMA", db.schema.as_deref().unwrap()),
        ("PROOFMESH_CAPABILITIES", "tasks,planner,admin-control"),
        ("PROOFMESH_RUST_BACKGROUND_TASKS", "false"),
        ("PROOFMESH_RUST_MEMBER_TOKENS", &tokens),
        ("PROOFMESH_TOKEN", HOST),
        ("PROOFMESH_OLEAN_GRANTS_PER_HOUR", "1"),
    ]))
    .unwrap();
    let origin = spawn(build_host_router(&cfg).await.unwrap()).await;
    let client = Client::builder().no_proxy().build().unwrap();
    let list = format!("{origin}/api/olean-cache/snapshots");
    let register = |row: &Value| {
        client
            .post(format!("{origin}/api/admin/olean-cache/snapshots"))
            .json(row)
    };
    let access = |policy: &str| {
        client
            .post(format!("{origin}/api/admin/olean-cache/tasks/demo/access"))
            .json(&json!({"olean_access": policy}))
    };
    let revoke = |id: &str| {
        client
            .post(format!(
                "{origin}/api/admin/olean-cache/snapshots/{id}/revoke"
            ))
            .json(&json!({}))
    };
    let grant = |id: &str, token: &str| {
        client
            .post(format!("{list}/{id}/grant"))
            .json(&json!({}))
            .bearer_auth(token)
    };
    let visible = |token: &str| {
        client
            .get(format!("{list}?task_id=demo"))
            .bearer_auth(token)
    };
    check(client.get(&list), 401).await;
    for token in [DRAFT, HOST] {
        check(visible(token), 403).await;
    }
    let row = entry("initial");
    check(register(&row).bearer_auth(OWNER), 403).await;
    check(register(&row).bearer_auth(ADMIN), 200).await;
    check(register(&row).bearer_auth(ADMIN), 409).await;
    for token in [ADMIN, OWNER, CO, TRUSTED] {
        let body = check(visible(token), 200).await;
        assert_eq!(body["snapshots"][0]["access_policy"], "planners_only");
        assert!(body["snapshots"][0].get("assets").is_none());
        assert_eq!(
            check(grant("initial", token), 503).await["error"],
            "olean_cache_unconfigured"
        );
    }
    for token in [MEMBER, THIRD] {
        assert_eq!(check(visible(token), 200).await["snapshots"], json!([]));
        check(grant("initial", token), 403).await;
    }
    // Missing owner data must not turn every named planner into an owner.
    sqlx::query("UPDATE tasks SET owner_planner=NULL WHERE task_id='demo'")
        .execute(pool.pool())
        .await
        .unwrap();
    for token in [OWNER, THIRD] {
        assert_eq!(check(visible(token), 200).await["snapshots"], json!([]));
        check(grant("initial", token), 403).await;
    }
    for token in [CO, ADMIN, TRUSTED] {
        check(grant("initial", token), 503).await;
    }
    // Legacy malformed co_planners data must not grant planner access via
    // a jsonb object key or prevent unrelated snapshots from being listed.
    sqlx::query("UPDATE tasks SET owner_planner='Plan',co_planners=$1 WHERE task_id='demo'")
        .bind(r#"{"Third":true}"#)
        .execute(pool.pool())
        .await
        .unwrap();
    check(grant("initial", THIRD), 403).await;
    assert_eq!(check(visible(THIRD), 200).await["snapshots"], json!([]));
    let mut leased = entry("leased");
    leased["access_policy"] = json!("active_claimers");
    leased["slice"] = json!("frozen-ancestors");
    check(register(&leased).bearer_auth(ADMIN), 200).await;
    sqlx::query("INSERT INTO nodes(node_id,task_id,statement,imports,status,claimed_by,lease_member_key,lease_expires_at)
                VALUES ('n','demo','Q','[]','LEASED','Ada:worker','Ada',extract(epoch from now())+60)")
            .execute(pool.pool()).await.unwrap();
    // Registration neither opens the task to claimers nor cuts off another slice.
    check(access("active_claimers").bearer_auth(OWNER), 403).await;
    check(grant("leased", MEMBER), 403).await;
    check(access("active_claimers").bearer_auth(ADMIN), 200).await;
    check(register(&entry("private")).bearer_auth(ADMIN), 200).await;
    check(register(&row).bearer_auth(ADMIN), 409).await;
    check(grant("private", MEMBER), 403).await;
    let body = check(visible(MEMBER), 200).await;
    assert_eq!(body["snapshots"].as_array().unwrap().len(), 1);
    assert_eq!(body["snapshots"][0]["snapshot_id"], "leased");
    check(grant("leased", MEMBER), 503).await;
    check(grant("leased", OTHER), 403).await;
    check(grant("initial", MEMBER), 403).await;
    signed_grants(&cfg, &pool, &origin).await;
    let mut obsolete = leased.clone();
    obsolete["snapshot_id"] = json!("obsolete");
    check(register(&obsolete).bearer_auth(ADMIN), 200).await;
    check(revoke("obsolete").bearer_auth(OWNER), 403).await;
    check(grant("obsolete", MEMBER), 503).await;
    check(access("planners_only").bearer_auth(ADMIN), 200).await;
    check(grant("leased", MEMBER), 403).await;
    assert_eq!(check(visible(MEMBER), 200).await["snapshots"], json!([]));
    check(grant("leased", OWNER), 503).await;
    check(revoke("obsolete").bearer_auth(ADMIN), 200).await;
    check(revoke("obsolete").bearer_auth(ADMIN), 200).await;
    check(access("active_claimers").bearer_auth(ADMIN), 200).await;
    check(grant("leased", MEMBER), 503).await;
    check(grant("obsolete", MEMBER), 404).await;
    check(grant("obsolete", ADMIN), 404).await;
    check(register(&obsolete).bearer_auth(ADMIN), 409).await;
    sqlx::query("UPDATE nodes SET lease_expires_at=0")
        .execute(pool.pool())
        .await
        .unwrap();
    check(grant("leased", MEMBER), 403).await;
    let mut project = entry("project");
    project["access_policy"] = json!("project_members");
    project["project_id"] = json!("proj");
    check(register(&project).bearer_auth(ADMIN), 200).await;
    check(grant("project", MEMBER), 403).await;
    check(access("project_members").bearer_auth(ADMIN), 200).await;
    check(grant("project", MEMBER), 503).await;
    check(grant("project", OTHER), 403).await;
    // A NULL project array element must not make a nonmember's list unreadable.
    assert_eq!(check(visible(OTHER), 200).await["snapshots"], json!([]));
    let mut standalone = project.clone();
    standalone["task_id"] = Value::Null;
    standalone["scope_kind"] = json!("project");
    standalone["snapshot_id"] = json!("standalone");
    check(register(&standalone).bearer_auth(ADMIN), 200).await;
    check(grant("standalone", MEMBER), 503).await;
    check(revoke("standalone").bearer_auth(ADMIN), 200).await;
    check(grant("standalone", MEMBER), 404).await;
    // A planner who neither owns nor co-plans this task still qualifies
    // as an explicitly authorized project member, but not for older grants.
    check(grant("project", THIRD), 403).await;
    sqlx::query("UPDATE pm_projects SET members=ARRAY['Third'] WHERE project_id='proj'")
        .execute(pool.pool())
        .await
        .unwrap();
    check(grant("project", THIRD), 503).await;
    check(grant("initial", THIRD), 403).await;
    assert_eq!(
        check(visible(THIRD), 200).await["snapshots"][0]["snapshot_id"],
        "project"
    );
    sqlx::query("UPDATE pm_projects SET members='{}'")
        .execute(pool.pool())
        .await
        .unwrap();
    check(grant("project", MEMBER), 403).await;
    let mut public = entry("public");
    public["scope_kind"] = json!("base");
    public["task_id"] = Value::Null;
    public["visibility"] = json!("public");
    public["slice"] = json!("base");
    public["github_repo"] = json!("ProofMesh-org/pmev-packs-pilot");
    check(register(&public).bearer_auth(ADMIN), 200).await;
    check(grant("public", DRAFT), 403).await;
    // The signing tests consumed quota for these identities.
    sqlx::query("DELETE FROM olean_cache_grant_quota")
        .execute(pool.pool())
        .await
        .unwrap();
    for token in [ADMIN, OWNER, TRUSTED, MEMBER] {
        let ticket = check(grant("public", token), 200).await;
        assert_eq!(ticket["assets"][0]["url"],"https://github.com/ProofMesh-org/pmev-packs-pilot/releases/download/v1/part-0001.olean.tar.gz");
        assert_eq!(ticket["assets"][1]["url"],"https://github.com/ProofMesh-org/pmev-packs-pilot/releases/download/v1/olean-manifest.v1.json");
        assert!(ticket.get("github_repo").is_none());
    }
    check(grant("public", MEMBER), 429).await;
    check(revoke("public").bearer_auth(ADMIN), 200).await;
    check(grant("public", OTHER), 404).await;

    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let repo = PgRepositories::new(pool.clone());
        jobs.spawn(async move { repo.reserve_ticket("concurrent", 3).await.unwrap() });
    }
    let mut count = 0;
    while let Some(result) = jobs.join_next().await {
        count += usize::from(result.unwrap());
    }
    assert_eq!(count, 3);
}

// Reuse the migrated database and real authorization service. Only the GitHub
// API origin and its credential are replaced by an isolated HTTP fixture.
async fn signed_grants(cfg: &HostConfig, pool: &pm_data::PgPoolHandle, policy_origin: &str) {
    use super::{
        runtime_info, token_config, HealthExtras, RegistryService, ServiceRegistry, TierConfig,
    };
    use pm_router::{build_router, AppState};
    use std::sync::Arc;
    // Restore the co-planner fixture after the legacy-data check.
    sqlx::query(r#"UPDATE tasks SET co_planners='["Co"]' WHERE task_id='demo'"#)
        .execute(pool.pool())
        .await
        .unwrap();
    let github = spawn(axum::Router::new().fallback(|| async {
        (
            axum::http::StatusCode::FOUND,
            [
                (
                    "location",
                    "https://objects.githubusercontent.com/fixture?sig=temporary",
                ),
                ("x-upstream-private", "test_only_credential"),
            ],
            "test_only_credential",
        )
    }))
    .await;
    let port = github.rsplit_once(':').unwrap().1.parse::<u16>().unwrap();
    let repo = PgRepositories::new(pool.clone());
    let cache =
        pm_service::olean::OleanService::loopback_for_test(Arc::new(repo.clone()), port).unwrap();
    let registry = ServiceRegistry::new(
        repo,
        pm_data::PgSystemRepository::new(pool.clone(), runtime_info(cfg)),
        token_config(cfg),
        TierConfig::default(),
    );
    let read = RegistryService::new(
        Arc::new(registry),
        cfg.public_live_cache,
        HealthExtras {
            l1_sandbox: cfg.l1_sandbox.clone(),
            unsafe_host_l1: cfg.unsafe_host_l1,
            metacognition: cfg.metacognition,
        },
    );
    let app = build_router(
        AppState::new(Arc::new(read))
            .with_routes(cfg.routes.clone())
            .with_olean(Some(Arc::new(cache))),
    );
    let origin = spawn(app).await;
    let client = Client::builder().no_proxy().build().unwrap();
    let grant = |token: &str| {
        client
            .post(format!("{origin}/api/olean-cache/snapshots/leased/grant"))
            .json(&json!({}))
            .bearer_auth(token)
    };
    for token in [ADMIN, OWNER, CO, TRUSTED, MEMBER] {
        let body = check(grant(token), 200).await;
        assert_eq!(body["assets"].as_array().unwrap().len(), 2);
        assert_eq!(
            body["assets"][0]["url"],
            "https://objects.githubusercontent.com/fixture?sig=temporary"
        );
    }
    for token in [DRAFT, OTHER, THIRD, HOST] {
        check(grant(token), 403).await;
    }
    unowned_task_membership(policy_origin, &origin).await;
}

// Both routers use the same migrated database. The cache router only replaces
// GitHub's asset redirect with a loopback fixture.
async fn unowned_task_membership(policy_origin: &str, cache_origin: &str) {
    let client = Client::builder().no_proxy().build().unwrap();
    let policy = |token: &str, body: Value| {
        client
            .post(format!("{policy_origin}/api/tasks/demo/policy"))
            .bearer_auth(token)
            .json(&body)
    };
    let list = || {
        client
            .get(format!(
                "{cache_origin}/api/olean-cache/snapshots?task_id=demo"
            ))
            .bearer_auth(THIRD)
    };
    let grant = || {
        client
            .post(format!(
                "{cache_origin}/api/olean-cache/snapshots/initial/grant"
            ))
            .bearer_auth(THIRD)
            .json(&json!({}))
    };
    let status =
        |request: RequestBuilder| async move { request.send().await.unwrap().status().as_u16() };

    assert_eq!(
        status(policy(OWNER, json!({"owner_planner":null}))).await,
        200
    );
    assert_eq!(status(policy(THIRD, json!({"priority":1}))).await, 200);
    for body in [
        json!({"owner_planner":"Third"}),
        json!({"co_planners":["Third"]}),
    ] {
        assert_eq!(status(policy(THIRD, body)).await, 403);
        assert_eq!(check(list(), 200).await["snapshots"], json!([]));
        check(grant(), 403).await;
    }

    assert_eq!(
        status(policy(ADMIN, json!({"owner_planner":"Third"}))).await,
        200
    );
    assert!(check(list(), 200).await["snapshots"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["snapshot_id"] == "initial"));
    assert_eq!(
        check(grant(), 200).await["assets"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        status(policy(THIRD, json!({"owner_planner":"Plan"}))).await,
        200
    );
    check(grant(), 403).await;
}

#[tokio::test]
async fn olean_core_read_has_no_writes() {
    let cfg = super::unwired_config();
    let origin = spawn(build_host_router(&cfg).await.unwrap()).await;
    let client = Client::builder().no_proxy().build().unwrap();
    for path in [
        "/api/olean-cache/snapshots/s/grant",
        "/api/admin/olean-cache/snapshots",
        "/api/admin/olean-cache/tasks/demo/access",
        "/api/admin/olean-cache/snapshots/s/revoke",
    ] {
        let response = client
            .post(format!("{origin}{path}"))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 404);
    }
}

#[test]
fn olean_config_is_redacted_and_quota_bounded() {
    let config = |limit: &str| {
        HostConfig::from_lookup(lookup(&[
            ("PROOFMESH_DATABASE_URL", "postgresql:///proofmesh"),
            ("PROOFMESH_RUST_HOST_TOKEN", HOST),
            ("PROOFMESH_OLEAN_CACHE_TOKEN", "do_not_show_this_test_value"),
            ("PROOFMESH_OLEAN_GRANTS_PER_HOUR", limit),
        ]))
    };
    for invalid in ["0", "10001", "abc"] {
        assert!(config(invalid).is_err());
    }
    assert!(!format!("{:?}", config("30").unwrap()).contains("do_not_show_this_test_value"));
}
