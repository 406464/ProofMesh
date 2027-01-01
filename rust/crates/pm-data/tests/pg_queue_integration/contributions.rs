use super::*;

async fn counters(f: &QueueCasFixture) -> Vec<(i32, i64)> {
    sqlx::query_as(
        "SELECT verify_calls, compile_ms FROM contribution_sessions
         WHERE node_id = 'leaf' ORDER BY session_id",
    )
    .fetch_all(f.pool.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn remote_metrics_are_atomic_scoped_and_idempotent() {
    let Some(f) = queue_cas_fixture("pm_ext_metrics", 4).await else {
        return;
    };
    let now = 1_700_000_000.;
    f.insert_task("t").await;
    f.insert_open_node("t", "leaf").await;
    let lease = f.claim("leaf", "Ada:1", "Ada", now).await;
    let reserve = |operation, id: u32| {
        external_reserve_req(
            operation,
            &format!("vj_{id:032x}"),
            "leaf",
            "t",
            "Ada:1",
            "Ada",
            lease.lease_epoch,
            lease.version,
            &format!("sub-{id}"),
            now + 1.,
        )
    };
    let draft = reserve("verify_draft", 1);
    assert!(f.repo.reserve_external_job(&draft).await.unwrap().inserted);
    let result = r#"{"ok":false,"compiler_checked":true,"execution_class":"PROOF_REJECTED","compile_ms":231,"queue_wait_ms":20000}"#;
    let settle = |request| {
        f.repo
            .complete_external_job(&draft.job_id, request, result, false, now + 30.)
    };
    assert!(settle("wrong").await.unwrap().unwrap().pending);
    assert_eq!(counters(&f).await, [(0, 0)]);
    let (one, two) = tokio::join!(settle("{}"), settle("{}"));
    assert!(!one.unwrap().unwrap().pending && !two.unwrap().unwrap().pending);
    assert_eq!(counters(&f).await, [(1, 231)]);

    // An infrastructure refund isn't a compiler verdict. Unknown durations
    // must not inherit either queue wait or total round-trip time.
    for (id, payload, refund) in [
        (
            2,
            r#"{"compiler_checked":false,"execution_class":"ENV_FAULT","compile_ms":1000}"#,
            true,
        ),
        (3, r#"{"ok":true,"elapsed_ms":231000}"#, false),
        (4, r#"{"ok":true,"compile_ms":-99}"#, false),
        (5, r#"{"ok":true,"compile_ms":1200}"#, false),
        (6, r#"{"ok":true,"compile_ms":86400001}"#, false),
    ] {
        let job = reserve("verify_draft", id);
        assert!(f.repo.reserve_external_job(&job).await.unwrap().inserted);
        let settled = f
            .repo
            .complete_external_job(&job.job_id, "{}", payload, refund, now + 30.)
            .await
            .unwrap()
            .unwrap();
        assert!(!settled.pending);
    }
    assert_eq!(counters(&f).await, [(5, 1431)]);

    // Successful terminal settlement closes the session before the audit.
    let job = reserve("submit_proof", 7);
    assert!(f.repo.reserve_external_job(&job).await.unwrap().inserted);
    let proof = verified_req(
        "leaf",
        "Ada:1",
        "Ada",
        lease.lease_epoch,
        lease.version,
        &job.submission_id,
        &job.request_digest,
        now + 32.,
    );
    for _ in 0..2 {
        let done = f
            .repo
            .commit_verified_proof_and_complete_job(
                &proof,
                &job.job_id,
                &job.submission_id,
                None,
                now + 32.,
            )
            .await
            .unwrap();
        assert!(!done.pending);
        assert_eq!(counters(&f).await, [(6, 1431)]);
    }
    assert_eq!(
        f.session_tokens("leaf", lease.lease_epoch).await.0,
        "VERIFIED"
    );
    f.cleanup().await;
}

#[tokio::test]
async fn late_draft_credits_only_the_original_session() {
    let Some(f) = queue_cas_fixture("pm_ext_late", 4).await else {
        return;
    };
    f.insert_task("t").await;
    f.insert_open_node("t", "leaf").await;
    let lease = f.claim("leaf", "Ada:1", "Ada", 100.).await;
    let job = external_reserve_req(
        "verify_draft",
        &format!("vj_{:032x}", 1),
        "leaf",
        "t",
        "Ada:1",
        "Ada",
        lease.lease_epoch,
        lease.version,
        "sub",
        101.,
    );
    assert!(f.repo.reserve_external_job(&job).await.unwrap().inserted);
    sqlx::query("UPDATE contribution_sessions SET outcome = 'RELEASED', ended_at = 102.")
        .execute(f.pool.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO contribution_sessions(task_id,node_id,node_version,lease_epoch,
            agent_id,member_key,started_at,last_activity_at)
         SELECT 't','leaf',v,e,a,m,103,103 FROM (VALUES
            ($1,$2 + 1,'Ada:1','Ada'), ($1 + 1,$2,'Ada:1','Ada'),
            ($1,$2,'Bo:1','Bo'), ($1,$2,'Ada:2','Ada')) other(v,e,a,m)",
    )
    .bind(lease.version)
    .bind(lease.lease_epoch)
    .execute(f.pool.pool())
    .await
    .unwrap();
    let done = f
        .repo
        .complete_external_job(
            &job.job_id,
            "{}",
            r#"{"ok":true,"compile_ms":321}"#,
            false,
            104.,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(!done.pending);
    assert_eq!(
        counters(&f).await,
        [(1, 321), (0, 0), (0, 0), (0, 0), (0, 0)]
    );
    f.cleanup().await;
}
