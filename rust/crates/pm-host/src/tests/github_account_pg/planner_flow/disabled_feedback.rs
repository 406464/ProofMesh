use super::{expect, json, with_schema, Fixture};
use tokio::time::{sleep, timeout, Duration};

#[tokio::test]
async fn feedback_rechecks_membership_after_waiting_for_member_lock_pg16() {
    with_schema(|config, db| async move {
        let f = Fixture::new(config, db).await;
        // The request can still authenticate against the committed roles.
        // Commit the disable only once it is waiting for our member row.
        let mut gate = f.pool.begin_read_write().await.unwrap();
        let blocker: i32 = sqlx::query_scalar(
            "UPDATE github_members SET roles='[]' WHERE github_id=1 RETURNING pg_backend_pid()",
        )
        .fetch_one(&mut *gate)
        .await
        .unwrap();
        let disable = async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
                 AND $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(blocker)
            .fetch_one(f.pool.pool())
            .await
            .unwrap()
            {
                sleep(Duration::from_millis(5)).await;
            }
            gate.commit().await.unwrap();
        };
        let ticket = json!({"category":"general","title":"Update","body":"Please check"});
        let submit = expect(f.post("/api/me/feedback", &f.web, ticket), 403);
        timeout(Duration::from_secs(15), async {
            tokio::join!(submit, disable)
        })
        .await
        .expect("feedback did not serialize on the member");
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM member_feedback_tickets")
            .fetch_one(f.pool.pool())
            .await
            .unwrap();
        assert_eq!(count, 0);
        f.pool.close().await;
    })
    .await;
}
