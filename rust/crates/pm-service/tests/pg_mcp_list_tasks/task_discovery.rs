use super::*;

#[tokio::test]
async fn prover_task_discovery_is_paged_and_does_not_grant_planner_access() {
    let Some((pool, cleanup)) = fixture().await else {
        return;
    };
    sqlx::query(
        r#"INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend,tags)
        SELECT 't-' || n, 'Demo', 'True', '[]', 'lean',
          CASE WHEN n % 2 = 0 THEN '["a","b"]' ELSE '["a"]' END
        FROM generate_series(10,34) n"#,
    )
    .execute(pool.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO nodes(task_id,node_id,status,statement,imports) VALUES
         ('t-13','n13','OPEN','True','[]'),('t-18','n18','OPEN','True','[]'),
         ('t-24','n24','OPEN','True','[]')",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    let service = catalog_mcp(PgRepositories::new(pool.clone())).await;
    let session = |role: &str| {
        McpSession::from_auth(AuthContext {
            member_id: Some("Ada".into()),
            primary_role: Some(role.into()),
            roles: BTreeSet::from([role.to_owned()]),
            ..Default::default()
        })
    };
    let prover = session("prover");
    let planner = session("planner");
    let call = async |who: &McpSession, arguments: Value| {
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"list_work","arguments":arguments}});
        let McpOutcome::Reply(response) = service.dispatch(who, &request, 1_700_000_000.).await
        else {
            panic!("expected reply")
        };
        response
    };
    let parse = |response: Value| {
        assert_eq!(response["result"]["isError"], false, "{response}");
        serde_json::from_str::<Value>(response["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()
    };

    let first = parse(call(&prover, json!({"view":"tasks"})).await);
    assert_eq!(first["items"].as_array().unwrap().len(), 20);
    assert_eq!(first["total"], 25);
    assert_eq!(first["limit"], 20);
    assert_eq!(first["offset"], 0);
    assert_eq!(first["has_more"], true);
    assert_eq!(first["next_offset"], 20);
    assert_eq!(first["items"][0]["task_id"], "t-10");
    for key in [
        "nodes",
        "frozen_statement",
        "merged_source",
        "solvability",
        "co_planners",
    ] {
        assert!(first["items"][0].get(key).is_none());
    }
    let second = parse(
        call(
            &prover,
            json!({"view":"tasks","offset":first["next_offset"]}),
        )
        .await,
    );
    assert_eq!(second["items"][0]["task_id"], "t-30");
    assert_eq!(second["items"].as_array().unwrap().len(), 5);
    assert_eq!(second["has_more"], false);
    assert!(second["next_offset"].is_null());
    // MCP supports arbitrary offsets, not only multiples of the page size.
    let shifted = parse(call(&prover, json!({"view":"tasks","offset":1,"limit":2})).await);
    assert_eq!(
        shifted["items"],
        json!([first["items"][1], first["items"][2]])
    );
    assert_eq!(shifted["total"], 25);
    assert_eq!(shifted["next_offset"], 3);
    assert_eq!(shifted["has_more"], true);
    let beyond = parse(call(&prover, json!({"view":"tasks","offset":100,"limit":100})).await);
    assert_eq!(beyond["total"], 25);
    assert_eq!(beyond["items"], json!([]));
    let filtered = parse(
        call(
            &prover,
            json!({"view":"tasks","ready_only":true,
        "required_tags":["a"," b "],"offset":1,"limit":2}),
        )
        .await,
    );
    assert_eq!(filtered["total"], 2, "{filtered}");
    assert_eq!(filtered["items"][0]["task_id"], "t-24");
    assert_eq!(filtered["items"][0]["ready_open_nodes"], 1);

    for arguments in [
        json!({"view":"tasks","limit":0}),
        json!({"view":"tasks","limit":101}),
        json!({"view":"tasks","offset":-1}),
        json!({"view":"tasks","offset":i64::MAX}),
        json!({"view":"tasks","limit":2.5}),
        json!({"view":"tasks","ready_only":1}),
        json!({"view":"tasks","required_tags":[" "]}),
        json!({"view":"tasks","required_tags":vec!["tag"; 33]}),
        json!({"view":"tasks","required_tags":[false]}),
        json!({"view":"tasks","after_node_id":"n24"}),
        json!({"view":"open_nodes"}),
    ] {
        let response = call(&prover, arguments.clone()).await;
        assert_eq!(
            response["result"]["isError"], true,
            "{arguments} → {response}"
        );
    }
    for arguments in [
        json!({"view":"dispatch_queue"}),
        json!({"view":"tasks","managed_only":true}),
    ] {
        assert_eq!(call(&prover, arguments).await["error"]["code"], -32003);
    }
    let mut instance = session("prover");
    assert_eq!(
        call(&session("researcher"), json!({"view":"tasks"})).await["error"]["code"],
        -32003
    );
    instance.auth.instance_enabled = Some(true);
    assert_eq!(
        call(&instance, json!({"view":"tasks"})).await["error"]["code"],
        -32003
    );
    let legacy = parse(call(&planner, json!({"view":"tasks"})).await);
    assert_eq!(legacy.as_array().unwrap().len(), 25);
    assert_eq!(
        parse(call(&planner, json!({"view":"tasks","limit":20})).await),
        first
    );
    pool.close().await;
    cleanup.finish().await;
}
