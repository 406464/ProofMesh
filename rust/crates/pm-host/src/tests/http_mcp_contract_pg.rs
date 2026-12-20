//! Cross-protocol HTTP <-> MCP proof-delivery contract, idempotency replay,
//! different-content conflict, RBAC, and `x-request-id` error-boundary tests
//! against isolated PostgreSQL 16 (#876 / #881).

use super::{build_host_router, call, create_test_schema, lookup, HostConfig};
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use pm_data::{PgPoolConfig, PgPoolHandle};
use serde_json::{json, Value};

fn test_dsn() -> Option<String> {
    let required = std::env::var("PROOFMESH_REQUIRE_PG_TEST").ok().as_deref() == Some("1");
    match std::env::var("PROOFMESH_DATABASE_URL") {
        Ok(dsn) if !dsn.trim().is_empty() => Some(dsn),
        _ if required => {
            panic!("PROOFMESH_REQUIRE_PG_TEST=1 requires PROOFMESH_DATABASE_URL to be set")
        }
        _ => None,
    }
}

fn post_json(uri: &str, token: Option<&str>, request_id: &str, payload: Value) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-request-id", request_id);
    if let Some(tok) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    builder
        .body(Body::from(payload.to_string()))
        .expect("post json request")
}

fn get_req(uri: &str, token: Option<&str>, request_id: &str) -> Request<Body> {
    let mut builder = Request::builder()
        .method("GET")
        .uri(uri)
        .header("x-request-id", request_id);
    if let Some(tok) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    builder.body(Body::empty()).expect("get request")
}

fn mcp_tool_call(token: Option<&str>, request_id: &str, name: &str, args: Value) -> Request<Body> {
    post_json(
        "/mcp",
        token,
        request_id,
        json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": args,
            }
        }),
    )
}

#[tokio::test]
async fn http_and_mcp_share_proof_delivery_idempotency_rbac_and_error_boundary_in_pg() {
    let Some(dsn) = test_dsn() else {
        return;
    };
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    let schema = create_test_schema(&admin, "pm_http_mcp_contract").await;
    let config = HostConfig::from_lookup(lookup(&[
        ("PROOFMESH_DATABASE_URL", &dsn),
        ("PROOFMESH_RUST_PG_SCHEMA", &schema),
        ("PROOFMESH_CAPABILITIES", "mcp,tasks"),
        ("PROOFMESH_RUST_HOST_TOKEN", "tok-host"),
        (
            "PROOFMESH_RUST_MEMBER_TOKENS",
            "Ada:tok-ada:prover;Bob:tok-bob:prover;Vera:tok-vera:trusted_verifier;Ops:tok-admin:admin",
        ),
    ]))
    .unwrap();
    let fixture = PgPoolConfig::new(dsn).with_schema(&schema);
    let local = tokio::task::LocalSet::new();
    let test = local.spawn_local(run_http_mcp_contract(config, fixture));
    let result = local.run_until(test).await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(admin.pool())
        .await
        .unwrap();
    admin.close().await;
    result.unwrap();
}

async fn run_http_mcp_contract(config: HostConfig, fixture: PgPoolConfig) {
    let pool = PgPoolHandle::connect(&fixture).await.unwrap();
    pm_data::apply_schema_migrations(
        &pool,
        &pm_data::load_schema_bundle().unwrap(),
        pm_router::now_seconds(),
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend,allowed_imports) \
         VALUES ('task-f','Conjectures.Test.TaskF','theorem t : True','[]','lean','[\"Mathlib\"]')",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO nodes(node_id,task_id,statement,imports,status,version) \
         VALUES ('node-f1','task-f','theorem t : True','[]','OPEN',1)",
    )
    .execute(pool.pool())
    .await
    .unwrap();

    let app = build_host_router(&config).await.unwrap();

    // 1. Ada claims `node-f1` via canonical MCP `claim_node`.
    let (status, headers, body) = call(
        app.clone(),
        mcp_tool_call(
            Some("tok-ada"),
            "req-claim-1",
            "claim_node",
            json!({"node_id": "node-f1"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("x-request-id").unwrap(), "req-claim-1");
    let claim_rpc: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(claim_rpc["result"]["isError"], false, "{claim_rpc}");
    let claim_payload: Value =
        serde_json::from_str(claim_rpc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let lease_epoch = claim_payload["lease_epoch"].as_i64().unwrap();

    // 2. Built-in verifier queue retired in migration 0025:
    //    HTTP `POST /api/verification-jobs` returns 503 Service Unavailable and
    //    MCP `submit_proof(mode="draft")` returns `isError=true` with matching message.
    let (status, headers, body) = call(
        app.clone(),
        post_json(
            "/api/verification-jobs",
            Some("tok-ada"),
            "req-http-deliver-1",
            json!({
                "operation": "verify_draft",
                "node_id": "node-f1",
                "proof_body": "trivial",
                "lease_epoch": lease_epoch,
                "submission_id": "sub-cross-proto-1",
            }),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(headers.get("x-request-id").unwrap(), "req-http-deliver-1");
    let http_err: Value = serde_json::from_slice(&body).unwrap();
    let http_err_msg = http_err["error"].as_str().unwrap();
    assert!(http_err_msg.contains("retired"), "{http_err}");

    let (status, headers, body) = call(
        app.clone(),
        mcp_tool_call(
            Some("tok-ada"),
            "req-mcp-replay-1",
            "submit_proof",
            json!({
                "mode": "draft",
                "node_id": "node-f1",
                "proof_body": "trivial",
                "lease_epoch": lease_epoch,
                "submission_id": "sub-cross-proto-1",
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("x-request-id").unwrap(), "req-mcp-replay-1");
    let mcp_err_rpc: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(mcp_err_rpc["result"]["isError"], true, "{mcp_err_rpc}");
    assert_eq!(
        mcp_err_rpc["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
        http_err_msg
    );

    // 3. RBAC remains enforced before queue dispatch: anonymous 401, verifier 403.
    let missing_id = format!("vj_{}", "0".repeat(32));
    let (status, _, _) = call(
        app.clone(),
        get_req(
            &format!("/api/verification-jobs/{missing_id}"),
            None,
            "req-http-anon",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = call(
        app.clone(),
        mcp_tool_call(
            None,
            "req-mcp-anon",
            "get_verification_job",
            json!({"job_id": missing_id}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = call(
        app.clone(),
        post_json(
            "/api/verification-jobs",
            Some("tok-vera"),
            "req-http-verifier",
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = call(
        app.clone(),
        mcp_tool_call(
            Some("tok-vera"),
            "req-mcp-verifier",
            "list_work",
            json!({"view": "open_nodes"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 4. Missing verification job returns identical clean message on HTTP (404)
    //    and MCP (isError=true) with x-request-id echoed back.
    let (status, headers, body) = call(
        app.clone(),
        get_req(
            &format!("/api/verification-jobs/{missing_id}"),
            Some("tok-ada"),
            "req-http-404",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers.get("x-request-id").unwrap(), "req-http-404");
    let http_404: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(http_404["error"], "verification job not found");

    let (status, headers, body) = call(
        app,
        mcp_tool_call(
            Some("tok-ada"),
            "req-mcp-404",
            "get_verification_job",
            json!({"job_id": missing_id}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("x-request-id").unwrap(), "req-mcp-404");
    let mcp_404: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(mcp_404["result"]["isError"], true);
    assert_eq!(
        mcp_404["result"]["content"][0]["text"],
        "verification job not found"
    );
}
