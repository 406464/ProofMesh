//! Named, direct Planner sessions use the ordinary lease policy outside their tasks.
use super::{decode_json_vec, sql::LOCK_TASK_FOR_CLAIM_SHARE};
use crate::DataError;
use pm_domain::{
    check_can_manage_task, member_allows_role, normalize_role_set, PlannerActor, PlannerLeaseScope,
};
use sqlx::{postgres::PgRow, PgConnection, Row};

/// Serialize against an audit revoking the Planner grant before taking any
/// instance or node lock. Named static members have no GitHub account row.
pub(super) async fn lock_planner(
    db: &mut PgConnection,
    scope: &PlannerLeaseScope,
) -> Result<(), DataError> {
    let roles: Option<String> = sqlx::query_scalar(
        "SELECT roles FROM github_members WHERE lower(member_id)=lower($1) FOR SHARE",
    )
    .bind(&scope.member_id)
    .fetch_optional(db)
    .await?;
    if let Some(raw) = roles {
        let grants = normalize_role_set(&decode_json_vec(&raw)?);
        if !member_allows_role(&grants, "planner") {
            return Err(DataError::Forbidden("planner role required".into()));
        }
    }
    Ok(())
}

/// A missing instance row cannot be locked with FOR UPDATE. Serialize with
/// first-slot creation before checking the instance in lock_claim_gates.
pub(super) async fn lock_direct_planner(
    db: &mut PgConnection,
    scope: &PlannerLeaseScope,
) -> Result<(), DataError> {
    lock_planner(db, scope).await?;
    crate::repo::account::lock_prover_slots(db, &scope.member_id).await
}

/// The slot identity must remain attributable to its independent Prover,
/// including when a direct Planner extends an existing short lease.
pub(super) fn require_direct_agent(instance: Option<i32>) -> Result<(), DataError> {
    if instance.is_some() {
        return Err(DataError::Forbidden(
            "Planner privileges require a direct agent identity, not a Prover slot".into(),
        ));
    }
    Ok(())
}

pub(super) fn manages(task: &PgRow, scope: &PlannerLeaseScope) -> Result<bool, DataError> {
    let actor = PlannerActor {
        role: "planner".into(),
        member_id: Some(scope.member_id.clone()),
    };
    Ok(check_can_manage_task(
        &actor,
        task.try_get("owner_planner")?,
        &decode_json_vec(task.try_get("co_planners")?)?,
        false,
    )
    .is_ok())
}

/// Renewals and checkpoints re-evaluate the current task under the same
/// nodes -> tasks lock order as the original claim.
pub(super) async fn fallback_ttl(
    db: &mut PgConnection,
    task_id: &str,
    scope: Option<&PlannerLeaseScope>,
) -> Result<Option<f64>, DataError> {
    let Some(scope) = scope else {
        return Ok(None);
    };
    let task = sqlx::query(LOCK_TASK_FOR_CLAIM_SHARE)
        .bind(task_id)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| DataError::NotFound(format!("task {task_id}")))?;
    Ok((!manages(&task, scope)?).then_some(scope.prover_ttl))
}
