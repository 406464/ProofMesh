//! PostgreSQL 16 integration tests for account/session/PAT/admin repositories.

#[path = "common/bootstrap.rs"]
mod bootstrap;
#[path = "common/test_schema.rs"]
mod test_schema;

use pm_data::{
    AccountAdminRepository, ClusterRepository, DataError, PgPoolConfig, PgPoolHandle,
    PgRepositories, SchemaMigrationRepository,
};
use pm_domain::*;
use std::env;
use std::time::Duration;

async fn exercise_account_admin(config: PgPoolConfig) {
    let pool = PgPoolHandle::connect(&config).await.unwrap();
    let repo = PgRepositories::new(pool.clone());

    // 1. Retired identity surfaces are gone and the final base schema is active.
    for retired in [
        "github_devices",
        "github_policy",
        "github_requests",
        "github_legacy_usage",
        "invite_codes",
        "member_tokens",
    ] {
        let found: Option<String> = sqlx::query_scalar("SELECT to_regclass($1)::text")
            .bind(retired)
            .fetch_one(pool.pool())
            .await
            .unwrap();
        assert!(
            found.is_none(),
            "retired identity table {retired} must be absent"
        );
    }
    for current in [
        "github_members",
        "github_sessions",
        "github_flows",
        "github_audit",
        "personal_access_tokens",
    ] {
        let found: Option<String> = sqlx::query_scalar("SELECT to_regclass($1)::text")
            .bind(current)
            .fetch_one(pool.pool())
            .await
            .unwrap();
        assert!(found.is_some(), "core identity table {current} must exist");
    }
    let retired_column: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_schema = current_schema() AND table_name = 'github_members'
           AND column_name = 'legacy_blocked'",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert_eq!(retired_column, 0);
    let migrations = repo.list_recorded_migrations().await.unwrap();
    assert!(migrations
        .iter()
        .any(|m| m.version == 23 && m.name == "identity-cutover"));

    // 2. Maintenance toggle still round-trips.
    let m = repo.set_maintenance(true, 1234.5).await.unwrap();
    assert!(m.enabled);
    assert_eq!(repo.maintenance().await.unwrap(), m);
    assert!(!repo.set_maintenance(false, 1235.5).await.unwrap().enabled);

    // 3. Prover instance lifecycle stays unchanged behind the auth boundary.
    let raw = repo
        .prover_snapshot_raw("Ada", "Ada:prover-1-0001", true, 2000.0)
        .await
        .unwrap();
    assert_eq!(raw.instances.len(), 1);
    repo.prover_configure(
        "Ada",
        &ProverConfigureCommand::Count(2),
        "Ada:prover-1-0001",
        &["Ada:prover-2-0002".into()],
    )
    .await
    .unwrap();
    let agent = repo
        .prover_attach(
            "Ada",
            ProverIssuer::Other("issuer_1"),
            1,
            "Ada:prover-1-0001",
            "sess_hash_1",
            2001.0,
        )
        .await
        .unwrap();
    assert_eq!(agent, "Ada:prover-1-0001");
    assert!(matches!(
        repo.prover_attach(
            "Ada",
            ProverIssuer::Other("issuer_2"),
            1,
            "Ada:prover-1-0001",
            "sess_hash_2",
            2010.0
        )
        .await
        .unwrap_err(),
        DataError::Conflict(_)
    ));
    assert!(
        !repo
            .prover_pulse("sess_hash_1", false, 2020.0)
            .await
            .unwrap()
            .stop
    );
    assert!(matches!(
        repo.prover_revoke("Ada", &agent, "wrong_hash", 2025.0)
            .await
            .unwrap_err(),
        DataError::Conflict(_)
    ));
    repo.prover_revoke("Ada", &agent, "sess_hash_1", 2026.0)
        .await
        .unwrap();

    // 4. First GitHub login auto-initializes exactly the minimal member role.
    let member = repo
        .ensure_github_member(101, "octo", "octo", "gh-101", 3000.0)
        .await
        .unwrap();
    assert_eq!(member.roles, vec!["member".to_string()]);
    let again = repo
        .ensure_github_member(101, "octo", "octo", "gh-101", 3001.0)
        .await
        .unwrap();
    assert_eq!(again.member_id, "octo");
    assert_eq!(again.roles, vec!["member".to_string()]);

    // 5. Personal access tokens (`pmt_`) are stored by digest, listable, revocable.
    let pat = repo
        .create_personal_access_token(
            "pat_1",
            "hash_pat_1",
            "pmt_ab…wxyz",
            "octo",
            "member",
            3010.0,
        )
        .await
        .unwrap();
    assert!(pat.active);
    let listed = repo
        .list_personal_access_tokens(Some("octo"), 3011.0)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].token_id, "pat_1");
    let revoked = repo
        .revoke_personal_access_token("pat_1", Some("octo"), 3012.0)
        .await
        .unwrap();
    assert!(!revoked.active);
    assert!(revoked.revoked_at.is_some());
    assert!(matches!(
        repo.revoke_personal_access_token("pat_1", Some("someone-else"), 3013.0)
            .await
            .unwrap_err(),
        DataError::NotFound(_)
    ));
    assert!(repo
        .list_personal_access_tokens(Some("octo"), 3014.0)
        .await
        .unwrap()
        .iter()
        .all(|token| !token.active));

    // 6. Member_id collisions fall back to the GitHub-id handle.
    let collision = repo
        .ensure_github_member(102, "octo", "octo", "gh-102", 3020.0)
        .await
        .unwrap();
    assert_eq!(collision.member_id, "gh-102");
    assert_eq!(collision.roles, vec!["member".to_string()]);

    // 7. Admin role changes normalize to the three public roles.
    let report = repo
        .manage_github(
            "admin",
            GitHubManagement::Roles {
                uid: 102,
                role: "maintainer".into(),
            },
            3030.0,
        )
        .await
        .unwrap();
    assert!(report["members"].as_array().is_some());
    let roles: String = sqlx::query_scalar("SELECT roles FROM github_members WHERE github_id=102")
        .fetch_one(pool.pool())
        .await
        .unwrap();
    assert_eq!(roles, r#"["maintainer"]"#);

    // 8. Removal tombstones the membership, drops PATs, releases work, and blocks re-init.
    sqlx::query(
        "INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend)
         VALUES('cut-task','CutMod','True','[]','lean')",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO nodes(node_id,task_id,statement,imports,status,claimed_by,lease_expires_at)
         VALUES('cut-node','cut-task','True','[]','LEASED','gh-102',9999.0)",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO contribution_sessions(task_id,node_id,agent_id,member_key,started_at,last_activity_at,outcome)
         VALUES('cut-task','cut-node','gh-102','gh-102',10.0,20.0,'ACTIVE')",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    repo.create_personal_access_token(
        "pat_2",
        "hash_pat_2",
        "pmt_cd…2345",
        "gh-102",
        "maintainer",
        3040.0,
    )
    .await
    .unwrap();
    repo.manage_github("admin", GitHubManagement::Remove { uid: 102 }, 3041.0)
        .await
        .unwrap();
    let tomb: String = sqlx::query_scalar("SELECT roles FROM github_members WHERE github_id=102")
        .fetch_one(pool.pool())
        .await
        .unwrap();
    assert_eq!(tomb, "[]");
    let tokens: i64 =
        sqlx::query_scalar("SELECT count(*) FROM personal_access_tokens WHERE member_id='gh-102'")
            .fetch_one(pool.pool())
            .await
            .unwrap();
    assert_eq!(tokens, 0);
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM nodes WHERE node_id='cut-node' AND status='OPEN' AND claimed_by IS NULL",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert_eq!(open, 1);
    let active_sessions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM contribution_sessions WHERE member_key='gh-102' AND outcome='ACTIVE'",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert_eq!(active_sessions, 0);
    let after = repo
        .ensure_github_member(102, "octo", "octo", "gh-102", 3050.0)
        .await
        .unwrap();
    assert!(
        after.roles.is_empty(),
        "removed member must not be re-enabled by login"
    );
    assert_eq!(after.member_id, "gh-102");

    pool.close().await;
}

#[tokio::test]
async fn postgres_phase4_account_admin_contract() {
    let Ok(dsn) = std::env::var("PROOFMESH_DATABASE_URL") else {
        if std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref() == Ok("1") {
            panic!("PROOFMESH_REQUIRE_PG_TEST=1 requires PROOFMESH_DATABASE_URL");
        }
        eprintln!("Skipping Phase 4 PostgreSQL contract (PROOFMESH_DATABASE_URL unset)");
        return;
    };
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    let schema = test_schema::create(&admin, "pm_account").await;
    let config = PgPoolConfig {
        max_connections: 8,
        statement_timeout: Some(Duration::from_secs(15)),
        ..PgPoolConfig::new(dsn).with_schema(schema.clone())
    };
    let local = tokio::task::LocalSet::new();
    let result = local
        .run_until(local.spawn_local(async move {
            bootstrap::migrate(&config).await;
            exercise_account_admin(config).await;
        }))
        .await;
    sqlx::query(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .execute(admin.pool())
        .await
        .unwrap();
    admin.close().await;
    result.unwrap();
}

/// #411 §3: `request_key` is the idempotency key for `publish_global_notice`. Concurrent retries
/// of the same request must replay the committed notice instead of racing into a unique
/// violation on `global_notices(publisher, request_key)`.
#[tokio::test]
async fn postgres_concurrent_publish_global_notice_replays_the_committed_notice() {
    let Ok(dsn) = env::var("PROOFMESH_DATABASE_URL") else {
        if env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref() == Ok("1") {
            panic!("PROOFMESH_REQUIRE_PG_TEST=1 requires PROOFMESH_DATABASE_URL");
        }
        eprintln!("Skipping concurrent publish contract (PROOFMESH_DATABASE_URL unset)");
        return;
    };
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    let schema = test_schema::create(&admin, "pm_notice").await;
    let config = PgPoolConfig {
        max_connections: 8,
        statement_timeout: Some(Duration::from_secs(15)),
        ..PgPoolConfig::new(dsn).with_schema(schema.clone())
    };

    let local = tokio::task::LocalSet::new();
    let result = local
        .run_until(local.spawn_local(async move {
            bootstrap::migrate(&config).await;
            let pool = PgPoolHandle::connect(&config).await.unwrap();
            let repo = PgRepositories::new(pool.clone());

            let params = PublishNoticeDbParams {
                publisher: "admin".into(),
                request_key: "pg-rk-concurrent".into(),
                body: "Maintenance soon".into(),
                audience: "human".into(),
                level: "info".into(),
                public: true,
                action: "inform".into(),
                task_id: None,
                starts_at: Some(2300.0),
                expires_at: None,
                deadline: None,
                now: 2300.0,
            };

            // Hold the table lock first, so every retry passes its lookup and queues on the
            // INSERT before any of them commits. Releasing it makes the retries race for real.
            let mut blocker = pool.begin_read_write().await.unwrap();
            sqlx::query("LOCK TABLE global_notices IN EXCLUSIVE MODE")
                .execute(&mut *blocker)
                .await
                .unwrap();

            let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(4));
            let mut publishes = tokio::task::JoinSet::new();
            for _ in 0..4 {
                let repo = repo.clone();
                let params = params.clone();
                let barrier = barrier.clone();
                publishes.spawn(async move {
                    barrier.wait().await;
                    repo.publish_global_notice(&params).await
                });
            }

            tokio::time::sleep(Duration::from_millis(300)).await;
            blocker.commit().await.unwrap();

            let mut ids = Vec::new();
            while let Some(joined) = publishes.join_next().await {
                let notice = joined
                    .unwrap()
                    .expect("a concurrent retry must replay the committed notice");
                ids.push(notice.id);
            }
            assert!(
                ids.iter().all(|id| *id == ids[0]),
                "every retry must return the same notice: {ids:?}"
            );

            let rows: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM global_notices \
                 WHERE publisher='admin' AND request_key='pg-rk-concurrent'",
            )
            .fetch_one(pool.pool())
            .await
            .unwrap();
            assert_eq!(
                rows, 1,
                "a concurrent retry must not create a second notice"
            );
            pool.close().await;
        }))
        .await;

    sqlx::query(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .execute(admin.pool())
        .await
        .unwrap();
    admin.close().await;
    result.unwrap();
}

/// #411 §3: a retry whose `now` already reached `expires_at` must still replay the notice a
/// concurrent publisher commits under the same `request_key`. Without serializing same-key
/// publishes, the retry's lookup cannot see the in-flight row and it fails the time-window
/// validation before ever reaching the replay.
#[tokio::test]
async fn postgres_publish_global_notice_replays_a_prepared_same_key_notice() {
    let Ok(dsn) = env::var("PROOFMESH_DATABASE_URL") else {
        if env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref() == Ok("1") {
            panic!("PROOFMESH_REQUIRE_PG_TEST=1 requires PROOFMESH_DATABASE_URL");
        }
        eprintln!("Skipping prepared publish contract (PROOFMESH_DATABASE_URL unset)");
        return;
    };
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    let schema = test_schema::create(&admin, "pm_prepared").await;
    let config = PgPoolConfig {
        max_connections: 8,
        statement_timeout: Some(Duration::from_secs(15)),
        ..PgPoolConfig::new(dsn).with_schema(schema.clone())
    };

    let local = tokio::task::LocalSet::new();
    let result = local
        .run_until(local.spawn_local(async move {
            bootstrap::migrate(&config).await;
            let pool = PgPoolHandle::connect(&config).await.unwrap();
            let repo = PgRepositories::new(pool.clone());

            let publish = |now: f64| PublishNoticeDbParams {
                publisher: "admin".into(),
                request_key: "pg-rk-prepared".into(),
                body: "Maintenance soon".into(),
                audience: "human".into(),
                level: "info".into(),
                public: true,
                action: "inform".into(),
                task_id: None,
                starts_at: None,
                expires_at: Some(2400.0),
                deadline: None,
                now,
            };

            // Hold the table lock so the first publisher commits its insert only after the
            // retry has already started.
            let mut blocker = pool.begin_read_write().await.unwrap();
            sqlx::query("LOCK TABLE global_notices IN EXCLUSIVE MODE")
                .execute(&mut *blocker)
                .await
                .unwrap();

            let first_repo = repo.clone();
            let mut first = tokio::task::JoinSet::new();
            first.spawn(async move { first_repo.publish_global_notice(&publish(2300.0)).await });

            // Only this schema's blocked INSERT proves that the first publisher
            // owns the request key. Parallel tests also hold unrelated advisory locks.
            let publisher_pid: i32 = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(pid) = sqlx::query_scalar(
                        "SELECT pid FROM pg_locks WHERE relation = 'global_notices'::regclass
                         AND mode = 'RowExclusiveLock' AND NOT granted",
                    )
                    .fetch_optional(pool.pool())
                    .await
                    .unwrap()
                    {
                        break pid;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("first publisher blocked on the notice insert");

            // The retry's `now` is past `expires_at`, so its own window is already invalid.
            let retry_repo = repo.clone();
            let mut retry = tokio::task::JoinSet::new();
            retry.spawn(async move { retry_repo.publish_global_notice(&publish(2500.0)).await });
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let waiting: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM pg_locks
                         WHERE locktype = 'advisory' AND NOT granted
                         AND $1 = ANY(pg_blocking_pids(pid)))",
                    )
                    .bind(publisher_pid)
                    .fetch_one(pool.pool())
                    .await
                    .unwrap();
                    if waiting {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("retry blocked by the first publisher");

            blocker.commit().await.unwrap();

            let committed = first
                .join_next()
                .await
                .unwrap()
                .unwrap()
                .expect("the first publish commits");
            let replayed = retry
                .join_next()
                .await
                .unwrap()
                .unwrap()
                .expect("a retry must replay the committed notice, not fail its time window");
            assert_eq!(replayed.id, committed.id);

            let rows: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM global_notices \
                 WHERE publisher='admin' AND request_key='pg-rk-prepared'",
            )
            .fetch_one(pool.pool())
            .await
            .unwrap();
            assert_eq!(rows, 1, "the retry must not create a second notice");
            pool.close().await;
        }))
        .await;

    sqlx::query(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .execute(admin.pool())
        .await
        .unwrap();
    admin.close().await;
    result.unwrap();
}
