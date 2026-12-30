//! The same tests run before and after the optional first-proof migration.
//! A provisional split must not cap a later solver's direct quote (#1490).
use super::*;

async fn assert_clean(pool: &PgPoolHandle) {
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM points_root_budgets WHERE task_id='t'),
                (SELECT count(*) FROM points_decomposition_evidence WHERE task_id='t'),
                (SELECT count(*) FROM points_claim_outbox WHERE task_id='t')",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert_eq!(counts, (0, 0, 0));
}

async fn configure(pool: &PgPoolHandle) -> bool {
    enable_subtree_policy(pool).await;
    insert_task(pool, "t").await;
    insert_node(pool, "t", "p", "OPEN").await;
    let has_batches: bool =
        sqlx::query_scalar("SELECT to_regclass('first_proof_batches') IS NOT NULL")
            .fetch_one(pool.pool())
            .await
            .unwrap();
    if has_batches {
        sqlx::query(
            "INSERT INTO runtime_settings(name,value,version)
             VALUES ('split_first_proof_enabled','true',1)
             ON CONFLICT (name) DO UPDATE SET value='true'",
        )
        .execute(pool.pool())
        .await
        .unwrap();
    }
    has_batches
}

async fn split(
    repo: &PgRepositories,
    pool: &PgPoolHandle,
    staged: bool,
) -> pm_domain::ClaimedNodeLease {
    let parent = claim_leaf(repo, "p", "Ada", pg_now(pool).await).await;
    let kept = repo
        .commit_decomposition(&CommitDecompositionRequest {
            operation: "submit_refinement".into(),
            parent_node_id: "p".into(),
            agent_id: "Ada:1".into(),
            member_key: "Ada".into(),
            lease_epoch: Some(parent.lease_epoch),
            expected_version: Some(parent.version),
            glue_proof: "by trivial".into(),
            parent_imports: vec!["Mathlib".into()],
            children: [
                ("a", "∀ n : Nat, n * 2 = n + n"),
                ("b", "∀ n : Nat, n ≤ n ^ 2"),
            ]
            .into_iter()
            .map(|(id, stmt)| ChildNodeSpec {
                node_id: id.into(),
                statement: stmt.into(),
                difficulty: "normal".into(),
                ..Default::default()
            })
            .collect(),
            keep_child_id: Some("a".into()),
            keep_fallback: "rollback".into(),
            lease_ttl_seconds: 600.,
            initial_activity_ttl_seconds: 600.,
            submission_id: Some("decomp".into()),
            request_digest: Some("d".repeat(64)),
            now: pg_now(pool).await,
            ..Default::default()
        })
        .await
        .unwrap()
        .kept_claim
        .unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM nodes WHERE node_id='b'")
        .fetch_one(pool.pool())
        .await
        .unwrap();
    assert_eq!(status, if staged { "STAGED" } else { "OPEN" });
    if staged {
        assert_clean(pool).await;
    }
    kept
}

#[tokio::test]
async fn direct_root_keeps_quote_after_discarded_first_proof() {
    let Some(dsn) = dsn() else { return };
    let (schema, pool) = fresh_pool(&dsn, "points_direct").await;
    let repo = PgRepositories::new(pool.clone()).with_points_startup_mode("microservice");
    let staged = configure(&pool).await;
    if staged {
        let kept = split(&repo, &pool, true).await;
        repo.save_checkpoint(&pm_domain::SaveCheckpointRequest {
            node_id: "a".into(),
            agent_id: "Ada:1".into(),
            member_key: "Ada".into(),
            lease_epoch: Some(kept.lease_epoch),
            release: true,
            now: pg_now(&pool).await,
            ..Default::default()
        })
        .await
        .unwrap();
        let pruned: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM nodes WHERE parent_node_id='p' AND status='PRUNED'",
        )
        .fetch_one(pool.pool())
        .await
        .unwrap();
        assert_eq!(pruned, 2);
    }
    assert_clean(&pool).await;
    let root = claim_leaf(&repo, "p", "Bob", pg_now(&pool).await).await;
    assert_eq!(root.version, if staged { 2 } else { 1 });
    let req = verified_proof_req(&root, "Bob", "direct", pg_now(&pool).await);
    assert!(!repo.commit_verified_proof(&req).await.unwrap().replayed);
    assert!(repo.commit_verified_proof(&req).await.unwrap().replayed);
    let claim = repo.next_points_claim().await.unwrap().unwrap();
    assert_eq!(claim.payload["claim_type"], "PROOF_SOLVED");
    assert_eq!(claim.payload["member_login"], "Bob");
    let evidence = &claim.payload["evidence"];
    assert_eq!(evidence["node_version"], root.version);
    assert_eq!(
        evidence["subtree_path"],
        json!([{"node_id":"p","difficulty":"normal","child_count":0}])
    );
    assert!(evidence.get("root_budget_difficulty").is_none());
    repo.complete_points_claim(claim.event_id, &json!({"granted":true}))
        .await
        .unwrap();
    assert!(repo.next_points_claim().await.unwrap().is_none());
    drop_schema(&dsn, &schema, pool).await;
}

#[tokio::test]
async fn first_proof_success_freezes_before_issuing_leaf_claim() {
    let Some(dsn) = dsn() else { return };
    let (schema, pool) = fresh_pool(&dsn, "points_activated").await;
    let repo = PgRepositories::new(pool.clone()).with_points_startup_mode("microservice");
    let staged = configure(&pool).await;
    let kept = split(&repo, &pool, staged).await;
    let req = verified_proof_req(&kept, "Ada", "leaf", pg_now(&pool).await);
    repo.commit_verified_proof(&req).await.unwrap();
    let claim = repo.next_points_claim().await.unwrap().unwrap();
    assert_eq!(claim.payload["claim_type"], "PROOF_SOLVED");
    assert_eq!(claim.payload["member_login"], "Ada");
    let evidence = &claim.payload["evidence"];
    assert_eq!(evidence["root_budget_difficulty"], "normal");
    assert_eq!(evidence["subtree_path"][0]["child_count"], 2);
    assert_eq!(evidence["subtree_path"][1]["node_id"], "a");
    let author: String = sqlx::query_scalar(
        "SELECT split_member_id FROM points_decomposition_evidence WHERE parent_node_id='p'",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert_eq!(author, "Ada");
    let status: String = sqlx::query_scalar("SELECT status FROM nodes WHERE node_id='b'")
        .fetch_one(pool.pool())
        .await
        .unwrap();
    assert_eq!(status, "OPEN");
    repo.complete_points_claim(claim.event_id, &json!({"granted":true}))
        .await
        .unwrap();
    assert!(repo.next_points_claim().await.unwrap().is_none());
    drop_schema(&dsn, &schema, pool).await;
}
