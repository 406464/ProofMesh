//! Phase 4 Slice 2 PostgreSQL 16 integration tests for `RuntimeSettingsRepository` (#336)
//! and `PlannerWriteRepository` against the canonical Rust-bootstrapped schema.

#[path = "common/bootstrap.rs"]
mod bootstrap;
use pm_data::{
    DataError, GoldbachEvidenceRepository, GoldbachReadRepository, PgPoolConfig, PgPoolHandle,
    PgRepositories, PlannerWriteRepository, RuntimeSettingsRepository,
};
use pm_domain::*;
use sqlx::Row;
use std::{env, time::Duration};

#[path = "common/test_schema.rs"]
mod test_schema;

// Hold an uncommitted revocation until PostgreSQL confirms the writer is
// waiting for it. A plain join would still see Bob's old authorization.
async fn assert_revoked<T>(
    pool: &PgPoolHandle,
    write: impl std::future::Future<Output = Result<T, DomainError>>,
) {
    sqlx::query(r#"UPDATE tasks SET co_planners = '["Bob"]' WHERE task_id = 'L-goldbach-pg-1'"#)
        .execute(pool.pool())
        .await
        .unwrap();
    let mut revoke = pool.begin_read_write().await.unwrap();
    sqlx::query("UPDATE tasks SET co_planners = '[]' WHERE task_id = 'L-goldbach-pg-1'")
        .execute(&mut *revoke)
        .await
        .unwrap();

    tokio::pin!(write);
    let blocked = async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_locks
                 WHERE NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))",
            )
            .fetch_one(&mut *revoke)
            .await
            .unwrap();
            if waiting {
                break;
            }
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        _ = &mut write => panic!("planner write bypassed the pending revocation"),
        result = tokio::time::timeout(Duration::from_secs(4), blocked) => {
            result.expect("planner write did not wait for the task lock");
        }
    }
    revoke.commit().await.unwrap();
    assert!(matches!(write.await, Err(DomainError::Forbidden(_))));
}

async fn exercise_planner_and_settings(config: PgPoolConfig) {
    let pool = PgPoolHandle::connect(&config).await.unwrap();
    let repo = PgRepositories::new(pool.clone());

    let alice = PlannerActor {
        role: "planner".into(),
        member_id: Some("Alice".into()),
    };
    let eve = PlannerActor {
        role: "planner".into(),
        member_id: Some("Eve".into()),
    };

    // 1. runtime_settings (#336) optimistic CAS lifecycle
    assert!(repo.read_runtime_setting("policy").await.unwrap().is_none());
    let v1 = repo
        .save_runtime_setting_cas("policy", 0, r#"{"enabled":true,"mode":"auto"}"#)
        .await
        .unwrap();
    assert_eq!(v1.version, 1);

    assert!(matches!(
        repo.save_runtime_setting_cas("policy", 0, r#"{"enabled":false}"#)
            .await
            .unwrap_err(),
        DataError::Conflict(_)
    ));

    let v2 = repo
        .save_runtime_setting_cas("policy", 1, r#"{"enabled":false,"mode":"manual"}"#)
        .await
        .unwrap();
    assert_eq!(v2.version, 2);

    assert!(matches!(
        repo.save_runtime_setting_cas("policy", 1, r#"{"enabled":true}"#)
            .await
            .unwrap_err(),
        DataError::Conflict(_)
    ));

    assert!(repo.goldbach_catalogue().await.unwrap().is_empty());

    // 2. Planner create_root_task + update_task_policy (RBAC + expected_tags CAS)
    let task = repo
        .create_root_task(&CreateTaskDbParams {
            task_id: "L-goldbach-pg-1".into(),
            root_node_id: "root_pg_1".into(),
            module_name: "Conjectures.Demo.PgSlice2".into(),
            frozen_statement: "theorem pg_ok : True := by trivial".into(),
            imports: vec!["Mathlib".into()],
            backend: "lean".into(),
            allowed_imports: vec!["Mathlib".into()],
            shared_prelude: String::new(),
            owner_planner: Some("Alice".into()),
            co_planners: vec!["Bob".into()],
            priority: 15,
            tags: vec!["demo".into()],
            dispatch_enabled: true,
        })
        .await
        .unwrap();
    assert_eq!(task.status, "ACTIVE");

    // The production gateway compares merge_version numerically and reads
    // details even before the first verified artifact exists.
    let detail = repo
        .goldbach_task_snapshot("L-goldbach-pg-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.merge_version, 0);
    assert_eq!(detail.root, "root_pg_1");
    assert!(detail.dispatch_enabled);
    assert!(!detail.certificate_ready && detail.source.is_none());
    assert!(repo
        .goldbach_task_snapshot("L-missing")
        .await
        .unwrap()
        .is_none());

    // Built-in certificate_jobs and verifier_modules tables were retired in
    // migration 0025 (#985 / #1018), so readiness/artifact/manifest reads
    // report empty/false cleanly without touching dropped tables.
    let id = "L-goldbach-pg-1";
    sqlx::query("UPDATE tasks SET merged_source='synthetic',merge_version=2 WHERE task_id=$1")
        .bind(id)
        .execute(pool.pool())
        .await
        .unwrap();
    let snap = repo.goldbach_task_snapshot(id).await.unwrap().unwrap();
    assert_eq!(snap.merge_version, 2);
    assert!(!snap.certificate_ready);
    assert!(snap.source.is_none());
    let certificate = repo.goldbach_certificate_row(id).await.unwrap().unwrap();
    assert!(certificate.job_merge_version.is_none());
    assert!(certificate.job_status.is_none());
    assert!(repo
        .goldbach_certificate_artifact(&certificate)
        .await
        .unwrap()
        .is_none());
    assert!(repo.goldbach_task_exists(id).await.unwrap());
    assert!(!repo.goldbach_task_exists("L-missing").await.unwrap());
    assert!(repo.goldbach_credit_rows(id).await.unwrap().is_empty());
    assert!(repo
        .goldbach_module_manifest("Fixture", &"a".repeat(64))
        .await
        .unwrap()
        .is_none());

    sqlx::query(
        "UPDATE tasks SET merged_source=NULL,merge_version=0 WHERE task_id='L-goldbach-pg-1'",
    )
    .execute(pool.pool())
    .await
    .unwrap();

    let prover = PlannerActor {
        role: "prover".into(),
        member_id: Some("Charlie".into()),
    };

    // Prover is blocked inside the FOR UPDATE transaction, while any planner can manage tasks
    assert!(matches!(
        repo.update_task_policy(&UpdateTaskPolicyDbParams {
            actor: prover.clone(),
            task_id: "L-goldbach-pg-1".into(),
            priority: Some(99),
            tags: None,
            expected_tags: None,
            catalogue_paused: None,
            co_planners: None,
            dispatch_enabled: None,
            owner_planner: None,
        })
        .await
        .unwrap_err(),
        DomainError::Forbidden(_)
    ));
    let eve_updated = repo
        .update_task_policy(&UpdateTaskPolicyDbParams {
            actor: eve.clone(),
            task_id: "L-goldbach-pg-1".into(),
            priority: Some(50),
            tags: None,
            expected_tags: None,
            catalogue_paused: None,
            co_planners: None,
            dispatch_enabled: None,
            owner_planner: None,
        })
        .await
        .unwrap();
    assert_eq!(eve_updated.priority, 50);

    let updated = repo
        .update_task_policy(&UpdateTaskPolicyDbParams {
            actor: alice.clone(),
            task_id: "L-goldbach-pg-1".into(),
            priority: Some(42),
            tags: Some(vec!["demo".into(), "urgent".into()]),
            expected_tags: Some(vec!["demo".into()]),
            catalogue_paused: None,
            co_planners: None,
            dispatch_enabled: Some(false),
            owner_planner: None,
        })
        .await
        .unwrap();
    assert_eq!(updated.priority, 42);
    assert!(!updated.dispatch_enabled);
    assert_eq!(updated.tags, vec!["demo", "urgent"]);

    // Mirror legacy data, including an older L- key, a rootless task, and a child.
    let mut tx = pool.begin_read_write().await.unwrap();
    sqlx::query(
        "INSERT INTO tasks (task_id, module_name, frozen_statement, imports, backend)
         VALUES ('T-other', 'Demo', 'True', '[]', 'lean'),
                ('L-rootless', 'Demo', 'True', '[]', 'lean'),
                ('L-legacy_v1', 'Demo', 'True', '[]', 'lean')",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO nodes (node_id, task_id, parent_node_id, statement, imports)
         VALUES ('other_root', 'T-other', NULL, 'True', '[]'),
                ('legacy_root', 'L-legacy_v1', NULL, 'True', '[]'),
                ('child_pg_1', 'L-goldbach-pg-1', 'root_pg_1', 'True', '[]')",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("UPDATE tasks SET tags = $1 WHERE task_id = 'L-goldbach-pg-1'")
        .bind(r#"["demo","goldbach:catalogue-paused","urgent","goldbach:catalogue-paused"]"#)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let catalogue = repo.goldbach_catalogue().await.unwrap();
    assert_eq!(catalogue.len(), 2);
    assert_eq!(
        catalogue["L-goldbach-pg-1"],
        GoldbachCatalogueEntry {
            root: "root_pg_1".into(),
            dispatch_enabled: false,
            priority: 42,
            catalogue_paused: true,
            tags: vec!["demo".into(), "urgent".into()],
        },
    );
    assert_eq!(
        catalogue["L-legacy_v1"],
        GoldbachCatalogueEntry {
            root: "legacy_root".into(),
            dispatch_enabled: true,
            priority: 10,
            catalogue_paused: false,
            tags: vec![],
        },
    );

    // 3. Node guidance & partial routing merge
    let g = repo
        .set_node_guidance(&alice, "root_pg_1", "split by parity")
        .await
        .unwrap();
    assert_eq!(g.planner_guidance, "split by parity");

    let r1 = repo
        .set_node_routing(&SetNodeRoutingDbParams {
            actor: alice.clone(),
            node_id: "root_pg_1".into(),
            difficulty: Some("hard".into()),
            min_tier: Some(Some("A".into())),
            preferred_tier: None,
        })
        .await
        .unwrap();
    assert_eq!(r1.difficulty, "hard");
    assert_eq!(r1.min_tier.as_deref(), Some("A"));

    let r2 = repo
        .set_node_routing(&SetNodeRoutingDbParams {
            actor: alice.clone(),
            node_id: "root_pg_1".into(),
            difficulty: None,
            min_tier: None,
            preferred_tier: Some(Some("S".into())),
        })
        .await
        .unwrap();
    assert_eq!(r2.difficulty, "hard");
    assert_eq!(r2.min_tier.as_deref(), Some("A"));
    assert_eq!(r2.preferred_tier.as_deref(), Some("S"));

    // 4. Lease node + active session, test set_node_dispatch(force_release=true, duplicate IDs)
    // and verify outcome='FORCE_RELEASED' matches Python service.py:192
    {
        let mut tx = pool.begin_read_write().await.unwrap();
        sqlx::query(
            "UPDATE nodes SET status = 'LEASED', claimed_by = 'Ada:1', lease_epoch = 1, \
             lease_expires_at = 9999.0 WHERE node_id = 'root_pg_1'",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO contribution_sessions \
             (task_id, node_id, lease_epoch, agent_id, member_key, started_at, last_activity_at, outcome) \
             VALUES ('L-goldbach-pg-1', 'root_pg_1', 1, 'Ada:1', 'Ada', 2900.0, 2950.0, 'ACTIVE')",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    let bob = PlannerActor {
        role: "prover".into(),
        member_id: Some("Bob".into()),
    };
    assert_revoked(&pool, repo.set_node_guidance(&bob, "root_pg_1", "stale")).await;
    assert_revoked(
        &pool,
        repo.set_node_routing(&SetNodeRoutingDbParams {
            actor: bob.clone(),
            node_id: "root_pg_1".into(),
            difficulty: Some("easy".into()),
            min_tier: None,
            preferred_tier: None,
        }),
    )
    .await;
    assert_revoked(
        &pool,
        repo.set_node_dispatch(&SetNodeDispatchDbParams {
            actor: bob.clone(),
            node_ids: vec!["root_pg_1".into(), "child_pg_1".into()],
            paused: true,
            reason: "stale".into(),
            category: "HARD_WALL".into(),
            force_release: true,
            actor_label: "Bob".into(),
            now: 2999.0,
        }),
    )
    .await;
    assert_revoked(
        &pool,
        repo.force_release_node(&bob, "root_pg_1", "stale", 2999.0),
    )
    .await;
    let unchanged: bool = sqlx::query_scalar(
        "SELECT planner_guidance='split by parity' AND difficulty='hard' AND status='LEASED'
          AND NOT EXISTS (SELECT 1 FROM dispatch_events)
         FROM nodes WHERE node_id='root_pg_1'",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert!(unchanged);

    let disp = repo
        .set_node_dispatch(&SetNodeDispatchDbParams {
            actor: alice.clone(),
            node_ids: vec!["root_pg_1".into(), "root_pg_1".into()],
            paused: true,
            reason: "blocked by missing lemma".into(),
            category: "HARD_WALL".into(),
            force_release: true,
            actor_label: "Alice".into(),
            now: 3000.0,
        })
        .await
        .unwrap();
    assert!(disp.force_released);
    assert_eq!(disp.released_node_ids, vec!["root_pg_1"]);

    let outcome: String = sqlx::query(
        "SELECT outcome FROM contribution_sessions WHERE node_id = 'root_pg_1' AND lease_epoch = 1",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap()
    .try_get("outcome")
    .unwrap();
    assert_eq!(outcome, "FORCE_RELEASED");

    // 5. reject_replan_proposal enforces task ownership and distinguishes 404 vs 409
    {
        let mut tx = pool.begin_read_write().await.unwrap();
        sqlx::query(
            "INSERT INTO replan_proposals \
             (proposal_id, task_id, target_node_id, proposer_member, status, \
              child_specs, glue_proof, rationale, target_version, created_at) \
             VALUES ('prop_pg_1', 'L-goldbach-pg-1', 'root_pg_1', 'Ada', 'PENDING', \
                     '[]', 'trivial', 'split', 1, 3020.0)",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    assert!(matches!(
        repo.reject_replan_proposal(&prover, "prop_pg_1", "Charlie", "hijack", 3025.0)
            .await
            .unwrap_err(),
        DomainError::Forbidden(_)
    ));
    let rej = repo
        .reject_replan_proposal(&eve, "prop_pg_1", "Eve", "Disposition: false", 3030.0)
        .await
        .unwrap();
    assert_eq!(rej.status, "REJECTED");

    assert!(matches!(
        repo.reject_replan_proposal(&alice, "prop_pg_1", "Alice", "again", 3035.0)
            .await
            .unwrap_err(),
        DomainError::Conflict(_)
    ));

    pool.close().await;
}

#[tokio::test]
async fn postgres_phase4_planner_and_runtime_settings_contract() {
    let Ok(dsn) = env::var("PROOFMESH_DATABASE_URL") else {
        if env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref() == Ok("1") {
            panic!("PROOFMESH_REQUIRE_PG_TEST=1 requires PROOFMESH_DATABASE_URL");
        }
        eprintln!("Skipping Phase 4 Slice 2 PG contract (PROOFMESH_DATABASE_URL unset)");
        return;
    };
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    let schema = test_schema::create(&admin, "pm_phase4_s2").await;
    let config = PgPoolConfig {
        statement_timeout: Some(Duration::from_secs(5)),
        ..PgPoolConfig::new(dsn).with_schema(schema.clone())
    };
    let local = tokio::task::LocalSet::new();
    let result = local
        .run_until(local.spawn_local(async move {
            bootstrap::migrate(&config).await;
            let schema_name = config.schema.clone().unwrap();
            exercise_planner_and_settings(config).await;
            eprintln!("Verified Phase 4 Slice 2 PG 16 contract against schema {schema_name}");
        }))
        .await;
    sqlx::query(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .execute(admin.pool())
        .await
        .unwrap();
    admin.close().await;
    result.unwrap();
}
