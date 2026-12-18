//! #725 B-batch E1 (#826): server-side closeout delivery ledger service tests.
//! Zero-DB: uses the in-memory `MockResearchCloseoutRepo` with the same
//! semantics as the PostgreSQL repository.

use std::collections::BTreeSet;
use std::sync::Arc;

use pm_data::MockResearchCloseoutRepo;
use pm_domain::research_closeout::{
    CloseoutDeliveryBlockerQuery, CloseoutDeliveryDecision, CloseoutDeliveryListQuery,
    CloseoutDeliverySubmission, CloseoutWorkOrder,
};
use pm_domain::DomainError;
use pm_service::auth::AuthContext;
use pm_service::research_closeout::{ResearchCloseoutRepository, ResearchCloseoutService};
use pm_service::research_projects::{ProjectTaskBinding, ResearchProject, ResearchProjectCatalog};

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

fn catalogue_with(
    status: &str,
    enabled: bool,
    allowed: &[&str],
    node_scope: &[&str],
) -> Arc<ResearchProjectCatalog> {
    Arc::new(ResearchProjectCatalog {
        schema_version: 1,
        projects: vec![ResearchProject {
            project_id: "parity-725".into(),
            display_name: "Demo project".into(),
            status: status.into(),
            version: "2026-12-18".into(),
            summary: String::new(),
            directions: vec![],
            maintainers: vec![],
            cost_hint: String::new(),
            acceptance: vec![],
            recent_results: vec![],
            task_bindings: vec![ProjectTaskBinding {
                task_id: "t1".into(),
                node_scope: node_scope.iter().map(|node| node.to_string()).collect(),
                authorization_source: "test".into(),
                allowed_work_types: allowed.iter().map(|kind| kind.to_string()).collect(),
                max_concurrent: 2,
                enabled,
            }],
        }],
    })
}

fn catalogue() -> Arc<ResearchProjectCatalog> {
    catalogue_with("active", true, &["exploration"], &[])
}

fn service(repo: &Arc<MockResearchCloseoutRepo>) -> ResearchCloseoutService {
    ResearchCloseoutService::new(repo.clone(), catalogue())
}

fn work_order(work_id: u64, member: &str) -> CloseoutWorkOrder {
    work_order_at(work_id, member, 1, "A", 1)
}

fn work_order_at(
    work_id: u64,
    member: &str,
    version: u64,
    direction: &str,
    epoch: u64,
) -> CloseoutWorkOrder {
    CloseoutWorkOrder {
        work_id: work_id as i64,
        task_id: "t1".into(),
        node_id: "n1".into(),
        version,
        direction: direction.into(),
        operator: Some(member.into()),
        agent: Some(format!("{member}:inst")),
        epoch,
        status: "LEASED".into(),
    }
}

fn seed_work(repo: &MockResearchCloseoutRepo, work_id: u64, member: &str) {
    repo.seed_work_order(work_order(work_id, member));
    repo.seed_work_event(work_id, 3);
    repo.seed_work_event(work_id, 4);
}

fn submission(work_id: u64, member: &str) -> CloseoutDeliverySubmission {
    CloseoutDeliverySubmission {
        project_id: "parity-725".into(),
        task_id: "t1".into(),
        target_version: 1,
        direction: "A".into(),
        input_fingerprint: format!("ctx-{work_id}"),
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
        input_fingerprint: "ctx-1".into(),
        attempt_purpose: attempt_purpose.into(),
        work_id,
    }
}

#[tokio::test]
async fn delivery_submission_is_idempotent_and_scoped_to_the_authenticated_member() {
    let repo = Arc::new(MockResearchCloseoutRepo::new());
    seed_work(&repo, 1, "ada");
    let svc = service(&repo);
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
async fn verification_rejects_unapproved_bindings_and_mismatched_work_order_or_events() {
    let ada = member_auth("ada", "prover");
    let bo = member_auth("bo", "prover");

    // Work order 9: version 2, direction B, epoch 3, held by ada/ada:inst.
    let repo = Arc::new(MockResearchCloseoutRepo::new());
    repo.seed_work_order(work_order_at(9, "ada", 2, "B", 3));
    repo.seed_work_event(9, 3);
    repo.seed_work_event(9, 4);
    let svc = service(&repo);
    let input = CloseoutDeliverySubmission {
        target_version: 2,
        direction: "B".into(),
        epoch: 3,
        ..submission(9, "ada")
    };

    // The approved binding + matching work order/events succeed.
    svc.record_delivery(&ada, &input, 100.0)
        .await
        .expect("verified delivery");

    // Unknown project.
    let mut bad = input.clone();
    bad.work_id = 10;
    bad.input_fingerprint = "ctx-10".into();
    bad.project_id = "not-a-project".into();
    let err = svc.record_delivery(&ada, &bad, 101.0).await.unwrap_err();
    assert!(matches!(err, DomainError::Forbidden(_)), "{err:?}");

    // Unbound task (new work id so the idempotent receipt path is not hit).
    let mut bad = input.clone();
    bad.work_id = 20;
    bad.input_fingerprint = "ctx-20".into();
    bad.task_id = "other-task".into();
    let err = svc.record_delivery(&ada, &bad, 102.0).await.unwrap_err();
    assert!(matches!(err, DomainError::Forbidden(_)), "{err:?}");

    // Stale target version.
    let mut bad = input.clone();
    bad.work_id = 11;
    bad.input_fingerprint = "ctx-11".into();
    bad.target_version = 1;
    repo.seed_work_order(work_order_at(11, "ada", 2, "B", 3));
    repo.seed_work_event(11, 3);
    repo.seed_work_event(11, 4);
    let err = svc.record_delivery(&ada, &bad, 103.0).await.unwrap_err();
    assert!(matches!(err, DomainError::Conflict(_)), "{err:?}");

    // Direction mismatch.
    let mut bad = input.clone();
    bad.work_id = 12;
    bad.input_fingerprint = "ctx-12".into();
    bad.direction = "A".into();
    repo.seed_work_order(work_order_at(12, "ada", 2, "B", 3));
    repo.seed_work_event(12, 3);
    repo.seed_work_event(12, 4);
    let err = svc.record_delivery(&ada, &bad, 104.0).await.unwrap_err();
    assert!(matches!(err, DomainError::BadRequest(_)), "{err:?}");

    // Stale work-order epoch.
    let mut bad = input.clone();
    bad.work_id = 13;
    bad.input_fingerprint = "ctx-13".into();
    bad.epoch = 2;
    repo.seed_work_order(work_order_at(13, "ada", 2, "B", 3));
    repo.seed_work_event(13, 3);
    repo.seed_work_event(13, 4);
    let err = svc.record_delivery(&ada, &bad, 105.0).await.unwrap_err();
    assert!(matches!(err, DomainError::Conflict(_)), "{err:?}");

    // Another member does not hold the lease.
    let mut bad = input.clone();
    bad.work_id = 14;
    bad.input_fingerprint = "ctx-14".into();
    repo.seed_work_order(work_order_at(14, "ada", 2, "B", 3));
    repo.seed_work_event(14, 3);
    repo.seed_work_event(14, 4);
    let err = svc
        .record_delivery(
            &bo,
            &CloseoutDeliverySubmission {
                work_id: 14,
                instance_id: "bo:inst".into(),
                ..bad.clone()
            },
            106.0,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::Forbidden(_)), "{err:?}");
    bad.work_id = 14;
    bad.input_fingerprint = "ctx-14".into();

    // Instance does not match the lease-holding agent.
    let mut bad_instance = input.clone();
    bad_instance.work_id = 15;
    bad_instance.input_fingerprint = "ctx-15".into();
    bad_instance.instance_id = "ada:other".into();
    repo.seed_work_order(work_order_at(15, "ada", 2, "B", 3));
    repo.seed_work_event(15, 3);
    repo.seed_work_event(15, 4);
    let err = svc
        .record_delivery(&ada, &bad_instance, 107.0)
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::Forbidden(_)), "{err:?}");

    // Referenced event is not from this work order.
    let mut bad_events = input.clone();
    bad_events.work_id = 16;
    bad_events.input_fingerprint = "ctx-16".into();
    bad_events.event_ids = vec![3, 999_001];
    repo.seed_work_order(work_order_at(16, "ada", 2, "B", 3));
    repo.seed_work_event(16, 3);
    let err = svc
        .record_delivery(&ada, &bad_events, 108.0)
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::BadRequest(_)), "{err:?}");
    assert!(err.to_string().contains("999001") || err.to_string().contains("999_001"));
    assert!(repo
        .closeout_delivery_by_attempt(16, 3, "ada")
        .await
        .unwrap()
        .is_none());

    // Unknown work order.
    let mut bad_order = input.clone();
    bad_order.work_id = 17;
    bad_order.input_fingerprint = "ctx-17".into();
    let err = svc
        .record_delivery(&ada, &bad_order, 109.0)
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::NotFound(_)), "{err:?}");

    // Project node scope restricts the work order node.
    let scoped_repo = Arc::new(MockResearchCloseoutRepo::new());
    scoped_repo.seed_work_order(work_order_at(18, "ada", 2, "B", 3));
    scoped_repo.seed_work_event(18, 3);
    scoped_repo.seed_work_event(18, 4);
    let scoped_svc = ResearchCloseoutService::new(
        scoped_repo.clone(),
        catalogue_with("active", true, &["exploration"], &["other-node"]),
    );
    let mut scoped = input.clone();
    scoped.work_id = 18;
    scoped.input_fingerprint = "ctx-18".into();
    let err = scoped_svc
        .record_delivery(&ada, &scoped, 110.0)
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::Forbidden(_)), "{err:?}");

    // Inactive project, disabled binding and non-exploration bindings are refused.
    for (projects, label) in [
        (
            catalogue_with("paused", true, &["exploration"], &[]),
            "project paused",
        ),
        (
            catalogue_with("active", false, &["exploration"], &[]),
            "binding disabled",
        ),
        (
            catalogue_with("active", true, &["proof"], &[]),
            "wrong work type",
        ),
    ] {
        let repo = Arc::new(MockResearchCloseoutRepo::new());
        repo.seed_work_order(work_order_at(19, "ada", 2, "B", 3));
        repo.seed_work_event(19, 3);
        repo.seed_work_event(19, 4);
        let svc = ResearchCloseoutService::new(repo, projects);
        let mut bad = input.clone();
        bad.work_id = 19;
        bad.input_fingerprint = "ctx-19".into();
        let err = svc.record_delivery(&ada, &bad, 111.0).await.unwrap_err();
        assert!(matches!(err, DomainError::Forbidden(_)), "{label}: {err:?}");
    }
}

#[tokio::test]
async fn verified_handoff_replay_returns_stored_receipt_without_current_lease() {
    let repo = Arc::new(MockResearchCloseoutRepo::new());
    repo.seed_work_order(work_order(1, "ada"));
    repo.seed_work_event(1, 3);
    repo.seed_work_event(1, 4);
    let svc = service(&repo);
    let ada = member_auth("ada", "prover");
    let input = submission(1, "ada");
    let first = svc
        .record_delivery(&ada, &input, 100.0)
        .await
        .expect("submit");

    // After a normal handoff the lease belongs to another member/agent/epoch;
    // replaying the previously accepted receipt stays idempotent.
    repo.seed_work_order(CloseoutWorkOrder {
        work_id: 1,
        operator: Some("cara".into()),
        agent: Some("cara:inst".into()),
        epoch: 2,
        status: "LEASED".into(),
        ..work_order_at(1, "ada", 1, "A", 2)
    });
    let replay = svc
        .record_delivery(&ada, &input, 110.0)
        .await
        .expect("handoff replay");
    assert_eq!(replay["duplicate"], true);
    assert_eq!(
        replay["delivery"]["delivery_id"],
        first["delivery"]["delivery_id"]
    );

    // A different attempt that has not been recorded is still rejected against
    // the stale lease.
    let mut next = input.clone();
    next.epoch = 1;
    next.work_id = 2;
    next.input_fingerprint = "ctx-2".into();
    repo.seed_work_order(CloseoutWorkOrder {
        work_id: 2,
        operator: Some("cara".into()),
        agent: Some("cara:inst".into()),
        epoch: 2,
        status: "LEASED".into(),
        ..work_order_at(2, "ada", 1, "A", 2)
    });
    let err = svc.record_delivery(&ada, &next, 120.0).await.unwrap_err();
    assert!(
        matches!(err, DomainError::Forbidden(_) | DomainError::Conflict(_)),
        "{err:?}"
    );
}

#[tokio::test]
async fn blocker_blocks_plain_duplicates_but_allows_explicit_purposes_and_handover() {
    let repo = Arc::new(MockResearchCloseoutRepo::new());
    seed_work(&repo, 1, "ada");
    let svc = service(&repo);
    let ada = member_auth("ada", "prover");
    svc.record_delivery(&ada, &submission(1, "ada"), 100.0)
        .await
        .expect("submit");

    let blocked = svc
        .delivery_blocker(&ada, &blocker("new", Some(2)))
        .await
        .unwrap();
    assert_eq!(blocked["blocked"], true);
    assert_eq!(blocked["advisory"], true);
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
    // Unbound task/project cannot be queried.
    let mut unbound = blocker("new", Some(2));
    unbound.task_id = "not-bound".into();
    assert!(matches!(
        svc.delivery_blocker(&ada, &unbound).await.unwrap_err(),
        DomainError::Forbidden(_)
    ));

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
    for (work, member) in [(1, "ada"), (2, "bo"), (3, "ada")] {
        seed_work(&repo, work, member);
    }
    let svc = service(&repo);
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
    seed_work(&repo, 1, "ada");
    seed_work(&repo, 2, "bo");
    let svc = service(&repo);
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

    // Unbound tasks cannot be listed.
    let err = svc
        .list_deliveries(
            &ada,
            &CloseoutDeliveryListQuery {
                project_id: "parity-725".into(),
                task_id: "other-task".into(),
            },
        )
        .await
        .expect_err("unbound task must be forbidden");
    assert!(matches!(err, DomainError::Forbidden(_)), "{err:?}");
}

#[tokio::test]
async fn plain_new_duplicate_fingerprint_is_blocked_and_explicit_purposes_pass() {
    let repo = Arc::new(MockResearchCloseoutRepo::new());
    seed_work(&repo, 1, "ada");
    seed_work(&repo, 2, "ada");
    let svc = service(&repo);
    let ada = member_auth("ada", "prover");
    svc.record_delivery(&ada, &submission(1, "ada"), 100.0)
        .await
        .expect("first delivery");

    let mut dup = submission(2, "ada");
    dup.input_fingerprint = "ctx-1".into();
    let err = svc.record_delivery(&ada, &dup, 110.0).await.unwrap_err();
    assert!(
        matches!(err, DomainError::Conflict(ref m) if m.starts_with("duplicate_delivery_pending_review:")),
        "{err:?}"
    );
    assert_eq!(repo.deliveries().len(), 1);

    // Explicit auditable purposes stay allowed for the same fingerprint.
    dup.attempt_purpose = "repair".into();
    let allowed = svc
        .record_delivery(&ada, &dup, 120.0)
        .await
        .expect("repair bypasses the pending block");
    assert_eq!(allowed["duplicate"], false);
    assert_eq!(repo.deliveries().len(), 2);
}

#[tokio::test]
async fn concurrent_plain_new_duplicate_fingerprint_has_single_winner() {
    let repo = Arc::new(MockResearchCloseoutRepo::new());
    seed_work(&repo, 3, "ada");
    seed_work(&repo, 4, "ada");
    let svc = service(&repo);
    let ada = member_auth("ada", "prover");
    let mut first = submission(3, "ada");
    first.input_fingerprint = "ctx-shared".into();
    let mut second = submission(4, "ada");
    second.input_fingerprint = "ctx-shared".into();
    let (left, right) = tokio::join!(
        svc.record_delivery(&ada, &first, 100.0),
        svc.record_delivery(&ada, &second, 100.0)
    );
    let accepted = [&left, &right].iter().filter(|r| r.is_ok()).count();
    let rejected = [&left, &right]
        .iter()
        .filter(|r| matches!(r, Err(DomainError::Conflict(_))))
        .count();
    assert_eq!(accepted, 1, "{left:?} {right:?}");
    assert_eq!(rejected, 1, "{left:?} {right:?}");
    assert_eq!(repo.deliveries().len(), 1);
}

#[tokio::test]
async fn unknown_attempt_purpose_and_foreign_instance_id_are_rejected() {
    let repo = Arc::new(MockResearchCloseoutRepo::new());
    repo.seed_work_order(work_order_at(9, "ada", 2, "B", 3));
    repo.seed_work_event(9, 3);
    repo.seed_work_event(9, 4);
    // Order 30: operator is ada but the recorded agent is bo's instance.
    repo.seed_work_order(CloseoutWorkOrder {
        work_id: 30,
        operator: Some("ada".into()),
        agent: Some("bo:inst".into()),
        ..work_order_at(30, "ada", 2, "B", 3)
    });
    repo.seed_work_event(30, 3);
    repo.seed_work_event(30, 4);
    // Order 32: operator and agent are the bare member id.
    repo.seed_work_order(CloseoutWorkOrder {
        work_id: 32,
        operator: Some("ada".into()),
        agent: Some("ada".into()),
        ..work_order_at(32, "ada", 2, "B", 3)
    });
    repo.seed_work_event(32, 3);
    repo.seed_work_event(32, 4);
    let svc = service(&repo);
    let ada = member_auth("ada", "prover");
    let base = |work: u64| CloseoutDeliverySubmission {
        target_version: 2,
        direction: "B".into(),
        epoch: 3,
        input_fingerprint: format!("ctx-{work}"),
        ..submission(work, "ada")
    };

    // Unknown purpose is rejected before any write.
    let mut bad = base(9);
    bad.attempt_purpose = "whatever".into();
    let err = svc.record_delivery(&ada, &bad, 100.0).await.unwrap_err();
    assert!(matches!(err, DomainError::BadRequest(_)), "{err:?}");
    assert!(repo.deliveries().is_empty());

    // The blocker query rejects unknown purposes too.
    let mut query = blocker("whatever", Some(9));
    query.input_fingerprint = "ctx-9".into();
    assert!(matches!(
        svc.delivery_blocker(&ada, &query).await.unwrap_err(),
        DomainError::BadRequest(_)
    ));

    // Another member's instance id cannot be used by ada.
    let mut spoof = base(30);
    spoof.instance_id = "bo:inst".into();
    let err = svc.record_delivery(&ada, &spoof, 110.0).await.unwrap_err();
    assert!(matches!(err, DomainError::Forbidden(_)), "{err:?}");

    // An own-namespace instance that is not the work order agent is refused.
    let mut wrong_agent = base(9);
    wrong_agent.instance_id = "ada:other".into();
    let err = svc
        .record_delivery(&ada, &wrong_agent, 111.0)
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::Forbidden(_)), "{err:?}");

    // The bare member id is inside the member namespace and matches its lease.
    let ok = svc
        .record_delivery(
            &ada,
            &CloseoutDeliverySubmission {
                instance_id: "ada".into(),
                ..base(32)
            },
            120.0,
        )
        .await
        .expect("bare member instance");
    assert_eq!(ok["delivery"]["instance_id"], "ada");
}
