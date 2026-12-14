//! Native Prover read paths, broadcasts, and replan proposals.
//!
//! This module deliberately contains the MCP-shaped validation and response
//! assembly.  SQL and transaction boundaries stay in pm-data.

use super::{McpService, McpSession, NativeToolError};
use pm_data::{McpProverRepository, NodeWriteRepository};
use serde_json::{json, Value};

mod history;

const GUIDE: &str = crate::mcp::catalog::DECOMPOSITION_GUIDANCE;

pub(crate) fn input_schema(name: &str) -> Value {
    let properties = match name {
        "get_model_tiers" => json!({"model_id":{"type":"string"}}),
        "list_failure_history" => json!({
            "task_id":{"type":"string","minLength":1,"maxLength":512},
            "node_id":{"type":"string","minLength":1,"maxLength":128},
            "version":{"type":"integer","minimum":1,"maximum":i64::MAX},
            "failure_class":{"type":"string","enum":super::FAILURE_CLASSES},
            "strategy_fingerprint":{"type":"string","maxLength":96},
            "limit":{"type":"integer","minimum":1,"maximum":50,"default":20},
            "before_id":{"type":"integer","minimum":1,"maximum":i64::MAX},
        }),
        "list_global_notices" => {
            json!({"after_id":{"type":"integer","minimum":0},"unread":{"type":"boolean"}})
        }
        "acknowledge_global_notice" | "revoke_global_notice" => {
            json!({"notice_id":{"type":"integer","minimum":1}})
        }
        "publish_global_notice" => {
            json!({"request_key":{"type":"string","minLength":1,"maxLength":128},"body":{"type":"string","minLength":1,"maxLength":4096},"audience":{"type":"string","enum":["human","agent"]},"level":{"type":"string","enum":["info","warning","critical"]},"public":{"type":"boolean"},"action":{"type":"string","enum":["inform","normal","pause","focus"]},"task_id":{"type":"string"},"starts_at":{"type":"number"},"expires_at":{"type":"number"},"deadline":{"type":"number"}})
        }
        "propose_replan" => {
            json!({"target_node_id":{"type":"string"},"glue_proof":{"type":"string"},"rationale":{"type":"string"},"child_specs":{"type":"array"},"keep_children":{"type":"array"},"shared_child_ids":{"type":"array"},"glue_helpers":{"type":"string"},"model_id":{"type":"string"},"model_family":{"type":"string"},"harness":{"type":"string"}})
        }
        "list_replan_proposals" => {
            json!({"task_id":{"type":"string"},"status":{"type":"string","enum":["PENDING","APPROVED","REJECTED","SUPERSEDED"]}})
        }
        "review_replan_proposal" => {
            json!({"proposal_id":{"type":"string"},"decision":{"type":"string","enum":["approve","reject"]},"review_note":{"type":"string"},"small_case":{"type":"string"},"counterexample":{"type":"string"}})
        }
        "replan_node" => {
            json!({"node_id":{"type":"string","minLength":1},"new_statement":{"type":"string"},"child_specs":{"type":"array","maxItems":8},"glue_proof":{"type":"string"},"proof_body":{"type":"string"},"keep_children":{"type":"array","items":{"type":"string"}}})
        }
        "review_count_counterexample" => {
            json!({"node_id":{"type":"string","minLength":1},"failure_id":{"type":"integer","minimum":1},"decision":{"type":"string","enum":["confirm","dismiss"]},"review_note":{"type":"string","minLength":1,"maxLength":2048}})
        }
        // Native Prover control plane (#39): each entry mirrors the argument
        // validation in `mod.rs::execute_native_tool` / `prover_tools::execute`.
        "report_presence" => json!({
            "model_id": {"type":"string","minLength":1},
            "harness": {"type":"string","minLength":1},
        }),
        "post_note" => json!({
            "task_id": {"type":"string","minLength":1},
            "content": {"type":"string","minLength":1,"maxLength":4096},
            "kind": {"type":"string","enum":super::NOTE_KINDS,"default":"proof_idea"},
            "node_id": {"type":"string"},
        }),
        "list_notes" => json!({
            "task_id": {"type":"string","minLength":1},
            "node_id": {"type":"string"},
            "kind": {"type":"string","enum":super::NOTE_KINDS},
            "after_note_id": {"type":"integer","minimum":0,"default":0},
            "limit": {"type":"integer","minimum":1,"maximum":200,"default":50},
        }),
        "get_allowed_import_signatures" => json!({
            "task_id": {"type":"string","minLength":1,"maxLength":512},
            "module_name": {"type":"string"},
            "offset": {"type":"integer","minimum":0,"default":0},
        }),
        "search_task_imports" => json!({
            "task_id": {"type":"string","minLength":1,"maxLength":512},
            "query": {"type":"string","minLength":1,"maxLength":256},
            "module_prefix": {"type":"string"},
            "limit": {"type":"integer","minimum":1,"maximum":20,"default":5},
            "offset": {"type":"integer","minimum":0,"default":0},
        }),
        "search_toolkit_catalog" => json!({
            "query": {"type":"string","minLength":1,"maxLength":256},
            "task_id": {"type":"string"},
            "kind": {"type":"string","enum":["kit","barrier","literature","research"]},
            "stage": {"type":"string","minLength":1,"maxLength":128},
            "only_importable": {"type":"boolean","default":false},
            "limit": {"type":"integer","minimum":1,"maximum":20,"default":5},
            "offset": {"type":"integer","minimum":0,"default":0},
        }),
        "search_verified_lemmas" => json!({
            "query": {"type":"string","minLength":1,"maxLength":256},
            "task_id": {"type":"string"},
            "tag": {"type":"string"},
            "only_merged": {"type":"boolean","default":false},
            "include_proof": {"type":"boolean","default":false},
            "limit": {"type":"integer","minimum":1,"maximum":20,"default":10},
        }),
        "list_open_nodes" => json!({
            "task_id": {"type":"string","minLength":1},
        }),
        "list_active_leases" => json!({
            "member_id": {"type":"string"},
        }),
        "claim_next_node" => json!({
            "task_ids": {"type":"array","items":{"type":"string"}},
            "task_id": {"type":"string"},
            "agent_id": {"type":"string"},
            "model_id": {"type":"string"},
            "model_family": {"type":"string"},
            "harness": {"type":"string"},
            "harness_version": {"type":"string"},
        }),
        "claim_node" => json!({
            "node_id": {"type":"string","minLength":1},
            "agent_id": {"type":"string"},
            "model_id": {"type":"string"},
            "model_family": {"type":"string"},
            "harness": {"type":"string"},
            "harness_version": {"type":"string"},
            "force_takeover": {"type":"boolean","default":false},
            "lease_ttl_seconds": {"type":"number","exclusiveMinimum":0},
        }),
        "renew_lease" => json!({
            "node_id": {"type":"string","minLength":1},
            "agent_id": {"type":"string"},
            "lease_epoch": {"type":"integer","minimum":1},
            "lease_ttl_seconds": {"type":"number","exclusiveMinimum":0},
        }),
        "get_lease_status" => json!({
            "node_id": {"type":"string","minLength":1},
            "agent_id": {"type":"string"},
        }),
        "save_checkpoint" => json!({
            "node_id": {"type":"string","minLength":1},
            "agent_id": {"type":"string"},
            "checkpoint": {"type":"string"},
            "code": {"type":"string"},
            "release": {"type":"boolean","default":false},
            "lease_epoch": {"type":"integer","minimum":1},
            "version": {"type":"integer"},
            "submission_id": {"type":"string","pattern":"^[A-Za-z0-9_.-]{1,96}$"},
            "tokens_used": {"type":"integer","minimum":0},
            "input_tokens": {"type":"integer","minimum":0},
            "output_tokens": {"type":"integer","minimum":0},
        }),
        "report_failure" => json!({
            "node_id": {"type":"string","minLength":1},
            "failure_class": {"type":"string","enum":super::FAILURE_CLASSES},
            "agent_id": {"type":"string"},
            "model_family": {"type":"string"},
            "lease_epoch": {"type":"integer","minimum":1},
            "version": {"type":"integer"},
            "submission_id": {"type":"string","pattern":"^[A-Za-z0-9_.-]{1,96}$"},
            "release": {"type":"boolean","default":true},
            "strategy_fingerprint": {"type":"string"},
            "tried_approach": {"type":"string"},
            "lean_error_digest": {"type":"string"},
            "verifiable_fact": {"type":"string"},
            "recommended_action": {"type":"string"},
            "compiler_fact": {"type":"string","maxLength":4096},
            "compiler_digest": {"type":"string","maxLength":4096},
            "tokens_used": {"type":"integer","minimum":0},
            "input_tokens": {"type":"integer","minimum":0},
            "output_tokens": {"type":"integer","minimum":0},
        }),
        "verify_draft" => json!({
            "node_id": {"type":"string","minLength":1},
            "proof_body": {"type":"string","minLength":1},
            "helpers": {"type":"string"},
            "imports": {"type":"array","items":{"type":"string"}},
            "agent_id": {"type":"string"},
            "lease_epoch": {"type":"integer","minimum":1},
            "submission_id": {"type":"string","pattern":"^[A-Za-z0-9_.-]{1,96}$"},
        }),
        "submit_proof" => json!({
            "node_id": {"type":"string","minLength":1},
            "proof_body": {"type":"string","minLength":1},
            "helpers": {"type":"string"},
            "imports": {"type":"array","items":{"type":"string"}},
            "agent_id": {"type":"string"},
            "lease_epoch": {"type":"integer","minimum":1},
            "submission_id": {"type":"string","pattern":"^[A-Za-z0-9_.-]{1,96}$"},
            "tokens_used": {"type":"integer","minimum":0},
            "input_tokens": {"type":"integer","minimum":0},
            "output_tokens": {"type":"integer","minimum":0},
        }),
        "get_verification_job" => json!({
            "job_id": {"type":"string","minLength":1},
        }),
        "submit_skeleton" => json!({
            "node_id": {"type":"string","minLength":1},
            "skeleton_proof": {"type":"string","minLength":1},
            "lease_epoch": {"type":"integer","minimum":1},
            "submission_id": {"type":"string","pattern":"^[A-Za-z0-9_.-]{1,96}$"},
            "agent_id": {"type":"string"},
            "helpers": {"type":"string"},
            "default_difficulty": {"type":"string","enum":["chore","normal"],"default":"chore"},
            "keep_fallback": {"type":"string","enum":["rollback","open"],"default":"rollback"},
            "keep_hole": {"type":"string"},
            "imports": {"type":"array","items":{"type":"string"}},
            "hole_dependencies": {"type":"object"},
            "version": {"type":"integer"},
            "tokens_used": {"type":"integer","minimum":0},
            "input_tokens": {"type":"integer","minimum":0},
            "output_tokens": {"type":"integer","minimum":0},
        }),
        "submit_refinement" => json!({
            "node_id": {"type":"string","minLength":1},
            "glue_proof": {"type":"string","minLength":1},
            "child_specs": {"type":"array","items":{"type":"object","properties":{
                "node_id": {"type":"string","minLength":1},
                "statement": {"type":"string","minLength":1},
                "difficulty": {"type":"string","enum":["hard","normal","chore"],"default":"normal"},
                "min_tier": {"type":"string","enum":["S","A","B","C"]},
                "preferred_tier": {"type":"string","enum":["S","A","B","C"]},
                "imports": {"type":"array","items":{"type":"string"}},
                "depends_on": {"type":"array","items":{"type":"string"}},
                "hypothesis_changes": {"type":"array","items":{"type":"string"}},
                "planner_guidance": {"type":"string"},
            },"required":["node_id","statement"]}},
            "shared_child_ids": {"type":"array","items":{"type":"string"}},
            "helpers": {"type":"string"},
            "imports": {"type":"array","items":{"type":"string"}},
            "agent_id": {"type":"string"},
            "lease_epoch": {"type":"integer","minimum":1},
            "submission_id": {"type":"string","pattern":"^[A-Za-z0-9_.-]{1,96}$"},
            "version": {"type":"integer"},
            "tokens_used": {"type":"integer","minimum":0},
            "input_tokens": {"type":"integer","minimum":0},
            "output_tokens": {"type":"integer","minimum":0},
        }),
        "get_task_overview" => json!({
            "task_id": {"type":"string","minLength":1,"maxLength":512},
        }),
        // Native Planner control plane (#39): mirrors `planner_tools.rs`.
        "list_tasks" => json!({
            "ready_only": {"type":"boolean","default":false},
            "managed_only": {"type":"boolean","default":false},
        }),
        "get_task_summary" => json!({
            "task_id": {"type":"string","minLength":1},
            "limit": {"type":"integer","minimum":1,"maximum":200,"default":50},
            "offset": {"type":"integer","minimum":0,"default":0},
            "since_change": {"type":"integer","minimum":0},
            "node_id": {"type":"string"},
        }),
        "get_merged_proof" => json!({
            "task_id": {"type":"string","minLength":1},
        }),
        "get_task_credits" => json!({
            "task_id": {"type":"string","minLength":1},
        }),
        // `get_dispatch_queue` reads `limit`/`ready_only` as text and always
        // rejects a present `required_tags` (retired route quirk, see
        // `dispatch.rs::DispatchQuery::parse`); the schema mirrors the wire.
        "get_dispatch_queue" => json!({
            "model_family": {"type":"string"},
            "model_id": {"type":"string"},
            "limit": {"type":"string","pattern":"^[1-9][0-9]*$","default":"50"},
            "ready_only": {"type":"string","enum":["true","false"],"default":"false"},
        }),
        "create_task" => json!({
            "module_name": {"type":"string","minLength":1},
            "frozen_statement": {"type":"string","minLength":1},
            "task_id": {"type":"string"},
            "root_node_id": {"type":"string"},
            "imports": {"type":"array","items":{"type":"string"}},
            "backend": {"type":"string","enum":["lean","mock"]},
            "allowed_imports": {"type":"array","items":{"type":"string"}},
            "shared_prelude": {"type":"string"},
            "owner_planner": {"type":"string"},
            "co_planners": {"type":"array","items":{"type":"string"},"maxItems":32},
            "priority": {"type":"integer","minimum":1,"maximum":100,"default":10},
            "tags": {"type":"array","items":{"type":"string"}},
            "dispatch_enabled": {"type":"boolean","default":true},
            "catalogue_paused": {"type":"boolean"},
        }),
        "update_task_policy" => json!({
            "task_id": {"type":"string","minLength":1},
            "priority": {"type":"integer","minimum":1,"maximum":100},
            "tags": {"type":"array","items":{"type":"string"}},
            "expected_tags": {"type":"array","items":{"type":"string"}},
            "catalogue_paused": {"type":"boolean"},
            "co_planners": {"type":"array","items":{"type":"string"},"maxItems":32},
            "dispatch_enabled": {"type":"boolean"},
            "owner_planner": {"type":"string"},
        }),
        "set_node_guidance" => json!({
            "node_id": {"type":"string","minLength":1},
            "guidance": {"type":"string","maxLength":4096,"default":""},
        }),
        // `validate_model_tier` accepts "" to clear a tier (and "" is the only
        // schema-valid clear under the single-type subset); difficulty keeps no
        // empty value because the handler rejects it.
        "set_node_routing" => json!({
            "node_id": {"type":"string","minLength":1},
            "difficulty": {"type":"string","enum":["hard","normal","chore"]},
            "min_tier": {"type":"string","enum":["S","A","B","C",""]},
            "preferred_tier": {"type":"string","enum":["S","A","B","C",""]},
        }),
        // `PlannerWriteService::set_node_dispatch` rejects empty or >50 node
        // ids ("provide 1 to 50 node IDs"), so node_ids is mandatory here.
        "set_node_dispatch" => json!({
            "node_ids": {"type":"array","items":{"type":"string"},"minItems":1,"maxItems":50},
            "paused": {"type":"boolean"},
            "reason": {"type":"string","maxLength":512},
            "category": {"type":"string","enum":["MANUAL","HARD_WALL","DUPLICATE_LEMMA","COMPUTE_WALL","MISSING_IMPORT"],"default":"MANUAL"},
            "force_release": {"type":"boolean","default":false},
        }),
        "force_release_node" => json!({
            "node_id": {"type":"string","minLength":1},
            "reason": {"type":"string","maxLength":4096},
        }),
        "resolve_failure_aggregate" => json!({
            "aggregate_id": {"type":"integer","minimum":1},
            "reason": {"type":"string","maxLength":512},
        }),
        _ => json!({}),
    };
    let mut schema = json!({"type":"object","properties":properties});
    let required = match name {
        "list_failure_history" => json!(["task_id"]),
        "acknowledge_global_notice" | "revoke_global_notice" => json!(["notice_id"]),
        "publish_global_notice" => json!(["request_key", "body"]),
        "propose_replan" => json!(["target_node_id", "glue_proof", "rationale"]),
        "list_replan_proposals" => json!(["task_id"]),
        "review_replan_proposal" => json!(["proposal_id", "decision"]),
        "replan_node" => json!(["node_id"]),
        "review_count_counterexample" => {
            json!(["node_id", "failure_id", "decision", "review_note"])
        }
        // Required sets (#39) mirror the `required_str` / pairing checks in
        // the native validators. `submit_skeleton` enforces the paired
        // `(lease_epoch, submission_id)` submission (`validate_paired_submission(_, true)`),
        // so both are required there; every other tool accepts them as an
        // optional pair or ignores them.
        "report_presence" => json!(["model_id", "harness"]),
        "post_note" => json!(["task_id", "content"]),
        "list_notes" => json!(["task_id"]),
        "get_allowed_import_signatures" => json!(["task_id"]),
        "search_task_imports" => json!(["task_id", "query"]),
        "search_toolkit_catalog" => json!(["query"]),
        "search_verified_lemmas" => json!(["query"]),
        "list_open_nodes" => json!(["task_id"]),
        "claim_node" => json!(["node_id"]),
        "renew_lease" => json!(["node_id"]),
        "get_lease_status" => json!(["node_id"]),
        "save_checkpoint" => json!(["node_id"]),
        "report_failure" => json!(["node_id", "failure_class"]),
        "verify_draft" | "submit_proof" => json!(["node_id", "proof_body"]),
        "get_verification_job" => json!(["job_id"]),
        "submit_skeleton" => json!(["node_id", "skeleton_proof", "lease_epoch", "submission_id"]),
        "submit_refinement" => json!(["node_id", "glue_proof", "child_specs"]),
        "get_task_overview" => json!(["task_id"]),
        "get_task_summary" => json!(["task_id"]),
        "get_merged_proof" => json!(["task_id"]),
        "get_task_credits" => json!(["task_id"]),
        "create_task" => json!(["module_name", "frozen_statement"]),
        "update_task_policy" => json!(["task_id"]),
        "set_node_guidance" => json!(["node_id"]),
        "set_node_routing" => json!(["node_id"]),
        "set_node_dispatch" => json!(["node_ids", "paused"]),
        "force_release_node" => json!(["node_id"]),
        "resolve_failure_aggregate" => json!(["aggregate_id"]),
        _ => json!([]),
    };
    schema["required"] = required;
    schema
}

pub(crate) async fn execute<R: NodeWriteRepository + McpProverRepository>(
    service: &McpService<R>,
    session: &McpSession,
    name: &str,
    args: &Value,
    now: f64,
) -> Result<Option<Value>, NativeToolError> {
    let actor = session
        .auth
        .member_id
        .as_deref()
        .or(session.auth.agent_id.as_deref())
        .unwrap_or("anonymous");
    let result = match name {
        "get_decomposition_guide" => Some(json!({"format":"markdown","markdown":GUIDE})),
        "get_model_tiers" => {
            let model_id = args
                .get("model_id")
                .map(|id| {
                    id.as_str().ok_or_else(|| {
                        pm_domain::DomainError::BadRequest("model_id must be a string".into())
                    })
                })
                .transpose()?;
            Some(service.config.model_tiers.query(&session.auth, model_id)?)
        }
        "list_failure_history" => Some(history::list(service, session, args, now).await?),
        "list_global_notices" | "acknowledge_global_notice" => Some(
            service
                .repo
                .prover_notice_call(name, actor, args, now)
                .await
                .map_err(pm_data::DataError::into_domain)?,
        ),
        "publish_global_notice" | "revoke_global_notice" => Some(
            service
                .repo
                .prover_notice_call(name, actor, args, now)
                .await
                .map_err(pm_data::DataError::into_domain)?,
        ),
        "propose_replan" | "list_replan_proposals" | "review_replan_proposal" => Some(
            service
                .repo
                .prover_replan_call(name, actor, args, now)
                .await
                .map_err(pm_data::DataError::into_domain)?,
        ),
        _ => None,
    };
    Ok(result)
}

#[cfg(test)]
mod schema_contract_tests {
    //! Contract pins for `tools/list` input schemas (#39).
    //!
    //! Policy: every catalog tool either (a) declares its real
    //! `properties`/`required` because its validation is native, (b) is a
    //! genuine zero-argument tool, or (c) is listed as an upstream-contract
    //! tool whose validation still lives in the Python Host reached through
    //! the fallback proxy. A tool migrating from (c) to (a) must leave the
    //! exemption list here, which forces its schema in the same change.

    use super::input_schema;
    use crate::mcp::catalog::{
        ADMIN_TOOLS, FAILURE_CLASSES, NOTE_KINDS, PLANNER_TOOLS, PROVER_TOOLS,
        RESEARCH_PLANNER_TOOLS, RESEARCH_TOOLS,
    };
    use serde_json::{json, Value};

    /// Validation lives in the Python upstream Host (`fallback_upstream`
    /// proxy); schemas stay empty until the tools migrate natively.
    const UPSTREAM_CONTRACT_TOOLS: &[&str] = &[
        "run_red_team_audit",
        "get_metacognition_report",
        "reflect_route",
        "list_exploration",
        "claim_next_exploration",
        "claim_exploration",
        "read_exploration_context",
        "guide_exploration_node",
        "renew_exploration",
        "publish_exploration",
        "check_exploration",
        "submit_exploration_candidate",
        "apply_exploration_candidate",
        "resume_exploration",
        "close_exploration",
        "delegate_exploration",
        "review_exploration_candidate",
        "resolve_exploration",
    ];

    /// Genuinely take no arguments; the empty schema is their true contract.
    const ZERO_ARG_TOOLS: &[&str] = &[
        "get_decomposition_guide",
        "get_leaderboard",
        "get_cluster_verifiers",
    ];

    /// Schemas declared before this PR (#685/#688/#707/#708). The array-items
    /// assertion covers newly declared tools only, per the review; completing
    /// the item shape of the preexisting child_specs arrays is tracked
    /// separately rather than guessed here.
    const PREEXISTING_SCHEMA_TOOLS: &[&str] = &[
        "get_model_tiers",
        "list_failure_history",
        "list_global_notices",
        "acknowledge_global_notice",
        "revoke_global_notice",
        "publish_global_notice",
        "propose_replan",
        "list_replan_proposals",
        "review_replan_proposal",
        "replan_node",
        "review_count_counterexample",
    ];

    fn all_catalog_tools() -> Vec<&'static str> {
        PROVER_TOOLS
            .iter()
            .chain(PLANNER_TOOLS.iter())
            .chain(RESEARCH_TOOLS.iter())
            .chain(RESEARCH_PLANNER_TOOLS.iter())
            .chain(ADMIN_TOOLS.iter())
            .copied()
            .collect()
    }

    #[test]
    fn every_catalog_tool_has_an_honest_schema_or_a_documented_exemption() {
        for tool in all_catalog_tools() {
            let schema = input_schema(tool);
            assert_eq!(schema["type"], json!("object"), "{tool}: schema type");
            let Some(props) = schema["properties"].as_object() else {
                panic!("{tool}: properties must be an object");
            };
            let Some(required) = schema["required"].as_array() else {
                panic!("{tool}: required must be an array");
            };
            for req in required {
                let key = req
                    .as_str()
                    .unwrap_or_else(|| panic!("{tool}: non-string required"));
                assert!(
                    props.contains_key(key),
                    "{tool}: required field {key} missing from properties"
                );
            }
            for (key, prop) in props {
                assert!(
                    prop.get("type").and_then(Value::as_str).is_some(),
                    "{tool}: property {key} lacks a single string type declaration"
                );
                if prop["type"] == json!("array") && !PREEXISTING_SCHEMA_TOOLS.contains(&tool) {
                    assert!(
                        prop.get("items").is_some(),
                        "{tool}: array property {key} lacks items"
                    );
                }
                if let Some(values) = prop.get("enum").and_then(Value::as_array) {
                    for value in values {
                        let consistent = match prop["type"].as_str() {
                            Some("string") => value.is_string(),
                            Some("integer") => value.is_i64(),
                            Some("number") => value.is_number(),
                            Some("boolean") => value.is_boolean(),
                            _ => false,
                        };
                        assert!(
                            consistent,
                            "{tool}: property {key} enum value inconsistent with its type"
                        );
                    }
                }
            }
            if UPSTREAM_CONTRACT_TOOLS.contains(&tool) {
                assert!(
                    props.is_empty(),
                    "{tool}: upstream-contract tool must stay empty until its validation migrates natively"
                );
            } else if ZERO_ARG_TOOLS.contains(&tool) {
                assert!(
                    props.is_empty() && required.is_empty(),
                    "{tool}: zero-arg tool must declare no properties"
                );
            } else {
                assert!(
                    !props.is_empty(),
                    "{tool}: natively validated tool must declare its properties (#39)"
                );
            }
        }
    }

    #[test]
    fn issue_39_named_tools_pin_their_required_contract() {
        let presence = input_schema("report_presence");
        assert_eq!(presence["required"], json!(["model_id", "harness"]));
        assert_eq!(presence["properties"]["model_id"]["type"], json!("string"));
        assert_eq!(presence["properties"]["harness"]["type"], json!("string"));

        let note = input_schema("post_note");
        assert_eq!(note["required"], json!(["task_id", "content"]));
        assert_eq!(note["properties"]["content"]["type"], json!("string"));
        assert_eq!(
            note["properties"]["kind"]["enum"],
            serde_json::to_value(NOTE_KINDS).unwrap()
        );

        let notes = input_schema("list_notes");
        assert_eq!(notes["required"], json!(["task_id"]));
        assert_eq!(notes["properties"]["limit"]["maximum"], json!(200));
    }

    #[test]
    fn submission_pairing_quirks_are_declared() {
        // submit_skeleton enforces the paired (lease_epoch, submission_id).
        let skeleton = input_schema("submit_skeleton");
        assert_eq!(
            skeleton["required"],
            json!(["node_id", "skeleton_proof", "lease_epoch", "submission_id"])
        );
        // verify_draft rejects token counts; submit_proof accepts them.
        assert_eq!(
            input_schema("verify_draft")["required"],
            json!(["node_id", "proof_body"])
        );
        assert!(input_schema("verify_draft")["properties"]
            .get("tokens_used")
            .is_none());
        assert!(input_schema("submit_proof")["properties"]
            .get("tokens_used")
            .is_some());
        // report_failure pins the failure_class enum to the validation list.
        assert_eq!(
            input_schema("report_failure")["properties"]["failure_class"]["enum"],
            serde_json::to_value(FAILURE_CLASSES).unwrap()
        );
    }

    #[test]
    fn dispatch_queue_wire_quirks_are_declared() {
        let queue = input_schema("get_dispatch_queue");
        // A present required_tags is always rejected by DispatchQuery::parse,
        // so the honest schema does not offer it.
        assert!(queue["properties"].get("required_tags").is_none());
        // limit and ready_only are read as text on the wire.
        assert_eq!(queue["properties"]["limit"]["type"], json!("string"));
        assert_eq!(queue["properties"]["ready_only"]["type"], json!("string"));
        assert_eq!(
            queue["properties"]["ready_only"]["enum"],
            json!(["true", "false"])
        );
    }

    #[test]
    fn pause_category_and_priority_bounds_mirror_domain_validators() {
        // set_node_dispatch.category is validated by validate_pause_category
        // against pm_domain::DISPATCH_PAUSE_CATEGORIES.
        let dispatch = input_schema("set_node_dispatch");
        assert_eq!(
            dispatch["properties"]["category"]["enum"],
            serde_json::to_value(pm_domain::DISPATCH_PAUSE_CATEGORIES).unwrap()
        );
        // create_task / update_task_policy priority go through
        // validate_task_priority (1..=100).
        assert_eq!(
            input_schema("create_task")["properties"]["priority"]["minimum"],
            json!(1)
        );
        assert_eq!(
            input_schema("create_task")["properties"]["priority"]["maximum"],
            json!(100)
        );
        assert_eq!(
            input_schema("update_task_policy")["properties"]["priority"]["minimum"],
            json!(1)
        );
        assert_eq!(
            input_schema("update_task_policy")["properties"]["priority"]["maximum"],
            json!(100)
        );
    }

    #[test]
    fn upstream_exemption_list_matches_the_cold_fallback_catalog() {
        // Bidirectional lockstep: the exemption list and the cold-fallback
        // catalog must stay exactly equal. A one-directional check would let
        // stale exemption entries (and their empty schemas) survive a tool's
        // migration out of COLD_FALLBACK_TOOLS silently.
        use crate::mcp::catalog::COLD_FALLBACK_TOOLS;
        use std::collections::BTreeSet;
        let cold: BTreeSet<&str> = COLD_FALLBACK_TOOLS.iter().copied().collect();
        let upstream: BTreeSet<&str> = UPSTREAM_CONTRACT_TOOLS.iter().copied().collect();
        assert_eq!(
            cold, upstream,
            "UPSTREAM_CONTRACT_TOOLS must equal COLD_FALLBACK_TOOLS in both directions"
        );
    }

    #[test]
    fn dispatch_and_routing_handler_pins() {
        // Review round 1 (YiMing-N8S, audited at 44cd404): the service layer
        // rejects empty or >50 node ids, and validate_model_tier accepts "" to
        // clear min_tier/preferred_tier (difficulty keeps no empty value).
        let dispatch = input_schema("set_node_dispatch");
        assert_eq!(dispatch["required"], json!(["node_ids", "paused"]));
        assert_eq!(dispatch["properties"]["node_ids"]["minItems"], json!(1));
        assert_eq!(dispatch["properties"]["node_ids"]["maxItems"], json!(50));
        let routing = input_schema("set_node_routing");
        assert_eq!(
            routing["properties"]["min_tier"]["enum"],
            json!(["S", "A", "B", "C", ""])
        );
        assert_eq!(
            routing["properties"]["preferred_tier"]["enum"],
            json!(["S", "A", "B", "C", ""])
        );
        assert_eq!(
            routing["properties"]["difficulty"]["enum"],
            json!(["hard", "normal", "chore"])
        );
        // submit_refinement's child specs keep the strict enum: parse_child_specs
        // rejects "" there.
        let refinement = input_schema("submit_refinement");
        assert_eq!(
            refinement["properties"]["child_specs"]["items"]["properties"]["min_tier"]["enum"],
            json!(["S", "A", "B", "C"])
        );
    }
}
