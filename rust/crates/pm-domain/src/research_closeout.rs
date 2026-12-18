//! #725 B-batch E1 (#826): server-side closeout delivery ledger types.
//!
//! Shared DTOs between the PostgreSQL repository, the service layer and the
//! HTTP router. The Closeout A local shared ledger keeps its own prototype
//! records (see `pm-tools::closeout_ledger`); this module is the server
//! contract that subsequent B-batch workers target.

use serde::{Deserialize, Serialize};

/// Status of a submitted delivery while it waits for (or has received) review.
pub const DELIVERY_STATUS_PENDING_REVIEW: &str = "delivered_pending_review";
pub const DELIVERY_STATUS_ACCEPTED: &str = "accepted";
pub const DELIVERY_STATUS_REPAIR: &str = "repair";
pub const DELIVERY_STATUS_DISPUTED: &str = "disputed";
pub const DELIVERY_STATUS_RETRACTED: &str = "retracted";

/// Statuses that keep blocking a plain `new` attempt for the same delivery
/// fingerprint (mirrors the Closeout A ledger `delivery_blocker` rule).
pub const DELIVERY_BLOCKING_STATUSES: [&str; 2] =
    [DELIVERY_STATUS_PENDING_REVIEW, DELIVERY_STATUS_ACCEPTED];

/// Attempt purposes that are explicit, auditable re-attempts of a pending
/// fingerprint instead of a silent duplicate.
pub const DELIVERY_EXPLICIT_PURPOSES: [&str; 4] = [
    "repair",
    "new_evidence",
    "new_version",
    "independent_reproduce",
];

/// The documented `attempt_purpose` contract (Closeout worker `--purpose`):
/// `new` is the ordinary attempt; the explicit purposes (`repair`,
/// `new_evidence`, `new_version`, `independent_reproduce`) and same-work
/// `handover_recovery` may bypass the pending-review duplicate block.
/// `recovered_handoff` is the worker's audited reconciliation purpose.
pub const DELIVERY_ATTEMPT_PURPOSES: [&str; 7] = [
    "new",
    "repair",
    "new_evidence",
    "new_version",
    "independent_reproduce",
    "handover_recovery",
    "recovered_handoff",
];

/// Authoritative exploration work-order snapshot used to verify a delivery
/// against the server-side source of truth (`explorations` / lease fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseoutWorkOrder {
    pub work_id: i64,
    pub task_id: String,
    pub node_id: String,
    pub version: u64,
    pub direction: String,
    pub operator: Option<String>,
    pub agent: Option<String>,
    pub epoch: u64,
    pub status: String,
}

/// One persisted delivery receipt.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CloseoutDeliveryRecord {
    pub delivery_id: i64,
    pub project_id: String,
    pub task_id: String,
    pub target_version: u64,
    pub direction: String,
    pub input_fingerprint: String,
    pub attempt_purpose: String,
    pub work_id: u64,
    pub member_id: String,
    pub instance_id: String,
    pub epoch: u64,
    pub event_ids: Vec<u64>,
    pub status: String,
    pub created_at: f64,
    pub updated_at: f64,
}

/// One append-only audit entry for a delivery (submission, review decision or
/// retraction).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CloseoutDeliveryEventRecord {
    pub event_id: i64,
    pub delivery_id: i64,
    pub actor_member: String,
    pub actor_role: String,
    pub action: String,
    pub note: String,
    pub created_at: f64,
}

/// `POST /api/research/closeout/deliveries` request body. Member identity and
/// status are filled server-side from the authenticated session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CloseoutDeliverySubmission {
    pub project_id: String,
    pub task_id: String,
    pub target_version: u64,
    pub direction: String,
    pub input_fingerprint: String,
    pub attempt_purpose: String,
    pub work_id: u64,
    pub instance_id: String,
    pub epoch: u64,
    #[serde(default)]
    pub event_ids: Vec<u64>,
}

/// `GET /api/research/closeout/deliveries` query.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CloseoutDeliveryListQuery {
    pub project_id: String,
    pub task_id: String,
}

/// Query for the delivery dedup check (mirrors the Closeout A worker's local
/// `delivery_blocker` arguments).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CloseoutDeliveryBlockerQuery {
    pub project_id: String,
    pub task_id: String,
    pub target_version: u64,
    pub direction: String,
    pub input_fingerprint: String,
    pub attempt_purpose: String,
    pub work_id: Option<u64>,
}

/// Review actions accepted by `POST /api/research/closeout/deliveries/decision`.
pub const DELIVERY_DECISION_ACTIONS: [&str; 4] = ["accepted", "repair", "disputed", "retracted"];

/// `POST /api/research/closeout/deliveries/decision` request body.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CloseoutDeliveryDecision {
    pub delivery_id: i64,
    /// The delivery epoch the reviewer observed; stale generations are rejected.
    pub epoch: u64,
    pub action: String,
    #[serde(default)]
    pub note: String,
}

/// Returns a stable blocker reason when an active (pending-review or accepted)
/// delivery already holds the same fingerprint. Plain `new` attempts are
/// blocked; explicit purposes (`repair`, `new_evidence`, `new_version`,
/// `independent_reproduce`) and same-work `handover_recovery` stay allowed.
pub fn delivery_blocker_reason(
    active: &[CloseoutDeliveryRecord],
    query: &CloseoutDeliveryBlockerQuery,
) -> Option<String> {
    let explicit = DELIVERY_EXPLICIT_PURPOSES.contains(&query.attempt_purpose.as_str());
    for item in active {
        if !DELIVERY_BLOCKING_STATUSES.contains(&item.status.as_str()) {
            continue;
        }
        if query.attempt_purpose == "handover_recovery" && query.work_id == Some(item.work_id) {
            continue;
        }
        if explicit {
            continue;
        }
        return Some(format!(
            "duplicate_delivery_pending_review: work_id={} epoch={} member={} status={} purpose={}",
            item.work_id, item.epoch, item.member_id, item.status, query.attempt_purpose
        ));
    }
    None
}
