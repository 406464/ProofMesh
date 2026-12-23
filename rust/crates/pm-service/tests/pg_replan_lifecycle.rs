//! End-to-end PostgreSQL 16 integration tests for the native replan lifecycle:
//! - `replan_node(action="propose")` (`propose_replan`) with trusted Lean glue check
//! - `replan_node(action="list")` (`list_replan_proposals`) returning full review fields
//! - `review_replan_proposal(decision="approve")` & `PlannerWriteService::approve_replan_proposal`
//! - Stale proposal auto-superseding without wasting a Lean verifier call
//! - Child-preserving `replan_node(action="execute")` (`keep_children` + `shared_child_ids` + `child_specs`)
//! - Externally shared descendant protection & bare `replan_node` superseding pending proposals

use async_trait::async_trait;
use pm_data::{PgPoolConfig, PgPoolHandle, PgRepositories};
use pm_domain::{DomainError, PlannerActor};
use pm_service::auth::AuthContext;
use pm_service::mcp::planner_tools::RepositoryPlannerTools;
use pm_service::mcp::{McpConfig, McpOutcome, McpService, McpSession};
use pm_service::planner::PlannerWriteService;
use pm_service::verifier::{
    DraftJobStatus, ExternalVerifierApi, ExternalVerifierBridge, TrustedJobStatus,
    VerifierLeanPayload, VerifierRequestEnvelope,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

struct Cleanup {
    admin: PgPoolHandle,
    schema: String,
}

impl Cleanup {
    async fn finish(self) {
        sqlx::query(&format!("DROP SCHEMA {} CASCADE", self.schema))
            .execute(self.admin.pool())
            .await
            .unwrap();
        self.admin.close().await;
    }
}

async fn fixture() -> Option<(PgPoolHandle, Cleanup)> {
    let Ok(dsn) = std::env::var("PROOFMESH_DATABASE_URL") else {
        assert_ne!(
            std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref(),
            Ok("1"),
            "PROOFMESH_REQUIRE_PG_TEST=1 requires PROOFMESH_DATABASE_URL"
        );
        return None;
    };
    let mut nonce = [0u8; 8];
    getrandom::getrandom(&mut nonce).unwrap();
    let schema = format!("pm_replan_lc_{}", hex::encode(nonce));
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(admin.pool())
        .await
        .unwrap();
    let pool = PgPoolHandle::connect(&PgPoolConfig::new(&dsn).with_schema(&schema))
        .await
        .unwrap();
    pm_data::apply_schema_migrations(
        &pool,
        &pm_data::load_schema_bundle().unwrap(),
        1_700_000_000.,
    )
    .await
    .unwrap();
    Some((pool, Cleanup { admin, schema }))
}

struct MockTrustedApi {
    status: Mutex<TrustedJobStatus>,
    captured_sources: Mutex<Vec<String>>,
}

impl MockTrustedApi {
    fn passing() -> Self {
        Self {
            status: Mutex::new(TrustedJobStatus::Completed {
                outcome: "passed".into(),
                trusted: true,
                failure_class: None,
                verified: true,
                receipt_json: json!({"verified": true}),
            }),
            captured_sources: Mutex::new(Vec::new()),
        }
    }

    fn set_status(&self, next: TrustedJobStatus) {
        *self.status.lock().unwrap() = next;
    }

    fn enqueue_count(&self) -> usize {
        self.captured_sources.lock().unwrap().len()
    }

    fn last_source(&self) -> String {
        self.captured_sources
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default()
    }
}

#[async_trait]
impl ExternalVerifierApi for MockTrustedApi {
    fn trusted_scope(&self) -> Option<(&str, &str)> {
        Some(("lean4:l1", "lean436"))
    }

    fn has_draft(&self) -> bool {
        false
    }

    async fn enqueue_trusted_lean(
        &self,
        payload: &VerifierLeanPayload,
    ) -> Result<String, DomainError> {
        self.captured_sources
            .lock()
            .unwrap()
            .push(payload.source.clone());
        Ok("enqueued".into())
    }

    async fn enqueue_trusted_request(
        &self,
        _request: &VerifierRequestEnvelope,
    ) -> Result<String, DomainError> {
        Ok("enqueued".into())
    }

    async fn poll_trusted_status(
        &self,
        _request: &VerifierRequestEnvelope,
    ) -> Result<TrustedJobStatus, DomainError> {
        Ok(self.status.lock().unwrap().clone())
    }

    async fn submit_draft(
        &self,
        _source: &str,
        _signatures: &[String],
        _allow_sorry: bool,
    ) -> Result<String, DomainError> {
        Err(DomainError::ServiceUnavailable("no draft".into()))
    }

    async fn poll_draft_status(&self, _request_id: &str) -> Result<DraftJobStatus, DomainError> {
        Err(DomainError::ServiceUnavailable("no draft".into()))
    }
}

async fn call_tool(
    service: &McpService<PgRepositories>,
    session: &McpSession,
    name: &str,
    args: Value,
    now: f64,
) -> Value {
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": name, "arguments": args}
    });
    let McpOutcome::Reply(resp) = service.dispatch(session, &req, now).await else {
        panic!("expected MCP reply");
    };
    resp
}

fn decode_tool_json(resp: &Value) -> Value {
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .expect("tool text");
    serde_json::from_str(text).unwrap_or_else(|e| panic!("invalid JSON {text:?}: {e}"))
}

#[tokio::test]
async fn full_native_replan_proposal_and_child_preserving_execution_lifecycle() {
    let Some((pool, cleanup)) = fixture().await else {
        return;
    };

    let repo = PgRepositories::new(pool.clone());
    sqlx::query(
        "INSERT INTO tasks(task_id, module_name, frozen_statement, imports, backend, owner_planner, co_planners)
         VALUES ('t-replan', 'Demo.Replan', 'theorem root_goal : True', '[\"Mathlib\"]', 'lean', 'PlanLead', '[]')",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO nodes(task_id, node_id, parent_node_id, status, statement, imports, version, replan_count) VALUES
         ('t-replan', 'n_root', NULL, 'DECOMPOSED', 'theorem root_goal : True', '[\"Mathlib\"]', 1, 0),
         ('t-replan', 'n_keep', 'n_root', 'VERIFIED', 'True', '[\"Mathlib\"]', 1, 0),
         ('t-replan', 'n_drop', 'n_root', 'LEASED', 'True', '[\"Mathlib\"]', 1, 0),
         ('t-replan', 'n_ext_shared', NULL, 'VERIFIED', 'True', '[\"Mathlib\"]', 1, 0)",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO contribution_sessions(task_id, node_id, node_version, lease_epoch, agent_id, member_key, started_at, last_activity_at, outcome)
         VALUES ('t-replan', 'n_drop', 1, 1, 'Bob:1', 'Bob', 10.0, 20.0, 'ACTIVE')",
    )
    .execute(pool.pool())
    .await
    .unwrap();

    let prover_session = McpSession::from_auth(AuthContext {
        member_id: Some("Ada".into()),
        primary_role: Some("prover".into()),
        roles: BTreeSet::from(["prover".to_string()]),
        ..Default::default()
    });
    let planner_session = McpSession::from_auth(AuthContext {
        member_id: Some("PlanLead".into()),
        primary_role: Some("planner".into()),
        roles: BTreeSet::from(["planner".to_string()]),
        ..Default::default()
    });
    let planner_actor = PlannerActor {
        role: "planner".into(),
        member_id: Some("PlanLead".into()),
    };

    // 1. Fail closed when external verifier is not configured.
    let unwired_service = McpService::new(
        repo.clone(),
        McpConfig::default()
            .with_planner_tools(Arc::new(RepositoryPlannerTools::new(repo.clone(), "lean"))),
    );
    let unwired_resp = call_tool(
        &unwired_service,
        &prover_session,
        "replan_node",
        json!({
            "action": "propose",
            "node_id": "n_root",
            "keep_children": ["n_keep"],
            "child_specs": [{"node_id": "n_new_1", "statement": "True"}],
            "glue_proof": "exact n_keep",
            "rationale": "keep verified branch and replace stalled branch"
        }),
        100.0,
    )
    .await;
    assert_eq!(unwired_resp["result"]["isError"], true, "{unwired_resp}");
    assert!(
        unwired_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("external verifier is not configured"),
        "{unwired_resp}"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM replan_proposals")
        .fetch_one(pool.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);

    // Wire mock trusted verifier bridge into MCP + PlannerTools + PlannerWriteService.
    let api = Arc::new(MockTrustedApi::passing());
    let bridge = Arc::new(ExternalVerifierBridge::new(repo.clone(), api.clone()));
    let planner_tools = Arc::new(
        RepositoryPlannerTools::new(repo.clone(), "lean").with_external_verifier(bridge.clone()),
    );
    let service = McpService::new(
        repo.clone(),
        McpConfig::default()
            .with_planner_tools(planner_tools)
            .with_external_verifier(bridge.clone()),
    );
    let planner_svc = PlannerWriteService::new(repo.clone()).with_external_verifier(bridge.clone());

    // 2. Prover cannot set min_tier in child_specs.
    let min_tier_resp = call_tool(
        &service,
        &prover_session,
        "replan_node",
        json!({
            "action": "propose",
            "target_node_id": "n_root",
            "child_specs": [{"node_id": "n_bad_tier", "statement": "True", "min_tier": "S"}],
            "glue_proof": "exact n_bad_tier",
            "rationale": "prover should not set min_tier"
        }),
        101.0,
    )
    .await;
    assert_eq!(min_tier_resp["error"]["code"], -32003, "{min_tier_resp}");

    // 3. Rejected Lean glue proof surfaces diagnostics and inserts 0 rows.
    api.set_status(TrustedJobStatus::Completed {
        outcome: "failed".into(),
        trusted: true,
        failure_class: Some("proof_rejected".into()),
        verified: false,
        receipt_json: json!({"detail": "unknown identifier 'missing_lemma'"}),
    });
    let rejected_resp = call_tool(
        &service,
        &prover_session,
        "replan_node",
        json!({
            "action": "propose",
            "node_id": "n_root",
            "keep_children": ["n_keep"],
            "child_specs": [{"node_id": "n_new_1", "statement": "True"}],
            "glue_proof": "exact missing_lemma",
            "rationale": "bad glue test"
        }),
        102.0,
    )
    .await;
    assert_eq!(rejected_resp["result"]["isError"], true, "{rejected_resp}");
    let rejected_body = decode_tool_json(&rejected_resp);
    assert_eq!(rejected_body["ok"], false);
    assert_eq!(rejected_body["verified"], false);
    assert!(rejected_body["diagnostic"]
        .as_str()
        .unwrap()
        .contains("missing_lemma"));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM replan_proposals")
        .fetch_one(pool.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);

    // 4. Valid Lean glue proposal inserts full PENDING row and list returns all fields.
    api.set_status(TrustedJobStatus::Completed {
        outcome: "passed".into(),
        trusted: true,
        failure_class: None,
        verified: true,
        receipt_json: json!({"verified": true}),
    });
    let propose_resp = call_tool(
        &service,
        &prover_session,
        "replan_node",
        json!({
            "action": "propose",
            "node_id": "n_root",
            "keep_children": ["n_keep"],
            "child_specs": [{"node_id": "n_new_1", "statement": "True", "difficulty": "hard"}],
            "glue_proof": "exact n_keep",
            "glue_helpers": "lemma aux_glue : True := trivial",
            "rationale": "preserve verified n_keep and replace n_drop",
            "model_id": "gemini-4-neon",
            "harness": "antigravity"
        }),
        105.0,
    )
    .await;
    assert_eq!(propose_resp["result"]["isError"], false, "{propose_resp}");
    let proposed = decode_tool_json(&propose_resp);
    let p1_id = proposed["proposal_id"].as_str().unwrap().to_string();
    assert!(p1_id.starts_with("rp_"), "{proposed}");
    assert_eq!(proposed["status"], "PENDING");
    assert_eq!(proposed["target_version"], 1);
    let assembled_src = api.last_source();
    assert!(
        assembled_src.contains("n_keep") && assembled_src.contains("n_new_1"),
        "expected both kept and new children bound in Lean glue source:\n{assembled_src}"
    );

    // Propose a competing PENDING proposal on the same node.
    let propose2_resp = call_tool(
        &service,
        &prover_session,
        "replan_node",
        json!({
            "action": "propose",
            "target_node_id": "n_root",
            "keep_children": ["n_keep"],
            "child_specs": [{"node_id": "n_alt_1", "statement": "True"}],
            "glue_proof": "exact n_keep",
            "rationale": "competing proposal"
        }),
        106.0,
    )
    .await;
    assert_eq!(propose2_resp["result"]["isError"], false, "{propose2_resp}");
    let p2_id = decode_tool_json(&propose2_resp)["proposal_id"]
        .as_str()
        .unwrap()
        .to_string();

    // `replan_node(action="list")` returns full proposal details.
    let list_resp = call_tool(
        &service,
        &prover_session,
        "replan_node",
        json!({"action": "list", "task_id": "t-replan", "status": "PENDING"}),
        107.0,
    )
    .await;
    assert_eq!(list_resp["result"]["isError"], false, "{list_resp}");
    let listed = decode_tool_json(&list_resp);
    let proposals = listed["proposals"].as_array().unwrap();
    assert_eq!(proposals.len(), 2);
    let p1_row = proposals
        .iter()
        .find(|p| p["proposal_id"] == p1_id)
        .expect("p1 listed");
    assert_eq!(p1_row["keep_children"], json!(["n_keep"]));
    assert_eq!(p1_row["child_specs"][0]["node_id"], "n_new_1");
    assert_eq!(p1_row["glue_proof"], "exact n_keep");
    assert_eq!(p1_row["glue_helpers"], "lemma aux_glue : True := trivial");
    assert_eq!(p1_row["proposer_model_id"], "gemini-4-neon");
    assert_eq!(p1_row["proposer_tier"], "S");
    assert_eq!(p1_row["proposer_harness"], "antigravity");

    // Wrong task_id on HTTP-style approve returns NotFound.
    let wrong_task = planner_svc
        .approve_replan_proposal(&planner_actor, Some("other-task"), &p1_id, "ok", 108.0)
        .await;
    assert!(matches!(wrong_task, Err(DomainError::NotFound(_))));

    // 5. Approve p1 via MCP `review_replan_proposal(decision="approve")`.
    let approve_resp = call_tool(
        &service,
        &planner_session,
        "review_replan_proposal",
        json!({
            "proposal_id": p1_id,
            "decision": "approve",
            "review_note": "clean decomposition"
        }),
        110.0,
    )
    .await;
    assert_eq!(approve_resp["result"]["isError"], false, "{approve_resp}");
    let approved = decode_tool_json(&approve_resp);
    assert_eq!(approved["status"], "DECOMPOSED");
    assert_eq!(approved["version"], 2);
    assert_eq!(approved["proposal_status"], "APPROVED");
    assert_eq!(approved["kept_children"], json!(["n_keep"]));
    assert_eq!(approved["pruned_children"], json!(["n_drop"]));
    assert_eq!(approved["new_children"], json!(["n_new_1"]));

    // Check DB invariants: n_keep stays VERIFIED, n_drop is PRUNED, active session released,
    // n_new_1 is OPEN, p1 is APPROVED, competing p2 is SUPERSEDED.
    let keep_status: String =
        sqlx::query_scalar("SELECT status FROM nodes WHERE node_id = 'n_keep'")
            .fetch_one(pool.pool())
            .await
            .unwrap();
    assert_eq!(keep_status, "VERIFIED");
    let drop_status: String =
        sqlx::query_scalar("SELECT status FROM nodes WHERE node_id = 'n_drop'")
            .fetch_one(pool.pool())
            .await
            .unwrap();
    assert_eq!(drop_status, "PRUNED");
    let sess_outcome: String = sqlx::query_scalar(
        "SELECT outcome FROM contribution_sessions WHERE node_id = 'n_drop' LIMIT 1",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert_eq!(sess_outcome, "FORCE_RELEASED");
    let new_status: String =
        sqlx::query_scalar("SELECT status FROM nodes WHERE node_id = 'n_new_1'")
            .fetch_one(pool.pool())
            .await
            .unwrap();
    assert_eq!(new_status, "OPEN");
    let p2_status: String =
        sqlx::query_scalar("SELECT status FROM replan_proposals WHERE proposal_id = $1")
            .bind(&p2_id)
            .fetch_one(pool.pool())
            .await
            .unwrap();
    assert_eq!(p2_status, "SUPERSEDED");

    // 6. Stale proposal targeting v1 (while n_root is now v2) auto-supersedes without Lean call.
    sqlx::query(
        "INSERT INTO replan_proposals(
             proposal_id, task_id, target_node_id, proposer_member,
             status, keep_children, shared_child_ids, child_specs,
             glue_proof, glue_helpers, rationale, target_version, created_at
         ) VALUES (
             'rp_stale_v1', 't-replan', 'n_root', 'Ada',
             'PENDING', '[\"n_keep\"]', '[]', '[]',
             'exact n_keep', '', 'old v1 proposal', 1, 100.0
         )",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    let before_enqueues = api.enqueue_count();
    let stale_err = planner_svc
        .approve_replan_proposal(
            &planner_actor,
            Some("t-replan"),
            "rp_stale_v1",
            "try stale",
            115.0,
        )
        .await;
    assert!(
        matches!(stale_err, Err(DomainError::Conflict(_))),
        "{stale_err:?}"
    );
    assert_eq!(
        api.enqueue_count(),
        before_enqueues,
        "stale proposal must not dispatch to Lean verifier"
    );
    let stale_status: String =
        sqlx::query_scalar("SELECT status FROM replan_proposals WHERE proposal_id = 'rp_stale_v1'")
            .fetch_one(pool.pool())
            .await
            .unwrap();
    assert_eq!(stale_status, "SUPERSEDED");

    // 7. Child-preserving `replan_node(action="execute")` with shared_child_ids & external-share guard.
    sqlx::query(
        "INSERT INTO nodes(task_id, node_id, parent_node_id, status, statement, imports)
         VALUES ('t-replan', 'n_outside', NULL, 'DECOMPOSED', 'True', '[\"Mathlib\"]')",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_edges(task_id, parent_id, child_id)
         VALUES ('t-replan', 'n_outside', 'n_new_1')",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    // Trying to drop externally shared `n_new_1` fails with Conflict.
    let ext_err = call_tool(
        &service,
        &planner_session,
        "replan_node",
        json!({
            "action": "execute",
            "node_id": "n_root",
            "keep_children": ["n_keep"],
            "shared_child_ids": ["n_ext_shared"],
            "child_specs": [{"node_id": "n_new_2", "statement": "True"}],
            "glue_proof": "exact n_keep"
        }),
        120.0,
    )
    .await;
    assert_eq!(ext_err["result"]["isError"], true, "{ext_err}");
    assert!(
        ext_err["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("shared by an active parent"),
        "{ext_err}"
    );

    // Keeping BOTH `n_keep` and externally shared `n_new_1` succeeds and adds `n_ext_shared` edge.
    let exec_ok = call_tool(
        &service,
        &planner_session,
        "replan_node",
        json!({
            "action": "execute",
            "node_id": "n_root",
            "keep_children": ["n_keep", "n_new_1"],
            "shared_child_ids": ["n_ext_shared"],
            "child_specs": [{"node_id": "n_new_2", "statement": "True"}],
            "glue_proof": "exact n_keep"
        }),
        125.0,
    )
    .await;
    assert_eq!(exec_ok["result"]["isError"], false, "{exec_ok}");
    let exec_body = decode_tool_json(&exec_ok);
    assert_eq!(exec_body["version"], 3);
    assert_eq!(exec_body["shared_child_ids"], json!(["n_ext_shared"]));
    let edge_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM node_edges WHERE parent_id = 'n_root' AND child_id = 'n_ext_shared')",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert!(edge_exists);

    // 8. Bare `replan_node(action="execute")` supersedes pending proposals.
    let p3_resp = call_tool(
        &service,
        &prover_session,
        "replan_node",
        json!({
            "action": "propose",
            "node_id": "n_root",
            "keep_children": ["n_keep"],
            "glue_proof": "exact n_keep",
            "rationale": "will be superseded by bare replan"
        }),
        130.0,
    )
    .await;
    assert_eq!(p3_resp["result"]["isError"], false, "{p3_resp}");
    let p3_id = decode_tool_json(&p3_resp)["proposal_id"]
        .as_str()
        .unwrap()
        .to_string();

    sqlx::query("DELETE FROM node_edges WHERE parent_id = 'n_outside'")
        .execute(pool.pool())
        .await
        .unwrap();
    let bare_resp = call_tool(
        &service,
        &planner_session,
        "replan_node",
        json!({"action": "execute", "node_id": "n_root"}),
        135.0,
    )
    .await;
    assert_eq!(bare_resp["result"]["isError"], false, "{bare_resp}");
    let bare_body = decode_tool_json(&bare_resp);
    assert_eq!(bare_body["status"], "OPEN");
    assert_eq!(bare_body["version"], 4);
    let p3_status: String =
        sqlx::query_scalar("SELECT status FROM replan_proposals WHERE proposal_id = $1")
            .bind(&p3_id)
            .fetch_one(pool.pool())
            .await
            .unwrap();
    assert_eq!(p3_status, "SUPERSEDED");

    pool.close().await;
    cleanup.finish().await;
}
