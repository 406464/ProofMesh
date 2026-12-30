//! Atomic settlement of first-proof batches. Shared children never change
//! state. Successful receipts and disposed checkpoints remain replayable.

use crate::{DataError, PgRepositories};
use pm_domain::CommitVerifiedProofRequest;
use sqlx::{PgConnection, Row};

/// Discover the batch without a row lock, then take all graph locks in
/// canonical order before the caller locks a job or contribution session.
/// Each mutation rechecks its batch, which may disappear while we wait.
pub(crate) async fn lock_family(
    tx: &mut PgConnection,
    node_id: &str,
    skip_busy: bool,
) -> Result<bool, DataError> {
    let Some((ids, task_id)) = sqlx::query_as::<_, (Vec<String>, String)>(
        "SELECT array_append(b.child_ids,b.parent_node_id),p.task_id
         FROM first_proof_batches b JOIN nodes p ON p.node_id=b.parent_node_id
         WHERE b.kept_node_id=$1",
    )
    .bind(node_id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(false);
    };
    let suffix = if skip_busy { " SKIP LOCKED" } else { "" };
    let nodes = sqlx::query(&format!(
        "SELECT 1 FROM nodes WHERE node_id=ANY($1) ORDER BY node_id FOR UPDATE{suffix}"
    ))
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await?;
    if nodes.len() != ids.len() {
        return Ok(false);
    }
    let task = sqlx::query(&format!(
        "SELECT 1 FROM tasks WHERE task_id=$1 FOR UPDATE{suffix}"
    ))
    .bind(task_id)
    .fetch_optional(tx)
    .await?;
    Ok(task.is_some())
}

/// The leaf CAS already succeeded. Activate before checking merge readiness.
/// An acknowledged VERIFYING job submitted in time retains its reservation
/// even when verification runs long (0048-final-proof-lock).
pub(super) async fn activate(
    repo: &PgRepositories,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    req: &CommitVerifiedProofRequest,
    accepted_job: Option<&str>,
    now: f64,
) -> Result<(), DataError> {
    let batch = sqlx::query(
        "SELECT b.child_ids,b.parent_node_id,
                (b.kept_lease_epoch=$2 AND b.member_id=$3 AND b.agent_id=$4
                 AND p.status='DECOMPOSED' AND p.version=b.parent_version
                 AND p.lease_epoch=b.parent_lease_epoch
                 AND ($5 OR b.expires_at>$6)) AS matches
         FROM first_proof_batches b JOIN nodes p ON p.node_id=b.parent_node_id
         WHERE b.kept_node_id=$1",
    )
    .bind(&req.node_id)
    .bind(req.lease_epoch)
    .bind(&req.member_key)
    .bind(&req.agent_id)
    .bind(accepted_job.is_some())
    .bind(now)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(batch) = batch else {
        return Ok(());
    };
    if !batch.try_get::<bool, _>("matches")? {
        return Err(DataError::Conflict(
            "stale first-proof batch or holder".into(),
        ));
    }
    let children: Vec<String> = batch.try_get("child_ids")?;
    let opened = sqlx::query(
        "UPDATE nodes SET status='OPEN'
         WHERE node_id=ANY($1) AND parent_node_id=$2 AND status='STAGED'",
    )
    .bind(&children)
    .bind(batch.try_get::<&str, _>("parent_node_id")?)
    .execute(&mut **tx)
    .await?;
    if opened.rows_affected() + 1 != children.len() as u64 {
        return Err(DataError::Conflict(
            "first-proof sibling set changed".into(),
        ));
    }
    sqlx::query("DELETE FROM first_proof_batches WHERE kept_node_id=$1")
        .bind(&req.node_id)
        .execute(&mut **tx)
        .await?;
    // The matching batch binds this proof to the original member and
    // parent version. Freeze ownership before the leaf claim is generated.
    repo.enqueue_points_claim(
        tx,
        "DECOMP_ACCEPTED",
        batch.try_get("parent_node_id")?,
        &req.member_key,
        now,
    )
    .await
}

/// Handoffs and failed proof settlements close their own session first. The
/// sweeper also handles account/Planner bulk releases and expired leases.
pub(crate) async fn rollback(
    tx: &mut PgConnection,
    node_id: &str,
    now: f64,
) -> Result<bool, DataError> {
    let batch = sqlx::query(
        "DELETE FROM first_proof_batches b USING nodes k
         WHERE b.kept_node_id=$1 AND k.node_id=b.kept_node_id
           AND k.lease_epoch=b.kept_lease_epoch AND
            (k.status IN ('OPEN','NEEDS_REPLAN') OR
             (k.status='LEASED' AND LEAST(k.lease_expires_at,b.expires_at)<=$2))
         RETURNING b.*",
    )
    .bind(node_id)
    .bind(now)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(batch) = batch else {
        return Ok(false);
    };
    let parent: &str = batch.try_get("parent_node_id")?;
    let children: Vec<String> = batch.try_get("child_ids")?;
    // A later split must not reuse the abandoned generation's immutable
    // points evidence or votes. Keep those rows for historical replays.
    let reopened = sqlx::query(
        "UPDATE nodes SET status='OPEN', version=version+1, imports=$2, glue_proof=NULL,
                glue_helpers='', contributor=NULL, split_author_member=NULL, lease_released_at=$5
         WHERE node_id=$1 AND status='DECOMPOSED' AND version=$3 AND lease_epoch=$4",
    )
    .bind(parent)
    .bind(batch.try_get::<&str, _>("parent_imports")?)
    .bind(batch.try_get::<i32, _>("parent_version")?)
    .bind(batch.try_get::<i32, _>("parent_lease_epoch")?)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    if reopened.rows_affected() != 1 {
        return Err(DataError::Conflict("first-proof parent changed".into()));
    }
    // Keep the draft with its exact child statement. Transplanting the
    // checkpoint could corrupt the parent, which has a different statement.
    let archived = sqlx::query(
        "UPDATE nodes SET status='PRUNED', claimed_by=NULL, lease_started_at=NULL,
                lease_expires_at=NULL, initial_activity_deadline_at=NULL,
                session_deadline_at=NULL, max_verify_attempts=NULL,
                token_budget=NULL, verify_attempts_used=0
         WHERE node_id=ANY($1) AND parent_node_id=$2
           AND (status='STAGED' OR (node_id=$3 AND status IN ('OPEN','NEEDS_REPLAN','LEASED')))",
    )
    .bind(&children)
    .bind(parent)
    .bind(node_id)
    .execute(&mut *tx)
    .await?;
    if archived.rows_affected() != children.len() as u64 {
        return Err(DataError::Conflict(
            "first-proof archive set changed".into(),
        ));
    }
    sqlx::query("DELETE FROM node_edges WHERE parent_id=$1 AND child_id=ANY($2)")
        .bind(parent)
        .bind(batch.try_get::<Vec<String>, _>("shared_ids")?)
        .execute(&mut *tx)
        .await?;
    // Retain the audit trail but don't count abandoned proposals as
    // completed decompositions in the recent-contributions feed.
    sqlx::query(
        "UPDATE contribution_sessions SET outcome='RELEASED'
         WHERE node_id=$1 AND lease_epoch=$2 AND outcome='DECOMPOSED'",
    )
    .bind(parent)
    .bind(batch.try_get::<i32, _>("parent_lease_epoch")?)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE contribution_sessions SET outcome='EXPIRED', ended_at=$3,
                active_seconds=GREATEST(0.0,last_activity_at-started_at)
         WHERE node_id=$1 AND lease_epoch=$2 AND outcome='ACTIVE'",
    )
    .bind(node_id)
    .bind(batch.try_get::<i32, _>("kept_lease_epoch")?)
    .bind(now)
    .execute(tx)
    .await?;
    Ok(true)
}

/// Lease expiry never detaches an accepted VERIFYING job. A failed
/// settlement will release it using the same rollback path.
pub(crate) async fn reclaim(
    tx: &mut PgConnection,
    now: f64,
    limit: usize,
    after: &mut Option<String>,
) -> Result<u64, DataError> {
    let kept: Vec<String> = sqlx::query_scalar(
        "SELECT k.node_id FROM first_proof_batches b JOIN nodes k ON k.node_id=b.kept_node_id
         WHERE ($3::text IS NULL OR k.node_id>$3)
           AND (k.status IN ('OPEN','NEEDS_REPLAN') OR
            (k.status='LEASED' AND LEAST(k.lease_expires_at,b.expires_at)<=$1))
         ORDER BY k.node_id LIMIT $2",
    )
    .bind(now)
    .bind(limit as i64)
    .bind(after.as_deref())
    .fetch_all(&mut *tx)
    .await?;
    *after = if kept.len() == limit {
        kept.last().cloned()
    } else {
        None
    };
    let mut count = 0;
    for node_id in kept {
        if !lock_family(tx, &node_id, true).await? {
            continue;
        }
        // Preserve the regular reclaimer's non-blocking semantics. If either
        // session is busy, leave the entire family for the next pass.
        let ready: bool = sqlx::query_scalar(
            "WITH affected AS MATERIALIZED (
                SELECT s.session_id FROM contribution_sessions s JOIN first_proof_batches b
                    ON ((s.node_id=b.kept_node_id AND s.lease_epoch=b.kept_lease_epoch
                         AND s.outcome='ACTIVE') OR
                        (s.node_id=b.parent_node_id AND s.lease_epoch=b.parent_lease_epoch
                         AND s.outcome='DECOMPOSED'))
                WHERE b.kept_node_id=$1
             ), locked AS MATERIALIZED (
                SELECT s.session_id FROM contribution_sessions s
                JOIN affected USING(session_id) ORDER BY s.session_id
                FOR UPDATE OF s SKIP LOCKED
             )
             SELECT (SELECT count(*) FROM affected)=(SELECT count(*) FROM locked)",
        )
        .bind(&node_id)
        .fetch_one(&mut *tx)
        .await?;
        if ready && rollback(tx, &node_id, now).await? {
            count += 1;
        }
    }
    Ok(count)
}
