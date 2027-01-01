use super::*;

/// Verifier and PMEV may report the first queue wait on a live lease.
/// Keep the existing recording API for request binding and terminal reads.
struct LiveWait(RecordingTrustedApi);

#[async_trait]
impl ExternalVerifierApi for LiveWait {
    fn trusted_scope(&self) -> Option<(&str, &str)> {
        self.0.trusted_scope()
    }

    async fn enqueue_trusted_lean(&self, _: &VerifierLeanPayload) -> Result<String, DomainError> {
        unreachable!("readback must not resubmit a job")
    }

    async fn enqueue_trusted_request(
        &self,
        _: &VerifierRequestEnvelope,
    ) -> Result<String, DomainError> {
        unreachable!("readback must not resubmit a job")
    }

    async fn poll_trusted_status(
        &self,
        req: &VerifierRequestEnvelope,
    ) -> Result<TrustedJobStatus, DomainError> {
        self.0.poll_trusted_status(req).await
    }

    async fn observe_trusted_status(
        &self,
        req: &VerifierRequestEnvelope,
        preserve: bool,
    ) -> Result<(TrustedJobStatus, pm_domain::VerificationMetrics), DomainError> {
        let (status, mut metrics) = self.0.observe_trusted_status(req, preserve).await?;
        if matches!(&status, TrustedJobStatus::Pending { state } if state == "leased") {
            metrics.queue_wait_ms = Some(23);
        }
        Ok((status, metrics))
    }
}

#[tokio::test]
async fn live_phase_tracks_lease_and_requeue_then_stores_worker_measurements() {
    let Some(r) = rig().await else { return };
    let (id, _) = queued_proof(&r, "n").await;
    let bridge = ExternalVerifierBridge::new(r.repo.clone(), Arc::new(LiveWait(r.api.clone())));
    let s = McpService::new(
        r.repo.clone(),
        McpConfig::default().with_external_verifier(Arc::new(bridge)),
    );
    let session = prover_session("Ada", "1");
    for (state, phase) in [
        ("queued", "queued"),
        ("leased", "running"),
        ("queued", "queued"),
    ] {
        *r.api.poll_result.lock().unwrap() = TrustedJobStatus::Pending {
            state: state.into(),
        };
        let read = assert_tool_ok_json(
            &mcp_call_tool(
                &s,
                &session,
                "get_verification_job",
                json!({"job_id":id}),
                T0 + 4.,
            )
            .await,
        );
        assert_eq!(read["status"], "QUEUED");
        assert_eq!(read["pending"], true);
        assert_eq!(read["remote_state"], state);
        assert_eq!(read["phase"], phase);
        assert_eq!(
            read["queue_wait_ms"].as_u64(),
            (state == "leased").then_some(23)
        );
        assert!(read.get("compile_ms").is_none());
        assert!(read["elapsed_ms"].as_u64().unwrap() > 0);
        assert!(read["result"].is_null());
    }

    *r.api.poll_result.lock().unwrap() = TrustedJobStatus::Completed {
        outcome: "passed".into(),
        trusted: true,
        verified: true,
        failure_class: None,
        receipt_json: json!({"worker_id":"w-test-1", "peak_rss_kb":4096, "queue_wait_ms":23, "compile_ms":54}),
    };
    let mut times = Vec::new();
    for now in [T0 + 8., T0 + 120.] {
        let read = assert_tool_ok_json(
            &mcp_call_tool(
                &s,
                &session,
                "get_verification_job",
                json!({"job_id":id}),
                now,
            )
            .await,
        );
        assert_eq!(read["status"], "DONE");
        assert_eq!(read["phase"], "succeeded");
        assert_eq!(read["pending"], false);
        assert_eq!(read["result"]["queue_wait_ms"], 23);
        assert_eq!(read["queue_wait_ms"], 23);
        assert_eq!(read["result"]["compile_ms"], 54);
        assert_eq!(read["result"]["peak_rss_mb"], 4.0);
        times.push(read["elapsed_ms"].as_u64().unwrap());
    }
    assert_eq!(times[0], times[1]);
    assert_eq!(r.api.poll_calls.load(Ordering::SeqCst), 4);
    let counters: (i32, i64) = sqlx::query_as(
        "SELECT verify_calls, compile_ms FROM contribution_sessions WHERE node_id = 'n'",
    )
    .fetch_one(r.pool.pool())
    .await
    .unwrap();
    assert_eq!(counters, (1, 54));
    r.finish().await;
}

#[tokio::test]
async fn timeout_pressure_augments_instead_of_overriding_the_error() {
    let Some(r) = rig().await else { return };
    let (id, _) = queued_proof(&r, "timeout").await;
    let s = McpService::new(
        r.repo.clone(),
        McpConfig::default().with_external_verifier(r.bridge.clone()),
    );
    *r.api.poll_result.lock().unwrap() = TrustedJobStatus::Completed {
        outcome: "infra_fault".into(),
        trusted: false,
        verified: false,
        failure_class: Some("timeout".into()),
        receipt_json: json!({"worker_id":"w-test-1", "memory_limit_mb":8192, "peak_rss_mb":8000, "elapsed_ms":545000}),
    };
    let read = assert_tool_ok_json(
        &mcp_call_tool(
            &s,
            &prover_session("Ada", "1"),
            "get_verification_job",
            json!({"job_id":id}),
            T0 + 600.,
        )
        .await,
    );
    assert_eq!(read["phase"], "failed");
    assert_eq!(read["result"]["error_code"], "TRANSPORT_TIMEOUT");
    assert_eq!(read["result"]["memory_signal"], "OOM_NEAR_LIMIT");
    assert!(read["result"]["compile_ms"].is_null());
    assert!(read["result"]["queue_wait_ms"].is_null());
    r.finish().await;
}
