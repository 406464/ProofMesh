//! Queue store operations for `verification_jobs` (SKIP LOCKED claim + fences).

use thiserror::Error;
use tokio_postgres::{types::ToSql, Client};

#[derive(Debug, Error)]
pub enum QueueError {
    #[error("query failed: {0}")]
    Query(#[from] tokio_postgres::Error),
    #[error("row decode failed: {0}")]
    Decode(String),
}

/// One queued verification job as enqueued by [`enqueue`].
///
/// Column set mirrors the Python store's enqueue contract; the remaining
/// columns keep their schema defaults (`status='QUEUED'`, `lease_epoch=0`,
/// `attempts=0`, ...).
#[derive(Debug, Clone)]
pub struct VerificationJob<'a> {
    pub job_id: &'a str,
    pub kind: &'a str,
    pub backend: &'a str,
    pub source: &'a str,
    pub created_at: f64,
    pub memory_tier: &'a str,
}

/// Insert a queued job.
pub async fn enqueue(client: &Client, job: &VerificationJob<'_>) -> Result<(), QueueError> {
    client
        .execute(
            "INSERT INTO verification_jobs(job_id,kind,backend,source,created_at,memory_tier) \
             VALUES($1,$2,$3,$4,$5,$6)",
            &[
                &job.job_id,
                &job.kind,
                &job.backend,
                &job.source,
                &job.created_at,
                &job.memory_tier,
            ],
        )
        .await?;
    Ok(())
}

/// Claim the top-ranked eligible job with `FOR UPDATE SKIP LOCKED`.
///
/// The candidate SELECT is executed with `LIMIT 1 FOR UPDATE SKIP LOCKED`
/// appended, so a row locked by another in-flight claim transaction is
/// skipped instead of being raced on: the loser takes the next eligible job
/// (or sees an empty queue) without blocking. The selected row stays locked
/// until the caller's transaction commits; the caller's UPDATE must carry a
/// `status='QUEUED'` fence so lease-recovery paths cannot double-claim.
///
/// `select_sql` / `update_sql` / the parameter slices mirror the Python
/// store's `claim_next(conn, select_sql, select_params, update_sql,
/// update_params)` contract: the job id is appended as the last UPDATE
/// parameter, and the claimed row is read from the UPDATE's `RETURNING`.
/// Returns `Ok(None)` when no eligible job is claimable right now.
///
/// The caller owns the transaction boundary (the lock and the UPDATE must
/// share one transaction); see `tests/queue_contract.rs` for the usage.
pub async fn claim_next(
    client: &Client,
    select_sql: &str,
    select_params: &[&(dyn ToSql + Sync)],
    update_sql: &str,
    update_params: &[&(dyn ToSql + Sync)],
) -> Result<Option<String>, QueueError> {
    let selected = client
        .query_opt(
            &format!("{select_sql} LIMIT 1 FOR UPDATE SKIP LOCKED"),
            select_params,
        )
        .await?;
    let Some(selected) = selected else { return Ok(None) };
    let job_id: String = selected
        .try_get("job_id")
        .map_err(|err| QueueError::Decode(err.to_string()))?;
    let mut params: Vec<&(dyn ToSql + Sync)> = update_params.to_vec();
    params.push(&job_id);
    let claimed = client.query_opt(update_sql, &params).await?;
    Ok(claimed.map(|row| row.get::<_, String>("job_id")))
}

/// Extend a claimed job's lease. Fences: epoch, worker identity and a live
/// lease; returns whether exactly one row was updated.
pub async fn renew_lease(
    client: &Client,
    job_id: &str,
    lease_epoch: i64,
    worker_id: Option<&str>,
    expires_at: f64,
    now: f64,
) -> Result<bool, QueueError> {
    let rows = client
        .execute(
            "UPDATE verification_jobs SET lease_expires_at=$1 \
             WHERE job_id=$2 AND lease_epoch=$3 \
               AND worker_id IS NOT DISTINCT FROM $4 \
               AND status='CLAIMED' AND lease_expires_at>$5",
            &[&expires_at, &job_id, &lease_epoch, &worker_id, &now],
        )
        .await?;
    Ok(rows == 1)
}

/// Finish a claimed job. Fences: epoch, worker identity and a live lease;
/// clears the claim columns on success. Returns whether exactly one row was
/// updated (a second complete for the same epoch is `false`).
#[allow(clippy::too_many_arguments)]
pub async fn complete(
    client: &Client,
    job_id: &str,
    lease_epoch: i64,
    worker_id: Option<&str>,
    status: &str,
    result_json: &str,
    completed_at: f64,
    now: f64,
) -> Result<bool, QueueError> {
    let rows = client
        .execute(
            "UPDATE verification_jobs SET status=$1,result_json=$2,completed_at=$3, \
               worker_id=NULL,worker_member_id=NULL,worker_admission=NULL,claim_id=NULL, \
               lease_expires_at=NULL,started_at=NULL \
             WHERE job_id=$4 AND lease_epoch=$5 \
               AND worker_id IS NOT DISTINCT FROM $6 \
               AND status='CLAIMED' AND lease_expires_at>$7",
            &[
                &status,
                &result_json,
                &completed_at,
                &job_id,
                &lease_epoch,
                &worker_id,
                &now,
            ],
        )
        .await?;
    Ok(rows == 1)
}
