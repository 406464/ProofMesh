//! #725 B-batch E1 (#826): PostgreSQL persistence for the server-side
//! closeout delivery ledger.
//!
//! The A-batch worker kept this ledger in a local JSON file; the server-side
//! port enforces the same rules with database constraints:
//! * one delivery receipt per `(work_id, epoch, member_id)` — repeated
//!   submissions and write-after-disconnect replays return the stored record;
//! * a delivery fingerprint index for the duplicate-delivery blocker;
//! * append-only audit events for submission, review decisions and retraction,
//!   and a conditional status update so a stale generation cannot overwrite a
//!   newer decision.

use super::*;
use async_trait::async_trait;
use pm_domain::research_closeout::{
    delivery_blocker_reason, CloseoutDeliveryBlockerQuery, CloseoutDeliveryEventRecord,
    CloseoutDeliveryRecord, CloseoutWorkOrder,
};
use sqlx::Row;

const DELIVERY_COLUMNS: &str = "delivery_id, project_id, task_id, target_version, \
    direction, input_fingerprint, attempt_purpose, work_id, member_id, instance_id, \
    epoch, event_ids, status, created_at, updated_at";

#[async_trait]
pub trait ResearchCloseoutRepository: Send + Sync {
    /// Idempotent insert on `(work_id, epoch, member_id)`. A replay returns the
    /// stored receipt with `duplicate = true` and writes no second audit event;
    /// a replay with different content is a `Conflict`.
    async fn record_closeout_delivery(
        &self,
        record: &CloseoutDeliveryRecord,
        submit_event: &CloseoutDeliveryEventRecord,
    ) -> Result<(CloseoutDeliveryRecord, bool), DataError>;

    async fn closeout_delivery_by_attempt(
        &self,
        work_id: u64,
        epoch: u64,
        member_id: &str,
    ) -> Result<Option<CloseoutDeliveryRecord>, DataError>;

    async fn closeout_delivery_by_id(
        &self,
        delivery_id: i64,
    ) -> Result<Option<CloseoutDeliveryRecord>, DataError>;

    async fn list_closeout_deliveries(
        &self,
        project_id: &str,
        task_id: &str,
        member_filter: Option<&str>,
        limit: i64,
    ) -> Result<Vec<CloseoutDeliveryRecord>, DataError>;

    /// Active (`delivered_pending_review` / `accepted`) deliveries sharing the
    /// dedup fingerprint.
    async fn list_active_closeout_deliveries(
        &self,
        project_id: &str,
        task_id: &str,
        target_version: u64,
        direction: &str,
        input_fingerprint: &str,
    ) -> Result<Vec<CloseoutDeliveryRecord>, DataError>;

    /// Conditional status transition (`allowed_from` must contain the current
    /// status; `expected_epoch` must match the stored epoch). Returns
    /// `Ok(None)` when the delivery does not exist. The audit event is
    /// appended in the same transaction.
    #[allow(clippy::too_many_arguments)]
    async fn transition_closeout_delivery(
        &self,
        delivery_id: i64,
        expected_epoch: u64,
        allowed_from: &[&str],
        new_status: &str,
        event: &CloseoutDeliveryEventRecord,
    ) -> Result<Option<CloseoutDeliveryRecord>, DataError>;

    async fn list_closeout_delivery_events(
        &self,
        delivery_id: i64,
    ) -> Result<Vec<CloseoutDeliveryEventRecord>, DataError>;

    /// Authoritative exploration work-order row for `work_id` (#827 review):
    /// task, node, version, direction, lease holder/agent, epoch and status.
    async fn closeout_work_order(
        &self,
        work_id: u64,
    ) -> Result<Option<CloseoutWorkOrder>, DataError>;

    /// Returns the subset of `event_ids` that actually belong to `work_id`
    /// (`exploration_events.work_id`). Used to reject mismatched references.
    async fn closeout_work_event_ids(
        &self,
        work_id: u64,
        event_ids: &[u64],
    ) -> Result<Vec<u64>, DataError>;
}

fn i64_of(value: u64, field: &str) -> Result<i64, DataError> {
    i64::try_from(value)
        .map_err(|_| DataError::Query(format!("{field} is out of the BIGINT range")))
}

fn delivery_from_row(row: &sqlx::postgres::PgRow) -> Result<CloseoutDeliveryRecord, DataError> {
    let event_ids = match row.try_get::<serde_json::Value, _>("event_ids")? {
        serde_json::Value::Array(items) => items
            .into_iter()
            .filter_map(|item| item.as_u64())
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    Ok(CloseoutDeliveryRecord {
        delivery_id: row.try_get("delivery_id")?,
        project_id: row.try_get("project_id")?,
        task_id: row.try_get("task_id")?,
        target_version: row.try_get::<i64, _>("target_version")? as u64,
        direction: row.try_get("direction")?,
        input_fingerprint: row.try_get("input_fingerprint")?,
        attempt_purpose: row.try_get("attempt_purpose")?,
        work_id: row.try_get::<i64, _>("work_id")? as u64,
        member_id: row.try_get("member_id")?,
        instance_id: row.try_get("instance_id")?,
        epoch: row.try_get::<i64, _>("epoch")? as u64,
        event_ids,
        status: row.try_get("status")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn event_from_row(row: &sqlx::postgres::PgRow) -> Result<CloseoutDeliveryEventRecord, DataError> {
    Ok(CloseoutDeliveryEventRecord {
        event_id: row.try_get("event_id")?,
        delivery_id: row.try_get("delivery_id")?,
        actor_member: row.try_get("actor_member")?,
        actor_role: row.try_get("actor_role")?,
        action: row.try_get("action")?,
        note: row.try_get("note")?,
        created_at: row.try_get("created_at")?,
    })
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
impl ResearchCloseoutRepository for PgRepositories {
    async fn record_closeout_delivery(
        &self,
        record: &CloseoutDeliveryRecord,
        submit_event: &CloseoutDeliveryEventRecord,
    ) -> Result<(CloseoutDeliveryRecord, bool), DataError> {
        let mut tx = self.pool.begin_read_write().await?;
        // Serialize dedup decisions per schema + fingerprint so the blocker
        // check and the insert are one atomic step (#827 review). The
        // transaction-scoped advisory lock releases on commit/rollback.
        let fingerprint_key = format!(
            "{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
            record.project_id,
            record.task_id,
            record.target_version,
            record.direction,
            record.input_fingerprint
        );
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtext(current_schema() || ':closeout_fp'), hashtext($1))",
        )
        .bind(&fingerprint_key)
        .execute(&mut *tx)
        .await?;

        // Replay of the same attempt: idempotent read-back, content must match.
        if let Some(row) = sqlx::query(&format!(
            "SELECT {DELIVERY_COLUMNS} FROM research_closeout_deliveries \
             WHERE work_id = $1 AND epoch = $2 AND member_id = $3"
        ))
        .bind(i64_of(record.work_id, "work_id")?)
        .bind(i64_of(record.epoch, "epoch")?)
        .bind(&record.member_id)
        .fetch_optional(&mut *tx)
        .await?
        {
            let stored = delivery_from_row(&row)?;
            let same = same_receipt_content(&stored, record);
            tx.commit().await?;
            if !same {
                return Err(DataError::Conflict(
                    "delivery receipt already recorded with different content".into(),
                ));
            }
            return Ok((stored, false));
        }

        // Plain `new` duplicate: enforce the fingerprint blocker atomically
        // inside this transaction; explicit purposes and same-work handover
        // recovery stay allowed (see delivery_blocker_reason).
        let active_rows = sqlx::query(&format!(
            "SELECT {DELIVERY_COLUMNS} FROM research_closeout_deliveries \
             WHERE project_id = $1 AND task_id = $2 AND target_version = $3 \
               AND direction = $4 AND input_fingerprint = $5 \
               AND status IN ('delivered_pending_review', 'accepted') \
             ORDER BY delivery_id ASC"
        ))
        .bind(&record.project_id)
        .bind(&record.task_id)
        .bind(i64_of(record.target_version, "target_version")?)
        .bind(&record.direction)
        .bind(&record.input_fingerprint)
        .fetch_all(&mut *tx)
        .await?;
        let active = active_rows
            .iter()
            .map(delivery_from_row)
            .collect::<Result<Vec<_>, _>>()?;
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

        let inserted: Option<i64> = sqlx::query_scalar(
            "INSERT INTO research_closeout_deliveries \
             (project_id, task_id, target_version, direction, input_fingerprint, \
              attempt_purpose, work_id, member_id, instance_id, epoch, event_ids, \
              status, created_at, updated_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14) \
             ON CONFLICT (work_id, epoch, member_id) DO NOTHING \
             RETURNING delivery_id",
        )
        .bind(&record.project_id)
        .bind(&record.task_id)
        .bind(i64_of(record.target_version, "target_version")?)
        .bind(&record.direction)
        .bind(&record.input_fingerprint)
        .bind(&record.attempt_purpose)
        .bind(i64_of(record.work_id, "work_id")?)
        .bind(&record.member_id)
        .bind(&record.instance_id)
        .bind(i64_of(record.epoch, "epoch")?)
        .bind(serde_json::json!(record.event_ids))
        .bind(&record.status)
        .bind(record.created_at)
        .bind(record.updated_at)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(delivery_id) = inserted {
            sqlx::query(
                "INSERT INTO research_closeout_delivery_events \
                 (delivery_id, actor_member, actor_role, action, note, created_at) \
                 VALUES ($1,$2,$3,$4,$5,$6)",
            )
            .bind(delivery_id)
            .bind(&submit_event.actor_member)
            .bind(&submit_event.actor_role)
            .bind(&submit_event.action)
            .bind(&submit_event.note)
            .bind(submit_event.created_at)
            .execute(&mut *tx)
            .await?;
            let row = sqlx::query(&format!(
                "SELECT {DELIVERY_COLUMNS} FROM research_closeout_deliveries \
                 WHERE delivery_id = $1"
            ))
            .bind(delivery_id)
            .fetch_one(&mut *tx)
            .await?;
            let stored = delivery_from_row(&row)?;
            tx.commit().await?;
            return Ok((stored, true));
        }

        // Defensive replay path (the fingerprint advisory lock serializes new
        // attempts; an identical attempt still returns the stored receipt).
        let row = sqlx::query(&format!(
            "SELECT {DELIVERY_COLUMNS} FROM research_closeout_deliveries \
             WHERE work_id = $1 AND epoch = $2 AND member_id = $3"
        ))
        .bind(i64_of(record.work_id, "work_id")?)
        .bind(i64_of(record.epoch, "epoch")?)
        .bind(&record.member_id)
        .fetch_one(&mut *tx)
        .await?;
        let stored = delivery_from_row(&row)?;
        let same = same_receipt_content(&stored, record);
        tx.commit().await?;
        if !same {
            return Err(DataError::Conflict(
                "delivery receipt already recorded with different content".into(),
            ));
        }
        Ok((stored, false))
    }

    async fn closeout_delivery_by_attempt(
        &self,
        work_id: u64,
        epoch: u64,
        member_id: &str,
    ) -> Result<Option<CloseoutDeliveryRecord>, DataError> {
        let row = sqlx::query(&format!(
            "SELECT {DELIVERY_COLUMNS} FROM research_closeout_deliveries \
             WHERE work_id = $1 AND epoch = $2 AND member_id = $3"
        ))
        .bind(i64_of(work_id, "work_id")?)
        .bind(i64_of(epoch, "epoch")?)
        .bind(member_id)
        .fetch_optional(self.pool.pool())
        .await?;
        row.as_ref().map(delivery_from_row).transpose()
    }

    async fn closeout_delivery_by_id(
        &self,
        delivery_id: i64,
    ) -> Result<Option<CloseoutDeliveryRecord>, DataError> {
        let row = sqlx::query(&format!(
            "SELECT {DELIVERY_COLUMNS} FROM research_closeout_deliveries \
             WHERE delivery_id = $1"
        ))
        .bind(delivery_id)
        .fetch_optional(self.pool.pool())
        .await?;
        row.as_ref().map(delivery_from_row).transpose()
    }

    async fn list_closeout_deliveries(
        &self,
        project_id: &str,
        task_id: &str,
        member_filter: Option<&str>,
        limit: i64,
    ) -> Result<Vec<CloseoutDeliveryRecord>, DataError> {
        let rows = sqlx::query(&format!(
            "SELECT {DELIVERY_COLUMNS} FROM research_closeout_deliveries \
             WHERE project_id = $1 AND task_id = $2 \
               AND ($3::text IS NULL OR member_id = $3) \
             ORDER BY delivery_id ASC LIMIT $4"
        ))
        .bind(project_id)
        .bind(task_id)
        .bind(member_filter)
        .bind(limit.clamp(1, 500))
        .fetch_all(self.pool.pool())
        .await?;
        rows.iter().map(delivery_from_row).collect()
    }

    async fn list_active_closeout_deliveries(
        &self,
        project_id: &str,
        task_id: &str,
        target_version: u64,
        direction: &str,
        input_fingerprint: &str,
    ) -> Result<Vec<CloseoutDeliveryRecord>, DataError> {
        let rows = sqlx::query(&format!(
            "SELECT {DELIVERY_COLUMNS} FROM research_closeout_deliveries \
             WHERE project_id = $1 AND task_id = $2 AND target_version = $3 \
               AND direction = $4 AND input_fingerprint = $5 \
               AND status IN ('delivered_pending_review', 'accepted') \
             ORDER BY delivery_id ASC"
        ))
        .bind(project_id)
        .bind(task_id)
        .bind(i64_of(target_version, "target_version")?)
        .bind(direction)
        .bind(input_fingerprint)
        .fetch_all(self.pool.pool())
        .await?;
        rows.iter().map(delivery_from_row).collect()
    }

    async fn transition_closeout_delivery(
        &self,
        delivery_id: i64,
        expected_epoch: u64,
        allowed_from: &[&str],
        new_status: &str,
        event: &CloseoutDeliveryEventRecord,
    ) -> Result<Option<CloseoutDeliveryRecord>, DataError> {
        let mut tx = self.pool.begin_read_write().await?;
        let row = sqlx::query(&format!(
            "SELECT {DELIVERY_COLUMNS} FROM research_closeout_deliveries \
             WHERE delivery_id = $1 FOR UPDATE"
        ))
        .bind(delivery_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let current = delivery_from_row(&row)?;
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
        sqlx::query(
            "UPDATE research_closeout_deliveries SET status = $2, updated_at = $3 \
             WHERE delivery_id = $1",
        )
        .bind(delivery_id)
        .bind(new_status)
        .bind(event.created_at)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO research_closeout_delivery_events \
             (delivery_id, actor_member, actor_role, action, note, created_at) \
             VALUES ($1,$2,$3,$4,$5,$6)",
        )
        .bind(delivery_id)
        .bind(&event.actor_member)
        .bind(&event.actor_role)
        .bind(&event.action)
        .bind(&event.note)
        .bind(event.created_at)
        .execute(&mut *tx)
        .await?;
        let updated_row = sqlx::query(&format!(
            "SELECT {DELIVERY_COLUMNS} FROM research_closeout_deliveries \
             WHERE delivery_id = $1"
        ))
        .bind(delivery_id)
        .fetch_one(&mut *tx)
        .await?;
        let updated = delivery_from_row(&updated_row)?;
        tx.commit().await?;
        Ok(Some(updated))
    }

    async fn closeout_work_order(
        &self,
        work_id: u64,
    ) -> Result<Option<CloseoutWorkOrder>, DataError> {
        let row = sqlx::query(
            "SELECT work_id, task_id, node_id, version, direction, operator, agent, \
                    epoch, status \
             FROM explorations WHERE work_id = $1",
        )
        .bind(i64_of(work_id, "work_id")?)
        .fetch_optional(self.pool.pool())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(CloseoutWorkOrder {
            work_id: row.try_get("work_id")?,
            task_id: row.try_get("task_id")?,
            node_id: row.try_get("node_id")?,
            version: row.try_get::<i32, _>("version")? as u64,
            direction: row.try_get("direction")?,
            operator: row.try_get("operator")?,
            agent: row.try_get("agent")?,
            epoch: row.try_get::<i32, _>("epoch")? as u64,
            status: row.try_get("status")?,
        }))
    }

    async fn closeout_work_event_ids(
        &self,
        work_id: u64,
        event_ids: &[u64],
    ) -> Result<Vec<u64>, DataError> {
        if event_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut ids = Vec::with_capacity(event_ids.len());
        for event_id in event_ids {
            ids.push(i64_of(*event_id, "event_id")?);
        }
        let rows: Vec<i64> = sqlx::query_scalar(
            "SELECT event_id FROM exploration_events \
             WHERE work_id = $1 AND event_id = ANY($2) ORDER BY event_id",
        )
        .bind(i64_of(work_id, "work_id")?)
        .bind(&ids)
        .fetch_all(self.pool.pool())
        .await?;
        Ok(rows.into_iter().map(|value| value as u64).collect())
    }

    async fn list_closeout_delivery_events(
        &self,
        delivery_id: i64,
    ) -> Result<Vec<CloseoutDeliveryEventRecord>, DataError> {
        let rows = sqlx::query(
            "SELECT event_id, delivery_id, actor_member, actor_role, action, note, \
                    created_at \
             FROM research_closeout_delivery_events WHERE delivery_id = $1 \
             ORDER BY event_id ASC",
        )
        .bind(delivery_id)
        .fetch_all(self.pool.pool())
        .await?;
        rows.iter().map(event_from_row).collect()
    }
}
