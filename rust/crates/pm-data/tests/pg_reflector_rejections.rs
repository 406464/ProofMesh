//! PG16 reporting contract for the admin-only reflector evidence view.
use pm_data::{PgPoolConfig, PgPoolHandle};
use serde_json::json;
use std::env;

#[path = "common/test_schema.rs"]
mod test_schema;

#[tokio::test]
async fn reflector_counts_only_authoritative_rejections_across_mcp_replans_and_v4() {
    let Ok(dsn) = env::var("PROOFMESH_DATABASE_URL") else {
        assert_ne!(env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref(), Ok("1"));
        eprintln!("Skipping reflector PG16 test");
        return;
    };
    let schema = test_schema::create_and_migrate(&dsn, "pm_reflector").await;
    let pool = PgPoolHandle::connect(&PgPoolConfig::new(&dsn).with_schema(&schema))
        .await
        .unwrap();
    sqlx::raw_sql(r#"
        INSERT INTO tasks(task_id,module_name,frozen_statement,imports,allowed_imports,backend,status)
            VALUES ('t','Demo','theorem root : True','["Init"]','["Init"]','lean','ACTIVE');
        INSERT INTO nodes(task_id,node_id,statement,imports,difficulty,status)
            VALUES ('t','n','True','["Init"]','normal','OPEN');
        INSERT INTO pm_projects(project_id,title,owner_id,members)
            VALUES ('p','Demo','alice',ARRAY['alice']);
        INSERT INTO pm_bench_manifests VALUES ('p','b','1','{}');
        INSERT INTO pm_project_benches VALUES ('p','b','1',1,true);
        INSERT INTO pm_work_items(project_id,work_id,bench_id,manifest_version,kind,title,spec,created_by)
            VALUES ('p','w','b','1','decomposition','Work','{}','alice');
        INSERT INTO pm_deliveries(project_id,delivery_id,work_id,version,author_id,lease_epoch,request_id,
                                  kind,input_fingerprint,config_sha256,evidence_level,content,content_sha256)
            VALUES ('p','d','w',1,'alice',1,'req','decomposition','fp',repeat('a',64),'L1','{}',repeat('b',64));
        INSERT INTO pm_delivery_verifications(
            project_id,delivery_id,work_id,work_version,bench_id,manifest_version,delivery_kind,
            capability,delivery_content_sha256,dispatch_state,outcome,receipt_json)
            VALUES ('p','d','w',1,'b','1','decomposition','lean4:l1-glue',repeat('b',64),'completed','failed',
                    '{"trusted":true,"outcome":"failed","failure_class":"proof_rejected","detail":"REFLECTOR_UNUSED_CHILD"}');
    "#).execute(pool.pool()).await.unwrap();
    let rejection = json!({
        "ok":false, "verified":false, "trusted":true, "outcome":"failed", "retryable":false,
        "execution_class":"PROOF_REJECTED", "error_code":"REFLECTOR_TRIVIAL_CHILD"
    });
    let mut untrusted = rejection.clone();
    untrusted["trusted"] = false.into();
    let mut diagnostic = rejection.clone();
    diagnostic["error_code"] = "COMPILE_ERROR".into();
    diagnostic["diagnostic"] = "REFLECTOR_UNUSED_CHILD".into();
    let mut inconclusive = rejection.clone();
    inconclusive["error_code"] = "REFLECTOR_PROBE_INCONCLUSIVE".into();
    for (index, (operation, member, result)) in [
        ("submit_skeleton", "alice", rejection.to_string()),
        ("submit_refinement", "alice", rejection.to_string()),
        ("propose_replan", "alice", rejection.to_string()),
        ("replan_node", "alice", rejection.to_string()),
        ("submit_proof", "alice", rejection.to_string()),
        ("submit_skeleton", "bob", rejection.to_string()),
        ("submit_skeleton", "alice", untrusted.to_string()),
        ("submit_skeleton", "alice", diagnostic.to_string()),
        ("submit_skeleton", "alice", inconclusive.to_string()),
        ("submit_skeleton", "alice", "\"REFLECTOR_broken".into()),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "INSERT INTO external_verification_jobs(
              job_id,operation,node_id,task_id,node_version,lease_epoch,agent_id,member_id,authenticated_member,
              submission_id,request_digest,payload_json,verifier_target,verifier_request_id,verifier_request_json,
              status,pending,result_json,created_at,updated_at)
             VALUES ($1,$2,'n','t',1,1,'instance','alice',$3,$1,'digest','{}','trusted',$1,'{}','DONE',false,$4,1,2)",
        )
        .bind(format!("vj_{index:032x}"))
        .bind(operation)
        .bind(member)
        .bind(result)
        .execute(pool.pool())
        .await
        .unwrap();
    }
    let counts: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT member_id,error_code,rejection_count FROM member_reflector_rejections ORDER BY error_code",
    )
    .fetch_all(pool.pool())
    .await
    .unwrap();
    pool.close().await;
    test_schema::drop(&dsn, &schema).await;
    assert_eq!(
        counts,
        vec![
            ("alice".into(), "REFLECTOR_TRIVIAL_CHILD".into(), 4),
            ("alice".into(), "REFLECTOR_UNUSED_CHILD".into(), 1),
        ]
    );
}
