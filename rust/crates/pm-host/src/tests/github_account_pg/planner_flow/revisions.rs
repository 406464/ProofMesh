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
