//! #725 B-batch E1 (#826): real PostgreSQL 16 contract for the server-side
//! closeout delivery ledger — idempotent receipts, member scoping, fingerprint
//! blocker input, stale-epoch rejection and append-only audit events.

#[path = "common/bootstrap.rs"]
mod bootstrap;

use pm_data::{DataError, PgPoolConfig, PgPoolHandle, PgRepositories, ResearchCloseoutRepository};
use pm_domain::research_closeout::{CloseoutDeliveryEventRecord, CloseoutDeliveryRecord};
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

fn delivery(work_id: u64, member: &str, direction: &str) -> CloseoutDeliveryRecord {
    CloseoutDeliveryRecord {
        delivery_id: 0,
        project_id: "p".into(),
        task_id: "t".into(),
        target_version: 1,
        direction: direction.into(),
        input_fingerprint: "ctx".into(),
        attempt_purpose: "new".into(),
        work_id,
        member_id: member.into(),
        instance_id: format!("{member}:inst"),
        epoch: 1,
        event_ids: vec![3, 4],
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
    let repo = PgRepositories::new(pool.clone());

    // First submission stores the receipt and its "submitted" audit event.
    let (stored, created) = repo
        .record_closeout_delivery(&delivery(1, "ada", "A"), &event("ada", "submitted", 10.0))
        .await
        .expect("insert delivery");
    assert!(created);
    assert_eq!(stored.member_id, "ada");
    assert_eq!(stored.event_ids, vec![3, 4]);
    assert_eq!(stored.status, "delivered_pending_review");

    // A write-after-disconnect replay returns the same receipt and writes no
    // second audit event.
    let (replay, created) = repo
        .record_closeout_delivery(&delivery(1, "ada", "A"), &event("ada", "submitted", 11.0))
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
    let err = repo
        .record_closeout_delivery(&delivery(1, "ada", "B"), &event("ada", "submitted", 12.0))
        .await
        .expect_err("changed replay must conflict");
    assert!(matches!(err, DataError::Conflict(_)), "{err:?}");

    // Fingerprint blocker input lists the active (pending review) delivery.
    let active = repo
        .list_active_closeout_deliveries("p", "t", 1, "A", "ctx")
        .await
        .expect("active deliveries");
    assert_eq!(active.len(), 1);

    // Member scoping vs whole-task listing.
    repo.record_closeout_delivery(&delivery(2, "bo", "A"), &event("bo", "submitted", 13.0))
        .await
        .expect("second delivery");
    let ada_rows = repo
        .list_closeout_deliveries("p", "t", Some("ada"), 50)
        .await
        .expect("member rows");
    assert_eq!(ada_rows.len(), 1);
    let all_rows = repo
        .list_closeout_deliveries("p", "t", None, 50)
        .await
        .expect("all rows");
    assert_eq!(all_rows.len(), 2);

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
            1,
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
            1,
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
            1,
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
