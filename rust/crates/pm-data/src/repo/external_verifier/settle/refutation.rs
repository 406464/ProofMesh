//! A signed refutation settles only its evidence job, never a positive proof.
use super::super::helpers::{
    decode_external_job, decode_str_vec, load_leaf_context_in_tx, SELECT_EXTERNAL_JOB_COLUMNS,
};
use super::fetch_job_unlocked_opt;
use crate::{DataError, PgRepositories};
use pm_domain::{ExternalVerificationJobRecord, RefutationScope};

/// Hold the original leaf, its dependencies and the task through the job CAS.
/// A graph edit yields historical evidence. A positive proof that won first
/// must surface as a conflict, never be overwritten.
pub(in crate::repo::external_verifier) async fn complete_refutation_job(
    repo: &PgRepositories,
    job: &ExternalVerificationJobRecord,
    scope: &RefutationScope,
    mut result: serde_json::Value,
    now: f64,
) -> Result<ExternalVerificationJobRecord, DataError> {
    if job.operation != "verify_refutation"
        || job.verifier_target != "trusted"
        || !job.explicit_submission
    {
        return Err(DataError::InvalidInput(
            "expected a strict refutation job".into(),
        ));
    }
    let started = std::time::Instant::now();
    let mut tx = repo.pool.begin_read_write().await?;
    let mut ids = scope.dependency_ids.clone();
    ids.push(job.node_id.clone());
    ids.sort();
    ids.dedup();
    let locked = sqlx::query_as::<_, (String, String)>(
        "SELECT node_id, depends_on FROM nodes WHERE task_id = $1 AND node_id = ANY($2)
         ORDER BY node_id FOR SHARE",
    )
    .bind(&job.task_id)
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query("SELECT 1 FROM tasks WHERE task_id = $1 FOR SHARE")
        .bind(&job.task_id)
        .execute(&mut *tx)
        .await?;
    let dependencies = locked
        .iter()
        .find(|(id, _)| id == &job.node_id)
        .map(|(_, raw)| decode_str_vec(raw))
        .transpose()?;
    let current =
        if locked.len() == ids.len() && dependencies.as_ref() == Some(&scope.dependency_ids) {
            load_leaf_context_in_tx(&mut tx, &job.node_id).await?
        } else {
            None
        };
    let assessment = scope
        .assessment(current.as_ref())
        .map_err(|e| DataError::Decode(e.to_string()))?;
    result["refutation"]["assessment"] = serde_json::json!(assessment);
    let checked_at =
        crate::lease_clock::lease_now(&mut tx, now + started.elapsed().as_secs_f64()).await?;
    // An acknowledgement can be recovered by this very poll. Check the
    // durable request ID, not a possibly stale pending-* value from the caller.
    let sql = format!(
        "UPDATE external_verification_jobs
         SET status = 'DONE', pending = FALSE, result_json = $2, updated_at = GREATEST(updated_at, $3)
         WHERE job_id = $1 AND pending AND operation = 'verify_refutation'
           AND verifier_target = 'trusted' AND explicit_submission
           AND verifier_request_json = $4 AND payload_json = $5
           AND verifier_request_id = (verifier_request_json::json ->> 'request_id')
         RETURNING {SELECT_EXTERNAL_JOB_COLUMNS}"
    );
    let updated = sqlx::query(&sql)
        .bind(&job.job_id)
        .bind(result.to_string())
        .bind(checked_at)
        .bind(&job.verifier_request_json)
        .bind(&job.payload_json)
        .fetch_optional(&mut *tx)
        .await?;
    let settled = match updated {
        Some(row) => decode_external_job(&row)?,
        None => fetch_job_unlocked_opt(&mut tx, &job.job_id)
            .await?
            .ok_or_else(|| {
                DataError::NotFound(format!("external verification job {}", job.job_id))
            })?,
    };
    tx.commit().await?;
    Ok(settled)
}
