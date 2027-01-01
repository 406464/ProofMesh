use super::{expect, json, Fixture, Value, APPLY, STATUS};

const LIMIT: &str = "planner_hourly_task_limit_default";
const SETTINGS: &str = "/api/admin/settings";
const QUOTA: &str = "/api/admin/members/Octo/quota";

fn task(idx: usize) -> Value {
    json!({
        "task_id": format!("t{idx}"), "root_node_id": format!("r{idx}"),
        "module_name": format!("Demo.Example{idx}"),
        "frozen_statement": "theorem goal : True",
    })
}

async fn instructions(f: &Fixture, token: &str) -> String {
    let body = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-03-26","capabilities":{},
        "clientInfo":{"name":"test","version":"1"}
    }});
    let reply = expect(f.post("/mcp", token, body), 200).await;
    reply["result"]["instructions"].as_str().unwrap().to_owned()
}

fn assert_limited(error: &Value) {
    assert_eq!(error["error"], "PLANNER_TASK_RATE_LIMITED", "{error}");
    assert_eq!(error["limit_per_hour"], 2);
    assert_eq!(error["used_in_last_hour"], 2);
    assert!((1..=3600).contains(&error["retry_after_seconds"].as_i64().unwrap()));
    assert_eq!(error["feedback_url"], "/account?tab=feedback");
    assert!(error["ai_hint"].as_str().unwrap().contains("反馈"));
}

async fn create(f: &Fixture, pat: &str, idx: usize, mcp: bool) -> bool {
    let mut body = task(idx);
    if mcp {
        body["action"] = json!("create");
        let rpc = json!({"jsonrpc":"2.0","id":idx,"method":"tools/call",
            "params":{"name":"manage_task","arguments":body}});
        let reply = expect(f.post("/mcp", pat, rpc), 200).await;
        let result = &reply["result"];
        if result["isError"] == false {
            return true;
        }
        assert_eq!(result["isError"], true, "{reply}");
        assert_limited(&result["structuredContent"]);
        let fallback: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(fallback, result["structuredContent"]);
    } else {
        let reply = f.post("/api/tasks", &f.web, body).send().await.unwrap();
        let status = reply.status();
        if status == 201 {
            return true;
        }
        let error: Value = reply.json().await.unwrap();
        assert_eq!(status, 429, "{error}");
        assert_limited(&error);
    }
    false
}

pub(super) async fn check(f: &Fixture) {
    let prover = f.pat("prover").await;
    assert!(instructions(f, &prover).await.contains("proofmesh-planner"));
    expect(f.post(APPLY, &f.web, json!({})), 200).await;
    // A grant on the parent account must not broaden an existing scoped PAT.
    expect(f.post("/api/tasks", &prover, task(0)), 403).await;
    let planner = f.pat("planner").await;
    let welcome = instructions(f, &planner).await;
    assert!(
        welcome.contains("manage_task") && welcome.contains("剩余 2 次"),
        "{welcome}"
    );

    // A browser session and a distinct MCP PAT must compete for the same two slots.
    let (web1, mcp1, web2, mcp2, web3, mcp3) = tokio::join!(
        create(f, &planner, 1, false),
        create(f, &planner, 2, true),
        create(f, &planner, 3, false),
        create(f, &planner, 4, true),
        create(f, &planner, 5, false),
        create(f, &planner, 6, true)
    );
    let results = [web1, mcp1, web2, mcp2, web3, mcp3];
    assert_eq!(results.into_iter().filter(|ok| *ok).count(), 2);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE owner_planner='Octo'")
        .fetch_one(f.pool.pool())
        .await
        .unwrap();
    assert_eq!(count, 2);
    assert!(!create(f, &planner, 7, false).await);
    assert!(!create(f, &planner, 8, true).await);
    assert!(instructions(f, &planner).await.contains("剩余 0 次"));

    let settings = expect(f.get(SETTINGS, &f.admin), 200).await;
    assert_eq!(settings[LIMIT]["value"], 2);
    let update = json!({"key":LIMIT,"value":3,"expected":settings[LIMIT]["version"]});
    expect(f.post(SETTINGS, &f.admin, update), 200).await;
    let status = expect(f.get(STATUS, &planner), 200).await;
    assert_eq!(status["remaining_this_hour"], 1);
    assert_eq!(status["hourly_task_limit_overridden"], false);
    expect(f.post(QUOTA, &f.web, json!({"hourly_task_limit":42})), 403).await;
    expect(f.post(QUOTA, &f.admin, json!({"hourly_task_limit":0})), 200).await;
    expect(f.post(QUOTA, &f.admin, json!({})), 400).await;
    let blocked = expect(f.post("/api/tasks", &f.web, task(9)), 429).await;
    assert_eq!(blocked["limit_per_hour"], 0);
    assert_eq!(blocked["retry_after_seconds"], 0);
    assert_eq!(
        expect(f.get(STATUS, &f.web), 200).await["hourly_task_limit_overridden"],
        true
    );
    expect(
        f.post(QUOTA, &f.admin, json!({"hourly_task_limit":null})),
        200,
    )
    .await;
    expect(f.post("/api/tasks", &f.web, task(9)), 201).await;

    // Neither a change of owner nor a reduced limit can free a slot early.
    // At k=1 all three existing creations must expire first, including the
    // one still fresh. The oldest will expire in only ten minutes.
    sqlx::query("UPDATE tasks SET owner_planner='Admin', created_at=EXTRACT(EPOCH FROM clock_timestamp())-3000 WHERE task_id='t9'")
        .execute(f.pool.pool()).await.unwrap();
    expect(f.post(QUOTA, &f.admin, json!({"hourly_task_limit":1})), 200).await;
    let denied = expect(f.post("/api/tasks", &f.web, task(10)), 429).await;
    assert_eq!(denied["used_in_last_hour"], 3);
    assert!(denied["retry_after_seconds"].as_i64().unwrap() > 3000);
    expect(
        f.post(QUOTA, &f.admin, json!({"hourly_task_limit":null})),
        200,
    )
    .await;
    // Move one task out of the rolling window without sleeping.
    sqlx::query(
        "UPDATE tasks SET created_at=EXTRACT(EPOCH FROM clock_timestamp())-3601 WHERE task_id='t9'",
    )
    .execute(f.pool.pool())
    .await
    .unwrap();
    assert_eq!(
        expect(f.get(STATUS, &f.web), 200).await["remaining_this_hour"],
        1
    );
    expect(f.post("/api/tasks", &f.web, task(10)), 201).await;
    // Even a zero global default must not block a real named admin.
    let settings = expect(f.get(SETTINGS, &f.admin), 200).await;
    let update = json!({"key":LIMIT,"value":0,"expected":settings[LIMIT]["version"]});
    expect(f.post(SETTINGS, &f.admin, update), 200).await;
    expect(f.post("/api/tasks", &f.admin, task(11)), 201).await;
    let status = expect(f.get(STATUS, &f.web), 200).await;
    assert_eq!(status["hourly_task_limit"], 0);
    assert_eq!(status["used_in_last_hour"], 3);
    assert_eq!(status["remaining_this_hour"], 0);
}
