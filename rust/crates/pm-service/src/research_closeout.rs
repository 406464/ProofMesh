//! #725 B-batch E1 (#826): server-side closeout delivery ledger service.
//!
//! Ports the Closeout A local ledger's delivery dedup and review-decision
//! semantics to the Host: deliveries are recorded with the authenticated
//! member identity, repeated submissions (including write-after-disconnect
//! replays) return the stored receipt, and review decisions are recorded as
//! append-only audit events with self-review and stale-generation protection.
//!
//! Every first-time delivery is verified against the authoritative server
//! state (#827 review):
//! * the project/task binding comes from the server-approved research project
//!   catalogue (active project, enabled binding, `exploration` allowed, node in
//!   the approved scope);
//! * the `explorations` work order must match task, target version, direction,
//!   lease holder (`operator` / `agent`) and epoch;
//! * every referenced event id must belong to that work order.
//!
//! Replaying an already-recorded receipt only compares the stored content, so
//! a normal handoff or lease expiry after the first write does not invalidate
//! the idempotent read-back.

use std::collections::BTreeSet;
use std::sync::Arc;

pub use pm_data::{DataError, ResearchCloseoutRepository};
use pm_domain::research_closeout::{
    delivery_blocker_reason, CloseoutDeliveryBlockerQuery, CloseoutDeliveryDecision,
    CloseoutDeliveryEventRecord, CloseoutDeliveryListQuery, CloseoutDeliveryRecord,
    CloseoutDeliverySubmission, DELIVERY_ATTEMPT_PURPOSES, DELIVERY_DECISION_ACTIONS,
    DELIVERY_STATUS_ACCEPTED, DELIVERY_STATUS_DISPUTED, DELIVERY_STATUS_PENDING_REVIEW,
    DELIVERY_STATUS_REPAIR, DELIVERY_STATUS_RETRACTED,
};
use pm_domain::DomainError;
use serde_json::{json, Value};

use crate::auth::{AuthContext, ReadRoute};
use crate::research_projects::{ProjectTaskBinding, ResearchProject, ResearchProjectCatalog};

pub const CLOSEOUT_ID_MAX_BYTES: usize = 128;
pub const CLOSEOUT_FINGERPRINT_MAX_BYTES: usize = 256;
pub const CLOSEOUT_NOTE_MAX_BYTES: usize = 2048;
pub const CLOSEOUT_EVENT_IDS_MAX: usize = 256;
const CLOSEOUT_LIST_LIMIT: i64 = 200;

/// Delivery ledger service behind the `/api/research/closeout/*` routes.
#[derive(Clone)]
pub struct ResearchCloseoutService {
    repo: Arc<dyn ResearchCloseoutRepository>,
    projects: Arc<ResearchProjectCatalog>,
}

impl ResearchCloseoutService {
    pub fn new(
        repo: Arc<dyn ResearchCloseoutRepository>,
        projects: Arc<ResearchProjectCatalog>,
    ) -> Self {
        Self { repo, projects }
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

    /// Server-approved project/task binding. Any delivery, blocker or review
    /// request must stay inside this catalogue scope (#827 review).
    fn binding(
        &self,
        project_id: &str,
        task_id: &str,
    ) -> Result<(&ResearchProject, &ProjectTaskBinding), DomainError> {
        let project = self
            .projects
            .projects
            .iter()
            .find(|project| project.project_id == project_id)
            .ok_or_else(|| {
                DomainError::Forbidden("project is not in the server-approved catalogue".into())
            })?;
        let binding = project
            .task_bindings
            .iter()
            .find(|binding| binding.task_id == task_id)
            .ok_or_else(|| {
                DomainError::Forbidden("task is not bound to this research project".into())
            })?;
        Ok((project, binding))
    }

    /// `POST /api/research/closeout/deliveries` — record one delivery receipt.
    /// Member identity always comes from the authenticated session; a member
    /// token may not write a receipt for another member, and `instance_id`
    /// must stay in that member's namespace. `attempt_purpose` must be one of
    /// the documented Closeout worker purposes.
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
        let project_id = bounded_text(&input.project_id, "project_id", CLOSEOUT_ID_MAX_BYTES)?;
        let task_id = bounded_text(&input.task_id, "task_id", CLOSEOUT_ID_MAX_BYTES)?;
        let direction = bounded_text(&input.direction, "direction", 64)?;
        let input_fingerprint = bounded_text(
            &input.input_fingerprint,
            "input_fingerprint",
            CLOSEOUT_FINGERPRINT_MAX_BYTES,
        )?;
        let attempt_purpose = bounded_text(&input.attempt_purpose, "attempt_purpose", 64)?;
        if !DELIVERY_ATTEMPT_PURPOSES.contains(&attempt_purpose.as_str()) {
            return Err(DomainError::BadRequest(format!(
                "unknown attempt_purpose: {attempt_purpose}"
            )));
        }
        let instance_id = bounded_text(&input.instance_id, "instance_id", CLOSEOUT_ID_MAX_BYTES)?;
        // A member token must not stamp a delivery with another member's
        // instance id (#827 review): the instance must live in the
        // authenticated member's namespace, matching the MCP agent_id rule.
        if !instance_belongs_to_member(&member, &instance_id) {
            return Err(DomainError::Forbidden(
                "instance_id does not belong to the authenticated member".into(),
            ));
        }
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
            project_id,
            task_id,
            target_version: input.target_version,
            direction,
            input_fingerprint,
            attempt_purpose,
            work_id: input.work_id,
            member_id: member.clone(),
            instance_id,
            epoch: input.epoch,
            event_ids: input.event_ids.clone(),
            status: DELIVERY_STATUS_PENDING_REVIEW.to_string(),
            created_at: now,
            updated_at: now,
        };

        // 1) Idempotent read-back of an already-recorded receipt. A normal
        //    handoff or lease expiry after the first write must not invalidate
        //    the receipt replay; only the content must match.
        if let Some(existing) = self
            .repo
            .closeout_delivery_by_attempt(input.work_id, input.epoch, &member)
            .await
            .map_err(DataError::into_domain)?
        {
            if !same_receipt_content(&existing, &record) {
                return Err(DomainError::Conflict(
                    "delivery receipt already recorded with different content".into(),
                ));
            }
            return Ok(json!({"delivery": existing, "duplicate": true}));
        }

        // 2) Project/task binding from the server-approved catalogue.
        let (project, binding) = self.binding(&record.project_id, &record.task_id)?;
        if project.status != "active" {
            return Err(DomainError::Forbidden(
                "research project is not active".into(),
            ));
        }
        if !binding.enabled {
            return Err(DomainError::Forbidden("task binding is disabled".into()));
        }
        if !binding
            .allowed_work_types
            .iter()
            .any(|kind| kind == "exploration")
        {
            return Err(DomainError::Forbidden(
                "task binding does not allow exploration deliveries".into(),
            ));
        }

        // 3) Authoritative work-order checks: task, version, direction, node
        //    scope, lease holder/agent and epoch.
        let order = self
            .repo
            .closeout_work_order(record.work_id)
            .await
            .map_err(DataError::into_domain)?
            .ok_or_else(|| {
                DomainError::NotFound(format!("exploration work order {}", record.work_id))
            })?;
        if order.task_id != record.task_id {
            return Err(DomainError::BadRequest(
                "work order does not belong to the delivery task".into(),
            ));
        }
        if order.version != record.target_version {
            return Err(DomainError::Conflict(format!(
                "stale delivery target version: work order is at version {}",
                order.version
            )));
        }
        if order.direction != record.direction {
            return Err(DomainError::BadRequest(
                "direction does not match the exploration work order".into(),
            ));
        }
        if !binding.node_scope.is_empty()
            && !binding.node_scope.iter().any(|node| node == &order.node_id)
        {
            return Err(DomainError::Forbidden(
                "work order node is outside the approved project scope".into(),
            ));
        }
        if order.operator.as_deref() != Some(record.member_id.as_str()) {
            return Err(DomainError::Forbidden(
                "delivery member does not hold the exploration lease".into(),
            ));
        }
        if order.agent.as_deref() != Some(record.instance_id.as_str()) {
            return Err(DomainError::Forbidden(
                "delivery instance does not match the lease holder agent".into(),
            ));
        }
        if order.epoch != record.epoch {
            return Err(DomainError::Conflict(format!(
                "stale work-order epoch: current epoch is {}",
                order.epoch
            )));
        }

        // 4) Every referenced event must belong to this work order.
        let wanted: Vec<u64> = record
            .event_ids
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let found: BTreeSet<u64> = self
            .repo
            .closeout_work_event_ids(record.work_id, &wanted)
            .await
            .map_err(DataError::into_domain)?
            .into_iter()
            .collect();
        let missing: Vec<u64> = wanted
            .iter()
            .copied()
            .filter(|event_id| !found.contains(event_id))
            .collect();
        if !missing.is_empty() {
            return Err(DomainError::BadRequest(format!(
                "event_ids are not from work order {}: {missing:?}",
                record.work_id
            )));
        }

        // 5) Insert. A concurrent winner may have inserted first; compare the
        //    stored content so only one receipt exists.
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
        if !created && !same_receipt_content(&stored, &record) {
            return Err(DomainError::Conflict(
                "delivery receipt already recorded with different content".into(),
            ));
        }
        Ok(json!({"delivery": stored, "duplicate": !created}))
    }

    /// `GET /api/research/closeout/deliveries` — planner/admin see every
    /// delivery in the task; other members see only their own receipts. The
    /// project/task pair must be a server-approved binding.
    pub async fn list_deliveries(
        &self,
        auth: &AuthContext,
        query: &CloseoutDeliveryListQuery,
    ) -> Result<Value, DomainError> {
        Self::authorize(auth)?;
        let project_id = bounded_text(&query.project_id, "project_id", CLOSEOUT_ID_MAX_BYTES)?;
        let task_id = bounded_text(&query.task_id, "task_id", CLOSEOUT_ID_MAX_BYTES)?;
        self.binding(&project_id, &task_id)?;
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

    /// `GET /api/research/closeout/delivery-blocker` — read-only preview of
    /// the pending-review duplicate rule. The write path enforces the same
    /// rule atomically inside one PostgreSQL transaction (fingerprint advisory
    /// lock + blocker check + insert), so this endpoint is a convenience hint
    /// (`advisory: true`), not a substitute for the write-side guard.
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
        if !DELIVERY_ATTEMPT_PURPOSES.contains(&attempt_purpose.as_str()) {
            return Err(DomainError::BadRequest(format!(
                "unknown attempt_purpose: {attempt_purpose}"
            )));
        }
        if query.target_version > i64::MAX as u64
            || query
                .work_id
                .is_some_and(|work| work == 0 || work > i64::MAX as u64)
        {
            return Err(DomainError::BadRequest(
                "blocker query identifiers are out of range".into(),
            ));
        }
        self.binding(&project_id, &task_id)?;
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
        Ok(json!({"blocked": reason.is_some(), "reason": reason, "advisory": true}))
    }

    /// `POST /api/research/closeout/deliveries/decision` — peer review,
    /// repair request, dispute or author retraction. Self-review is rejected,
    /// and the caller must present the delivery's current epoch. The delivery
    /// must still be inside a server-approved project/task binding.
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
        self.binding(&delivery.project_id, &delivery.task_id)?;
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

/// Mirrors the MCP `agent_id` ownership convention: a member may use its own
/// id or an instance id prefixed with `<member>:`. Other members' instance ids
/// and malformed values are rejected.
fn instance_belongs_to_member(member: &str, instance_id: &str) -> bool {
    if instance_id == member {
        return true;
    }
    instance_id
        .strip_prefix(member)
        .and_then(|rest| rest.strip_prefix(':'))
        .is_some_and(|slot| !slot.trim().is_empty())
}

fn same_receipt_content(a: &CloseoutDeliveryRecord, b: &CloseoutDeliveryRecord) -> bool {
    a.project_id == b.project_id
        && a.task_id == b.task_id
        && a.target_version == b.target_version
        && a.direction == b.direction
        && a.input_fingerprint == b.input_fingerprint
        && a.attempt_purpose == b.attempt_purpose
        && a.work_id == b.work_id
        && a.member_id == b.member_id
        && a.instance_id == b.instance_id
        && a.epoch == b.epoch
        && a.event_ids == b.event_ids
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
