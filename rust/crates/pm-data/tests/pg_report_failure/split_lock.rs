use std::time::Duration;

async fn wait_for_report(tx: &mut sqlx::PgConnection) {
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
             AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        if waiting {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn split_reports_lock_verified_target_before_later_siblings() {
    let Ok(dsn) = std::env::var("PROOFMESH_DATABASE_URL") else {
        assert_ne!(
            std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref(),
            Ok("1")
        );
        return;
    };
    let schema = test_schema::create_and_migrate(&dsn, "pm_split_lock").await;
    let pool = PgPoolHandle::connect(&PgPoolConfig::new(&dsn).with_schema(&schema))
        .await
        .unwrap();
    let repo = PgRepositories::new(pool.clone());
    sqlx::raw_sql(
        "INSERT INTO runtime_settings(name,value,version) VALUES ('split_reports_enabled:t','true',1);
         INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend)
         VALUES ('t','Demo','True','[]','lean');
         INSERT INTO nodes(task_id,node_id,parent_node_id,status,statement,imports)
         VALUES ('t','parent',NULL,'DECOMPOSED','True','[]'),
                ('t','a','parent','OPEN','True','[]'),
                ('t','b','parent','OPEN','True','[]');",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    let report = split_report(&repo, "a", "Ada", 1000.).await;

    // The settings read separates lease discovery from the ordered lock pass.
    // Commit verification in that gap, then take the first lock as a replan would.
    let mut gate = pool.begin_read_write().await.unwrap();
    sqlx::query("LOCK TABLE runtime_settings IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    let replan = async {
        wait_for_report(&mut gate).await;
        sqlx::query(
            "UPDATE nodes SET status='VERIFIED',claimed_by=NULL,lease_expires_at=NULL
             WHERE node_id='a'",
        )
        .execute(pool.pool())
        .await
        .unwrap();
        let mut tx = pool.begin_read_write().await.unwrap();
        sqlx::query("SELECT node_id FROM nodes WHERE node_id='a' FOR UPDATE")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        gate.commit().await.unwrap();
        wait_for_report(&mut tx).await;
        // If the reporter skipped the verified target and locked it later,
        // it is now holding both larger IDs while waiting for the smaller one.
        let available: Vec<String> = sqlx::query_scalar(
            "SELECT node_id FROM nodes WHERE node_id IN ('b','parent')
             ORDER BY node_id FOR UPDATE SKIP LOCKED",
        )
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        available
    };
    let (result, available) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(repo.report_failure(&report), replan)
    })
    .await
    .expect("report did not reach both lock barriers");
    assert_eq!(available, ["b", "parent"]);
    assert!(matches!(result, Err(DataError::Conflict(_))));
    assert_eq!(node_state(&pool, "a").await.0, "VERIFIED");
    assert_eq!(neg_cache_count(&pool, "a").await, 0);
    pool.close().await;
    test_schema::drop(&dsn, &schema).await;
}
