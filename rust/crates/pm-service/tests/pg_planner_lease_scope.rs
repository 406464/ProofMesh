//! Exercise the public MCP tools and PostgreSQL lease transactions together.
use pm_data::{PgPoolConfig, PgPoolHandle, PgRepositories};
use pm_service::auth::AuthContext;
use pm_service::live::{tiers::TierConfig, LiveService};
use pm_service::mcp::{
    McpConfig, McpOutcome, McpService, McpSession, PLANNER_DEFAULT_LEASE_TTL_SECONDS,
};
use serde_json::{json, Value};

fn session(member: Option<&str>, role: &str) -> McpSession {
    McpSession::from_auth(AuthContext {
        member_id: member.map(str::to_owned),
        roles: [role.to_owned()].into(),
        primary_role: Some(role.into()),
        ..Default::default()
    })
}

async fn tool(
    mcp: &McpService<PgRepositories>,
    who: &McpSession,
    name: &str,
    args: Value,
    now: f64,
) -> Result<Value, String> {
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":name,"arguments":args}});
    let McpOutcome::Reply(reply) = mcp.dispatch(who, &request, now).await else {
        panic!("expected an MCP reply")
    };
    let result = &reply["result"];
    let message = result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("unexpected reply: {reply}"));
    if result["isError"] == true {
        return Err(message.to_owned());
    }
    Ok(serde_json::from_str(message).unwrap())
}

#[tokio::test]
async fn planner_lease_privileges_follow_the_task_and_current_role() {
    let Ok(dsn) = std::env::var("PROOFMESH_DATABASE_URL") else {
        assert_ne!(
            std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref(),
            Ok("1")
        );
        return;
    };
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    let mut nonce = [0; 8];
    getrandom::getrandom(&mut nonce).unwrap();
    let schema = format!("pm_planner_lease_{}", hex::encode(nonce));
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(admin.pool())
        .await
        .unwrap();
    let pool = PgPoolHandle::connect(&PgPoolConfig::new(&dsn).with_schema(&schema))
        .await
        .unwrap();
    pm_data::apply_schema_migrations(&pool, &pm_data::load_schema_bundle().unwrap(), 100.)
        .await
        .unwrap();
    sqlx::raw_sql(
        r#"INSERT INTO github_members(github_id,login,member_id,roles,joined_at)
           VALUES (1,'former','former','["prover"]',1);
           INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend,owner_planner,co_planners)
           VALUES ('t','Demo','True','[]','lean','owner','["co","former"]');
           INSERT INTO nodes(task_id,node_id,status,statement,imports)
           SELECT 't',id,'OPEN','True','[]' FROM unnest(ARRAY['held','free','extra','paused']) AS n(id);
           UPDATE nodes SET dispatch_paused=1 WHERE node_id='paused';"#,
    ).execute(pool.pool()).await.unwrap();
    let tiers = TierConfig {
        tier_overrides: vec![("test-model".into(), "S".into())],
        ..Default::default()
    };
    let mcp = McpService::new(
        PgRepositories::new(pool.clone()),
        McpConfig {
            model_tiers: LiveService::new((), (), &Default::default(), tiers).model_tier_catalog(),
            max_active_leases_per_member: Some(1),
            initial_activity_ttl_seconds: 90.,
            default_lease_ttl_seconds: 420.,
            ..Default::default()
        },
    );
    let claim = async |who: &McpSession, id: &str, force: bool| {
        let mut args = json!({"node_id":id, "model_id":"test-model", "force_takeover":force});
        if who.auth.member_id.is_none() {
            args["agent_id"] = json!("host");
        }
        tool(&mcp, who, "claim_node", args, 100.).await
    };
    let outsider = session(Some("other"), "planner");
    let holder = session(Some("holder"), "prover");
    let first = claim(&holder, "held", false).await.unwrap();
    assert_eq!(first["claimed_by"], "holder");
    assert_eq!(
        first["initial_activity_deadline_at"],
        first["lease_expires_at"]
    );
    assert_eq!(
        claim(&outsider, "held", true).await.unwrap_err(),
        "task belongs to another planner"
    );
    let still_held: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM nodes JOIN contribution_sessions USING(node_id,lease_epoch)
         WHERE node_id='held' AND claimed_by='holder' AND outcome='ACTIVE')",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert!(still_held);
    assert_eq!(
        claim(&session(Some("former"), "planner"), "extra", false)
            .await
            .unwrap_err(),
        "planner role required"
    );
    assert!(claim(&outsider, "paused", false)
        .await
        .unwrap_err()
        .contains("paused"));

    sqlx::query("UPDATE tasks SET dispatch_enabled=0 WHERE task_id='t'")
        .execute(pool.pool())
        .await
        .unwrap();
    assert!(claim(&outsider, "free", false)
        .await
        .unwrap_err()
        .contains("dispatch"));
    for (member, role) in [
        (Some("owner"), "planner"),
        (Some("co"), "planner"),
        (Some("admin"), "admin"),
        (None, "planner"),
    ] {
        let result = claim(&session(member, role), "held", true).await.unwrap();
        assert_eq!(result["claimed_by"], member.unwrap_or("host"));
        assert!(result["initial_activity_deadline_at"].is_null());
        assert!(
            result["lease_expires_at"].as_f64().unwrap()
                >= 100. + PLANNER_DEFAULT_LEASE_TTL_SECONDS
        );
    }
    sqlx::query("UPDATE tasks SET dispatch_enabled=1 WHERE task_id='t'")
        .execute(pool.pool())
        .await
        .unwrap();

    // A normal claim on someone else's task honors the site's configured
    // Prover quota, initial countdown and TTL, even if a long TTL is supplied.
    let free = tool(
        &mcp,
        &outsider,
        "claim_node",
        json!({
            "node_id":"free", "model_id":"test-model", "lease_ttl_seconds":90000
        }),
        110.,
    )
    .await
    .unwrap();
    let deadline = free["initial_activity_deadline_at"].as_f64().unwrap();
    let started: f64 =
        sqlx::query_scalar("SELECT lease_started_at FROM nodes WHERE node_id='free'")
            .fetch_one(pool.pool())
            .await
            .unwrap();
    assert!(
        (deadline - started - 90.).abs() < 0.001,
        "{deadline} vs {started}"
    );
    assert_eq!(
        free["lease_expires_at"],
        free["initial_activity_deadline_at"]
    );
    assert!(claim(&outsider, "extra", false)
        .await
        .unwrap_err()
        .contains("LEASE_LIMIT_REACHED"));
    let renew = json!({"action":"renew", "node_id":"free", "lease_epoch":free["lease_epoch"],
                       "lease_ttl_seconds":90000});
    let early = tool(&mcp, &outsider, "manage_lease", renew.clone(), 120.)
        .await
        .unwrap();
    assert_eq!(early["lease_expires_at"], free["lease_expires_at"]);
    let saved = tool(
        &mcp,
        &outsider,
        "save_checkpoint",
        json!({
            "node_id":"free","checkpoint":"by trivial","lease_epoch":free["lease_epoch"],
            "submission_id":"save-1"
        }),
        130.,
    )
    .await
    .unwrap();
    let expiry: f64 = sqlx::query_scalar(
        "SELECT lease_expires_at FROM nodes WHERE node_id='free' AND initial_activity_deadline_at IS NULL"
    ).fetch_one(pool.pool()).await.unwrap();
    // Lock waits use up part of each requested TTL. Compare against
    // the server's clock instead of assuming a fixed request latency.
    let remaining = expiry - saved["saved_at"].as_f64().unwrap();
    assert!((330.0..=420.001).contains(&remaining), "{remaining}");
    let late = tool(&mcp, &outsider, "manage_lease", renew, 140.)
        .await
        .unwrap();
    assert!(
        (330.0..=420.001).contains(&late["remaining_seconds"].as_f64().unwrap()),
        "{late}"
    );

    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(admin.pool())
        .await
        .unwrap();
    admin.close().await;
}
