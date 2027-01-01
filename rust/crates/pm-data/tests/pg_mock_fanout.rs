use pm_data::{ExternalVerifierRepository, PgPoolConfig, PgPoolHandle, PgRepositories};
use pm_domain::{ChildNodeSpec, CommitDecompositionRequest};

#[path = "common/test_schema.rs"]
mod test_schema;

#[tokio::test]
async fn mock_matches_legacy_refinement_counts() {
    let Ok(dsn) = std::env::var("PROOFMESH_DATABASE_URL") else {
        assert_ne!(
            std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref(),
            Ok("1")
        );
        return;
    };
    let schema = test_schema::create_and_migrate(&dsn, "pm_mock_fanout").await;
    let pool = PgPoolHandle::connect(&PgPoolConfig::new(&dsn).with_schema(&schema))
        .await
        .unwrap();
    let repo = PgRepositories::new(pool.clone());
    for (mode, n, expected) in [
        ("default", 1, false),
        ("default", 2, true),
        ("default", 4, true),
        ("default", 5, false),
        ("default", 8, false),
        ("shared", 2, true),
        ("shared", 5, false),
        ("duplicate", 2, false),
        ("duplicate", 3, false),
        ("duplicate_topology", 2, false),
        ("duplicate_lean", 2, false),
        ("observe", 5, false),
        ("topology", 5, true),
        ("skeleton", 1, true),
        ("skeleton", 8, true),
    ] {
        let task = format!("mock_{mode}_{n}");
        let switch = mode.strip_prefix("duplicate_").unwrap_or(mode);
        if matches!(switch, "observe" | "topology") {
            sqlx::query("INSERT INTO runtime_settings VALUES ($1,'true',1)")
                .bind(format!("split_{switch}_enabled:{task}"))
                .execute(pool.pool())
                .await
                .unwrap();
        }
        let root = format!("{task}_root");
        sqlx::query(
            "INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend,owner_planner)
             VALUES ($1,'Demo','2 + 2 = 4','[]',$2,'owner')",
        )
        .bind(&task)
        .bind(if mode == "duplicate_lean" {
            "lean"
        } else {
            "mock"
        })
        .execute(pool.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO nodes(task_id,node_id,statement,imports,status,difficulty,min_tier,
                               preferred_tier,claimed_by,lease_expires_at,lease_epoch)
             VALUES ($1,$2,'2 + 2 = 4','[]','LEASED','hard','B','S','Ada:1',200,1)",
        )
        .bind(&task)
        .bind(&root)
        .execute(pool.pool())
        .await
        .unwrap();
        let mut shared_child_ids = Vec::new();
        let duplicate = mode.starts_with("duplicate");
        if mode == "shared" || duplicate {
            let id = format!("{task}_shared");
            sqlx::query(
                "INSERT INTO nodes(task_id,node_id,statement,imports,status)
                 VALUES ($1,$2,'2 < 3','[]','OPEN')",
            )
            .bind(&task)
            .bind(&id)
            .execute(pool.pool())
            .await
            .unwrap();
            // Two copies must never count as two obligations, with or without new children.
            shared_child_ids = vec![id; if duplicate || n == 5 { 2 } else { 1 }];
        }
        let req = CommitDecompositionRequest {
            operation: if mode == "skeleton" {
                "submit_skeleton"
            } else {
                "submit_refinement"
            }
            .into(),
            submission_id: Some("fixture".into()),
            request_digest: Some("test-digest".into()),
            parent_node_id: root.clone(),
            agent_id: "Ada:1".into(),
            member_key: "Ada".into(),
            authenticated_member: Some("Ada".into()),
            lease_epoch: Some(1),
            expected_version: Some(1),
            children: (0..n - shared_child_ids.len())
                .map(|i| ChildNodeSpec {
                    node_id: format!("{task}_child_{i}"),
                    statement: format!("{i} + 1 = {}", i + 1),
                    difficulty: "normal".into(),
                    ..Default::default()
                })
                .collect(),
            shared_child_ids,
            glue_proof: "by decide".into(),
            now: 100.,
            ..Default::default()
        };
        let preflight = repo.preflight_split(&task, &req).await;
        assert_eq!(preflight.is_ok(), expected, "{task}");
        if duplicate {
            assert!(
                matches!(preflight, Err(pm_data::DataError::Conflict(ref msg)) if msg.contains("shared_child_ids must be distinct")),
                "{task}"
            );
            if mode == "duplicate_lean" {
                // Lean requests stop at preflight, before dispatching a verifier job.
                continue;
            }
        }
        let committed = repo.commit_mock_decomposition(&req).await;
        if expected {
            assert!(!committed.unwrap().replayed);
            if mode == "topology" {
                // Policy changes apply to new submissions, not committed receipts.
                sqlx::query("DELETE FROM runtime_settings WHERE name=$1")
                    .bind(format!("split_topology_enabled:{task}"))
                    .execute(pool.pool())
                    .await
                    .unwrap();
                assert!(repo.commit_mock_decomposition(&req).await.unwrap().replayed);
            }
        } else {
            assert!(
                matches!(committed, Err(pm_data::DataError::Conflict(ref msg)) if msg.starts_with("REFLECTOR_FANOUT")),
                "{task}"
            );
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM nodes WHERE task_id=$1")
                .bind(&task)
                .fetch_one(pool.pool())
                .await
                .unwrap();
            assert_eq!(
                count,
                if req.shared_child_ids.is_empty() {
                    1
                } else {
                    2
                }
            );
        }
    }
    pool.close().await;
    test_schema::drop(&dsn, &schema).await;
}
