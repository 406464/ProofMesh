//! #725 B-batch E1 (#826): real PostgreSQL 16 contract for the server-side
//! closeout delivery ledger — authoritative work-order/event lookups,
//! idempotent receipts under concurrency, member scoping, blocker input,
//! stale-epoch rejection and append-only audit events.

#[path = "common/bootstrap.rs"]
mod bootstrap;

use pm_data::{DataError, PgPoolConfig, PgPoolHandle, PgRepositories, ResearchCloseoutRepository};
use pm_domain::research_closeout::{CloseoutDeliveryEventRecord, CloseoutDeliveryRecord};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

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

fn delivery(work_id: u64, member: &str) -> CloseoutDeliveryRecord {
    CloseoutDeliveryRecord {
        delivery_id: 0,
        project_id: "p".into(),
        task_id: "t".into(),
        target_version: 2,
        direction: "B".into(),
        input_fingerprint: format!("ctx-{work_id}"),
        attempt_purpose: "new".into(),
        work_id,
        member_id: member.into(),
        instance_id: format!("{member}:inst"),
        epoch: 3,
        event_ids: vec![1, 2],
        status: "delivered_pending_review".into(),
        created_at: 10.0,
        updated_at: 10.0,
    }
}

fn event(actor: &str, action: &str, at: f64) -> CloseoutDeliveryEventRecord {
    CloseoutDeliveryEventRecord {
        event_id: 0,
        delivery_id: 0,
        actor_member: actor.into(),
        actor_role: "prover".into(),
        action: action.into(),
        note: String::new(),
        created_at: at,
    }
}

async fn seed_authority(pool: &PgPoolHandle) {
    for statement in [
        "INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend,owner_planner,co_planners,tags,merged_source) \
         VALUES ('t','Demo','True','[\"Mathlib\"]','lean','owner','[]','[]','')",
        "INSERT INTO nodes(task_id,node_id,status,statement,imports) VALUES ('t','n1','OPEN','True','[]')",
        "INSERT INTO exploration_settings(task_id,enabled,max_active,draft_limit) VALUES ('t',1,3,5)",
        "INSERT INTO explorations(work_id,task_id,node_id,version,direction,delegated_by,planner_agent,operations,minutes,token_budget,status,operator,agent,epoch,expires_at,created_at) \
         VALUES (1,'t','n1',2,'B','pl','pl','[]',30,1000,'LEASED','ada','ada:inst',3,9999999999,1), \
                (2,'t','n1',2,'B','pl','pl','[]',30,1000,'LEASED','ada','ada:inst',3,9999999999,1), \
                (3,'t','n1',2,'B','pl','pl','[]',30,1000,'LEASED','ada','ada:inst',3,9999999999,1), \
                (4,'t','n1',2,'B','pl','pl','[]',30,1000,'LEASED','ada','ada:inst',3,9999999999,1)",
        "INSERT INTO exploration_events(work_id,operator,agent,epoch,kind,content,created_at) \
         VALUES (1,'ada','ada:inst',3,'claimed','claim',1), \
                (1,'ada','ada:inst',3,'complete','done',2), \
                (2,'ada','ada:inst',3,'claimed','claim',1), \
                (3,'ada','ada:inst',3,'claimed','claim',1), \
                (4,'ada','ada:inst',3,'claimed','claim',1)",
    ] {
        sqlx::query(statement)
            .execute(pool.pool())
            .await
            .expect("seed closeout authority");
    }
}

#[tokio::test]
async fn postgres_closeout_delivery_ledger_contract() {
    let Some(dsn) = test_dsn() else {
        return;
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let schema = format!(
        "pm_closeout_{}_{}",
        std::process::id(),
        nanos % 1_000_000_000
    );
    bootstrap::migrate(&PgPoolConfig::new(&dsn).with_schema(&schema)).await;

    let pool = PgPoolHandle::connect(&PgPoolConfig::new(&dsn).with_schema(&schema))
        .await
        .expect("connect test schema");
    seed_authority(&pool).await;
    let repo = PgRepositories::new(pool.clone());

    // Authoritative work-order/event lookups used by the service verifier.
    let order = repo
        .closeout_work_order(1)
        .await
        .expect("work order lookup")
        .expect("seeded work order");
    assert_eq!(order.task_id, "t");
    assert_eq!(order.node_id, "n1");
    assert_eq!(order.version, 2);
    assert_eq!(order.direction, "B");
    assert_eq!(order.operator.as_deref(), Some("ada"));
    assert_eq!(order.agent.as_deref(), Some("ada:inst"));
    assert_eq!(order.epoch, 3);
    assert_eq!(order.status, "LEASED");
    assert!(repo.closeout_work_order(999).await.unwrap().is_none());
    let found = repo
        .closeout_work_event_ids(1, &[1, 2, 999])
        .await
        .expect("event lookup");
    assert_eq!(found, vec![1, 2]);

    // First submission stores the receipt and its "submitted" audit event.
    let (stored, created) = repo
        .record_closeout_delivery(&delivery(1, "ada"), &event("ada", "submitted", 10.0))
        .await
        .expect("insert delivery");
    assert!(created);
    assert_eq!(stored.member_id, "ada");
    assert_eq!(stored.event_ids, vec![1, 2]);
    assert_eq!(stored.status, "delivered_pending_review");

    // A write-after-disconnect replay returns the same receipt and writes no
    // second audit event.
    let (replay, created) = repo
        .record_closeout_delivery(&delivery(1, "ada"), &event("ada", "submitted", 11.0))
        .await
        .expect("replay delivery");
    assert!(!created);
    assert_eq!(replay.delivery_id, stored.delivery_id);
    let events = repo
        .list_closeout_delivery_events(stored.delivery_id)
        .await
        .expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].action, "submitted");

    // The same attempt identity with different content cannot rewrite the receipt.
    let mut changed = delivery(1, "ada");
    changed.input_fingerprint = "other".into();
    let err = repo
        .record_closeout_delivery(&changed, &event("ada", "submitted", 12.0))
        .await
        .expect_err("changed replay must conflict");
    assert!(matches!(err, DataError::Conflict(_)), "{err:?}");

    // Concurrent receipts for one attempt: exactly one winner, all callers get
    // the same stored receipt, one row and one audit event.
    let mut joinset = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let repo = repo.clone();
        joinset.spawn(async move {
            repo.record_closeout_delivery(&delivery(2, "ada"), &event("ada", "submitted", 13.0))
                .await
        });
    }
    let mut winners = 0usize;
    let mut receipt_ids = HashSet::new();
    while let Some(joined) = joinset.join_next().await {
        let (record, created) = joined.expect("join").expect("concurrent record");
        winners += usize::from(created);
        receipt_ids.insert(record.delivery_id);
    }
    assert_eq!(winners, 1, "exactly one concurrent receipt insert wins");
    assert_eq!(receipt_ids.len(), 1, "all callers see the same receipt");
    let row_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM research_closeout_deliveries WHERE work_id = 2")
            .fetch_one(pool.pool())
            .await
            .expect("count deliveries");
    assert_eq!(row_count, 1);
    let event_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM research_closeout_delivery_events \
         WHERE delivery_id = (SELECT delivery_id FROM research_closeout_deliveries WHERE work_id = 2)",
    )
    .fetch_one(pool.pool())
    .await
    .expect("count events");
    assert_eq!(event_count, 1);

    // Atomic fingerprint dedup across work orders: two different work ids
    // sharing one fingerprint with purpose `new` — exactly one is accepted,
    // the other gets the duplicate-delivery conflict; an explicit purpose then
    // stays allowed for the same fingerprint.
    let mut shared_a = delivery(3, "ada");
    shared_a.input_fingerprint = "ctx-shared".into();
    let mut shared_b = delivery(4, "ada");
    shared_b.input_fingerprint = "ctx-shared".into();
    let submit_a = event("ada", "submitted", 15.0);
    let submit_b = event("ada", "submitted", 15.0);
    let (left, right) = tokio::join!(
        repo.record_closeout_delivery(&shared_a, &submit_a),
        repo.record_closeout_delivery(&shared_b, &submit_b)
    );
    let ok = [&left, &right].iter().filter(|r| r.is_ok()).count();
    let conflicts = [&left, &right]
        .iter()
        .filter(|r| matches!(r, Err(DataError::Conflict(_))))
        .count();
    assert_eq!(ok, 1, "{left:?} {right:?}");
    assert_eq!(conflicts, 1, "{left:?} {right:?}");
    let shared_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM research_closeout_deliveries WHERE input_fingerprint = 'ctx-shared'",
    )
    .fetch_one(pool.pool())
    .await
    .expect("count shared fingerprint");
    assert_eq!(shared_rows, 1);
    let loser = if left.is_err() { &shared_a } else { &shared_b };
    let mut shared_explicit = loser.clone();
    shared_explicit.attempt_purpose = "repair".into();
    repo.record_closeout_delivery(&shared_explicit, &event("ada", "submitted", 16.0))
        .await
        .expect("explicit purpose bypasses the pending block");

    // Fingerprint blocker input lists the active (pending review) delivery
    // for the work-1 fingerprint only.
    let active = repo
        .list_active_closeout_deliveries("p", "t", 2, "B", "ctx-1")
        .await
        .expect("active deliveries");
    assert_eq!(active.len(), 1);

    // Member scoping vs whole-task listing.
    let ada_rows = repo
        .list_closeout_deliveries("p", "t", Some("ada"), 50)
        .await
        .expect("member rows");
    assert_eq!(ada_rows.len(), 4);
    let other_rows = repo
        .list_closeout_deliveries("p", "t", Some("bo"), 50)
        .await
        .expect("other rows");
    assert!(other_rows.is_empty());
    let all_rows = repo
        .list_closeout_deliveries("p", "t", None, 50)
        .await
        .expect("all rows");
    assert_eq!(all_rows.len(), 4);

    // Stale epoch is rejected; the current epoch transitions and audits.
    let err = repo
        .transition_closeout_delivery(
            stored.delivery_id,
            9,
            &["delivered_pending_review"],
            "accepted",
            &event("bo", "accepted", 20.0),
        )
        .await
        .expect_err("stale epoch must conflict");
    assert!(matches!(err, DataError::Conflict(_)), "{err:?}");
    let updated = repo
        .transition_closeout_delivery(
            stored.delivery_id,
            3,
            &["delivered_pending_review"],
            "accepted",
            &event("bo", "accepted", 21.0),
        )
        .await
        .expect("transition")
        .expect("delivery exists");
    assert_eq!(updated.status, "accepted");
    assert_eq!(updated.updated_at, 21.0);

    // The previous status no longer permits another transition.
    let err = repo
        .transition_closeout_delivery(
            stored.delivery_id,
            3,
            &["delivered_pending_review"],
            "repair",
            &event("bo", "repair", 22.0),
        )
        .await
        .expect_err("accepted delivery cannot be repaired");
    assert!(matches!(err, DataError::Conflict(_)), "{err:?}");

    let events = repo
        .list_closeout_delivery_events(stored.delivery_id)
        .await
        .expect("events");
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].action, "accepted");
    assert_eq!(events[1].actor_member, "bo");

    // Missing delivery is reported as None, not an error.
    assert!(repo
        .transition_closeout_delivery(
            999_999,
            3,
            &["delivered_pending_review"],
            "accepted",
            &event("bo", "accepted", 23.0),
        )
        .await
        .expect("missing lookup")
        .is_none());

    sqlx::query(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .execute(pool.pool())
        .await
        .expect("drop test schema");
}
