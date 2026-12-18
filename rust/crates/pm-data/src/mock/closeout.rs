//! #725 B-batch E1 (#826): in-memory closeout delivery ledger for zero-DB
//! tests. Mirrors the PostgreSQL repository semantics (one receipt per
//! `(work_id, epoch, member_id)`, fingerprint blocker input, conditional
//! status transitions and append-only audit events).

use crate::{DataError, ResearchCloseoutRepository};
use async_trait::async_trait;
use pm_domain::research_closeout::{
    delivery_blocker_reason, CloseoutDeliveryBlockerQuery, CloseoutDeliveryEventRecord,
    CloseoutDeliveryRecord, CloseoutWorkOrder, DELIVERY_BLOCKING_STATUSES,
};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct MockResearchCloseoutState {
    deliveries: Vec<CloseoutDeliveryRecord>,
    events: Vec<CloseoutDeliveryEventRecord>,
    next_delivery_id: i64,
    next_event_id: i64,
    /// Seeded exploration work-order authorities (`explorations` rows).
    work_orders: Vec<CloseoutWorkOrder>,
    /// Seeded `(work_id, event_id)` pairs (`exploration_events` rows).
    work_events: Vec<(u64, u64)>,
}

/// In-memory `ResearchCloseoutRepository`.
#[derive(Clone, Default)]
pub struct MockResearchCloseoutRepo {
    state: Arc<Mutex<MockResearchCloseoutState>>,
}

impl MockResearchCloseoutRepo {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn deliveries(&self) -> Vec<CloseoutDeliveryRecord> {
        self.state
            .lock()
            .expect("closeout mock lock")
            .deliveries
            .clone()
    }

    /// Seed an authoritative exploration work-order row for delivery checks.
    pub fn seed_work_order(&self, order: CloseoutWorkOrder) {
        let mut state = self.state.lock().expect("closeout mock lock");
        state
            .work_orders
            .retain(|item| item.work_id != order.work_id);
        state.work_orders.push(order);
    }

    /// Seed one `exploration_events` row for the event-reference check.
    pub fn seed_work_event(&self, work_id: u64, event_id: u64) {
        let mut state = self.state.lock().expect("closeout mock lock");
        if !state.work_events.contains(&(work_id, event_id)) {
            state.work_events.push((work_id, event_id));
        }
    }

    pub fn events(&self, delivery_id: i64) -> Vec<CloseoutDeliveryEventRecord> {
        self.state
            .lock()
            .expect("closeout mock lock")
            .events
            .iter()
            .filter(|event| event.delivery_id == delivery_id)
            .cloned()
            .collect()
    }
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

#[async_trait]
impl ResearchCloseoutRepository for MockResearchCloseoutRepo {
    async fn record_closeout_delivery(
        &self,
        record: &CloseoutDeliveryRecord,
        submit_event: &CloseoutDeliveryEventRecord,
    ) -> Result<(CloseoutDeliveryRecord, bool), DataError> {
        let mut state = self.state.lock().expect("closeout mock lock");
        if let Some(existing) = state.deliveries.iter().find(|item| {
            item.work_id == record.work_id
                && item.epoch == record.epoch
                && item.member_id == record.member_id
        }) {
            let existing = existing.clone();
            if !same_receipt_content(&existing, record) {
                return Err(DataError::Conflict(
                    "delivery receipt already recorded with different content".into(),
                ));
            }
            return Ok((existing, false));
        }
        // Mirror the PG transaction: a plain `new` attempt for a fingerprint
        // that already has a pending/accepted delivery is rejected atomically
        // (explicit purposes and same-work handover recovery stay allowed).
        let active: Vec<CloseoutDeliveryRecord> = state
            .deliveries
            .iter()
            .filter(|item| {
                item.project_id == record.project_id
                    && item.task_id == record.task_id
                    && item.target_version == record.target_version
                    && item.direction == record.direction
                    && item.input_fingerprint == record.input_fingerprint
                    && DELIVERY_BLOCKING_STATUSES.contains(&item.status.as_str())
            })
            .cloned()
            .collect();
        let query = CloseoutDeliveryBlockerQuery {
            project_id: record.project_id.clone(),
            task_id: record.task_id.clone(),
            target_version: record.target_version,
            direction: record.direction.clone(),
            input_fingerprint: record.input_fingerprint.clone(),
            attempt_purpose: record.attempt_purpose.clone(),
            work_id: Some(record.work_id),
        };
        if let Some(reason) = delivery_blocker_reason(&active, &query) {
            return Err(DataError::Conflict(reason));
        }
        state.next_delivery_id += 1;
        let delivery_id = state.next_delivery_id;
        let mut stored = record.clone();
        stored.delivery_id = delivery_id;
        state.deliveries.push(stored.clone());
        state.next_event_id += 1;
        let event_id = state.next_event_id;
        state.events.push(CloseoutDeliveryEventRecord {
            event_id,
            delivery_id,
            ..submit_event.clone()
        });
        Ok((stored, true))
    }

    async fn closeout_delivery_by_attempt(
        &self,
        work_id: u64,
        epoch: u64,
        member_id: &str,
    ) -> Result<Option<CloseoutDeliveryRecord>, DataError> {
        let state = self.state.lock().expect("closeout mock lock");
        Ok(state
            .deliveries
            .iter()
            .find(|item| {
                item.work_id == work_id && item.epoch == epoch && item.member_id == member_id
            })
            .cloned())
    }

    async fn closeout_delivery_by_id(
        &self,
        delivery_id: i64,
    ) -> Result<Option<CloseoutDeliveryRecord>, DataError> {
        let state = self.state.lock().expect("closeout mock lock");
        Ok(state
            .deliveries
            .iter()
            .find(|item| item.delivery_id == delivery_id)
            .cloned())
    }

    async fn list_closeout_deliveries(
        &self,
        project_id: &str,
        task_id: &str,
        member_filter: Option<&str>,
        limit: i64,
    ) -> Result<Vec<CloseoutDeliveryRecord>, DataError> {
        let state = self.state.lock().expect("closeout mock lock");
        let mut rows: Vec<_> = state
            .deliveries
            .iter()
            .filter(|item| {
                item.project_id == project_id
                    && item.task_id == task_id
                    && member_filter.is_none_or(|member| item.member_id == member)
            })
            .cloned()
            .collect();
        rows.sort_by_key(|item| item.delivery_id);
        rows.truncate(limit.clamp(1, 500) as usize);
        Ok(rows)
    }

    async fn list_active_closeout_deliveries(
        &self,
        project_id: &str,
        task_id: &str,
        target_version: u64,
        direction: &str,
        input_fingerprint: &str,
    ) -> Result<Vec<CloseoutDeliveryRecord>, DataError> {
        let state = self.state.lock().expect("closeout mock lock");
        Ok(state
            .deliveries
            .iter()
            .filter(|item| {
                item.project_id == project_id
                    && item.task_id == task_id
                    && item.target_version == target_version
                    && item.direction == direction
                    && item.input_fingerprint == input_fingerprint
                    && DELIVERY_BLOCKING_STATUSES.contains(&item.status.as_str())
            })
            .cloned()
            .collect())
    }

    async fn transition_closeout_delivery(
        &self,
        delivery_id: i64,
        expected_epoch: u64,
        allowed_from: &[&str],
        new_status: &str,
        event: &CloseoutDeliveryEventRecord,
    ) -> Result<Option<CloseoutDeliveryRecord>, DataError> {
        let mut state = self.state.lock().expect("closeout mock lock");
        let Some(index) = state
            .deliveries
            .iter()
            .position(|item| item.delivery_id == delivery_id)
        else {
            return Ok(None);
        };
        let current = state.deliveries[index].clone();
        if current.epoch != expected_epoch {
            return Err(DataError::Conflict(
                "stale delivery epoch: the reviewer observed an old generation".into(),
            ));
        }
        if !allowed_from.contains(&current.status.as_str()) {
            return Err(DataError::Conflict(format!(
                "delivery status {} does not allow this decision",
                current.status
            )));
        }
        let mut updated = current;
        updated.status = new_status.to_string();
        updated.updated_at = event.created_at;
        state.deliveries[index] = updated.clone();
        state.next_event_id += 1;
        let event_id = state.next_event_id;
        state.events.push(CloseoutDeliveryEventRecord {
            event_id,
            delivery_id,
            ..event.clone()
        });
        Ok(Some(updated))
    }

    async fn closeout_work_order(
        &self,
        work_id: u64,
    ) -> Result<Option<CloseoutWorkOrder>, DataError> {
        let state = self.state.lock().expect("closeout mock lock");
        Ok(state
            .work_orders
            .iter()
            .find(|order| order.work_id == work_id as i64)
            .cloned())
    }

    async fn closeout_work_event_ids(
        &self,
        work_id: u64,
        event_ids: &[u64],
    ) -> Result<Vec<u64>, DataError> {
        let state = self.state.lock().expect("closeout mock lock");
        Ok(event_ids
            .iter()
            .copied()
            .filter(|event_id| state.work_events.contains(&(work_id, *event_id)))
            .collect())
    }

    async fn list_closeout_delivery_events(
        &self,
        delivery_id: i64,
    ) -> Result<Vec<CloseoutDeliveryEventRecord>, DataError> {
        let state = self.state.lock().expect("closeout mock lock");
        Ok(state
            .events
            .iter()
            .filter(|event| event.delivery_id == delivery_id)
            .cloned()
            .collect())
    }
}
