//! Use the real decomposition dispatcher, MCP job lookup and PostgreSQL
//! settlement. Only the remote verifier is simulated.
use super::*;

struct DraftPass {
    api: RecordingTrustedApi,
    during_poll: Option<Arc<tokio::sync::Barrier>>,
}

#[async_trait]
impl ExternalVerifierApi for DraftPass {
    fn trusted_scope(&self) -> Option<(&str, &str)> {
        self.api.trusted_scope()
    }

    async fn enqueue_trusted_lean(
        &self,
        payload: &VerifierLeanPayload,
    ) -> Result<String, DomainError> {
        self.api.enqueue_trusted_lean(payload).await
    }

    async fn enqueue_trusted_request(
        &self,
        _: &VerifierRequestEnvelope,
    ) -> Result<String, DomainError> {
        unreachable!()
    }

    async fn poll_trusted_status(
        &self,
        req: &VerifierRequestEnvelope,
    ) -> Result<TrustedJobStatus, DomainError> {
        if req.bench_id == "lean4-auto-close" {
            return Ok(TrustedJobStatus::DraftCompleted {
                outcome: "passed".into(),
                failure_class: None,
                detail: None,
                worker_id: None,
                peak_rss_mb: Some(1.0),
            });
        }
        let status = self.api.poll_trusted_status(req).await?;
        if let Some(gate) = &self.during_poll {
            gate.wait().await;
            gate.wait().await;
        }
        Ok(status)
    }
}

async fn stage_inline(r: &BridgeRig) -> String {
    r.task("t").await;
    r.open_node("t", "root").await;
    r.claim("root", "Ada:1", "Ada", T0, 3600.).await;
    let bridge = ExternalVerifierBridge::new(
        r.repo.clone(),
        Arc::new(DraftPass {
            api: r.api.clone(),
            during_poll: None,
        }),
    )
    .with_glue_inline_wait(Duration::ZERO);
    let mut config = McpConfig::default().with_external_verifier(Arc::new(bridge));
    config.native_decomposition = true;
    let svc = McpService::new(r.repo.clone(), config);
    let args = json!({
        "mode":"refinement", "node_id":"root", "agent_id":"Ada:1", "lease_epoch":1,
        "submission_id":"split", "glue_proof":"by trivial", "child_specs":[
            {"node_id":"easy","statement":"2 + 2 = 4"},
            {"node_id":"other","statement":"3 < 4"}
        ]
    });
    let reply = mcp_call_tool(
        &svc,
        &prover_session("Ada", "1"),
        "decompose_node",
        args,
        T0 + 1.,
    )
    .await;
    let jobs = r.repo.list_pending_external_jobs(2).await.unwrap();
    assert_eq!(jobs.len(), 1, "{reply}");
    assert!(
        jobs[0].verifier_request_id.starts_with("pminline-"),
        "{reply}"
    );
    assert_eq!(r.api.enqueue_count(), 3);
    jobs[0].job_id.clone()
}

async fn assert_terminal(r: &BridgeRig, id: &str, class: &str, retryable: bool) {
    let svc = r.mcp_service();
    let session = prover_session("Ada", "1");
    let calls = r.api.poll_calls.load(Ordering::SeqCst);
    for now in [T0 + 3., T0 + 40.] {
        let read = assert_tool_ok_json(
            &mcp_call_tool(
                &svc,
                &session,
                "get_verification_job",
                json!({"job_id":id}),
                now,
            )
            .await,
        );
        let result = &read["result"];
        assert_eq!(read["phase"], "failed", "{read}");
        assert_eq!(result["execution_class"], class);
        assert_eq!(result["retryable"], retryable);
        assert_eq!(result["ok"], false);
        assert_eq!(result["queue_wait_ms"], 21);
        assert_eq!(result["compile_ms"], 134);
        assert_eq!(result["peak_rss_mb"], 3.5);
        assert_eq!(result["memory_limit_mb"], 512.);
    }
    assert_eq!(r.api.poll_calls.load(Ordering::SeqCst), calls + 1);
    let untouched: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT FROM nodes WHERE node_id <> 'root'
                 OR status IN ('DECOMPOSED','VERIFIED') OR verified_body IS NOT NULL)
           AND NOT EXISTS (SELECT FROM submission_receipts)
           AND NOT EXISTS (SELECT FROM contribution_sessions WHERE outcome='VERIFIED')
           AND (SELECT count(*) FROM verifications WHERE ok=0 AND counts_toward_job_outcome=0)=1",
    )
    .fetch_one(r.pool.pool())
    .await
    .unwrap();
    assert!(untouched);
}

fn complete(r: &BridgeRig, passed: bool) {
    *r.api.poll_result.lock().unwrap() = TrustedJobStatus::Completed {
        outcome: if passed { "passed" } else { "failed" }.into(),
        trusted: true,
        verified: passed,
        failure_class: (!passed).then(|| "proof_rejected".into()),
        receipt_json: json!({"worker_id":"w-test-1","queue_wait_ms":21,"compile_ms":134,
            "peak_rss_kb":3584,"memory_limit_mb":512}),
    };
}

#[tokio::test]
async fn inline_success_cannot_commit_after_lease_loss_but_keeps_metrics() {
    let Some(mut r) = rig().await else { return };
    let id = stage_inline(&r).await;
    complete(&r, true);
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    r.bridge = Arc::new(ExternalVerifierBridge::new(
        r.repo.clone(),
        Arc::new(DraftPass {
            api: r.api.clone(),
            during_poll: Some(gate.clone()),
        }),
    ));
    // Expire the lease after the verifier has produced its formal pass,
    // while the Host is awaiting that reply. No wall-clock sleeps.
    let expire = async {
        gate.wait().await;
        let changed = sqlx::query("UPDATE nodes SET lease_expires_at=$1 WHERE node_id='root'")
            .bind(T0 + 2.)
            .execute(r.pool.pool())
            .await
            .unwrap();
        assert_eq!(changed.rows_affected(), 1);
        gate.wait().await;
    };
    tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(expire, assert_terminal(&r, &id, "LEASE_CONFLICT", false));
    })
    .await
    .unwrap();
    r.finish().await;
}

#[tokio::test]
async fn inline_failure_keeps_metrics_when_original_cannot_be_assembled_or_enqueued() {
    for rejected in [false, true] {
        let Some(r) = rig().await else { return };
        let id = stage_inline(&r).await;
        complete(&r, false);
        if rejected {
            r.api.reject_enqueue.store(true, Ordering::SeqCst);
        } else {
            // The original now requires an import no longer allowed by the project.
            sqlx::raw_sql(
                r#"UPDATE nodes SET imports='["Init"]';
                UPDATE tasks SET imports='["Init"]', allowed_imports='["Init"]'"#,
            )
            .execute(r.pool.pool())
            .await
            .unwrap();
        }
        assert_terminal(&r, &id, "ENV_FAULT", true).await;
        r.finish().await;
    }
}

#[tokio::test]
async fn corrupt_inline_plan_preserves_observations_without_trusting_the_pass() {
    let Some(r) = rig().await else { return };
    let id = stage_inline(&r).await;
    complete(&r, true);
    sqlx::query("UPDATE external_verification_jobs SET payload_json='{}' WHERE job_id=$1")
        .bind(&id)
        .execute(r.pool.pool())
        .await
        .unwrap();
    assert_terminal(&r, &id, "CORRUPT_PAYLOAD", false).await;
    r.finish().await;
}

#[tokio::test]
async fn fallback_job_does_not_inherit_a_different_requests_measurements() {
    let Some(r) = rig().await else { return };
    let id = stage_inline(&r).await;
    complete(&r, false);
    let pending = r.bridge.poll_mcp_job(&id, T0 + 3.).await.unwrap().unwrap();
    assert!(pending.pending && pending.result_json.is_none());
    let replacement = r.repo.get_external_job(&id).await.unwrap().unwrap();
    assert!(replacement.verifier_request_id.starts_with("pmjob-"));
    r.api.set_completed("failed", false, Some("proof_rejected"));
    let result = r
        .mcp_service()
        .get_verification_job_http(&prover_session("Ada", "1"), &id, T0 + 4.)
        .await
        .unwrap();
    assert_eq!(result["phase"], "failed");
    assert_eq!(result["result"]["execution_class"], "PROOF_REJECTED");
    for field in [
        "queue_wait_ms",
        "compile_ms",
        "peak_rss_mb",
        "memory_limit_mb",
    ] {
        assert!(result["result"][field].is_null());
    }
    r.finish().await;
}
