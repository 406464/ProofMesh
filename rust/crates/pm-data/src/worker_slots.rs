//! Explicit transactional helpers for releasing `verifier_workers.active_jobs`.
//!
//! Replaces the retired PostgreSQL `release_verifier_slot`,
//! `release_certificate_slot`, `remove_certificate_slot`, and
//! `release_build_slot` triggers (migration `0021-drop-worker-slot-triggers.sql`).
//!
//! All helpers operate inside the caller's read-write transaction after the
//! corresponding `CLAIMED` job row(s) have been locked and transitioned out of
//! `'CLAIMED'`, preserving the `job -> verifier_workers` lock order. Batch
//! releases aggregate counts per worker and update `verifier_workers` in
//! strictly ascending `worker_id` order to prevent cross-transaction deadlocks.

use crate::DataError;
use sqlx::PgConnection;
use std::collections::BTreeMap;

const DECREMENT_WORKER_ACTIVE_JOBS: &str = "
UPDATE verifier_workers
SET active_jobs = GREATEST(0, active_jobs - $2)
WHERE worker_id = $1";

/// Release `count` active job slots for a single worker inside the active
/// transaction. No-op when `count <= 0`.
pub async fn release_worker_slot(
    tx: &mut PgConnection,
    worker_id: &str,
    count: i32,
) -> Result<(), DataError> {
    if count <= 0 {
        return Ok(());
    }
    sqlx::query(DECREMENT_WORKER_ACTIVE_JOBS)
        .bind(worker_id)
        .bind(count)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Aggregate and release active job slots across one or more workers in
/// strictly ascending `worker_id` order inside the active transaction.
pub async fn release_worker_slots_from_iter<'a, I>(
    tx: &mut PgConnection,
    worker_ids: I,
) -> Result<(), DataError>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut counts: BTreeMap<&'a str, i32> = BTreeMap::new();
    for worker_id in worker_ids {
        if !worker_id.is_empty() {
            *counts.entry(worker_id).or_insert(0) += 1;
        }
    }
    for (worker_id, count) in counts {
        release_worker_slot(&mut *tx, worker_id, count).await?;
    }
    Ok(())
}
