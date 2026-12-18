//! #725 B-batch E1 (#826): server-side closeout delivery ledger service.
//!
//! Ports the Closeout A local ledger's delivery dedup and review-decision
//! semantics to the Host: deliveries are recorded with the authenticated
//! member identity, repeated submissions (including write-after-disconnect
//! replays) return the stored receipt, and review decisions are recorded as
//! append-only audit events with self-review and stale-generation protection.

use std::sync::Arc;

pub use pm_data::{DataError, ResearchCloseoutRepository};
use pm_domain::research_closeout::{
    delivery_blocker_reason, CloseoutDeliveryBlockerQuery, CloseoutDeliveryDecision,
    CloseoutDeliveryEventRecord, CloseoutDeliveryListQuery, CloseoutDeliveryRecord,
    CloseoutDeliverySubmission, DELIVERY_DECISION_ACTIONS, DELIVERY_STATUS_ACCEPTED,
    DELIVERY_STATUS_DISPUTED, DELIVERY_STATUS_PENDING_REVIEW, DELIVERY_STATUS_REPAIR,
    DELIVERY_STATUS_RETRACTED,
};
use pm_domain::DomainError;
use serde_json::{json, Value};

use crate::auth::{AuthContext, ReadRoute};

pub const CLOSEOUT_ID_MAX_BYTES: usize = 128;
pub const CLOSEOUT_FINGERPRINT_MAX_BYTES: usize = 256;
pub const CLOSEOUT_NOTE_MAX_BYTES: usize = 2048;
pub const CLOSEOUT_EVENT_IDS_MAX: usize = 256;
const CLOSEOUT_LIST_LIMIT: i64 = 200;

/// Delivery ledger service behind the `/api/research/closeout/*` routes.
#[derive(Clone)]
pub struct ResearchCloseoutService {
    repo: Arc<dyn ResearchCloseoutRepository>,
}

impl ResearchCloseoutService {
    pub fn new(repo: Arc<dyn ResearchCloseoutRepository>) -> Self {
        Self { repo }
    }

    fn authorize(auth: &AuthContext) -> Result<(), DomainError> {
        auth.authorize(ReadRoute::ResearchCloseout)
    }

    fn member(auth: &AuthContext) -> Result<String, DomainError> {
        auth.member_id
            .clone()
            .filter(|member| !member.trim().is_empty())
            .ok_or_else(|| DomainError::Unauthorized("member identity required".into()))
    }

    /// `POST /api/research/closeout/deliveries` — record one delivery receipt.
    /// Member identity always comes from the authenticated session; an
    /// instance credential may only record deliveries for itself.
    pub async fn record_delivery(
        &self,
        auth: &AuthContext,
        input: &CloseoutDeliverySubmission,
        now: f64,
    ) -> Result<Value, DomainError> {
        Self::authorize(auth)?;
        let member = Self::member(auth)?;
        if input.work_id == 0 || input.epoch == 0 {
            return Err(DomainError::BadRequest(
                "work_id and epoch must be positive".into(),
            ));
        }
        if input.target_version > i64::MAX as u64
            || input.work_id > i64::MAX as u64
            || input.epoch > i64::MAX as u64
        {
            return Err(DomainError::BadRequest(
                "delivery identifiers are out of range".into(),
            ));
        }
        if input.event_ids.len() > CLOSEOUT_EVENT_IDS_MAX {
            return Err(DomainError::BadRequest(format!(
                "event_ids exceeds {CLOSEOUT_EVENT_IDS_MAX} entries"
            )));
        }
        let instance_id = bounded_text(&input.instance_id, "instance_id", CLOSEOUT_ID_MAX_BYTES)?;
        if let Some(agent_id) = auth.agent_id.as_deref() {
            if agent_id != instance_id {
                return Err(DomainError::Forbidden(
                    "instance credential can only act as its own instance".into(),
                ));
            }
        }
        let role = auth
            .primary_role
            .clone()
            .unwrap_or_else(|| "member".to_string());
        let record = CloseoutDeliveryRecord {
            delivery_id: 0,
            project_id: bounded_text(&input.project_id, "project_id", CLOSEOUT_ID_MAX_BYTES)?,
            task_id: bounded_text(&input.task_id, "task_id", CLOSEOUT_ID_MAX_BYTES)?,
            target_version: input.target_version,
            direction: bounded_text(&input.direction, "direction", 64)?,
            input_fingerprint: bounded_text(
                &input.input_fingerprint,
                "input_fingerprint",
                CLOSEOUT_FINGERPRINT_MAX_BYTES,
            )?,
            attempt_purpose: bounded_text(&input.attempt_purpose, "attempt_purpose", 64)?,
            work_id: input.work_id,
            member_id: member.clone(),
            instance_id,
            epoch: input.epoch,
            event_ids: input.event_ids.clone(),
            status: DELIVERY_STATUS_PENDING_REVIEW.to_string(),
            created_at: now,
            updated_at: now,
        };
        let submit_event = CloseoutDeliveryEventRecord {
            event_id: 0,
            delivery_id: 0,
            actor_member: member,
            actor_role: role,
            action: "submitted".to_string(),
            note: String::new(),
            created_at: now,
        };
        let (stored, created) = self
            .repo
            .record_closeout_delivery(&record, &submit_event)
            .await
            .map_err(DataError::into_domain)?;
        Ok(json!({"delivery": stored, "duplicate": !created}))
    }

    /// `GET /api/research/closeout/deliveries` — planner/admin see every
    /// delivery in the task; other members see only their own receipts.
    pub async fn list_deliveries(
        &self,
        auth: &AuthContext,
        query: &CloseoutDeliveryListQuery,
    ) -> Result<Value, DomainError> {
        Self::authorize(auth)?;
        let project_id = bounded_text(&query.project_id, "project_id", CLOSEOUT_ID_MAX_BYTES)?;
        let task_id = bounded_text(&query.task_id, "task_id", CLOSEOUT_ID_MAX_BYTES)?;
        let privileged = auth.planner() || auth.is_host_admin();
        let member = if privileged {
            None
        } else {
            Some(Self::member(auth)?)
        };
        let filter = member.as_deref();
        let deliveries = self
            .repo
            .list_closeout_deliveries(&project_id, &task_id, filter, CLOSEOUT_LIST_LIMIT)
            .await
            .map_err(DataError::into_domain)?;
        Ok(json!({"deliveries": deliveries, "scoped_to_member": !privileged}))
    }

    /// `GET /api/research/closeout/delivery-blocker` — check whether a plain
    /// attempt for this fingerprint is blocked by a pending/accepted delivery.
    pub async fn delivery_blocker(
        &self,
        auth: &AuthContext,
        query: &CloseoutDeliveryBlockerQuery,
    ) -> Result<Value, DomainError> {
        Self::authorize(auth)?;
        let _member = Self::member(auth)?;
        let project_id = bounded_text(&query.project_id, "project_id", CLOSEOUT_ID_MAX_BYTES)?;
        let task_id = bounded_text(&query.task_id, "task_id", CLOSEOUT_ID_MAX_BYTES)?;
        let direction = bounded_text(&query.direction, "direction", 64)?;
        let input_fingerprint = bounded_text(
            &query.input_fingerprint,
            "input_fingerprint",
            CLOSEOUT_FINGERPRINT_MAX_BYTES,
        )?;
        let attempt_purpose = bounded_text(&query.attempt_purpose, "attempt_purpose", 64)?;
        if query.target_version > i64::MAX as u64
            || query
                .work_id
                .is_some_and(|work| work == 0 || work > i64::MAX as u64)
        {
            return Err(DomainError::BadRequest(
                "blocker query identifiers are out of range".into(),
            ));
        }
        let normalized = CloseoutDeliveryBlockerQuery {
            project_id,
            task_id,
            target_version: query.target_version,
            direction,
            input_fingerprint,
            attempt_purpose,
            work_id: query.work_id,
        };
        let active = self
            .repo
            .list_active_closeout_deliveries(
                &normalized.project_id,
                &normalized.task_id,
                normalized.target_version,
                &normalized.direction,
                &normalized.input_fingerprint,
            )
            .await
            .map_err(DataError::into_domain)?;
        let reason = delivery_blocker_reason(&active, &normalized);
        Ok(json!({"blocked": reason.is_some(), "reason": reason}))
    }

    /// `POST /api/research/closeout/deliveries/decision` — peer review,
    /// repair request, dispute or author retraction. Self-review is rejected,
    /// and the caller must present the delivery's current epoch.
    pub async fn decide_delivery(
        &self,
        auth: &AuthContext,
        input: &CloseoutDeliveryDecision,
        now: f64,
    ) -> Result<Value, DomainError> {
        Self::authorize(auth)?;
        let member = Self::member(auth)?;
        if input.delivery_id <= 0 {
            return Err(DomainError::BadRequest(
                "delivery_id must be positive".into(),
            ));
        }
        if input.epoch == 0 || input.epoch > i64::MAX as u64 {
            return Err(DomainError::BadRequest("epoch is out of range".into()));
        }
        if !DELIVERY_DECISION_ACTIONS.contains(&input.action.as_str()) {
            return Err(DomainError::BadRequest(
                "action must be accepted, repair, disputed or retracted".into(),
            ));
        }
        let note = bounded_optional_text(&input.note, "note", CLOSEOUT_NOTE_MAX_BYTES)?;
        let delivery = self
            .repo
            .closeout_delivery_by_id(input.delivery_id)
            .await
            .map_err(DataError::into_domain)?
            .ok_or_else(|| DomainError::NotFound(format!("delivery {}", input.delivery_id)))?;
        let (allowed_from, target_status): (&[&str], &str) = match input.action.as_str() {
            "accepted" => (&[DELIVERY_STATUS_PENDING_REVIEW], DELIVERY_STATUS_ACCEPTED),
            "repair" => (&[DELIVERY_STATUS_PENDING_REVIEW], DELIVERY_STATUS_REPAIR),
            "disputed" => (
                &[DELIVERY_STATUS_PENDING_REVIEW, DELIVERY_STATUS_REPAIR],
                DELIVERY_STATUS_DISPUTED,
            ),
            _ => (
                &[
                    DELIVERY_STATUS_PENDING_REVIEW,
                    DELIVERY_STATUS_REPAIR,
                    DELIVERY_STATUS_DISPUTED,
                ],
                DELIVERY_STATUS_RETRACTED,
            ),
        };
        if input.action == "retracted" {
            if delivery.member_id != member {
                return Err(DomainError::Forbidden(
                    "only the delivering member may retract this delivery".into(),
                ));
            }
        } else if delivery.member_id == member {
            return Err(DomainError::Forbidden(
                "self-review is not allowed: another member must decide this delivery".into(),
            ));
        }
        let event = CloseoutDeliveryEventRecord {
            event_id: 0,
            delivery_id: delivery.delivery_id,
            actor_member: member,
            actor_role: auth
                .primary_role
                .clone()
                .unwrap_or_else(|| "member".to_string()),
            action: input.action.clone(),
            note,
            created_at: now,
        };
        let updated = self
            .repo
            .transition_closeout_delivery(
                delivery.delivery_id,
                input.epoch,
                allowed_from,
                target_status,
                &event,
            )
            .await
            .map_err(DataError::into_domain)?
            .ok_or_else(|| DomainError::NotFound(format!("delivery {}", delivery.delivery_id)))?;
        let events = self
            .repo
            .list_closeout_delivery_events(updated.delivery_id)
            .await
            .map_err(DataError::into_domain)?;
        Ok(json!({"delivery": updated, "events": events}))
    }
}

fn bounded_text(value: &str, field: &str, max_bytes: usize) -> Result<String, DomainError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(DomainError::BadRequest(format!("{field} is required")));
    }
    if trimmed.len() > max_bytes {
        return Err(DomainError::BadRequest(format!(
            "{field} exceeds {max_bytes} bytes"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(DomainError::BadRequest(format!(
            "{field} contains control characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn bounded_optional_text(
    value: &str,
    field: &str,
    max_bytes: usize,
) -> Result<String, DomainError> {
    let trimmed = value.trim();
    if trimmed.len() > max_bytes {
        return Err(DomainError::BadRequest(format!(
            "{field} exceeds {max_bytes} bytes"
        )));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(DomainError::BadRequest(format!(
            "{field} contains control characters"
        )));
    }
    Ok(trimmed.to_string())
}
