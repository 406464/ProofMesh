//! A request authenticated before a Planner audit must not use its old quota.
use super::*;
use std::time::Duration;

fn identity(role: &str) -> McpSession {
    McpSession::from_auth(AuthContext {
        member_id: Some("Plan".into()),
        primary_role: Some(role.into()),
        roles: [role.into(), "draft_verifier".into()].into(),
        pat_id: Some("test-planner-pat".into()),
        ..Default::default()
    })
}

async fn auto_claim(
    mcp: &McpService<PgRepositories>,
    session: &McpSession,
    task: &str,
) -> Result<Value, String> {
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"claim_node","arguments":{"task_id":task,"model_id":"gpt-6-luna"}}});
    let McpOutcome::Reply(reply) = mcp.dispatch(session, &request, 100.).await else {
        panic!("expected MCP reply")
    };
    let result = &reply["result"];
    let text = result["content"][0]["text"].as_str().unwrap();
    if result["isError"] == true {
        return Err(text.to_owned());
    }
    Ok(serde_json::from_str(text).unwrap())
}

async fn concurrent_downgrade(retain_prover: bool) {
    let Some((pool, cleanup)) = fixture().await else {
        return;
    };
    sqlx::raw_sql(
        r#"INSERT INTO github_members(github_id, login, member_id, roles, joined_at)
           VALUES (1,'plan','Plan','["planner","draft_verifier"]',1);
           INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend)
           VALUES ('a','Demo.A','True','[]','lean'),('b','Demo.B','True','[]','lean');
           INSERT INTO nodes(task_id,node_id,status,statement,imports)
           VALUES ('a','held','OPEN','True','[]'),('b','next','OPEN','True','[]');"#,
    )
    .execute(pool.pool())
    .await
    .unwrap();
    let mcp = catalog_mcp_with_config(
        PgRepositories::new(pool.clone()),
        McpConfig {
            max_active_leases_per_member: Some(1),
            max_active_leases_per_planner: 2,
            ..Default::default()
        },
    )
    .await;
    let planner = identity("planner");
    if retain_prover {
        // Keep an ordinary lease so the restored Prover has no spare quota.
        assert_eq!(
            auto_claim(&mcp, &identity("prover"), "a").await.unwrap()["node_id"],
            "held"
        );
    }
    let mut audit = pool.pool().begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar(
        "UPDATE github_members SET roles=$1 WHERE member_id='Plan' RETURNING pg_backend_pid()",
    )
    .bind(if retain_prover {
        r#"["prover","draft_verifier"]"#
    } else {
        r#"["draft_verifier"]"#
    })
    .fetch_one(&mut *audit)
    .await
    .unwrap();
    // Commit only when the actual auto-claim transaction is waiting behind
    // the audit. No timing assumption about the dispatch preview is needed.
    let (claimed, ()) = tokio::join!(auto_claim(&mcp, &planner, "b"), async {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let blocked: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))",
                )
                .bind(pid)
                .fetch_one(pool.pool())
                .await
                .unwrap();
                if blocked { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("claim must wait on the member row");
        audit.commit().await.unwrap();
    });
    let state: (String, i32, i64) = sqlx::query_as(
        "SELECT status,lease_epoch,(SELECT COUNT(*) FROM contribution_sessions
         WHERE node_id='next' AND outcome='ACTIVE') FROM nodes WHERE node_id='next'",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert_eq!(state, ("OPEN".to_owned(), 0, 0));
    assert_eq!(claimed.unwrap_err(), "planner role required");
    if retain_prover {
        let denied = auto_claim(&mcp, &identity("prover"), "b")
            .await
            .unwrap_err();
        assert!(denied.contains("LEASE_LIMIT_REACHED"), "{denied}");
    }
    pool.close().await;
    cleanup.finish().await;
}

#[tokio::test]
async fn auto_claim_rechecks_downgrade_to_verifier() {
    concurrent_downgrade(false).await;
}

#[tokio::test]
async fn auto_claim_rechecks_downgrade_to_prover_and_uses_fresh_quota() {
    concurrent_downgrade(true).await;
}
