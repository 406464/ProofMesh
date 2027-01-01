//! Versioned writes guard stale browser tabs, including a later application
//! for the same account, without treating wall-clock seconds as a revision.
use super::{expect, json, with_schema, Fixture, APPLY, AUDIT, STATUS};

const QUEUE: &str = "/api/admin/feedback";
const QUOTA: &str = "/api/admin/members/octo/quota";
const MINE: &str = "/api/me/feedback";

#[tokio::test]
async fn planner_apply_rechecks_roles_after_concurrent_admin_demotion_pg16() {
    use tokio::time::{sleep, timeout, Duration};

    with_schema(|config, db| async move {
        let f = Fixture::new(config, db).await;
        let prover = f.pat("prover").await;
        // Stop the real admin request after it locks and edits the member
        // but before it revokes the PAT. The caller can still authenticate.
        let mut gate = f.pool.begin_read_write().await.unwrap();
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtext('pm_member_pat'),
                 hashtext(current_schema() || ':octo'))",
        )
        .execute(&mut *gate)
        .await
        .unwrap();
        let edit = json!({"action":"roles","github_id":1,"roles":["trusted_verifier"]});
        let admin = expect(f.post("/api/admin/github", &f.admin, edit), 200);
        let apply = async {
            // Observe both lock waits instead of assuming a request won a race.
            let mut blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *gate)
                .await
                .unwrap();
            let pool = f.pool.pool();
            let wait_for_lock = |pid: i32| async move {
                loop {
                    let waiter: Option<i32> = sqlx::query_scalar(
                        "SELECT pid FROM pg_locks WHERE NOT granted
                         AND $1 = ANY(pg_blocking_pids(pid))",
                    )
                    .bind(pid)
                    .fetch_optional(pool)
                    .await
                    .unwrap();
                    if let Some(waiter) = waiter {
                        return waiter;
                    }
                    sleep(Duration::from_millis(5)).await;
                }
            };
            blocker = wait_for_lock(blocker).await;
            let release = async {
                wait_for_lock(blocker).await;
                gate.commit().await.unwrap();
            };
            tokio::join!(expect(f.post(APPLY, &prover, json!({})), 403), release);
        };
        timeout(Duration::from_secs(15), async {
            tokio::join!(admin, apply)
        })
        .await
        .expect("admin and application did not serialize on the member");

        expect(f.get(STATUS, &prover), 401).await;
        let current = expect(f.get(STATUS, &f.web), 200).await;
        assert_eq!(current["roles"], json!(["trusted_verifier"]));
        assert_eq!(current["audit_status"], "none");
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM member_planner_profiles WHERE member_id='Octo'),
                    (SELECT count(*) FROM member_planner_audit WHERE member_id='Octo')",
        )
        .fetch_one(f.pool.pool())
        .await
        .unwrap();
        assert_eq!(counts, (0, 0));
        f.pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn admin_writes_compare_the_profile_after_the_member_lock_pg16() {
    with_schema(|config, db| async move {
        let f = Fixture::new(config, db).await;
        let request = json!({"category":"quota_increase","title":"Quota","body":"More tasks"});
        expect(f.post(MINE, &f.web, request), 201).await;
        let page = expect(f.get(QUEUE, &f.admin), 200).await;
        assert_eq!(page["tickets"][0]["profile_version"], 0);
        let id = page["tickets"][0]["ticket_id"].as_str().unwrap();
        let resolve = format!("{QUEUE}/{id}/resolve");
        let quota = |limit| json!({"hourly_task_limit":limit, "expected_profile_version":0});
        let (a, b) = tokio::join!(
            f.post(QUOTA, &f.admin, quota(4)).send(),
            f.post(QUOTA, &f.admin, quota(5)).send()
        );
        let mut codes = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
        codes.sort_unstable();
        assert_eq!(codes, [200, 409]);
        let search = json!({"action":"search","query":"Octo","offset":0});
        for req in [search, json!({})] {
            let members = expect(f.post("/api/admin/github", &f.admin, req), 200).await;
            let first = &members["members"][0];
            assert_eq!(first["member_id"], "Octo");
            assert_eq!(first["profile_version"], 1);
        }
        let grant = |version| {
            json!({"status":"approved", "admin_reply":"OK",
            "grant_hourly_limit":8, "expected_profile_version":version})
        };
        expect(f.post(&resolve, &f.admin, grant(0)), 409).await;
        let page = expect(f.get(QUEUE, &f.admin), 200).await;
        assert_eq!(page["tickets"][0]["status"], "pending");
        assert_eq!(page["tickets"][0]["profile_version"], 1);
        expect(f.post(&resolve, &f.admin, grant(1)), 200).await;
        let audit = |action, version| {
            json!({"action":action, "member_id":"Octo",
            "cooldown_hours":0, "expected_profile_version":version})
        };
        expect(f.post(APPLY, &f.web, json!({})), 200).await;
        let page = expect(f.get(QUEUE, &f.admin), 200).await;
        assert_eq!(page["provisional_planners"][0]["profile_version"], 3);
        expect(f.post(AUDIT, &f.admin, audit("approve", 3)), 200).await;
        expect(f.post(AUDIT, &f.admin, audit("revoke", 3)), 409).await;
        let current = expect(f.get(STATUS, &f.web), 200).await;
        assert_eq!(current["audit_status"], "approved");
        expect(f.post(AUDIT, &f.admin, audit("revoke", 4)), 200).await;
        expect(f.post(APPLY, &f.web, json!({})), 200).await;
        expect(f.post(AUDIT, &f.admin, audit("approve", 3)), 409).await;
        let current = expect(f.get(STATUS, &f.web), 200).await;
        assert_eq!(current["audit_status"], "provisional");
        assert_eq!(current["hourly_task_limit"], 8);
        f.pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn verifier_account_feedback_does_not_grant_planner_access_pg16() {
    with_schema(|config, db| async move {
        let f = Fixture::new(config, db).await;
        for role in ["draft_verifier", "trusted_verifier"] {
            sqlx::query("UPDATE github_members SET roles=$1 WHERE github_id=1")
                .bind(json!([role]).to_string())
                .execute(f.pool.pool())
                .await
                .unwrap();
            let req = json!({"category":"general","title":"Node","body":"Help"});
            expect(f.post(MINE, &f.web, req), 201).await;
            expect(f.get(MINE, &f.web), 200).await;
            expect(f.get(STATUS, &f.web), 200).await;
            expect(f.post(APPLY, &f.web, json!({})), 403).await;
            expect(f.get(QUEUE, &f.web), 403).await;
        }
        f.pool.close().await;
    })
    .await;
}

async fn check_revoked_leases(f: &Fixture, keep_prover: bool) {
    let db = f.pool.pool();
    if keep_prover {
        expect(f.post(APPLY, &f.web, json!({})), 200).await;
    } else {
        // A pre-existing Planner + Verifier grant with no prior Prover grant.
        sqlx::query(
            r#"UPDATE github_members SET roles='["planner","draft_verifier"]' WHERE github_id=1"#,
        )
        .execute(db)
        .await
        .unwrap();
    }
    let prover = f.pat("prover").await;
    sqlx::raw_sql(
        "INSERT INTO prover_instances(member_id,slot,agent_id,session_hash,last_seen_at) VALUES
            ('Octo',1,'Octo:1','web-live',extract(epoch FROM clock_timestamp())),
            ('Octo',2,'Octo:2','web-expired',1);
         INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend)
            VALUES ('t','Demo','True','[]','lean');
         INSERT INTO nodes(node_id,task_id,statement,imports,status,claimed_by,lease_epoch,
                           lease_started_at,lease_expires_at)
            SELECT id,'t','True','[]','LEASED',agent,1,10,extract(epoch FROM now())+2592000
            FROM (VALUES ('direct','Octo'),('named','Octo:planner'),('web','Octo:1'),
                         ('expired','Octo:2'),('other','Octopus:1'),('flight','Octo')) v(id,agent);
         INSERT INTO contribution_sessions(task_id,node_id,lease_epoch,agent_id,member_key,
                                           started_at,last_activity_at)
            SELECT task_id,node_id,lease_epoch,claimed_by,split_part(claimed_by,':',1),10,15
            FROM nodes WHERE task_id='t';
         INSERT INTO external_verification_jobs(job_id,operation,node_id,task_id,node_version,
              lease_epoch,agent_id,member_id,submission_id,request_digest,payload_json,
              verifier_target,verifier_request_id,verifier_request_json,created_at,updated_at)
            VALUES ('vj_'||repeat('a',32),'submit_proof','flight','t',1,1,'Octo','Octo','proof',
                    'digest','{}','trusted','request','{}',15,15);
         UPDATE nodes SET status='VERIFYING',verifying_job_id='vj_'||repeat('a',32)
            WHERE node_id='flight';",
    )
    .execute(db)
    .await
    .unwrap();
    let request = json!({"member_id":"octo","action":"revoke"});
    let revoked = expect(f.post(AUDIT, &f.admin, request), 200).await;
    assert_eq!(revoked["revoked_tokens"], if keep_prover { 0 } else { 1 });
    expect(f.get(STATUS, &prover), if keep_prover { 200 } else { 401 }).await;
    let live: Vec<i32> = sqlx::query_scalar(
        "SELECT slot FROM prover_instances WHERE member_id='Octo' AND session_hash IS NOT NULL",
    )
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(live, if keep_prover { vec![1] } else { vec![] });
    let rows: Vec<(String, String, bool, String, bool)> = sqlx::query_as(
        "SELECT n.node_id,n.status,n.claimed_by IS NULL AND n.lease_expires_at IS NULL,
                s.outcome,s.ended_at IS NOT NULL AND s.active_seconds=5
         FROM nodes n JOIN contribution_sessions s USING(task_id,node_id,lease_epoch)
         WHERE n.task_id='t'",
    )
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(rows.len(), 6);
    for (id, status, cleared, outcome, settled) in rows {
        let expected = match id.as_str() {
            "flight" => "VERIFYING",
            "other" => "LEASED",
            "web" if keep_prover => "LEASED",
            _ => "OPEN",
        };
        let released = expected == "OPEN";
        assert_eq!(status, expected, "{id}");
        assert_eq!(cleared, released, "{id}");
        assert_eq!(
            outcome,
            if released { "RELEASED" } else { "ACTIVE" },
            "{id}"
        );
        assert_eq!(settled, released, "{id}");
    }
}

#[tokio::test]
async fn revoke_releases_direct_leases_but_keeps_live_prover_pg16() {
    with_schema(|config, db| async move {
        let f = Fixture::new(config, db).await;
        check_revoked_leases(&f, true).await;
        f.pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn revoke_to_verifier_also_releases_web_leases_pg16() {
    with_schema(|config, db| async move {
        let f = Fixture::new(config, db).await;
        check_revoked_leases(&f, false).await;
        f.pool.close().await;
    })
    .await;
}
