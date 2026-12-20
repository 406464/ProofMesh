//! Constrained metadata filter contract for `search_toolkit_catalog` / `search_knowledge`
//! (Work Package E: zero core topic exemptions in `rust/architecture.toml` #880/#881).
//!
//! Verifies:
//! 1. Equivalence between legacy topic-filter semantics and constrained `metadata_filters`
//!    on the same valid Schema v2 catalog.
//! 2. Explicit fail-closed migration error when legacy `parity_class` is passed via MCP
//!    (never silently dropped to widen search hits) or loaded as a top-level snapshot key.
//! 3. Strict rejection of malformed metadata labels, unknown/non-string types, and >8 filters.
//! 4. True zero hits on unknown metadata values (without widening).
//! 5. Stale / unavailable catalog handling and task-scope authorization boundaries.
//! 6. Research & literature entries matched via `metadata_filters` never gain Lean
//!    `direct_import` eligibility (`only_importable=true` returns 0 non-kit entries).

mod mcp_common;

use mcp_common::{lazy_pg_repo, PgMcpFixture, TaskSeed};
use pm_domain::DomainError;
use pm_service::auth::AuthContext;
use pm_service::mcp::signatures::SignatureIndex;
use pm_service::mcp::toolkit::{ToolkitCatalog, ToolkitSearchFilters};
use pm_service::mcp::{McpConfig, McpOutcome, McpService, McpSession};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

const V2_CATALOG_FIXTURE: &str =
    include_str!("../../pm-host/tests/fixtures/toolkit-catalog-v2.json");

fn auth_for(member: &str, role: &str) -> AuthContext {
    AuthContext {
        member_id: Some(member.into()),
        roles: [role.to_string()].into(),
        primary_role: Some(role.into()),
        ..Default::default()
    }
}

fn unwrap_reply(outcome: McpOutcome) -> Value {
    match outcome {
        McpOutcome::Reply(v) => v,
        other => panic!("expected Reply, got {other:?}"),
    }
}

fn tool_json(reply: &Value) -> Value {
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .expect("MCP tool text response");
    serde_json::from_str(text).expect("tool JSON payload")
}

#[test]
fn metadata_filters_preserve_old_classification_results_and_true_zero_hits() {
    let catalog = ToolkitCatalog::from_json_str(V2_CATALOG_FIXTURE).expect("valid v2 catalog");

    // 1. Old-vs-new result equivalence: `classification=breaks_reflected_hN` matches only
    //    `parity-reflect-1` (research).
    let mut f_reflected = ToolkitSearchFilters::default();
    f_reflected
        .metadata_filters
        .insert("classification".into(), "breaks_reflected_hN".into());
    let reflected = catalog
        .search_with_filters(
            "reflected",
            None,
            None,
            &SignatureIndex::default(),
            None,
            None,
            None,
            false,
            10,
            0,
            &f_reflected,
        )
        .unwrap();
    let ids: Vec<&str> = reflected["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["parity-reflect-1"]);
    assert_eq!(
        reflected["entries"][0]["reuse_mode"],
        json!("research_reference")
    );

    // 2. `classification=harman_type_ii` matches both `parity-kit` (kit) and
    //    `parity-reflect-2` (research), never the caveated literature entry.
    let mut f_harman = ToolkitSearchFilters::default();
    f_harman
        .metadata_filters
        .insert("classification".into(), "harman_type_ii".into());
    let harman = catalog
        .search_with_filters(
            "reflected",
            None,
            None,
            &SignatureIndex::default(),
            None,
            None,
            None,
            false,
            10,
            0,
            &f_harman,
        )
        .unwrap();
    let mut harman_ids: Vec<&str> = harman["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["id"].as_str())
        .collect();
    harman_ids.sort_unstable();
    assert_eq!(harman_ids, vec!["parity-kit", "parity-reflect-2"]);

    // 3. Research entries matched via metadata_filters NEVER gain Lean direct_import eligibility.
    let only_imp = catalog
        .search_with_filters(
            "reflected",
            None,
            None,
            &SignatureIndex::default(),
            None,
            None,
            None,
            true,
            10,
            0,
            &f_harman,
        )
        .unwrap();
    let imp_entries = only_imp["entries"].as_array().unwrap();
    assert_eq!(imp_entries.len(), 1);
    assert_eq!(imp_entries[0]["id"], "parity-kit");
    assert_eq!(imp_entries[0]["kind"], "kit");

    let research_imp = catalog
        .search_with_filters(
            "reflected",
            None,
            None,
            &SignatureIndex::default(),
            None,
            None,
            None,
            true,
            10,
            0,
            &f_reflected,
        )
        .unwrap();
    assert_eq!(research_imp["entries"].as_array().unwrap().len(), 0);

    // 4. Unknown metadata value yields true zero hits (never widens).
    let mut f_unknown = ToolkitSearchFilters::default();
    f_unknown
        .metadata_filters
        .insert("classification".into(), "unknown_bench_tag".into());
    let zero = catalog
        .search_with_filters(
            "reflected",
            None,
            None,
            &SignatureIndex::default(),
            None,
            None,
            None,
            false,
            10,
            0,
            &f_unknown,
        )
        .unwrap();
    assert_eq!(zero["entries"].as_array().unwrap().len(), 0);

    // 5. Legacy top-level `parity_class` field in a snapshot is rejected on load.
    let legacy_snapshot = V2_CATALOG_FIXTURE.replace(
        "\"metadata\": {\n        \"classification\": \"breaks_reflected_hN\"\n      }",
        "\"parity_class\": \"breaks_reflected_hN\"",
    );
    assert!(
        ToolkitCatalog::from_json_str(&legacy_snapshot).is_err(),
        "legacy top-level parity_class must fail closed on catalog load"
    );
}

#[tokio::test]
async fn mcp_rejects_legacy_parity_class_and_malformed_metadata_without_widening() {
    let catalog = Arc::new(ToolkitCatalog::from_json_str(V2_CATALOG_FIXTURE).unwrap());
    let svc = McpService::new(
        lazy_pg_repo(),
        McpConfig {
            toolkit_catalog: catalog,
            ..McpConfig::default()
        },
    );

    // Legacy `parity_class` must fail closed with an explicit migration error, never drop the filter.
    let legacy_err = svc
        .toolkit_catalog_search(&json!({
            "query": "reflected",
            "parity_class": "breaks_reflected_hN"
        }))
        .await
        .expect_err("legacy parity_class must be rejected");
    assert!(
        matches!(legacy_err, DomainError::BadRequest(ref msg) if msg.contains("metadata_filters")),
        "unexpected error: {legacy_err:?}"
    );

    // Same fail-closed behavior through canonical `search_knowledge(scope="toolkit")`.
    let prover = McpSession::from_auth(auth_for("ada", "prover"));
    let rpc = unwrap_reply(
        svc.dispatch(
            &prover,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "search_knowledge",
                    "arguments": {
                        "scope": "toolkit",
                        "query": "reflected",
                        "parity_class": "harman_type_ii"
                    }
                }
            }),
            100.0,
        )
        .await,
    );
    assert_eq!(
        rpc["result"]["isError"],
        json!(true),
        "legacy parity_class via search_knowledge must fail closed: {rpc}"
    );
    let err_text = rpc["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        err_text.contains("metadata_filters"),
        "expected migration hint in MCP tool error: {err_text}"
    );

    // Bad metadata_filters labels, non-object, non-string, and >8 keys all return BadRequest.
    let mut nine_keys = serde_json::Map::new();
    for i in 0..9 {
        nine_keys.insert(format!("k_{i}"), json!("v1"));
    }
    for bad_args in [
        json!({"query": "reflected", "metadata_filters": "not-an-object"}),
        json!({"query": "reflected", "metadata_filters": {"BadKey": "v1"}}),
        json!({"query": "reflected", "metadata_filters": {"classification": ""}}),
        json!({"query": "reflected", "metadata_filters": {"classification": 42}}),
        json!({"query": "reflected", "metadata_filters": {"classification": "bad value"}}),
        json!({"query": "reflected", "metadata_filters": Value::Object(nine_keys)}),
    ] {
        let err = svc
            .toolkit_catalog_search(&bad_args)
            .await
            .expect_err(&format!("expected BadRequest for {bad_args}"));
        assert!(
            matches!(err, DomainError::BadRequest(_)),
            "expected BadRequest for {bad_args}, got {err:?}"
        );
    }

    // Valid constrained metadata_filters through `search_knowledge` succeeds and returns expected hit.
    let ok_reply = tool_json(&unwrap_reply(
        svc.dispatch(
            &prover,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "search_knowledge",
                    "arguments": {
                        "scope": "toolkit",
                        "query": "reflected",
                        "metadata_filters": {"classification": "breaks_reflected_hN"}
                    }
                }
            }),
            100.0,
        )
        .await,
    ));
    let entries = ok_reply["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["id"], "parity-reflect-1");

    // Discovery schema advertises `metadata_filters` and no longer advertises `parity_class`.
    let listed = unwrap_reply(
        svc.dispatch(
            &prover,
            &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {}}),
            100.0,
        )
        .await,
    );
    let sk = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "search_knowledge")
        .expect("search_knowledge schema");
    let props = sk["inputSchema"]["properties"].as_object().unwrap();
    assert!(props.contains_key("metadata_filters"));
    assert!(!props.contains_key("parity_class"));

    // Stale / unavailable catalog source returns `available: false` cleanly.
    let unavail_svc = McpService::new(lazy_pg_repo(), McpConfig::default());
    let unavail = unavail_svc
        .toolkit_catalog_search(&json!({
            "query": "reflected",
            "metadata_filters": {"classification": "harman_type_ii"}
        }))
        .await
        .unwrap();
    assert_eq!(unavail["available"], false);
}

#[tokio::test]
async fn metadata_filters_respect_task_scope_and_never_promote_research_to_importable() {
    let Some(fx) = PgMcpFixture::new().await else {
        return;
    };
    fx.seed_task(TaskSeed {
        task_id: "t-allow".into(),
        module_name: "Task.Allow".into(),
        allowed_imports: vec!["Custom.Kit".into()],
        ..Default::default()
    })
    .await;
    fx.seed_task(TaskSeed {
        task_id: "t-deny".into(),
        module_name: "Task.Deny".into(),
        allowed_imports: vec!["Mathlib".into()],
        ..Default::default()
    })
    .await;

    let catalog = Arc::new(ToolkitCatalog::from_json_str(V2_CATALOG_FIXTURE).unwrap());
    let svc = McpService::new(
        fx.repo.clone(),
        McpConfig {
            toolkit_catalog: catalog,
            ..McpConfig::default()
        },
    );

    // Allowed task sees `parity-kit` as importable, never `parity-reflect-2` (research).
    let allowed = svc
        .toolkit_catalog_search(&json!({
            "query": "reflected",
            "task_id": "t-allow",
            "only_importable": true,
            "metadata_filters": {"classification": "harman_type_ii"}
        }))
        .await
        .unwrap();
    let entries = allowed["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["id"], "parity-kit");
    assert_eq!(entries[0]["importable_in_task"], true);

    // Denied task (scope does not allow `Custom.Kit`) sees zero importable entries.
    let denied = svc
        .toolkit_catalog_search(&json!({
            "query": "reflected",
            "task_id": "t-deny",
            "only_importable": true,
            "metadata_filters": {"classification": "harman_type_ii"}
        }))
        .await
        .unwrap();
    assert_eq!(denied["entries"].as_array().unwrap().len(), 0);

    // Nonexistent task fails closed with NotFound.
    let missing = svc
        .toolkit_catalog_search(&json!({
            "query": "reflected",
            "task_id": "t-missing",
            "metadata_filters": BTreeMap::from([("classification", "harman_type_ii")])
        }))
        .await
        .expect_err("missing task must return NotFound");
    assert!(matches!(missing, DomainError::NotFound(_)));

    // Unauthorized verifier-only session cannot invoke `search_knowledge`.
    let verifier = McpSession::from_auth(auth_for("worker", "verifier"));
    let denied_rpc = unwrap_reply(
        svc.dispatch(
            &verifier,
            &json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": {
                    "name": "search_knowledge",
                    "arguments": {
                        "scope": "toolkit",
                        "query": "reflected",
                        "metadata_filters": {"classification": "harman_type_ii"}
                    }
                }
            }),
            100.0,
        )
        .await,
    );
    assert!(
        denied_rpc.get("error").is_some(),
        "verifier role must be rejected on search_knowledge: {denied_rpc}"
    );

    fx.finish().await;
}
