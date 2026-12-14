//! #726 slice 2: PG16 contract for reflux congestion detection: first
//! observation never alerts, the stall clock lives in the persisted snapshot,
//! both stages produce the right takeover hint, a gateway job switches the
//! pushback hint to the reconcile flow, and the repository read-back mirrors
//! the persisted snapshot.

use pm_data::{
    reflux_congestion::{run_reflux_congestion_pass, CongestionStage, SNAPSHOT_KEY},
    PgPoolConfig, PgPoolHandle, PgRepositories, RefluxCongestionRepository,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn test_dsn() -> Option<String> {
    let required = std::env::var("PROOFMESH_REQUIRE_PG_TEST").ok().as_deref() == Some("1");
    match std::env::var("PROOFMESH_DATABASE_URL") {
        Ok(dsn) if !dsn.trim().is_empty() => Some(dsn),
        _ if required => {
            panic!("PROOFMESH_REQUIRE_PG_TEST=1 requires PROOFMESH_DATABASE_URL to be set")
        }
        _ => None,
    }
}

#[tokio::test]
async fn postgres_reflux_congestion_contract() {
    let Some(dsn) = test_dsn() else {
        return;
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let schema = format!("pm_reflux_{}_{}", std::process::id(), nanos % 1_000_000_000);
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    pm_data::ensure_migration_schema(&admin, &schema)
        .await
        .unwrap();
    let pool = PgPoolHandle::connect(&PgPoolConfig {
        max_connections: 8,
        acquire_timeout: Duration::from_secs(5),
        statement_timeout: Some(Duration::from_secs(10)),
        ..PgPoolConfig::new(&dsn).with_schema(&schema)
    })
    .await
    .expect("connect test schema");
    pm_data::apply_schema_migrations(
        &pool,
        &pm_data::load_schema_bundle().unwrap(),
        1_700_000_000.,
    )
    .await
    .unwrap();

    for (task_id, status) in [
        ("L-a", "ACTIVE"),
        ("L-b", "MERGED"),
        ("L-c", "MERGED"),
        ("L-d", "ACTIVE"),
    ] {
        sqlx::query(
            "INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend,status)
             VALUES($1,'M','stmt','[]','lean',$2)",
        )
        .bind(task_id)
        .bind(status)
        .execute(pool.pool())
        .await
        .unwrap();
    }
    // Leaves are childless nodes; L-d keeps one OPEN sibling so its ratio
    // stays partial and it never congests.
    for (node_id, task_id, status) in [
        ("n-a1", "L-a", "VERIFIED"),
        ("n-a2", "L-a", "VERIFIED"),
        ("n-b1", "L-b", "VERIFIED"),
        ("n-b2", "L-b", "VERIFIED"),
        ("n-c1", "L-c", "VERIFIED"),
        ("n-c2", "L-c", "VERIFIED"),
        ("n-d1", "L-d", "VERIFIED"),
        ("n-d2", "L-d", "OPEN"),
    ] {
        sqlx::query(
            "INSERT INTO nodes(node_id,task_id,statement,imports,status)
             VALUES($1,$2,'stmt','[]',$3)",
        )
        .bind(node_id)
        .bind(task_id)
        .bind(status)
        .execute(pool.pool())
        .await
        .unwrap();
    }
    // L-c already has a REMOTE_ACCEPTED outbox entry: not congested.
    sqlx::query("INSERT INTO runtime_settings(name,value,version) VALUES($1,$2,1)")
        .bind("goldbach_outbox")
        .bind(
            serde_json::json!({
                "schema_version": 1,
                "entries": {
                    "submit:L-c:aaa": {
                        "task_id": "L-c",
                        "action": "submit",
                        "idempotency_key": "submit:L-c:aaa",
                        "state": "REMOTE_ACCEPTED"
                    }
                },
                "stats": {}
            })
            .to_string(),
        )
        .execute(pool.pool())
        .await
        .unwrap();

    let t0 = 1_700_000_000.;
    // First observation: congested set recorded, nothing alerts yet.
    let snap1 = run_reflux_congestion_pass(&pool, t0, 100.).await.unwrap();
    assert!(snap1.records.is_empty());
    assert_eq!(snap1.first_seen.len(), 2);
    // Still inside the window: no alert.
    let snap2 = run_reflux_congestion_pass(&pool, t0 + 50., 100.)
        .await
        .unwrap();
    assert!(snap2.records.is_empty());
    // Past the window: both stages alert with the right hints.
    let snap3 = run_reflux_congestion_pass(&pool, t0 + 150., 100.)
        .await
        .unwrap();
    assert_eq!(snap3.records.len(), 2);
    let merge = snap3
        .records
        .iter()
        .find(|r| r.task_id == "L-a")
        .expect("L-a congested");
    assert_eq!(merge.stage, CongestionStage::AwaitingMerge);
    assert_eq!(merge.recommended_action, "planner-audit");
    let push = snap3
        .records
        .iter()
        .find(|r| r.task_id == "L-b")
        .expect("L-b congested");
    assert_eq!(push.stage, CongestionStage::AwaitingPushback);
    assert_eq!(push.recommended_action, "dispatch-goldbach");

    // The snapshot persists the stall clock.
    let row: String = sqlx::query_scalar("SELECT value FROM runtime_settings WHERE name=$1")
        .bind(SNAPSHOT_KEY)
        .fetch_one(pool.pool())
        .await
        .unwrap();
    let doc: serde_json::Value = serde_json::from_str(&row).unwrap();
    assert_eq!(doc["first_seen"]["L-a"].as_f64(), Some(t0));

    // A gateway job for L-b switches its hint to the reconcile flow.
    sqlx::query("INSERT INTO runtime_settings(name,value,version) VALUES($1,$2,1)")
        .bind("goldbach_gateway_jobs")
        .bind(
            serde_json::json!({"jobs": {"L-b": {"state": "submitted", "submission_id": "sub-1"}}})
                .to_string(),
        )
        .execute(pool.pool())
        .await
        .unwrap();
    let snap4 = run_reflux_congestion_pass(&pool, t0 + 300., 100.)
        .await
        .unwrap();
    let push = snap4
        .records
        .iter()
        .find(|r| r.task_id == "L-b")
        .expect("L-b congested");
    assert_eq!(push.recommended_action, "reconcile-upload");

    // Repository read-back mirrors the persisted snapshot for the read route.
    let repo = PgRepositories::new(pool.clone());
    let payload = repo.reflux_congestion(t0 + 350.).await.unwrap();
    assert_eq!(payload["records"].as_array().unwrap().len(), 2);
    assert_eq!(payload["scanned_age_seconds"].as_f64(), Some(50.));

    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(admin.pool())
        .await
        .unwrap();
    admin.close().await;
    pool.close().await;
}
