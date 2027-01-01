#[tokio::test]
async fn four_slots_two_releases_expiry_takeover_reaper_and_offline_success() {
    let Some(r) = rig().await else { return };
    r.task("t").await;
    let s = service(&r, true);
    let views = ProverInstanceService::new(r.repo.clone(), 4);
    sqlx::query(
        "INSERT INTO prover_instances(member_id,slot,agent_id)
        SELECT 'Ada',i,'Ada:'||i FROM generate_series(1,5) i",
    )
    .execute(r.pool.pool())
    .await
    .unwrap();
    for slot in 1..=7 {
        let id = slot.to_string();
        r.open_node("t", &id).await;
        if slot <= 4 {
            let mut req = claim(&id, "Ada", &id, T0);
            req.claim_token_id = Some(format!("pat-{slot}"));
            if slot <= 2 {
                req.lease_ttl_seconds = 60.;
                req.initial_activity_ttl_seconds = 60.;
            }
            r.repo.claim_node(&req, &|_| true).await.unwrap();
        }
    }
    let (a, b) = tokio::join!(final_job(&s, "1", "1"), final_job(&s, "2", "2"));
    let mut human = prover_session("Ada", "5");
    human.auth.agent_id = None;
    let full = mcp_call_tool(
        &s,
        &human,
        "claim_node",
        json!({"node_id":"7","agent_id":"Ada:5"}),
        T0 + 2.,
    )
    .await;
    let error: Value = serde_json::from_str(&assert_tool_error_text(&full)).unwrap();
    assert_eq!(error["verifying_jobs"].as_array().unwrap().len(), 2);
    assert_eq!(error["verifying_jobs"][0]["can_release_after_submit"], true);
    let now = T0 + 2000.;
    assert_eq!(
        r.repo.reclaim_if_leader(now).await.unwrap().expired_nodes,
        0
    );
    let snapshot = views.snapshot("Ada", false, now).await.unwrap();
    assert_eq!(
        (
            snapshot.active_leases,
            snapshot.solving_count,
            snapshot.verifying_count,
            snapshot.remaining_leases
        ),
        (4, 2, 2, 0)
    );
    for (job, slot) in [(&a, "1"), (&b, "2")] {
        let id = job["job_id"].as_str().unwrap();
        assert_eq!(job["can_release_after_submit"], true);
        assert_eq!(job["quota_occupied"], true);
        assert_eq!(job["release_action"]["arguments"], release(id));
        assert_locked(&r, slot, now).await;
        assert!(
            matches!(r.repo.claim_node(&claim("7","Ada",slot,now),&|_|true).await,Err(DataError::Conflict(m)) if m.starts_with("INSTANCE_BUSY"))
        );
        for wrong in [prover_session("Bob", slot), prover_session("Ada", "3")] {
            let result = mcp_call_tool(&s, &wrong, "manage_lease", release(id), now).await;
            assert_eq!(result["error"]["code"], -32003);
        }
        let ada = prover_session("Ada", slot);
        let (one, two) = tokio::join!(
            mcp_call_tool(&s, &ada, "manage_lease", release(id), now),
            mcp_call_tool(&s, &ada, "manage_lease", release(id), now + 1.)
        );
        let released = assert_tool_ok_json(&one);
        assert_eq!(released, assert_tool_ok_json(&two));
        assert_eq!(released["quota_occupied"], false);
        assert_eq!(released["verification_locked"], true);
        assert_eq!(released["quota_released_early"], true);
        let read = assert_tool_ok_json(
            &mcp_call_tool(
                &s,
                &ada,
                "get_verification_job",
                json!({"job_id":id}),
                now + 2.,
            )
            .await,
        );
        assert_eq!(read["can_release_after_submit"], false);
        assert_eq!(read["quota_occupied"], false);
        assert_locked(&r, slot, now + 3.).await;
    }
    let free = views.snapshot("Ada", true, now + 4.).await.unwrap();
    assert_eq!(
        (
            free.active_leases,
            free.verifying_count,
            free.remaining_leases
        ),
        (2, 2, 2)
    );
    let work = free.work.unwrap();
    assert_eq!(work.len(), 4);
    let first = work
        .iter()
        .find(|w| w.claim_token_id.as_deref() == Some("pat-1"))
        .unwrap();
    assert_eq!(first.phase, pm_domain::WorkPhase::Verifying);
    assert!(!first.quota_occupied);
    assert_eq!(first.expires_at, None);
    assert_ne!(first.agent_ref.as_deref(), Some("Ada:1"));
    assert!(views
        .snapshot("Bob", true, now + 4.)
        .await
        .unwrap()
        .work
        .unwrap()
        .is_empty());
    assert!(free.agents[..2].iter().all(|a| a.node_id.is_none()));
    let (x, y, z) = (
        claim("5", "Ada", "1", now + 5.),
        claim("6", "Ada", "2", now + 5.),
        claim("7", "Ada", "5", now + 5.),
    );
    let (one, two) = tokio::join!(
        r.repo.claim_node(&x, &|_| true),
        r.repo.claim_node(&y, &|_| true)
    );
    one.unwrap();
    two.unwrap();
    assert!(
        matches!(r.repo.claim_node(&z,&|_|true).await,Err(DataError::Conflict(m)) if m.starts_with("LEASE_LIMIT_REACHED"))
    );
    r.api.set_completed("passed", true, None);
    let restarted =
        ExternalVerifierBridge::new(PgRepositories::new(r.pool.clone()), Arc::new(r.api.clone()));
    assert_eq!(restarted.reconcile_pending_mcp_jobs(now + 10.).await, 2);
    assert_eq!(restarted.reconcile_pending_mcp_jobs(now + 11.).await, 0);
    let verified:i64=sqlx::query_scalar("SELECT count(*) FROM nodes n JOIN contribution_sessions s USING(node_id,lease_epoch)
        WHERE n.status='VERIFIED' AND n.contributor=s.agent_id AND s.member_key='Ada' AND s.outcome='VERIFIED'").fetch_one(r.pool.pool()).await.unwrap();
    assert_eq!(verified, 2);
    let after = views.snapshot("Ada", true, now + 12.).await.unwrap();
    assert_eq!(
        (
            after.active_leases,
            after.verifying_count,
            after.remaining_leases
        ),
        (4, 0, 0)
    );
    let history = after.work.unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|w| w.phase == pm_domain::WorkPhase::Verified)
            .count(),
        2
    );
    // Slot 1 was reused for another node without a PAT. Its old token must not follow it.
    assert!(history.iter().any(|w| w.agent_ref == first.agent_ref
        && w.phase == pm_domain::WorkPhase::Solving
        && w.claim_token_id.is_none()));
    assert!(r
        .repo
        .claim_node(&claim("1", "Bob", "1", now + 12.), &|_| true)
        .await
        .is_err());
    r.finish().await;
}
