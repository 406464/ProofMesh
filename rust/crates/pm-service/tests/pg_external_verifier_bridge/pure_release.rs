use super::*;

#[tokio::test]
async fn pure_release_guards_ownership_epoch_and_draft_without_a_submission() {
    let Some(r) = rig().await else { return };
    r.task("t").await;
    r.open_node("t", "n").await;
    let lease = r.claim("n", "Ada:1", "Ada", T0, 60.).await;
    let s = McpService::new(r.repo.clone(), McpConfig::default());
    let ada = prover_session("Ada", "1");
    let epoch = lease.lease_epoch;
    let checkpoint = json!({"node_id":"n", "lease_epoch":epoch, "release":true});
    let err = mcp_call_tool(&s, &ada, "save_checkpoint", checkpoint, T0 + 1.).await;
    assert!(assert_tool_error_text(&err).contains("provided together"));
    let draft = json!({"node_id":"n", "lease_epoch":epoch, "submission_id":"draft", "checkpoint":"by trivial"});
    assert_tool_ok_json(&mcp_call_tool(&s, &ada, "save_checkpoint", draft, T0 + 2.).await);
    let release = json!({"action":"release","node_id":"n","lease_epoch":epoch});
    for who in [prover_session("Ada", "2"), prover_session("Bob", "1")] {
        let reply = mcp_call_tool(&s, &who, "manage_lease", release.clone(), T0 + 3.).await;
        assert_tool_error_text(&reply);
    }
    for (key, value) in [
        ("lease_epoch", json!(epoch + 1)),
        ("lease_epoch", json!(0)),
        ("lease_epoch", Value::Null),
        ("lease_epoch", json!("1")),
        ("version", json!(9)),
        ("note", json!("overwrite")),
        ("code", json!("by decide")),
        ("job_id", json!("not-a-job")),
        ("submission_id", json!("draft")),
        ("release", json!(false)),
    ] {
        let mut bad = release.clone();
        bad[key] = value;
        let reply = mcp_call_tool(&s, &ada, "manage_lease", bad, T0 + 4.).await;
        assert_tool_error_text(&reply);
    }
    let reply = mcp_call_tool(&s, &ada, "manage_lease", release.clone(), T0 + 5.).await;
    let ok = assert_tool_ok_json(&reply);
    assert_eq!(ok["released"], true);
    assert_eq!(ok["status"], "OPEN");
    assert_eq!(ok["lease_epoch"], epoch);
    assert!(ok.get("checkpoint_warning").is_none());
    let preserved: bool = sqlx::query_scalar(
        "SELECT status='OPEN' AND claimed_by IS NULL AND draft_checkpoint='by trivial'
         AND (SELECT count(*) FROM submission_receipts) = 1
         FROM nodes WHERE node_id='n'",
    )
    .fetch_one(r.pool.pool())
    .await
    .unwrap();
    assert!(preserved);
    let first = r.claim("n", "Ada:1", "Ada", T0 + 7200., 60.).await;
    assert!(first.lease_epoch > epoch);
    let stale = mcp_call_tool(&s, &ada, "manage_lease", release, T0 + 7201.).await;
    assert_tool_error_text(&stale);
    let current = json!({"action":"release", "node_id":"n"});
    let reply = mcp_call_tool(&s, &ada, "manage_lease", current, T0 + 7202.).await;
    assert_eq!(
        assert_tool_ok_json(&reply)["lease_epoch"],
        first.lease_epoch
    );
    r.finish().await;
}

#[tokio::test]
async fn pure_release_cannot_free_a_verifying_node() {
    let Some(r) = rig().await else { return };
    r.task("t").await;
    r.open_node("t", "n").await;
    let lease = r.claim("n", "Ada:1", "Ada", T0, 60.).await;
    let s = McpService::new(
        r.repo.clone(),
        McpConfig::default().with_external_verifier(r.bridge.clone()),
    );
    let ada = prover_session("Ada", "1");
    let args = mcp_submit_args(
        "n",
        "Ada:1",
        "by trivial",
        Some(lease.lease_epoch),
        Some("proof"),
    );
    assert_tool_ok_json(&mcp_call_tool(&s, &ada, "submit_proof", args, T0 + 1.).await);
    let release = json!({"action":"release","node_id":"n","lease_epoch":lease.lease_epoch});
    let reply = mcp_call_tool(&s, &ada, "manage_lease", release, T0 + 2.).await;
    assert_tool_error_text(&reply);
    let status = json!({"action":"status","node_id":"n"});
    let reply = mcp_call_tool(&s, &ada, "manage_lease", status, T0 + 3.).await;
    assert_eq!(assert_tool_ok_json(&reply)["status"], "VERIFYING");
    r.finish().await;
}
