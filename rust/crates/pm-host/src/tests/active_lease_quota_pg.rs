//! #1352: real router, MCP and isolated PG. Run both with and without the
//! experimental-lease-quota Host feature. No verifier or external services.
#[cfg(feature = "experimental-lease-quota")]
use super::presence_pg::mcp;
use super::presence_pg::{send, test_dsn};
use super::{build_host_router, lookup, run_with_pg_pool, HostConfig};
use axum::{http::StatusCode, Router};
use pm_data::PgPoolHandle;
use pm_domain::ACTIVE_LEASE_QUOTA as KEY;
use serde_json::{json, Value};

const SETTINGS: &str = "/api/admin/settings";
const ADMIN: &str = "quota-test-admin";
const MEMBER: &str = "quota-test-ada";
const OTHER: &str = "quota-test-bo";
const PLANNER: &str = "quota-test-plan";

async fn router(pool: &PgPoolHandle, startup: &str) -> Router {
    let schema: String = sqlx::query_scalar("SELECT current_schema()")
        .fetch_one(pool.pool())
        .await
        .unwrap();
    let tokens =
        format!("Ada:{MEMBER}:prover;Bo:{OTHER}:prover;Ops:{ADMIN}:admin;Plan:{PLANNER}:planner");
    let config = HostConfig::from_lookup(lookup(&[
        ("PROOFMESH_DATABASE_URL", &test_dsn().unwrap()),
        ("PROOFMESH_RUST_PG_SCHEMA", &schema),
        ("PROOFMESH_CAPABILITIES", "core,admin-control,agents"),
        ("PROOFMESH_RUST_MEMBER_TOKENS", &tokens),
        ("PROOFMESH_RUST_BACKGROUND_TASKS", "0"),
        ("PROOFMESH_RUST_MAX_ACTIVE_LEASES_PER_MEMBER", startup),
    ]))
    .unwrap();
    build_host_router(&config).await.unwrap()
}

async fn get(app: &Router, token: &str, path: &str) -> Value {
    let (status, headers, body) = send(app, "GET", path, Some(token), None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    if path == SETTINGS {
        assert_eq!(headers["cache-control"], "no-store");
    }
    body
}

async fn update(app: &Router, expected: i64, value: Value) -> (StatusCode, Value) {
    let body = json!({"key":KEY, "expected":expected, "value":value});
    let (status, _, result) = send(app, "POST", SETTINGS, Some(ADMIN), Some(body), &[]).await;
    (status, result)
}

async fn snapshot(app: &Router, token: &str, active: u64, limit: u64) {
    let body = get(app, token, "/api/me/agents").await;
    assert_eq!(body["active_leases"], active, "{body}");
    assert_eq!(body["lease_limit"], limit, "{body}");
}

#[tokio::test]
async fn active_lease_quota_permissions_startup_and_atomic_updates() {
    run_with_pg_pool("pm_quota_settings", |pool| async move {
        let app = &router(&pool, "7").await;
        let settings = get(app, ADMIN, SETTINGS).await;
        assert_eq!(settings["planner_can_create_tasks"]["value"], true);
        let proposed = json!({"coefficient":0.02,"base":4,"cap":20});
        snapshot(app, MEMBER, 0, 7).await;
        for token in [MEMBER, PLANNER] {
            let body = json!({"key":KEY,"expected":0,"value":proposed});
            for (method, data) in [("GET", None), ("POST", Some(body))] {
                let (status, _, _) = send(app, method, SETTINGS, Some(token), data, &[]).await;
                assert_eq!(status, StatusCode::FORBIDDEN);
            }
        }
        let (status, _, _) = send(
            app,
            "POST",
            SETTINGS,
            Some(ADMIN),
            Some(json!({"key":KEY,"expected":0,"value":proposed})),
            &[("origin", "https://wrong.invalid")],
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        if !cfg!(feature = "experimental-lease-quota") {
            assert!(settings.get(KEY).is_none());
            assert_eq!(
                update(app, 0, proposed.clone()).await.0,
                StatusCode::BAD_REQUEST
            );
            // A binary rollback must ignore even a valid previously persisted policy.
            sqlx::query("INSERT INTO runtime_settings(name,value,version) VALUES ($1,$2,1)")
                .bind(KEY)
                .bind(proposed.to_string())
                .execute(pool.pool())
                .await
                .unwrap();
            assert!(get(app, ADMIN, SETTINGS).await.get(KEY).is_none());
            snapshot(app, MEMBER, 0, 7).await;
            return;
        }

        assert_eq!(settings[KEY]["value"]["base"], 7);
        assert_eq!(settings[KEY]["version"], 0);
        for invalid in [
            json!(true),
            json!({"coefficient":-1,"base":4,"cap":20}),
            json!({"coefficient":0,"base":4,"cap":20,"score":500}),
            json!({"coefficient":0.02,"base":4}),
            json!({"coefficient":0,"base":0,"cap":20}),
            json!({"coefficient":0.02,"base":4,"cap":2.5}),
        ] {
            assert_eq!(update(app, 0, invalid).await.0, StatusCode::BAD_REQUEST);
        }
        assert_eq!(
            update(app, -1, proposed.clone()).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(get(app, ADMIN, SETTINGS).await, settings);

        for expected in [0, 1] {
            let (a, b) = tokio::join!(
                update(app, expected, proposed.clone()),
                update(app, expected, json!({"coefficient":0.1,"base":9,"cap":5})),
            );
            let (winner, loser) = if a.0 == StatusCode::OK {
                (a, b)
            } else {
                (b, a)
            };
            assert_eq!(winner.0, StatusCode::OK, "{winner:?}");
            assert_eq!(loser.0, StatusCode::CONFLICT, "{loser:?}");
            let readback = get(app, ADMIN, SETTINGS).await;
            assert_eq!(readback[KEY], winner.1);
            assert_eq!(readback[KEY]["version"], expected + 1);
            assert_eq!(
                readback["planner_can_create_tasks"],
                settings["planner_can_create_tasks"]
            );
            let value = &winner.1["value"];
            let limit = if value["base"] == 9 { 5 } else { 4 };
            snapshot(app, MEMBER, 0, limit).await;
        }
        assert_eq!(update(app, 1, Value::Null).await.0, StatusCode::CONFLICT);
        let (status, reset) = update(app, 2, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reset["value"], settings[KEY]["startup"]);
        assert_eq!(reset["version"], 3);
        assert_eq!(reset["overridden"], false);
        assert_eq!(get(app, ADMIN, SETTINGS).await[KEY], reset);
        snapshot(app, MEMBER, 0, 7).await;
    })
    .await;
}

#[cfg(feature = "experimental-lease-quota")]
async fn claim(app: &Router, member: &str, token: &str, n: u64, allowed: bool) {
    let (status, body) = mcp(
        app,
        token,
        "tools/call",
        json!({
            "name":"claim_node",
            "arguments":{"model_id":"gpt-6-luna","agent_id":format!("{member}:agent{n}"),
                "node_id":format!("{member}-{n}")},
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let reply = &body["result"];
    assert_eq!(reply["isError"], !allowed, "{body}");
    if !allowed {
        assert!(
            reply["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("LEASE_LIMIT_REACHED"),
            "{body}"
        );
    }
}

#[cfg(feature = "experimental-lease-quota")]
#[tokio::test]
async fn active_lease_quota_live_limits_match_leaderboard_and_new_claims() {
    run_with_pg_pool("pm_quota_claims", |pool| async move {
        let app = &router(&pool, "").await;
        sqlx::raw_sql(
            "INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend)
             VALUES ('quota','Demo','True','[]','lean');
             INSERT INTO nodes(task_id,node_id,status,statement,imports,difficulty,contributor)
             SELECT 'quota', member||'-proof-'||i, 'VERIFIED','True','[]',
               CASE WHEN i<count THEN 'hard' WHEN member='Ada' THEN 'chore' ELSE 'normal' END,
               member||':past-'||(i%3)
             FROM (VALUES ('Ada',8),('Bo',72)) AS authors(member,count)
             CROSS JOIN LATERAL generate_series(1,count) i;
             INSERT INTO nodes(task_id,node_id,statement,imports)
             SELECT 'quota',member||'-'||i,'True','[]'
             FROM (VALUES ('Ada'),('Bo')) names(member) CROSS JOIN generate_series(1,25) i;",
        )
        .execute(pool.pool())
        .await
        .unwrap();
        let board = get(app, MEMBER, "/api/leaderboard").await;
        for (member, token, score) in [("Ada", MEMBER, 100.), ("Bo", OTHER, 1000.)] {
            let row = board["members"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["member"] == member)
                .unwrap();
            assert_eq!(row["total_score"].as_f64(), Some(score));
            for n in 1..=5 {
                claim(app, member, token, n, n <= 4).await;
            }
            snapshot(app, token, 4, 4).await;
        }
        for (version, cap) in [(0, 20), (1, 30)] {
            let (status, ack) =
                update(app, version, json!({"coefficient":0.02,"base":4,"cap":cap})).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(get(app, ADMIN, SETTINGS).await[KEY], ack);
            if version == 0 {
                for n in 5..=7 {
                    claim(app, "Ada", MEMBER, n, n <= 6).await;
                }
                snapshot(app, MEMBER, 6, 6).await;
            }
            let (start, max) = if cap == 20 { (5, 20) } else { (21, 24) };
            for n in start..=max + 1 {
                claim(app, "Bo", OTHER, n, n <= max).await;
            }
            snapshot(app, OTHER, max, max).await;
        }
        let (_, ack) = update(app, 2, json!({"coefficient":0,"base":4,"cap":30})).await;
        assert_eq!(ack["version"], 3);
        snapshot(app, MEMBER, 6, 4).await;
        snapshot(app, OTHER, 24, 4).await;
        claim(app, "Ada", MEMBER, 7, false).await;
        sqlx::query(
            "UPDATE nodes SET lease_expires_at=0 WHERE node_id IN ('Ada-1','Ada-2','Ada-3')",
        )
        .execute(pool.pool())
        .await
        .unwrap();
        claim(app, "Ada", MEMBER, 7, true).await;
        snapshot(app, MEMBER, 4, 4).await;
        claim(app, "Ada", MEMBER, 8, false).await;
    })
    .await;
}

#[cfg(feature = "experimental-lease-quota")]
#[tokio::test]
async fn active_lease_quota_matches_nested_ancestor_credit_and_template_rules() {
    run_with_pg_pool("pm_quota_tree", |pool| async move {
        let app = &router(&pool, "").await;
        // The open sibling suppresses Bo's template share. The pruned sibling
        // must not re-enable it. Ada gets a quarter share two levels above her
        // own leaf plus a normal share on Bo's leaf. Adam's work is unrelated.
        sqlx::raw_sql(
            r"INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend)
              VALUES ('tree','Demo','True','[]','lean');
              INSERT INTO nodes(task_id,node_id,parent_node_id,status,statement,imports,difficulty,contributor)
              VALUES
                ('tree','top',NULL,'DECOMPOSED','T','[]','normal',E'\u3000Ada\u00a0:root'),
                ('tree','mid','top','DECOMPOSED','A','[]','normal','Bo:split'),
                ('tree','side','top','VERIFIED','B','[]','normal','Bo:side'),
                ('tree','proof','mid','VERIFIED','P 1','[]','hard','Ada:solver'),
                ('tree','open','mid','OPEN','P 2','[]','normal',NULL),
                ('tree','gone','mid','PRUNED','Q','[]','normal',NULL),
                ('tree','other',NULL,'VERIFIED','C','[]','hard','Adam:other');",
        )
        .execute(pool.pool())
        .await
        .unwrap();
        let board = get(app, MEMBER, "/api/leaderboard").await;
        let (status, _) = update(app, 0, json!({"coefficient":2,"base":4,"cap":50})).await;
        assert_eq!(status, StatusCode::OK);
        for (member, token, score, limit) in [("Ada", MEMBER, 15.55, 35), ("Bo", OTHER, 6., 16)] {
            let row = board["members"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["member"] == member)
                .unwrap();
            assert_eq!(row["total_score"].as_f64(), Some(score));
            snapshot(app, token, 0, limit).await;
        }
    })
    .await;
}

#[cfg(feature = "experimental-lease-quota")]
#[tokio::test]
async fn active_lease_quota_corruption_does_not_change_planner_permissions() {
    run_with_pg_pool("pm_quota_bad", |pool| async move {
        let app = &router(&pool, "").await;
        sqlx::query(
            "INSERT INTO runtime_settings(name,value,version)
             VALUES ($1,'{}',1),('planner_can_create_tasks','false',1)",
        )
        .bind(KEY)
        .execute(pool.pool())
        .await
        .unwrap();
        let health = get(app, PLANNER, "/api/health").await;
        assert_eq!(health["planner_can_create_tasks"], false);
        for (token, path) in [(ADMIN, SETTINGS), (MEMBER, "/api/me/agents")] {
            let (status, _, _) = send(app, "GET", path, Some(token), None, &[]).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        }
        // An explicit CAS replacing a known bad generation can repair the row.
        let (status, _) = update(app, 1, json!({"coefficient":0,"base":3,"cap":20})).await;
        assert_eq!(status, StatusCode::OK);
        snapshot(app, MEMBER, 0, 3).await;
        let settings = get(app, ADMIN, SETTINGS).await;
        assert_eq!(settings["planner_can_create_tasks"]["value"], false);
        assert_eq!(settings[KEY]["version"], 2);
    })
    .await;
}
