use super::*;

#[tokio::test]
async fn environment_and_transport_faults_waive_final_proof_reclaim_cooldown() {
    let Some(f) = queue_cas_fixture("pm_fault_cooldown", 4).await else {
        return;
    };
    let repo = f.repo.clone().with_lease_reclaim_cooldown(300);
    let t0 = 1_700_000_000.;
    f.insert_task("t").await;
    for (i, (class, failure, code, waived)) in [
        ("ENV_FAULT", None, None, true),
        ("ENV_FAULT", Some("environment"), None, true),
        ("TRANSPORT", Some("timeout"), None, true),
        ("ENV_FAULT", Some("invalid_input"), None, false),
        ("ENV_FAULT", None, Some("INVALID_INPUT"), false),
        ("RESOURCE_LIMIT", Some("resource_limit"), None, false),
        ("PROOF_REJECTED", Some("proof_rejected"), None, false),
        ("LEASE_CONFLICT", None, None, false),
        ("UNKNOWN", None, None, false),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("n-{i}");
        f.insert_open_node("t", &id).await;
        let first = f.claim(&id, "Ada:1", "Ada", t0).await;
        let job = external_reserve_req(
            "submit_proof",
            &format!("vj_{i:032x}"),
            &id,
            "t",
            "Ada:1",
            "Ada",
            first.lease_epoch,
            first.version,
            &format!("final-{i}"),
            t0 + 1.,
        );
        assert!(repo.reserve_external_job(&job).await.unwrap().inserted);
        let result = serde_json::json!({
            "ok": false,
            "execution_class": class,
            "failure_class": failure,
            "error_code": code,
            "compiler_checked": class == "PROOF_REJECTED",
            "retryable": matches!(class, "ENV_FAULT" | "RESOURCE_LIMIT" | "TRANSPORT"),
        });
        let settled = repo
            .complete_external_job(
                &job.job_id,
                &job.verifier_request_json,
                &result.to_string(),
                false,
                t0 + 2.,
            )
            .await
            .unwrap()
            .unwrap();
        assert!(!settled.pending);
        let (released, outcome, ended): (Option<f64>, String, f64) = sqlx::query_as(
            "SELECT n.lease_released_at, s.outcome, s.ended_at
             FROM nodes n JOIN contribution_sessions s USING(node_id, lease_epoch)
             WHERE n.node_id = $1 AND n.status = 'OPEN' AND n.lease_member_key = 'Ada'",
        )
        .bind(&id)
        .fetch_one(f.pool.pool())
        .await
        .unwrap();
        assert_eq!(ended, settled.updated_at);
        assert_eq!(released, (!waived).then_some(ended), "{class}");
        assert_eq!(
            outcome,
            if class == "PROOF_REJECTED" {
                "FAILED"
            } else {
                "RELEASED"
            }
        );

        let targeted = ClaimNodeRequest {
            node_id: id.clone(),
            agent_id: "Ada:2".into(),
            member_key: "Ada".into(),
            model_id: "test-model".into(),
            model_family: "test".into(),
            harness: "cli".into(),
            harness_version: "1".into(),
            lease_ttl_seconds: 600.,
            initial_activity_ttl_seconds: 600.,
            now: ended + 1.,
            ..Default::default()
        };
        let auto = ClaimNextNodeRequest {
            candidates: vec![pm_domain::ClaimCandidate {
                node_id: id.clone(),
                version: first.version,
            }],
            agent_id: targeted.agent_id.clone(),
            member_key: targeted.member_key.clone(),
            model_id: targeted.model_id.clone(),
            model_family: targeted.model_family.clone(),
            harness: targeted.harness.clone(),
            harness_version: targeted.harness_version.clone(),
            lease_ttl_seconds: 600.,
            initial_activity_ttl_seconds: 600.,
            now: targeted.now,
            ..Default::default()
        };
        if waived {
            let next = if class == "TRANSPORT" {
                repo.claim_next_node(&auto).await.unwrap().unwrap()
            } else {
                repo.claim_node(&targeted, &|_| false).await.unwrap()
            };
            assert_eq!(next.lease_epoch, first.lease_epoch + 1);
        } else {
            assert_eq!(
                repo.claim_node(&targeted, &|_| false).await.unwrap_err(),
                DataError::ReclaimCooldown(299)
            );
            assert_eq!(
                repo.claim_next_node(&auto).await.unwrap_err(),
                DataError::ReclaimCooldown(299)
            );
        }
    }
    f.cleanup().await;
}
