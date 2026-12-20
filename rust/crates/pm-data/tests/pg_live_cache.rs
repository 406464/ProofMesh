//! Heavy live inputs must stay consistent with the caller's database snapshot.
#[path = "common/bootstrap.rs"]
mod bootstrap;
#[path = "common/test_schema.rs"]
mod test_schema;

use pm_data::{ClusterRepository, PgPoolConfig, PgPoolHandle, PgRepositories};

async fn exercise(pool: PgPoolHandle) {
    let db = pool.pool();
    let source = "x\r\ny\u{85}z\u{2028}\u{1f}\u{2029}";
    sqlx::query(
        "INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend,owner_planner)
        VALUES ('demo','Demo','True','[]','lean','planner')",
    )
    .execute(db)
    .await
    .unwrap();
    // Cross source batch boundaries. The unused text column in each state is
    // intentionally populated and must never affect the line count.
    sqlx::query("INSERT INTO nodes(task_id,node_id,status,statement,imports,contributor,verified_body,verified_helpers,glue_proof,glue_helpers)
        SELECT 'demo','n'||i,CASE WHEN i%2=0 THEN 'VERIFIED' ELSE 'DECOMPOSED' END,
            'True','[]','Ada',$1,repeat('h',5000),'a',E'b\\nc\\n\\nd\\ne'
        FROM generate_series(0,66) i").bind(source).execute(db).await.unwrap();
    let repo = PgRepositories::new(pool.clone());
    let snapshot = repo.live_projection(100., 30., false).await.unwrap();
    let hot = repo
        .clone()
        .live_projection(100., 30., false)
        .await
        .unwrap();
    assert_eq!(snapshot, hot);
    assert!(hot.verifiers.is_empty());
    let board = repo.leaderboard_projection(100., 30.).await.unwrap();
    assert!(board.verifiers.is_empty());
    assert_eq!(board.contributions, hot.contributions);
    assert_eq!(board.tasks, hot.tasks);
    assert_eq!(board.totals, hot.totals);
    assert_eq!(hot.contributions.nodes.len(), 67);
    for n in &hot.contributions.nodes {
        assert_eq!(
            n.proof_lines,
            Some(if n.status == "VERIFIED" { 4 } else { 5 })
        );
        assert!(n.verified_helpers.is_empty() && n.verified_body.is_none());
        assert!(n.glue_helpers.is_empty() && n.glue_proof.is_none());
        assert_eq!(n.statement, "True");
    }

    // Do not trust matching byte lengths or stale cached node summaries.
    sqlx::query("UPDATE nodes SET verified_helpers=E'h\\nh'||repeat(' ',4997) WHERE node_id='n0'")
        .execute(db)
        .await
        .unwrap();
    sqlx::query("UPDATE nodes SET contributor=NULL WHERE node_id='n1'")
        .execute(db)
        .await
        .unwrap();
    let changed_view = repo.live_projection(100., 30., true).await.unwrap();
    assert!(changed_view.verifiers.is_empty());
    let node = |id: &str| {
        changed_view
            .contributions
            .nodes
            .iter()
            .find(|n| n.node_id == id)
            .unwrap()
    };
    assert_eq!(node("n0").proof_lines, Some(5));
    assert_eq!(node("n1").proof_lines, None);
    assert_eq!(node("n2").proof_lines, Some(4));
    let legacy = repo.cluster_live_snapshot(100., 30.).await.unwrap();
    assert!(legacy.verifiers.is_empty());
    pool.close().await;
}

#[tokio::test]
async fn pg_live_projection_matches_current_sources() {
    let Ok(dsn) = std::env::var("PROOFMESH_DATABASE_URL") else {
        assert_ne!(
            std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref(),
            Ok("1")
        );
        return;
    };
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    let schema = test_schema::create(&admin, "pm_live_inputs").await;
    let config = PgPoolConfig::new(dsn).with_schema(schema.clone());
    let result = tokio::task::LocalSet::new()
        .run_until(async {
            tokio::task::spawn_local(async move {
                bootstrap::migrate(&config).await;
                exercise(PgPoolHandle::connect(&config).await.unwrap()).await;
            })
            .await
        })
        .await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(admin.pool())
        .await
        .unwrap();
    admin.close().await;
    result.unwrap();
}
