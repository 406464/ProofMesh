//! #1352: actual MCP dispatch, PG scoring inputs, runtime settings and row locks.
//! Only verifier acceptance is simulated by the parent module's CommitRuntime.

use super::*;
use pm_data::RuntimeSettingsRepository;
use pm_domain::{ActiveLeaseQuota, ClaimCandidate, ClaimNextNodeRequest, ACTIVE_LEASE_QUOTA};
use pm_service::{live::member_score_cents, mcp::planner_tools::RepositoryPlannerTools};
use std::{future::Future, time::Duration};

async fn setup(pool: &PgPoolHandle) -> (PgRepositories, McpService<PgRepositories>) {
    insert_task(pool, "t").await;
    // Seven hard leaves plus one chore across Ada's agents = 100 points.
    sqlx::raw_sql(
        "INSERT INTO nodes(task_id,node_id,status,statement,imports,contributor,difficulty)
         SELECT 't','solved'||i,'VERIFIED','True','[]',
                CASE WHEN i=8 THEN 'Ada' ELSE 'Ada:other' END,
                CASE WHEN i=8 THEN 'chore' ELSE 'hard' END
         FROM generate_series(1,8) i;
         INSERT INTO nodes(task_id,node_id,statement,imports) VALUES ('t','root','2 + 2 = 4','[]');
         INSERT INTO prover_instances(member_id,slot,agent_id,enabled)
         VALUES ('Ada',1,'Ada:1',1),('Ada',2,'Ada:2',1),('Ada',7,'Ada:7',0);",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    for i in 2..=6 {
        insert_leased(pool, "t", &format!("held{i}"), &format!("Ada:{i}"), 1).await;
    }
    let repo = PgRepositories::new(pool.clone())
        .with_active_lease_quota(ActiveLeaseQuota::default(), member_score_cents);
    let config = McpConfig {
        max_active_leases_per_member: Some(4),
        native_decomposition: true,
        ..Default::default()
    }
    .with_planner_tools(Arc::new(RepositoryPlannerTools::new(repo.clone(), "lean")))
    .with_external_verifier(Arc::new(CommitRuntime::new(repo.clone())));
    (repo.clone(), McpService::new(repo, config))
}

fn instance(slot: i32) -> McpSession {
    let mut session = prover_session();
    // Even a Planner's instance must go through both Prover gates. A stale
    // enabled flag on the session must not override a stopped PG slot.
    session.auth.roles.insert("planner".into());
    session.auth.agent_id = Some(format!("Ada:{slot}"));
    session.auth.instance_enabled = Some(true);
    session
}

async fn set_cap(repo: &PgRepositories, expected: i64, cap: i64) {
    let value = json!({"coefficient": 0.02, "base": 4, "cap": cap});
    repo.save_runtime_setting_cas(ACTIVE_LEASE_QUOTA, expected, &value.to_string())
        .await
        .unwrap();
}

// Follow just this fixture's blocking chain, never unrelated concurrent tests.
async fn wait_for_blocked(db: &mut sqlx::PgConnection, blocker: i32, count: usize) -> i32 {
    loop {
        let waiting: Vec<i32> = sqlx::query_scalar(
            "SELECT DISTINCT pid FROM pg_locks WHERE NOT granted AND $1=ANY(pg_blocking_pids(pid))",
        )
        .bind(blocker)
        .fetch_all(&mut *db)
        .await
        .unwrap();
        if waiting.len() == count {
            return waiting[0];
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// Force an admin save after MCP constructs the requests but before quota
// admission. Count only waiters on this fixture's own schema + member lock.
async fn save_while_waiting<T>(
    pool: &PgPoolHandle,
    waiters: usize,
    requests: impl Future<Output = T>,
    save: impl Future<Output = ()>,
) -> T {
    let mut lock = pool.begin_read_write().await.unwrap();
    let holder = sqlx::query_scalar(
        "SELECT pg_backend_pid(), pg_advisory_xact_lock(hashtext('pm_member_lease'),
                                                       hashtext(current_schema() || ':ada'))",
    )
    .fetch_one(&mut *lock)
    .await
    .unwrap();
    let update = async {
        wait_for_blocked(&mut lock, holder, waiters).await;
        save.await;
        lock.commit().await.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(requests, update).0
    })
    .await
    .expect("expected all requests to reach the member lock and observe the settings write")
}

#[tokio::test]
async fn first_settings_insert_waits_for_an_already_admitted_claim_to_commit() {
    let Some((pool, cleanup)) = fixture().await else {
        return;
    };
    let (repo, mcp) = setup(&pool).await;
    insert_leased(&pool, "t", "other", "Bob:2", 1).await;
    let mut bob = prover_session();
    bob.auth.member_id = Some("Bob".into());
    let mut lock = pool.begin_read_write().await.unwrap();
    let holder =
        sqlx::query_scalar("SELECT pg_backend_pid() FROM nodes WHERE node_id='root' FOR UPDATE")
            .fetch_one(&mut *lock)
            .await
            .unwrap();
    let args = json!({"node_id":"root", "model_id":"gpt-6-luna"});
    let claim = call(&mcp, &bob, "claim_node", args);
    let save = async {
        // No settings row exists yet. Wait until the claim has passed its
        // quota gate and is blocked on the target node, then attempt v0 CAS.
        let claimant = wait_for_blocked(&mut lock, holder, 1).await;
        let release = async {
            wait_for_blocked(&mut lock, claimant, 1).await;
            lock.commit().await.unwrap();
        };
        tokio::join!(set_cap(&repo, 0, 1), release);
    };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(claim, save) })
            .await
            .expect("the first CAS must wait behind the admitted claim");
    assert_eq!(ok_payload(&result)["node_id"], "root");
    let snapshot = pm_service::ProverInstanceService::new(repo, 4)
        .snapshot("Bob", false, NOW)
        .await
        .unwrap();
    assert_eq!((snapshot.lease_limit, snapshot.active_leases), (1, 2));
    pool.close().await;
    cleanup.finish().await;
}

#[tokio::test]
async fn targeted_and_auto_claims_share_the_last_slot_after_an_admin_raise() {
    let Some((pool, cleanup)) = fixture().await else {
        return;
    };
    let (repo, mcp) = setup(&pool).await;
    // Disjoint eligible nodes ensure contention is only over the member slot.
    insert_task(&pool, "queue").await;
    sqlx::query(
        "INSERT INTO nodes(task_id,node_id,statement,imports) VALUES ('queue','auto','True','[]')",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    set_cap(&repo, 0, 5).await;
    let direct = json!({"node_id":"root", "model_id":"gpt-6-luna"});
    let auto = json!({"task_id":"queue", "model_id":"gpt-6-luna"});
    let first = instance(1);
    let manual = prover_session();
    let requests = async {
        tokio::join!(
            call(&mcp, &first, "claim_node", direct.clone()),
            call(&mcp, &manual, "claim_node", auto.clone())
        )
    };
    let (one, two) = save_while_waiting(&pool, 2, requests, set_cap(&repo, 1, 20)).await;
    let (winner, loser, target) = if one["isError"] == false {
        (&one, &two, "root")
    } else {
        (&two, &one, "auto")
    };
    assert_eq!(ok_payload(winner)["node_id"], target);
    assert!(error_text(loser).contains("LEASE_LIMIT_REACHED"), "{loser}");
    assert_eq!(repo.list_active_leases("Ada", NOW).await.unwrap().len(), 6);

    for (slot, code) in [(2, "INSTANCE_BUSY"), (7, "INSTANCE_STOPPING")] {
        for args in [direct.clone(), auto.clone()] {
            let reply = call(&mcp, &instance(slot), "claim_node", args).await;
            assert!(error_text(&reply).contains(code), "{reply}");
        }
    }

    // At the exact expiry boundary the other path must also admit a sixth
    // lease. A stale fixed limit on the loser would otherwise go unnoticed.
    sqlx::query("UPDATE nodes SET lease_expires_at=$1 WHERE node_id=$2")
        .bind(NOW)
        .bind(target)
        .execute(pool.pool())
        .await
        .unwrap();
    let (other, args, expected) = if target == "root" {
        (&manual, auto, "auto")
    } else {
        (&first, direct, "root")
    };
    // A corrected attribution drops Ada to 98 points, so floor(1.96)+4=5.
    // A stale score, rounding up, or treating Adam as Ada would admit six.
    sqlx::query("UPDATE nodes SET contributor='Adam' WHERE node_id='solved8'")
        .execute(pool.pool())
        .await
        .unwrap();
    let denied = call(&mcp, other, "claim_node", args.clone()).await;
    assert!(
        error_text(&denied).contains("LEASE_LIMIT_REACHED"),
        "{denied}"
    );
    sqlx::query("UPDATE nodes SET contributor='Ada' WHERE node_id='solved8'")
        .execute(pool.pool())
        .await
        .unwrap();
    let retry = call(&mcp, other, "claim_node", args).await;
    assert_eq!(ok_payload(&retry)["node_id"], expected);
    assert_eq!(repo.list_active_leases("Ada", NOW).await.unwrap().len(), 6);

    pool.close().await;
    cleanup.finish().await;
}

// Model a stored request from before #1352. Its numeric limit carries no
// role information, so it cannot be interpreted as an opt-in to the formula.
fn legacy<T: serde::Serialize + serde::de::DeserializeOwned>(request: T) -> T {
    let mut old = serde_json::to_value(request).unwrap();
    old.as_object_mut().unwrap().remove("use_member_quota");
    serde_json::from_value(old).unwrap()
}

#[tokio::test]
async fn requests_without_a_member_quota_marker_respect_their_fixed_limits() {
    let Some((pool, cleanup)) = fixture().await else {
        return;
    };
    let (repo, _) = setup(&pool).await;
    set_cap(&repo, 0, 20).await;
    let mut next = legacy(ClaimNextNodeRequest {
        agent_id: "Ada:1".into(),
        member_key: "Ada".into(),
        max_active_leases_per_member: Some(5),
        use_member_quota: true,
        candidates: vec![ClaimCandidate {
            node_id: "root".into(),
            version: 1,
        }],
        lease_ttl_seconds: 600.,
        now: NOW,
        ..Default::default()
    });
    assert!(!next.use_member_quota);
    // Five active leases < formula limit six, but at the fixed limit of five.
    let err = repo.claim_next_node(&next).await.unwrap_err();
    assert!(err.to_string().contains("LEASE_LIMIT_REACHED"), "{err}");

    // Reverse the limits. Both automatic claim and the later retained-child
    // transfer must honour the fixed six, even though the formula yields five.
    set_cap(&repo, 1, 5).await;
    next.max_active_leases_per_member = Some(6);
    let parent = repo.claim_next_node(&next).await.unwrap().unwrap();
    insert_leased(&pool, "t", "sh", "Bob:1", 1).await;
    let mut split = data_request("root", "sh", &[]);
    split.lease_epoch = Some(parent.lease_epoch);
    split.max_active_leases_per_member = Some(6);
    let split = legacy(split);
    assert!(!split.use_member_quota);
    let outcome = repo.commit_decomposition(&split).await.unwrap();
    assert_eq!(outcome.kept_claim.unwrap().node_id, "c1");
    assert_eq!(repo.list_active_leases("Ada", NOW).await.unwrap().len(), 6);
    pool.close().await;
    cleanup.finish().await;
}

#[tokio::test]
async fn retained_children_recheck_quota_at_commit_and_replace_the_parent_slot() {
    for mut args in [
        refinement_args(json!("c1")),
        json!({
            "mode":"skeleton", "node_id":"root", "agent_id":"Ada:1", "keep_hole":"h",
            "skeleton_proof":"by\n  have h : (4 = 2 + 2) ∧ True := by sorry\n  exact h.1.symm",
            "submission_id":"keep-h"
        }),
    ] {
        let Some((pool, cleanup)) = fixture().await else {
            return;
        };
        let (repo, mcp) = setup(&pool).await;
        insert_leased(&pool, "t", "sh", "Bob:1", 1).await;
        set_cap(&repo, 0, 20).await;
        let session = instance(1);
        let parent = call(
            &mcp,
            &session,
            "claim_node",
            json!({"node_id":"root", "model_id":"gpt-6-luna"}),
        )
        .await;
        args["lease_epoch"] = ok_payload(&parent)["lease_epoch"].clone();

        // After releasing the parent there would still be five active leases.
        let request = call(&mcp, &session, "decompose_node", args.clone());
        let rejected = save_while_waiting(&pool, 1, request, set_cap(&repo, 1, 5)).await;
        assert!(
            error_text(&rejected).contains("LEASE_LIMIT_REACHED"),
            "{rejected}"
        );
        let rolled_back: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM nodes n JOIN contribution_sessions s USING(node_id,lease_epoch)
                WHERE n.node_id='root' AND n.status='LEASED' AND n.claimed_by='Ada:1'
                  AND s.outcome='ACTIVE' AND s.ended_at IS NULL)
             AND NOT EXISTS(SELECT 1 FROM nodes WHERE parent_node_id='root')
             AND NOT EXISTS(SELECT 1 FROM node_edges)
             AND NOT EXISTS(SELECT 1 FROM submission_receipts)",
        )
        .fetch_one(pool.pool())
        .await
        .unwrap();
        assert!(rolled_back, "{args}");

        // At six leases both the member quota and the instance slot are full.
        // The transfer can succeed only if the parent is released first.
        set_cap(&repo, 2, 20).await;
        let accepted = ok_payload(&call(&mcp, &session, "decompose_node", args.clone()).await);
        assert_eq!(accepted["kept_claim"]["claimed_by"], "Ada:1");
        let active = repo.list_active_leases("Ada", NOW).await.unwrap();
        assert_eq!(active.len(), 6);
        assert!(!active.iter().any(|lease| lease.node_id == "root"));

        // Replaying a committed receipt consumes no new slot after a reduction.
        set_cap(&repo, 3, 5).await;
        let replay = ok_payload(&call(&mcp, &session, "decompose_node", args).await);
        assert_eq!(replay["replayed"], true);
        for key in ["node_id", "claimed_by", "lease_epoch", "version", "status"] {
            assert_eq!(replay["kept_claim"][key], accepted["kept_claim"][key]);
        }
        // Compare exact expiry times from PG, independent of JSON float formatting.
        assert_eq!(repo.list_active_leases("Ada", NOW).await.unwrap(), active);
        pool.close().await;
        cleanup.finish().await;
    }
}
