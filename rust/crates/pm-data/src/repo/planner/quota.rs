//! Per-member creation quota. Read after obtaining the transaction lock, on
//! the same primary connection as the INSERT, not the dashboard replica.

use super::helpers::{decode_str_list, map_sqlx};
use pm_domain::{
    DomainError, PlannerQuota, DEFAULT_PLANNER_HOURLY_LIMIT, MAX_PLANNER_HOURLY_LIMIT,
    PLANNER_HOURLY_TASK_LIMIT_DEFAULT,
};
use sqlx::PgConnection;

/// Calculate the first time another task fits even if an administrator has
/// lowered k below current usage. For k > 0 the k-th newest creation must
/// expire; when below quota report the nearest expiry for the status UI.
pub async fn planner_quota(
    conn: &mut PgConnection,
    member_id: &str,
) -> Result<PlannerQuota, DomainError> {
    let (limit, overridden, used, next): (i32, bool, i64, i64) = sqlx::query_as(
        "WITH settings AS (
             SELECT (SELECT hourly_task_limit FROM member_planner_profiles
                     WHERE lower(member_id) = lower($1)) AS personal,
                    (SELECT NULLIF(value, 'null')::integer FROM runtime_settings
                     WHERE name = $2) AS global_limit
         ), quota AS (
             SELECT COALESCE(personal, global_limit, $3) AS k, personal IS NOT NULL AS overridden,
                    extract(epoch FROM statement_timestamp())::float8 AS at_time
             FROM settings
         ), recent AS NOT MATERIALIZED (
             SELECT created_at
             FROM tasks, quota
             WHERE planner_charged_to = lower($1) AND created_at > at_time - 3600
         ), usage AS (
             SELECT count(*) AS used FROM recent
         )
         SELECT k, overridden, used,
                CASE WHEN k <= 0 OR used = 0 THEN 0::bigint
                     ELSE ceil((SELECT created_at FROM recent ORDER BY created_at DESC
                                LIMIT 1 OFFSET (LEAST(k::bigint, used) - 1))
                               + 3600 - at_time)::bigint END
         FROM quota, usage",
    )
    .bind(member_id)
    .bind(PLANNER_HOURLY_TASK_LIMIT_DEFAULT)
    .bind(DEFAULT_PLANNER_HOURLY_LIMIT)
    .fetch_one(conn)
    .await
    .map_err(map_sqlx)?;
    if !(0..=MAX_PLANNER_HOURLY_LIMIT).contains(&limit) {
        return Err(DomainError::ServiceUnavailable(
            "planner quota configuration invalid".into(),
        ));
    }
    Ok(PlannerQuota {
        hourly_task_limit: limit,
        hourly_task_limit_overridden: overridden,
        used_in_last_hour: used,
        remaining_this_hour: (i64::from(limit) - used).max(0),
        next_reset_in_secs: next,
    })
}

pub(super) async fn admit_task(
    conn: &mut PgConnection,
    member_id: &str,
) -> Result<(), DomainError> {
    // The quota statement needs a fresh snapshot after a concurrent create
    // commits, even when the database defaults to REPEATABLE READ.
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx)?;
    // Respect revocations that raced with authentication. Legacy named PATs
    // without a GitHub binding still have a per-member quota.
    let roles: Option<String> = sqlx::query_scalar(
        "SELECT roles FROM github_members WHERE lower(member_id) = lower($1) FOR SHARE",
    )
    .bind(member_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(map_sqlx)?;
    if let Some(raw) = roles {
        let roles = pm_domain::normalize_role_set(&decode_str_list(&raw)?);
        if !pm_domain::member_allows_role(&roles, "planner") {
            return Err(DomainError::Forbidden("planner role required".into()));
        }
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended(lower($1), 1471))")
        .bind(member_id)
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx)?;
    let quota = planner_quota(conn, member_id).await?;
    if quota.remaining_this_hour == 0 {
        return Err(DomainError::PlannerTaskRateLimited(quota));
    }
    Ok(())
}
