// Only the external verdicts are simulated. The bridge selects and inlines
// "easy", assembles the remaining obligation and settles the job in PostgreSQL.
struct Verifier;

#[async_trait]
impl ExternalVerifierApi for Verifier {
    fn trusted_scope(&self) -> Option<(&str, &str)> {
        Some(("lean4:l1", "lean436"))
    }

    async fn enqueue_trusted_lean(
        &self,
        payload: &VerifierLeanPayload,
    ) -> Result<String, DomainError> {
        Ok(payload.request.request_id.clone())
    }

    async fn enqueue_trusted_request(
        &self,
        _: &VerifierRequestEnvelope,
    ) -> Result<String, DomainError> {
        unreachable!("only Lean jobs are expected")
    }

    async fn poll_trusted_status(
        &self,
        req: &VerifierRequestEnvelope,
    ) -> Result<TrustedJobStatus, DomainError> {
        if req.capability == "lean4:l1-draft" {
            return Ok(TrustedJobStatus::DraftCompleted {
                outcome: if req.work_id == "easy" {
                    "passed"
                } else {
                    "failed"
                }
                .into(),
                failure_class: None,
                detail: None,
                worker_id: None,
                peak_rss_mb: None,
            });
        }
        Ok(TrustedJobStatus::Completed {
            outcome: "passed".into(),
            verified: true,
            trusted: true,
            failure_class: None,
            receipt_json: json!({}),
        })
    }
}

async fn decompose_reply(repo: &PgRepositories, mut args: Value, now: f64) -> Value {
    let bridge = ExternalVerifierBridge::new(repo.clone(), Arc::new(Verifier));
    let mut config = McpConfig::default().with_external_verifier(Arc::new(bridge));
    config.native_decomposition = true;
    let service = McpService::new(repo.clone(), config);
    let session = McpSession::from_auth(AuthContext {
        member_id: Some("Ada".into()),
        primary_role: Some("prover".into()),
        roles: ["prover".into()].into(),
        ..Default::default()
    });
    args["node_id"] = json!("root");
    args["agent_id"] = json!("Ada:1");
    args["lease_epoch"] = json!(1);
    args["submission_id"] = json!("split");
    let call = json!({
        "jsonrpc":"2.0", "id":1, "method":"tools/call",
        "params":{"name":"decompose_node", "arguments":args}
    });
    let McpOutcome::Reply(reply) = service.dispatch(&session, &call, now).await else {
        panic!("expected MCP reply")
    };
    reply
}

async fn decompose(repo: &PgRepositories, args: Value, now: f64) -> CommitDecompositionOutcome {
    let reply = decompose_reply(repo, args, now).await;
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn both_split_modes_guard_before_reservation_and_reread_policy_at_commit() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let baseline = refinement(START + 2.);
    sqlx::query("UPDATE nodes SET difficulty='chore' WHERE node_id='root'").execute(f.pool.pool()).await.unwrap();
    f.repo.preflight_split("t", &baseline).await.unwrap();
    sqlx::query("INSERT INTO runtime_settings VALUES ('split_observe_enabled:t','true',1),('split_topology_enabled:other','true',1)").execute(f.pool.pool()).await.unwrap();
    f.repo.preflight_split("t", &baseline).await.unwrap();
    sqlx::query("INSERT INTO runtime_settings VALUES ('split_topology_enabled','true',1),('split_topology_enabled:t','false',1)").execute(f.pool.pool()).await.unwrap();
    f.repo.preflight_split("t", &baseline).await.unwrap();
    sqlx::query("UPDATE runtime_settings SET value='true' WHERE name='split_topology_enabled:t'").execute(f.pool.pool()).await.unwrap();
    assert!(f.repo.preflight_split("t", &baseline).await.unwrap_err().to_string().contains("REFLECTOR_CHORE"));
    sqlx::query("UPDATE nodes SET difficulty='normal' WHERE node_id='root'").execute(f.pool.pool()).await.unwrap();
    let args = json!({
        "mode":"refinement","glue_proof":"by decide",
        "child_specs":[{"node_id":"left","statement":"0 < 1"},{"node_id":"right","statement":"3 < 5"}]
    });
    let rejected = |input: Value, code: &'static str| {
        let f = &f;
        async move {
            let reply = decompose_reply(&f.repo, input, START + 1.).await;
            assert_eq!(reply["result"]["isError"], true, "{reply}");
            let data: Value =
                serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(data["code"], code, "{reply}");
            let jobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM external_verification_jobs")
                .fetch_one(f.pool.pool())
                .await
                .unwrap();
            assert_eq!(jobs, 0);
        }
    };
    rejected(
        json!({"mode":"skeleton","skeleton_proof":"by\n  have h : 3 < 5 := by sorry\n  decide"}),
        "REFLECTOR_FANOUT",
    )
    .await;
    let mut wide = args.clone();
    wide["shared_child_ids"] = json!(["a", "b", "c", "d", "e", "f", "g"]);
    rejected(wide, "REFLECTOR_FANOUT").await;
    let mut residual = args.clone();
    residual["child_specs"][1]["statement"] = json!("(h : 0 < 1) → 2 + 2 = 4");
    rejected(residual, "REFLECTOR_RESIDUAL_GOAL").await;
    for (set, code) in [
        (
            "UPDATE nodes SET difficulty='chore' WHERE node_id='root'",
            "REFLECTOR_CHORE",
        ),
        (
            "UPDATE nodes SET difficulty='normal',dispatch_paused=1 WHERE node_id='root'",
            "REFLECTOR_PAUSED",
        ),
    ] {
        sqlx::query(set).execute(f.pool.pool()).await.unwrap();
        rejected(args.clone(), code).await;
    }
    sqlx::raw_sql(
        r#"UPDATE nodes SET dispatch_paused=0 WHERE node_id='root';
      INSERT INTO runtime_settings VALUES ('split_policy','{"max_depth":0}',1)"#,
    )
    .execute(f.pool.pool())
    .await
    .unwrap();
    rejected(args, "REFLECTOR_DEPTH").await;
    sqlx::query(r#"INSERT INTO runtime_settings VALUES ('split_policy:t','{"max_depth":1}',1)"#)
        .execute(f.pool.pool())
        .await
        .unwrap();
    let req = refinement(START + 2.);
    f.repo.preflight_split("t", &req).await.unwrap();
    sqlx::query("DELETE FROM runtime_settings WHERE name='split_policy:t'")
        .execute(f.pool.pool())
        .await
        .unwrap();
    let err = f.repo.commit_decomposition(&req).await.unwrap_err();
    assert!(err.to_string().contains("REFLECTOR_DEPTH"), "{err}");
    f.finish().await;
}

#[tokio::test]
async fn draft_auto_close_clears_absorbed_keep_or_preserves_the_survivors_clock() {
    for keep in ["easy", "child"] {
        let Some(f) = Fixture::new().await else {
            return;
        };
        f.request_parent().await;
        let args = json!({
            "mode":"refinement", "glue_proof":"by decide", "keep_child_id":keep,
            "child_specs":[
                {"node_id":"easy","statement":"True ∧ True"},
                {"node_id":"child","statement":"∀ a b : Nat, a * b = b * a"}
            ]
        });
        let result = decompose(&f.repo, args, REQUEST + 1.).await;
        assert_eq!(result.children.len(), 1);
        assert_eq!(result.children[0].node_id, "child");
        let (absent, sessions, receipt): (bool, i64, Option<String>) = sqlx::query_as(
            "SELECT NOT EXISTS (SELECT 1 FROM nodes WHERE node_id='easy'),
                    (SELECT count(*) FROM contribution_sessions WHERE node_id <> 'root'),
                    kept_node_id FROM submission_receipts WHERE node_id='root'",
        )
        .fetch_one(f.pool.pool())
        .await
        .unwrap();
        assert!(absent);
        if keep == "easy" {
            assert!(result.kept_claim.is_none());
            assert_eq!((sessions, receipt), (0, None));
            let open: bool = sqlx::query_scalar(
                "SELECT status='OPEN' AND claimed_by IS NULL AND lease_started_at IS NULL
                 AND lease_epoch=0 FROM nodes WHERE node_id='child'",
            )
            .fetch_one(f.pool.pool())
            .await
            .unwrap();
            assert!(open);
        } else {
            assert_eq!(result.kept_claim.unwrap().node_id, "child");
            assert_eq!((sessions, receipt), (1, Some("child".into())));
            f.assert_kept("child", "Ada:1", Some(START)).await;
        }
        f.assert_request("PENDING").await;
        f.finish().await;
    }
}

#[tokio::test]
async fn multiple_unresolved_obligations_start_a_fresh_hold() {
    for new_sibling in [true, false] {
        let Some(f) = Fixture::new().await else {
            return;
        };
        f.request_parent().await;
        let mut split = refinement(REQUEST + 1.);
        if new_sibling {
            split.shared_child_ids.clear();
            split.children.push(ChildNodeSpec {
                node_id: "other".into(),
                statement: "3 < 4".into(),
                difficulty: "normal".into(),
                ..Default::default()
            });
        } else {
            sqlx::query("UPDATE nodes SET status='OPEN' WHERE node_id='shared'")
                .execute(f.pool.pool())
                .await
                .unwrap();
        }
        f.repo.commit_decomposition(&split).await.unwrap();
        f.assert_kept("child", "Ada:1", None).await;
        let err = f
            .repo
            .request_preemption(&request("child", TRANSFER), &|_| false)
            .await
            .unwrap_err();
        assert!(matches!(err, DataError::Conflict(msg) if msg.contains("threshold")));
        f.finish().await;
    }
}

#[tokio::test]
async fn first_proof_validation_precedes_enqueue_and_draft_hit_cannot_discard_required_lease() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    sqlx::query("INSERT INTO runtime_settings VALUES ('split_first_proof_enabled:t','true',1)").execute(f.pool.pool()).await.unwrap();
    sqlx::query("UPDATE tasks SET owner_planner='Lead' WHERE task_id='t'")
        .execute(f.pool.pool())
        .await
        .unwrap();
    let mut split = json!({
        "mode":"refinement", "glue_proof":"by decide",
        "child_specs":[
            {"node_id":"easy","statement":"True ∧ True"},
            {"node_id":"child","statement":"∀ a b : Nat, a * b = b * a"}
        ]
    });
    let skeleton = json!({
        "mode":"skeleton", "keep_hole":"h", "default_difficulty":"chore",
        "skeleton_proof":"by\n  have h : (4 = 2 + 2) ∧ True := by sorry\n  exact h.1.symm"
    });
    for invalid in [split.clone(), skeleton] {
        let reply = decompose_reply(&f.repo, invalid, START + 1.).await;
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        let message = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(message.contains("FIRST_PROOF_REQUIRED"), "{reply}");
        let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM external_verification_jobs")
            .fetch_one(f.pool.pool())
            .await
            .unwrap();
        assert_eq!(queued, 0, "{reply}");
    }

    // Only "easy" passes the simulated draft. Removing it while leaving
    // "child" would expose an unearned public split.
    split["keep_child_id"] = json!("easy");
    let result = decompose(&f.repo, split.clone(), START + 2.).await;
    let kept = result.kept_claim.unwrap();
    assert_eq!(kept.node_id, "easy");
    let state: (String, String) = sqlx::query_as(
        "SELECT a.status,b.status FROM nodes a, nodes b
         WHERE a.node_id='easy' AND b.node_id='child'",
    )
    .fetch_one(f.pool.pool())
    .await
    .unwrap();
    assert_eq!(state, ("LEASED".into(), "STAGED".into()));
    let replay = decompose(&f.repo, split, START + 3.).await;
    assert!(replay.replayed);
    assert_eq!(replay.kept_claim, Some(kept));
    f.finish().await;
}
