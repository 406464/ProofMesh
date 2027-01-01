use super::*;

#[tokio::test]
async fn legacy_claims_remain_independent_but_a_budgeted_proof_waits() {
    let Some(dsn) = dsn() else { return };
    let (schema, pool) = fresh_pool(&dsn, "points_old").await;
    let repo = PgRepositories::new(pool.clone());
    sqlx::raw_sql(
        r#"INSERT INTO points_claim_outbox
            (claim_type,task_id,node_id,node_version,member_id,difficulty,settled_at,attempts,extra_evidence)
           VALUES
            ('PROOF_SOLVED','t','old',1,'alice','normal',1,8,'{}'),
            ('PROOF_SOLVED','t','independent',1,'dan','normal',2,0,'{}'),
            ('PROOF_SOLVED','t','budgeted',1,'carol','normal',3,0,'{"subtree_path":[]}')"#,
    )
    .execute(pool.pool())
    .await
    .unwrap();
    // A historical v2 lease already retried eight times remains deliverable.
    let old = repo.next_points_claim().await.unwrap().unwrap();
    assert_eq!(old.attempts, 9);
    assert_eq!(old.payload["user_id"], "alice");
    repo.park_rejected_points_claim(old.event_id, old.attempts)
        .await
        .unwrap();
    let next = repo.next_points_claim().await.unwrap().unwrap();
    assert_eq!(next.payload["user_id"], "dan");
    repo.complete_points_claim(next.event_id, &json!({"granted":true}))
        .await
        .unwrap();
    assert!(repo.next_points_claim().await.unwrap().is_none());
    drop_schema(&dsn, &schema, pool).await;
}

#[tokio::test]
async fn stale_rejection_cannot_park_a_new_lease_or_override_a_late_ack() {
    let Some(dsn) = dsn() else { return };
    let (schema, pool) = fresh_pool(&dsn, "points_park").await;
    let repo = PgRepositories::new(pool.clone());
    sqlx::raw_sql(
        r#"INSERT INTO points_claim_outbox
            (claim_type,task_id,node_id,node_version,member_id,difficulty,settled_at,attempts,extra_evidence)
           VALUES
            ('PROOF_SOLVED','t','first',1,'alice','normal',1,7,'{"subtree_path":[]}'),
            ('SPLIT_INVALIDATED','t','parent',1,'bob','normal',2,0,'{"reason":"REPLAN"}'),
            ('PROOF_SOLVED','t','last',1,'carol','normal',3,0,'{}')"#,
    )
    .execute(pool.pool())
    .await
    .unwrap();
    let first = repo.next_points_claim().await.unwrap().unwrap();
    assert_eq!(first.payload["user_id"], "alice");
    assert!(repo.next_points_claim().await.unwrap().is_none());
    sqlx::query("UPDATE points_claim_outbox SET retry_at=now() WHERE event_id=$1")
        .bind(first.event_id)
        .execute(pool.pool())
        .await
        .unwrap();
    let (left, right) = tokio::join!(repo.next_points_claim(), repo.next_points_claim());
    let [left, right] = [left.unwrap(), right.unwrap()];
    let retry = left.xor(right).expect("exactly one concurrent lease");
    assert_eq!(retry.payload, first.payload);
    assert_eq!(retry.attempts, 9);
    repo.park_rejected_points_claim(first.event_id, first.attempts)
        .await
        .unwrap();
    assert!(sqlx::query_scalar::<_, bool>(
        "SELECT parked_at IS NULL FROM points_claim_outbox WHERE event_id=$1"
    )
    .bind(first.event_id)
    .fetch_one(pool.pool())
    .await
    .unwrap());
    repo.park_rejected_points_claim(retry.event_id, retry.attempts)
        .await
        .unwrap();
    let states: Vec<(i32, bool, bool)> = sqlx::query_as(
        "SELECT attempts, parked_at IS NOT NULL, delivered_at IS NOT NULL
         FROM points_claim_outbox ORDER BY event_id",
    )
    .fetch_all(pool.pool())
    .await
    .unwrap();
    assert_eq!(
        states,
        [(9, true, false), (0, false, false), (0, false, false)]
    );
    for granted in [true, false] {
        repo.complete_points_claim(first.event_id, &json!({"granted":granted}))
            .await
            .unwrap();
    }
    repo.park_rejected_points_claim(retry.event_id, retry.attempts)
        .await
        .unwrap();
    assert!(sqlx::query_scalar::<_, bool>(
        "SELECT parked_at IS NULL AND delivered_at IS NOT NULL AND decision->>'granted'='true'
         FROM points_claim_outbox WHERE event_id=$1",
    )
    .bind(first.event_id)
    .fetch_one(pool.pool())
    .await
    .unwrap());
    let second = repo.next_points_claim().await.unwrap().unwrap();
    assert_eq!(second.payload["user_id"], "bob");
    assert!(repo.next_points_claim().await.unwrap().is_none());
    repo.complete_points_claim(second.event_id, &json!({"granted":true}))
        .await
        .unwrap();
    assert_eq!(
        repo.next_points_claim().await.unwrap().unwrap().payload["user_id"],
        "carol"
    );
    drop_schema(&dsn, &schema, pool).await;
}

#[tokio::test]
async fn malformed_evidence_cannot_stop_delivery_for_other_tasks() {
    let Some(dsn) = dsn() else { return };
    let (schema, pool) = fresh_pool(&dsn, "points_shape").await;
    let repo = PgRepositories::new(pool.clone());
    sqlx::raw_sql(
        r#"INSERT INTO points_claim_outbox
            (claim_type,task_id,node_id,node_version,member_id,difficulty,settled_at,extra_evidence)
           VALUES
            ('PROOF_SOLVED','t','bad',1,'alice','normal',1,'[]'),
            ('PROOF_SOLVED','t','later',1,'bob','normal',2,'{"subtree_path":[]}'),
            ('PROOF_SOLVED','other','ok',1,'carol','normal',3,'{}')"#,
    )
    .execute(pool.pool())
    .await
    .unwrap();
    let next = repo.next_points_claim().await.unwrap().unwrap();
    assert_eq!(next.payload["user_id"], "carol");
    assert!(repo.next_points_claim().await.unwrap().is_none());
    assert!(sqlx::query_scalar::<_, bool>(
        "SELECT parked_at IS NOT NULL AND attempts=0 AND extra_evidence='[]'::jsonb
         FROM points_claim_outbox WHERE node_id='bad'",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap());
    drop_schema(&dsn, &schema, pool).await;
}
