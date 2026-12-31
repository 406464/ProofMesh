//! Admission for #1476. The early check is advisory; repeat after the task lock.
use crate::repo::planner::replanning::validation::reject_first_proof_conflict;
use crate::DataError;
use pm_domain::CommitDecompositionRequest;
use sqlx::Row;

/// Returns the configured first-proof submission window, or None for exempt work.
pub(in crate::repo) async fn check(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    req: &CommitDecompositionRequest,
    phase: &str,
) -> Result<Option<f64>, DataError> {
    let mut touched = vec![req.parent_node_id.as_str()];
    touched.extend(req.shared_child_ids.iter().map(String::as_str));
    for child in &req.children {
        touched.extend(child.depends_on.iter().map(String::as_str));
    }
    reject_first_proof_conflict(tx, &touched).await?;

    // A plan folded entirely into the verified glue without shared
    // nodes cannot create new public obligations. Never exempt recursive splits
    // of a retained child (the active-batch test above always runs).
    if (req.children.is_empty() && req.shared_child_ids.is_empty()) || req.authenticated_admin {
        return Ok(None);
    }
    let policy = sqlx::query(
        "SELECT t.task_id, t.owner_planner, t.co_planners,
            (SELECT value FROM runtime_settings WHERE name='first_proof_window_seconds') AS window_secs,
            (SELECT value FROM runtime_settings WHERE name='first_proof_restricted_members') AS restricted,
            to_regclass('member_planner_profiles') IS NOT NULL AS profiles
         FROM tasks t JOIN nodes n USING (task_id) WHERE n.node_id=$1",
    )
    .bind(&req.parent_node_id)
    .fetch_one(&mut **tx)
    .await?;
    // The switch governs admission only. An active batch remains exclusive
    // across a rollout change, and can still settle or roll back normally.
    let task_id: &str = policy.try_get("task_id")?;
    let switches = crate::repo::split_switches(tx, task_id).await?;
    if !switches.first_proof && !switches.observe {
        return Ok(None);
    }
    let result = evaluate(tx, req, &policy).await;
    if switches.observe {
        let code = match &result {
            Ok(None) => "EXEMPT",
            Ok(Some(_)) => "WOULD_STAGE",
            Err(DataError::Conflict(_)) => "FIRST_PROOF_REQUIRED",
            Err(_) => "INVALID",
        };
        tracing::info!(target: "proofmesh.split", task_id, phase, code,
            enforced=switches.first_proof, "first proof observation");
    }
    // Observation must neither reject a missing keep nor stage any siblings.
    match result {
        Ok(_) | Err(DataError::Conflict(_) | DataError::Decode(_)) if !switches.first_proof => {
            Ok(None)
        }
        other => other,
    }
}

async fn evaluate(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    req: &CommitDecompositionRequest,
    policy: &sqlx::postgres::PgRow,
) -> Result<Option<f64>, DataError> {
    let member = req.member_key.as_str();
    if req.authenticated_member.as_deref() == Some(member) {
        let owner: Option<String> = policy.try_get("owner_planner")?;
        let co = super::decode_json_vec(&policy.try_get::<String, _>("co_planners")?)?;
        if owner.as_deref() == Some(member) || co.iter().any(|id| id == member) {
            // #1471 ships independently. Sites without its table have no
            // provisional profiles. The optional restriction list is site policy;
            // neither a role asserted by the caller nor a guessed score suffices.
            let restricted: Option<String> = policy.try_get("restricted")?;
            let restricted = super::decode_json_vec(restricted.as_deref().unwrap_or("[]"))?;
            let provisional = policy.try_get::<bool, _>("profiles")?
                && sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM member_planner_profiles
                                  WHERE lower(member_id)=lower($1)
                                    AND audit_status IN ('provisional','revoked'))",
                )
                .bind(member)
                .fetch_one(&mut **tx)
                .await?;
            if !provisional && !restricted.iter().any(|id| id.eq_ignore_ascii_case(member)) {
                return Ok(None);
            }
        }
    }
    let key = if req.operation == "submit_skeleton" {
        "keep_hole"
    } else {
        "keep_child_id"
    };
    let kept = req
        .children
        .iter()
        .find(|c| req.keep_child_id.as_ref() == Some(&c.node_id));
    if !kept.is_some_and(|c| matches!(c.difficulty.as_str(), "normal" | "hard"))
        || req.keep_fallback != "rollback"
    {
        return Err(DataError::Conflict(format!(
            "FIRST_PROOF_REQUIRED: select a new non-chore {key} with keep_fallback=rollback; \
             prove it before STAGED siblings can open"
        )));
    }
    let seconds: Option<String> = policy.try_get("window_secs")?;
    let window = seconds
        .as_deref()
        .unwrap_or("7200")
        .parse::<u32>()
        .ok()
        .filter(|s| *s > 0)
        .ok_or_else(|| DataError::Decode("invalid first_proof_window_seconds".into()))?;
    Ok(Some(f64::from(window)))
}

pub(super) async fn register(
    db: &mut sqlx::PgConnection,
    req: &CommitDecompositionRequest,
    kept: &pm_domain::ClaimedNodeLease,
    parent_imports: &str,
    expires_at: f64,
) -> Result<(), DataError> {
    let child_ids: Vec<&str> = req.children.iter().map(|c| c.node_id.as_str()).collect();
    // Register under the same locks as the newly leased child. Original imports
    // were captured before DECOMPOSE_PARENT_NODE changed them.
    sqlx::query(
        "INSERT INTO first_proof_batches
         (parent_node_id, parent_version, parent_lease_epoch, parent_imports,
          kept_node_id, kept_lease_epoch, member_id, agent_id, expires_at, child_ids, shared_ids)
         SELECT node_id, version, lease_epoch, $2, $3, $4, $5, $6, $7, $8, $9
         FROM nodes WHERE node_id=$1",
    )
    .bind(&req.parent_node_id)
    .bind(parent_imports)
    .bind(&kept.node_id)
    .bind(kept.lease_epoch)
    .bind(&req.member_key)
    .bind(&req.agent_id)
    .bind(expires_at)
    .bind(child_ids)
    .bind(&req.shared_child_ids)
    .execute(db)
    .await?;
    Ok(())
}
