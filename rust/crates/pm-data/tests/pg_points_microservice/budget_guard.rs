//! Corrupt or incomplete historical enrollment must never reprice an old split.
use super::*;
use pm_data::DataError;
use pm_domain::DomainError;

const MISSING: &str = "Points frozen root budget missing; reconcile before retrying";

async fn split_request(repo: &PgRepositories, pool: &PgPoolHandle) -> CommitDecompositionRequest {
    let lease = claim_leaf(repo, "root", "alice", pg_now(pool).await).await;
    CommitDecompositionRequest {
        operation: "submit_skeleton".into(),
        parent_node_id: "root".into(),
        agent_id: "alice:1".into(),
        member_key: "alice".into(),
        lease_epoch: Some(lease.lease_epoch),
        expected_version: Some(lease.version),
        glue_proof: "by exact And.intro child_a child_b".into(),
        parent_imports: vec!["Mathlib".into()],
        children: [("a", "2+2=4"), ("b", "1+1=2")]
            .into_iter()
            .map(|(id, statement)| ChildNodeSpec {
                node_id: id.into(),
                statement: format!("theorem child_{id} : {statement}"),
                difficulty: "normal".into(),
                ..Default::default()
            })
            .collect(),
        lease_ttl_seconds: 600.,
        initial_activity_ttl_seconds: 600.,
        now: pg_now(pool).await,
        ..Default::default()
    }
}

#[tokio::test]
async fn split_requires_one_live_root_and_preserves_the_lease_on_conflict() {
    let Some(dsn) = dsn() else { return };
    let (schema, pool) = fresh_pool(&dsn, "points_roots").await;
    enable_subtree_policy(&pool).await;
    insert_task(&pool, "t").await;
    insert_node(&pool, "t", "root", "OPEN").await;
    insert_node(&pool, "t", "other", "OPEN").await;
    let repo = PgRepositories::new(pool.clone()).with_points_startup_mode("microservice");
    let req = split_request(&repo, &pool).await;
    for roots in [2, 0] {
        if roots == 0 {
            // A missing parent normally fails graph validation earlier. Simulate
            // a damaged write after validation to exercise the final SQL guard.
            sqlx::raw_sql(
                "UPDATE nodes SET status='PRUNED' WHERE node_id='other';
                 CREATE FUNCTION lose_root() RETURNS trigger LANGUAGE plpgsql AS $$
                 BEGIN NEW.parent_node_id := 'other'; RETURN NEW; END $$;
                 CREATE TRIGGER lose_root BEFORE UPDATE ON nodes FOR EACH ROW
                 WHEN (NEW.node_id='root' AND NEW.status='DECOMPOSED')
                 EXECUTE FUNCTION lose_root();",
            )
            .execute(pool.pool())
            .await
            .unwrap();
        }
        let err = repo.commit_decomposition(&req).await.unwrap_err();
        assert_eq!(
            err,
            DataError::Conflict("Points split requires exactly one live task root".into()),
            "roots={roots}"
        );
        let clean: bool = sqlx::query_scalar(
            "SELECT (SELECT status='LEASED' FROM nodes WHERE node_id='root')
                AND NOT EXISTS (SELECT 1 FROM nodes WHERE node_id IN ('a','b'))
                AND NOT EXISTS (SELECT 1 FROM points_decomposition_evidence)
                AND NOT EXISTS (SELECT 1 FROM points_root_budgets)
                AND NOT EXISTS (SELECT 1 FROM points_claim_outbox)",
        )
        .fetch_one(pool.pool())
        .await
        .unwrap();
        assert!(clean);
    }
    sqlx::query("DROP TRIGGER lose_root ON nodes")
        .execute(pool.pool())
        .await
        .unwrap();
    repo.commit_decomposition(&req).await.unwrap();
    drop_schema(&dsn, &schema, pool).await;
}

#[tokio::test]
async fn missing_budget_blocks_replan_and_proof_until_reconciled() {
    let Some(dsn) = dsn() else { return };
    let (schema, pool) = fresh_pool(&dsn, "points_damage").await;
    enable_subtree_policy(&pool).await;
    insert_task(&pool, "t").await;
    insert_node(&pool, "t", "root", "OPEN").await;
    let repo = PgRepositories::new(pool.clone()).with_points_startup_mode("microservice");
    let req = split_request(&repo, &pool).await;
    repo.commit_decomposition(&req).await.unwrap();
    sqlx::raw_sql(
        "DELETE FROM points_root_budgets;
         UPDATE nodes SET difficulty='hard' WHERE node_id='root';",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    let actor = PlannerActor {
        role: "admin".into(),
        member_id: Some("operator".into()),
    };
    let reset = ResetNodeReplanRequest {
        node_id: "root".into(),
        now: pg_now(&pool).await,
    };
    let err = repo.replan_node(&actor, &reset).await.unwrap_err();
    assert!(
        matches!(err, DomainError::Conflict(ref message) if message == MISSING),
        "{err:?}"
    );
    let lease = claim_leaf(&repo, "a", "bob", pg_now(&pool).await).await;
    let proof = verified_proof_req(&lease, "bob", "attempt", pg_now(&pool).await);
    assert_eq!(
        repo.commit_verified_proof(&proof).await.unwrap_err(),
        DataError::Conflict(MISSING.into())
    );
    let clean: bool = sqlx::query_scalar(
        "SELECT (SELECT version=1 AND status='DECOMPOSED' FROM nodes WHERE node_id='root')
            AND (SELECT status='LEASED' FROM nodes WHERE node_id='a')
            AND NOT EXISTS (SELECT 1 FROM points_root_budgets)
            AND NOT EXISTS (SELECT 1 FROM points_claim_outbox)",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert!(clean);
    sqlx::query("INSERT INTO points_root_budgets(task_id,difficulty) VALUES ('t','normal')")
        .execute(pool.pool())
        .await
        .unwrap();
    repo.replan_node(&actor, &reset).await.unwrap();
    let event = repo.next_points_claim().await.unwrap().unwrap();
    assert_eq!(event.payload["claim_type"], "SPLIT_INVALIDATED");
    assert_eq!(event.payload["root_budget_difficulty"], "normal");
    assert_eq!(event.payload["user_id"], "alice");
    drop_schema(&dsn, &schema, pool).await;
}

#[tokio::test]
async fn historical_planner_budget_cannot_be_recreated_from_a_changed_root() {
    let Some(dsn) = dsn() else { return };
    let (schema, pool) = fresh_pool(&dsn, "points_history").await;
    enable_subtree_policy(&pool).await;
    insert_task(&pool, "t").await;
    insert_node(&pool, "t", "root", "OPEN").await;
    let repo = PgRepositories::new(pool.clone()).with_points_startup_mode("microservice");
    let req = split_request(&repo, &pool).await;
    // A planner split had no member attribution, but a proof already used its cap.
    sqlx::query(
        r#"INSERT INTO points_claim_outbox(
        claim_type, task_id, node_id, node_version, member_id, difficulty, settled_at,
        extra_evidence, delivered_at
    ) VALUES ('PROOF_SOLVED','t','old',1,'bob','normal',0,
              '{"root_budget_difficulty":"chore","subtree_path":[]}',now())"#,
    )
    .execute(pool.pool())
    .await
    .unwrap();
    assert_eq!(
        repo.commit_decomposition(&req).await.unwrap_err(),
        DataError::Conflict(MISSING.into())
    );
    let empty: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM points_root_budgets)
            AND NOT EXISTS (SELECT 1 FROM points_decomposition_evidence)",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert!(empty);
    drop_schema(&dsn, &schema, pool).await;
}

#[tokio::test]
async fn legacy_evidence_cannot_leave_a_new_budget_without_an_enrolled_owner() {
    let Some(dsn) = dsn() else { return };
    let (schema, pool) = fresh_pool(&dsn, "points_legacy").await;
    enable_subtree_policy(&pool).await;
    insert_task(&pool, "t").await;
    insert_node(&pool, "t", "root", "OPEN").await;
    let repo = PgRepositories::new(pool.clone()).with_points_startup_mode("microservice");
    let req = split_request(&repo, &pool).await;
    sqlx::query(
        "INSERT INTO points_decomposition_evidence(
            parent_node_id,parent_version,task_id,sibling_statements)
         VALUES ('root',1,'t','[]')",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    assert_eq!(
        repo.commit_decomposition(&req).await.unwrap_err(),
        DataError::Conflict("Points split owner conflicts with frozen evidence".into())
    );
    let untouched: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM points_root_budgets)
            AND (SELECT split_member_id IS NULL FROM points_decomposition_evidence)
            AND (SELECT status='LEASED' FROM nodes WHERE node_id='root')",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert!(untouched);
    drop_schema(&dsn, &schema, pool).await;
}
