//! The Planner and Prover below are independent sessions of the same member.
use super::{expect, json, with_schema, Fixture, Value, APPLY, AUDIT, STATUS};

async fn tool(f: &Fixture, token: &str, name: &str, args: Value) -> Value {
    let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":name,"arguments":args}});
    let reply = expect(f.post("/mcp", token, call), 200).await;
    reply["result"].clone()
}

async fn revoke_leases(f: &Fixture, editor: bool) {
    let prover = f.pat("prover").await;
    expect(f.post(APPLY, &f.web, json!({})), 200).await;
    let planner = f.pat("planner").await;
    let attached = expect(
        f.post("/api/me/agents/attach", &prover, json!({"slot":1})),
        201,
    )
    .await;
    let slot = attached["agent_id"].as_str().unwrap();
    let db = f.pool.pool();
    sqlx::raw_sql(
        "INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend,owner_planner)
            VALUES ('owned','Demo','True','[]','lean','Octo');
         INSERT INTO nodes(node_id,task_id,statement,imports,status)
            VALUES ('direct','owned','True','[]','OPEN'),
                   ('slot','owned','True','[]','OPEN');",
    )
    .execute(db)
    .await
    .unwrap();
    let result = tool(f, &planner, "claim_node", json!({"node_id":"direct"})).await;
    assert_eq!(result["isError"], false, "{result}");
    let direct_epoch: i32 = sqlx::query_scalar(
        "SELECT lease_epoch FROM nodes WHERE node_id='direct'
         AND lease_expires_at - lease_started_at > 86400",
    )
    .fetch_one(db)
    .await
    .unwrap();
    // A failed concurrent edit must leave the grant and the lease intact.
    let edit = |expected| json!({"action":"roles","github_id":1,"roles":["prover"],"expected_roles":expected});
    if editor {
        expect(
            f.post("/api/admin/github", &f.admin, edit(json!(["prover"]))),
            409,
        )
        .await;
        expect(f.get(STATUS, &planner), 200).await;
        let pending: bool = sqlx::query_scalar(
            "SELECT n.status='LEASED' AND s.outcome='ACTIVE' FROM nodes n
             JOIN contribution_sessions s USING(task_id,node_id,lease_epoch)
             WHERE n.node_id='direct' AND n.lease_epoch=$1",
        )
        .bind(direct_epoch)
        .fetch_one(db)
        .await
        .unwrap();
        assert!(pending);
    } else {
        let result = tool(
            f,
            &planner,
            "claim_node",
            json!({"node_id":"slot","agent_id":slot}),
        )
        .await;
        assert_eq!(result["isError"], true, "{result}");
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Prover slot"),
            "{result}"
        );
    }
    let ordinary_expiry = pm_router::now_seconds() + 120.;
    let updated = sqlx::query(
        "UPDATE nodes SET status='LEASED',claimed_by=$1,lease_member_key='Octo',
             lease_epoch=1,lease_started_at=$2-120,lease_expires_at=$2
         WHERE node_id='slot' AND status='OPEN'",
    )
    .bind(slot)
    .bind(ordinary_expiry)
    .execute(db)
    .await
    .unwrap();
    assert_eq!(updated.rows_affected(), 1);
    sqlx::query(
        "INSERT INTO contribution_sessions(task_id,node_id,lease_epoch,agent_id,member_key,
                                        started_at,last_activity_at)
            VALUES ('owned','slot',1,$1,'Octo',$2,$2)",
    )
    .bind(slot)
    .bind(ordinary_expiry - 120.)
    .execute(db)
    .await
    .unwrap();
    if editor {
        let roles = expect(f.get(STATUS, &planner), 200).await;
        expect(
            f.post("/api/admin/github", &f.admin, edit(roles["roles"].clone())),
            200,
        )
        .await;
    } else {
        for (name, args) in [
            (
                "manage_lease",
                json!({"node_id":"slot","lease_epoch":1,"agent_id":slot,"action":"renew"}),
            ),
            (
                "save_checkpoint",
                json!({"node_id":"slot","lease_epoch":1,"agent_id":slot,
                                       "submission_id":"keep","checkpoint":"by trivial"}),
            ),
        ] {
            let result = tool(f, &planner, name, args).await;
            assert_eq!(result["isError"], true, "{result}");
            assert!(
                result["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("Prover slot"),
                "{result}"
            );
        }
        expect(
            f.post(
                AUDIT,
                &f.admin,
                json!({"action":"revoke","member_id":"Octo"}),
            ),
            200,
        )
        .await;
    }
    expect(f.get(STATUS, &planner), 401).await;
    let status = expect(f.get(STATUS, &prover), 200).await;
    assert_eq!(status["audit_status"], "revoked");
    let leases: Vec<(String, String, String, Option<f64>)> = sqlx::query_as(
        "SELECT n.node_id,n.status,s.outcome,n.lease_expires_at FROM nodes n
           JOIN contribution_sessions s USING(task_id,node_id,lease_epoch)
         WHERE n.task_id='owned' ORDER BY n.node_id",
    )
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(
        leases,
        vec![
            ("direct".into(), "OPEN".into(), "RELEASED".into(), None),
            (
                "slot".into(),
                "LEASED".into(),
                "ACTIVE".into(),
                Some(ordinary_expiry)
            ),
        ]
    );
    let live: bool = sqlx::query_scalar(
        "SELECT session_hash IS NOT NULL FROM prover_instances WHERE agent_id=$1",
    )
    .bind(slot)
    .fetch_one(db)
    .await
    .unwrap();
    assert!(live);
}

#[tokio::test]
async fn editor_demotion_releases_direct_but_not_prover_pg16() {
    with_schema(|config, db| async move {
        let f = Fixture::new(config, db).await;
        revoke_leases(&f, true).await;
        f.pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn planner_cannot_take_or_extend_slot_as_privileged_pg16() {
    with_schema(|config, db| async move {
        let f = Fixture::new(config, db).await;
        revoke_leases(&f, false).await;
        f.pool.close().await;
    })
    .await;
}
