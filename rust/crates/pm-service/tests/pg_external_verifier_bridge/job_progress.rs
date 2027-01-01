use super::*;

#[tokio::test]
async fn live_phase_tracks_lease_and_requeue_then_stores_worker_measurements() {
    let Some(r) = rig().await else { return };
    let (id, _) = queued_proof(&r, "n").await;
    let s = McpService::new(
        r.repo.clone(),
        McpConfig::default().with_external_verifier(r.bridge.clone()),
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
        assert_eq!(read["result"]["compile_ms"], 54);
        assert_eq!(read["result"]["peak_rss_mb"], 4.0);
        times.push(read["elapsed_ms"].as_u64().unwrap());
    }
    assert_eq!(times[0], times[1]);
    assert_eq!(r.api.poll_calls.load(Ordering::SeqCst), 4);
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
