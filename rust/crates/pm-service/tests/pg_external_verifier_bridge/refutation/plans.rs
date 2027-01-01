//! A missing status must neither delete worker inputs nor refund a live check.
use super::*;

// Simulate a verifier reporting 404. The HTTP client's destructive poll
// removes a plan on 404, so reject that path even if the job stays pending.
struct Missing {
    request_id: String,
}

#[async_trait]
impl ExternalVerifierApi for Missing {
    fn trusted_scope(&self) -> Option<(&str, &str)> {
        Some(("lean4:l1", "env-test-1"))
    }

    async fn enqueue_trusted_lean(&self, _: &VerifierLeanPayload) -> Result<String, DomainError> {
        unreachable!()
    }

    async fn enqueue_trusted_request(
        &self,
        _: &VerifierRequestEnvelope,
    ) -> Result<String, DomainError> {
        unreachable!()
    }

    async fn poll_trusted_status(
        &self,
        _: &VerifierRequestEnvelope,
    ) -> Result<TrustedJobStatus, DomainError> {
        panic!("destructive poll for a pending refutation")
    }

    async fn probe_trusted_status(
        &self,
        request: &VerifierRequestEnvelope,
    ) -> Result<TrustedJobStatus, DomainError> {
        assert_eq!(request.request_id, self.request_id);
        Err(DomainError::NotFound(self.request_id.clone()))
    }
}

// Exercise the real hard-age scan. A plan beyond 24h skips status lookup,
// so this test needs neither a listener nor a worker.
fn aged_plan(r: &BridgeRig) -> (ExternalVerifierBridge<PgRepositories>, std::path::PathBuf) {
    use pm_service::verifier::{
        ExternalVerifierConfig, HttpExternalVerifier, SameHostPlanConfig, TrustedVerifierConfig,
    };
    use sha2::{Digest, Sha256};
    use std::{fs, time::SystemTime};
    let request = r.api.enqueued.lock().unwrap()[0].request.clone();
    let dir = std::env::temp_dir().join(format!("pm-refutation-{}", request.request_id));
    fs::create_dir(&dir).unwrap();
    let plan = dir.join(format!(
        "{:x}.json",
        Sha256::digest(request.request_id.as_bytes())
    ));
    let file = fs::File::create(&plan).unwrap();
    serde_json::to_writer(&file, &json!({"request": request})).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(90_000))
        .unwrap();
    let verifier = HttpExternalVerifier::new(ExternalVerifierConfig {
        reconcile_interval: Duration::from_secs(1),
        trusted: Some(TrustedVerifierConfig {
            url: String::new(),
            submit_token: String::new(),
            receipt_key: String::new(),
            fallback_receipt_keys: vec![],
            pmev_receipt_keys: vec![],
            worker_id: "test".into(),
            capability: "lean4:l1".into(),
            environment_id: "env-test-1".into(),
            required_modules: BTreeSet::new(),
            same_host_plans: Some(SameHostPlanConfig {
                lean: dir.join("lean"),
                lake: None,
                directory: dir.join("project"),
                plans_dir: dir,
                revision: "1".repeat(40),
                toolchain: "leanprover/lean4:v4.36.0".into(),
                manifest_sha256: "2".repeat(64),
                timeout_secs: 60,
                memory_mb: 1024,
            }),
        }),
    })
    .unwrap();
    (
        ExternalVerifierBridge::new(r.repo.clone(), Arc::new(verifier)),
        plan,
    )
}

fn missing(r: &BridgeRig) -> ExternalVerifierBridge<PgRepositories> {
    let request_id = r.api.enqueued.lock().unwrap()[0].request.request_id.clone();
    ExternalVerifierBridge::new(r.repo.clone(), Arc::new(Missing { request_id }))
}

#[tokio::test]
async fn lost_ack_and_missing_status_preserve_the_plan_until_a_trusted_pass() {
    let Some(r) = rig().await else { return };
    let args = setup(&r).await;
    r.api.lost_ack.store(true, Ordering::SeqCst);
    let reply = mcp_call_tool(
        &r.mcp_service(),
        &prover_session("Ada", "1"),
        "submit_proof",
        args,
        T0 + 1.,
    )
    .await;
    assert_eq!(reply["result"]["isError"], true);
    let job = r
        .repo
        .list_pending_external_jobs(1)
        .await
        .unwrap()
        .remove(0);
    assert!(job.verifier_request_id.starts_with("pending-"));
    let absent = missing(&r);
    let (gc, plan) = aged_plan(&r);
    assert_eq!(gc.sweep_stale_same_host_plans(Duration::ZERO).await, 0);
    assert!(plan.is_file());
    assert_eq!(absent.reconcile_pending_mcp_jobs(T0 + 60.).await, 0);
    assert_eq!(r.verify_attempts_used("n").await, 1);
    r.api.lost_ack.store(false, Ordering::SeqCst);
    let id = &job.job_id;
    assert!(
        r.bridge
            .poll_mcp_job(id, T0 + 65.)
            .await
            .unwrap()
            .unwrap()
            .pending
    );
    assert_eq!(gc.sweep_stale_same_host_plans(Duration::ZERO).await, 0);
    assert!(plan.is_file());
    // A stale pre-ACK probe cannot advance the new confirmation window.
    r.repo
        .reconcile_unconfirmed_proof(&job, "{}", T0 + 66.)
        .await
        .unwrap();
    let probes: i32 = sqlx::query_scalar(
        "SELECT unconfirmed_probes FROM external_verification_jobs WHERE job_id = $1",
    )
    .bind(id)
    .fetch_one(r.pool.pool())
    .await
    .unwrap();
    assert_eq!(probes, 0);
    r.api.set_completed("passed", true, None);
    let done = r.bridge.poll_mcp_job(id, T0 + 70.).await.unwrap().unwrap();
    let result: Value = serde_json::from_str(done.result_json.as_deref().unwrap()).unwrap();
    assert_eq!(result["refutation"]["assessment"], "confirmed");
    assert_eq!(gc.sweep_stale_same_host_plans(Duration::ZERO).await, 1);
    assert!(!plan.exists());
    std::fs::remove_dir(plan.parent().unwrap()).unwrap();
    assert_eq!(r.verify_attempts_used("n").await, 1);
    r.finish().await;
}

#[tokio::test]
async fn sustained_missing_status_refunds_only_once_and_only_the_original_epoch() {
    for new_epoch in [false, true] {
        let Some(r) = rig_with_connections(2).await else {
            return;
        };
        let args = setup(&r).await;
        let job = submit(&r, args).await;
        let id = job["job_id"].as_str().unwrap();
        // Keep one unrelated charge to make a double refund observable.
        sqlx::query("UPDATE nodes SET verify_attempts_used = 2 WHERE node_id = 'n'")
            .execute(r.pool.pool())
            .await
            .unwrap();
        let absent = missing(&r);
        assert_eq!(absent.reconcile_pending_mcp_jobs(T0 + 60.).await, 0);
        assert_eq!(absent.reconcile_pending_mcp_jobs(T0 + 61.).await, 0);
        // A confirmed queue status resets both count and time. Node changes
        // must not turn a single later miss into a terminal result either.
        assert_eq!(r.bridge.reconcile_pending_mcp_jobs(T0 + 70.).await, 0);
        if new_epoch {
            sqlx::query("UPDATE nodes SET lease_epoch = lease_epoch + 1 WHERE node_id = 'n'")
                .execute(r.pool.pool())
                .await
                .unwrap();
        }
        assert_eq!(absent.reconcile_pending_mcp_jobs(T0 + 3700.).await, 0);
        if new_epoch {
            // Two misses are insufficient even after an hour.
            assert_eq!(absent.reconcile_pending_mcp_jobs(T0 + 7301.).await, 0);
        } else {
            // Three misses over less than an hour are insufficient too.
            assert_eq!(absent.reconcile_pending_mcp_jobs(T0 + 3701.).await, 0);
            assert_eq!(absent.reconcile_pending_mcp_jobs(T0 + 7299.).await, 0);
        }
        assert_eq!(r.verify_attempts_used("n").await, 2);
        let poll = || absent.poll_mcp_job(id, T0 + 7302.);
        let (first, second) = tokio::join!(poll(), poll());
        let done = first.unwrap().unwrap();
        assert!(!done.pending);
        assert_eq!(second.unwrap().unwrap(), done);
        let result: Value = serde_json::from_str(done.result_json.as_deref().unwrap()).unwrap();
        assert_eq!(result["execution_class"], "ENV_FAULT");
        assert_eq!(result["retryable"], true);
        assert!(r.repo.pending_proof_job_ids().await.unwrap().is_empty());
        r.api.set_completed("passed", true, None);
        assert_eq!(
            r.bridge
                .poll_mcp_job(id, T0 + 7303.)
                .await
                .unwrap()
                .unwrap(),
            done
        );
        assert_eq!(r.verify_attempts_used("n").await, 1 + i32::from(new_epoch));
        r.finish().await;
    }
}
