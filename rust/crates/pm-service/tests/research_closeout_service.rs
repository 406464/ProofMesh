//! #725 B-batch E1 (#826): server-side closeout delivery ledger service tests.
//! Zero-DB: uses the in-memory `MockResearchCloseoutRepo` with the same
//! semantics as the PostgreSQL repository.

use std::collections::BTreeSet;
use std::sync::Arc;

use pm_data::MockResearchCloseoutRepo;
use pm_domain::research_closeout::{
    CloseoutDeliveryBlockerQuery, CloseoutDeliveryDecision, CloseoutDeliveryListQuery,
    CloseoutDeliverySubmission,
};
use pm_domain::DomainError;
use pm_service::auth::AuthContext;
use pm_service::research_closeout::ResearchCloseoutService;

fn member_auth(member: &str, role: &str) -> AuthContext {
    AuthContext {
        member_id: Some(member.to_string()),
        primary_role: Some(role.to_string()),
        roles: BTreeSet::from([role.to_string()]),
        ..Default::default()
    }
}

fn planner_auth() -> AuthContext {
    AuthContext {
        primary_role: Some("planner".to_string()),
        roles: BTreeSet::from(["planner".to_string()]),
        ..Default::default()
    }
}

fn submission(work_id: u64, member: &str) -> CloseoutDeliverySubmission {
    CloseoutDeliverySubmission {
        project_id: "parity-725".into(),
        task_id: "t1".into(),
        target_version: 1,
        direction: "A".into(),
        input_fingerprint: "ctx".into(),
        attempt_purpose: "new".into(),
        work_id,
        instance_id: format!("{member}:inst"),
        epoch: 1,
        event_ids: vec![3, 4],
    }
}

fn blocker(attempt_purpose: &str, work_id: Option<u64>) -> CloseoutDeliveryBlockerQuery {
    CloseoutDeliveryBlockerQuery {
        project_id: "parity-725".into(),
        task_id: "t1".into(),
        target_version: 1,
        direction: "A".into(),
        input_fingerprint: "ctx".into(),
        attempt_purpose: attempt_purpose.into(),
        work_id,
    }
}

#[tokio::test]
async fn delivery_submission_is_idempotent_and_scoped_to_the_authenticated_member() {
    let repo = Arc::new(MockResearchCloseoutRepo::new());
    let svc = ResearchCloseoutService::new(repo.clone());
    let ada = member_auth("ada", "prover");
    let input = submission(1, "ada");

    let first = svc
        .record_delivery(&ada, &input, 100.0)
        .await
        .expect("submit");
    assert_eq!(first["duplicate"], false);
    assert_eq!(first["delivery"]["member_id"], "ada");
    assert_eq!(first["delivery"]["status"], "delivered_pending_review");
    assert_eq!(first["delivery"]["event_ids"], serde_json::json!([3, 4]));
    let delivery_id = first["delivery"]["delivery_id"].as_i64().unwrap();

    // Write-after-disconnect replay returns the same receipt and adds no event.
    let replay = svc
        .record_delivery(&ada, &input, 110.0)
        .await
        .expect("replay");
    assert_eq!(replay["duplicate"], true);
    assert_eq!(replay["delivery"]["delivery_id"], delivery_id);
    assert_eq!(repo.events(delivery_id).len(), 1);
    assert_eq!(repo.deliveries().len(), 1);

    // Same attempt identity with different content must not rewrite the receipt.
    let mut changed = input.clone();
    changed.direction = "B".into();
    let err = svc
        .record_delivery(&ada, &changed, 120.0)
        .await
        .expect_err("changed replay must conflict");
    assert!(matches!(err, DomainError::Conflict(_)), "{err:?}");

    // Verifier-only credentials stay restricted to worker endpoints.
    let err = svc
        .record_delivery(
            &member_auth("vera", "draft_verifier"),
            &submission(2, "vera"),
            130.0,
        )
        .await
        .expect_err("verifier must be forbidden");
    assert!(matches!(err, DomainError::Forbidden(_)), "{err:?}");

    // Prover-instance credentials stay limited to their Prover session and
    // cannot write the research ledger (member tokens only).
    let mut instance = member_auth("ada", "prover");
    instance.agent_id = Some("ada:inst".into());
    instance.instance_enabled = Some(true);
    let err = svc
        .record_delivery(&instance, &submission(4, "ada"), 150.0)
        .await
        .expect_err("instance credential must stay on prover routes");
    assert!(matches!(err, DomainError::Forbidden(_)), "{err:?}");
}

#[tokio::test]
async fn blocker_blocks_plain_duplicates_but_allows_explicit_purposes_and_handover() {
    let repo = Arc::new(MockResearchCloseoutRepo::new());
    let svc = ResearchCloseoutService::new(repo.clone());
    let ada = member_auth("ada", "prover");
    svc.record_delivery(&ada, &submission(1, "ada"), 100.0)
        .await
        .expect("submit");

    let blocked = svc
        .delivery_blocker(&ada, &blocker("new", Some(2)))
        .await
        .unwrap();
    assert_eq!(blocked["blocked"], true);
    assert!(blocked["reason"]
        .as_str()
        .unwrap()
        .starts_with("duplicate_delivery_pending_review"));
    // Same-work handover recovery and explicit auditable purposes are allowed.
    for (purpose, work) in [
        ("handover_recovery", Some(1)),
        ("repair", Some(2)),
        ("new_evidence", Some(2)),
        ("new_version", Some(2)),
        ("independent_reproduce", Some(2)),
    ] {
        let result = svc
            .delivery_blocker(&ada, &blocker(purpose, work))
            .await
            .unwrap();
        assert_eq!(result["blocked"], false, "{purpose}");
    }
    // Handover recovery still blocks another work id.
    let result = svc
        .delivery_blocker(&ada, &blocker("handover_recovery", Some(2)))
        .await
        .unwrap();
    assert_eq!(result["blocked"], true);
    // A different version or direction is a different fingerprint.
    let mut other = blocker("new", Some(2));
    other.target_version = 2;
    assert_eq!(
        svc.delivery_blocker(&ada, &other).await.unwrap()["blocked"],
        false
    );
    let mut other = blocker("new", Some(2));
    other.direction = "B".into();
    assert_eq!(
        svc.delivery_blocker(&ada, &other).await.unwrap()["blocked"],
        false
    );

    // Retraction clears the duplicate block.
    let decision = CloseoutDeliveryDecision {
        delivery_id: 1,
        epoch: 1,
        action: "retracted".into(),
        note: "withdrawn".into(),
    };
    svc.decide_delivery(&ada, &decision, 200.0)
        .await
        .expect("retract");
    assert_eq!(
        svc.delivery_blocker(&ada, &blocker("new", Some(2)))
            .await
            .unwrap()["blocked"],
        false
    );
}

#[tokio::test]
async fn review_decision_blocks_self_review_and_stale_epochs_and_keeps_audit_trail() {
    let repo = Arc::new(MockResearchCloseoutRepo::new());
    let svc = ResearchCloseoutService::new(repo.clone());
    let ada = member_auth("ada", "prover");
    let bo = member_auth("bo", "prover");
    let ada_delivery = svc
        .record_delivery(&ada, &submission(1, "ada"), 100.0)
        .await
        .expect("submit");
    let ada_id = ada_delivery["delivery"]["delivery_id"].as_i64().unwrap();

    let decide = |delivery_id: i64, epoch: u64, action: &str| CloseoutDeliveryDecision {
        delivery_id,
        epoch,
        action: action.into(),
        note: "review".into(),
    };

    // Self-review is rejected before any transition.
    let err = svc
        .decide_delivery(&ada, &decide(ada_id, 1, "accepted"), 110.0)
        .await
        .expect_err("self-review must be forbidden");
    assert!(matches!(err, DomainError::Forbidden(_)), "{err:?}");

    // Another member must present the current epoch; old generations conflict.
    let err = svc
        .decide_delivery(&bo, &decide(ada_id, 9, "accepted"), 120.0)
        .await
        .expect_err("stale epoch must conflict");
    assert!(matches!(err, DomainError::Conflict(_)), "{err:?}");

    let accepted = svc
        .decide_delivery(&bo, &decide(ada_id, 1, "accepted"), 130.0)
        .await
        .expect("peer accept");
    assert_eq!(accepted["delivery"]["status"], "accepted");
    let actions: Vec<_> = accepted["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["action"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(actions, vec!["submitted", "accepted"]);
    assert_eq!(accepted["events"][1]["actor_member"], "bo");

    // An accepted delivery cannot be accepted again.
    let err = svc
        .decide_delivery(&bo, &decide(ada_id, 1, "accepted"), 140.0)
        .await
        .expect_err("second accept must conflict");
    assert!(matches!(err, DomainError::Conflict(_)), "{err:?}");

    // Only the delivering member may retract, and the retraction is audited.
    let bo_delivery = svc
        .record_delivery(&bo, &submission(2, "bo"), 150.0)
        .await
        .expect("bo submit");
    let bo_id = bo_delivery["delivery"]["delivery_id"].as_i64().unwrap();
    let repair = svc
        .decide_delivery(&ada, &decide(bo_id, 1, "repair"), 160.0)
        .await
        .expect("repair requested");
    assert_eq!(repair["delivery"]["status"], "repair");
    let err = svc
        .decide_delivery(&ada, &decide(bo_id, 1, "retracted"), 170.0)
        .await
        .expect_err("non-author retract must be forbidden");
    assert!(matches!(err, DomainError::Forbidden(_)), "{err:?}");
    let retracted = svc
        .decide_delivery(&bo, &decide(bo_id, 1, "retracted"), 180.0)
        .await
        .expect("author retract");
    assert_eq!(retracted["delivery"]["status"], "retracted");
    let actions: Vec<_> = retracted["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["action"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(actions, vec!["submitted", "repair", "retracted"]);

    // Dispute is allowed from pending review or repair.
    let third = svc
        .record_delivery(&ada, &submission(3, "ada"), 190.0)
        .await
        .expect("submit");
    let third_id = third["delivery"]["delivery_id"].as_i64().unwrap();
    let disputed = svc
        .decide_delivery(&bo, &decide(third_id, 1, "disputed"), 200.0)
        .await
        .expect("dispute");
    assert_eq!(disputed["delivery"]["status"], "disputed");
}

#[tokio::test]
async fn delivery_list_scopes_members_and_planner_sees_all() {
    let repo = Arc::new(MockResearchCloseoutRepo::new());
    let svc = ResearchCloseoutService::new(repo.clone());
    let ada = member_auth("ada", "prover");
    let bo = member_auth("bo", "prover");
    let planner = planner_auth();
    svc.record_delivery(&ada, &submission(1, "ada"), 100.0)
        .await
        .unwrap();
    svc.record_delivery(&bo, &submission(2, "bo"), 110.0)
        .await
        .unwrap();

    let query = CloseoutDeliveryListQuery {
        project_id: "parity-725".into(),
        task_id: "t1".into(),
    };
    let ada_view = svc.list_deliveries(&ada, &query).await.unwrap();
    assert_eq!(ada_view["scoped_to_member"], true);
    let rows = ada_view["deliveries"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["member_id"], "ada");

    let planner_view = svc.list_deliveries(&planner, &query).await.unwrap();
    assert_eq!(planner_view["scoped_to_member"], false);
    assert_eq!(planner_view["deliveries"].as_array().unwrap().len(), 2);

    let err = svc
        .list_deliveries(
            &ada,
            &CloseoutDeliveryListQuery {
                project_id: " ".into(),
                task_id: "t1".into(),
            },
        )
        .await
        .expect_err("empty project must be rejected");
    assert!(matches!(err, DomainError::BadRequest(_)), "{err:?}");
}
