//! Member feedback and the two independent admin queues (#1471).
use super::*;
use sqlx::PgConnection;

// Explicit wire projection shared by reads and RETURNING. Never expose columns
// added for internal triage by serializing the whole database row.
const TICKET: &str = "jsonb_build_object(
    'ticket_id',ticket_id, 'member_id',member_id, 'category',category,
    'status',status, 'title',title, 'body',body,
    'requested_hourly_limit',requested_hourly_limit,
    'granted_hourly_limit',granted_hourly_limit,
    'admin_reply',admin_reply, 'handled_by',handled_by,
    'created_at',floor(created_at)::bigint, 'updated_at',floor(updated_at)::bigint,
    'handled_at',floor(handled_at)::bigint)";

pub(super) async fn submit(
    repo: &PgRepositories,
    member: &str,
    form: &NewTicket,
    now: f64,
) -> Result<Value, DataError> {
    let mut tx = super::profile::begin_write(repo).await?;
    // Serialize even the very first two requests. The count must be a new
    // statement after the lock wait so it sees the preceding writer's commit.
    let (canonical, raw): (String, String) = sqlx::query_as(
        "SELECT member_id,roles FROM github_members WHERE lower(member_id)=lower($1) FOR UPDATE",
    )
    .bind(member)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| DataError::NotFound("member not found".into()))?;
    // Membership can change while an authenticated request waits for the lock.
    let roles: Vec<String> =
        serde_json::from_str(&raw).map_err(|_| DataError::Decode("invalid member roles".into()))?;
    if roles.is_empty() {
        return Err(DataError::Forbidden("member disabled".into()));
    }
    let limited: bool = sqlx::query_scalar(
        "SELECT count(*) FILTER (WHERE created_at > $2) >= 5
             OR count(*) FILTER (WHERE status='pending') >= 10
         FROM member_feedback_tickets WHERE member_id=$1",
    )
    .bind(&canonical)
    .bind(now - 3600.0)
    .fetch_one(&mut *tx)
    .await?;
    if limited {
        return Err(DataError::FeedbackLimit);
    }
    let ticket: Value = sqlx::query_scalar(&format!(
        "INSERT INTO member_feedback_tickets
            (member_id,category,status,title,body,requested_hourly_limit,created_at,updated_at)
         VALUES ($1,$2,'pending',$3,$4,$5,$6,$6) RETURNING {TICKET}"
    ))
    .bind(canonical)
    .bind(&form.category)
    .bind(&form.title)
    .bind(&form.body)
    .bind(form.requested_hourly_limit)
    .bind(now)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(json!({"ticket":ticket}))
}

pub(super) async fn list(
    repo: &PgRepositories,
    member: &str,
    query: &MemberTicketsQuery,
) -> Result<Value, DataError> {
    let mut tx = repo.pool.begin_read_only().await?;
    // Count and page the same member snapshot, even for an empty final page.
    let (tickets, total): (Value, i64) = sqlx::query_as(&format!(
        "WITH mine AS NOT MATERIALIZED (
            SELECT * FROM member_feedback_tickets
            WHERE member_id=(SELECT member_id FROM github_members WHERE lower(member_id)=lower($1))
         ), page AS (
            SELECT * FROM mine ORDER BY created_at DESC,ticket_id LIMIT $2 OFFSET $3
         )
         SELECT coalesce(jsonb_agg({TICKET} ORDER BY created_at DESC,ticket_id),'[]'::jsonb),
                (SELECT count(*) FROM mine) FROM page"
    ))
    .bind(member)
    .bind(query.limit)
    .bind(query.offset)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(json!({"tickets":tickets,"total":total,"limit":query.limit,"offset":query.offset}))
}

pub(super) async fn queue(repo: &PgRepositories, query: &QueueQuery) -> Result<Value, DataError> {
    let mut tx = repo.pool.begin_read_only().await?;
    // A count independent of the requested page also works after the last row
    // on a page is resolved. Search text is literal, not a LIKE/regex pattern.
    let (tickets, total): (Value, i64) = sqlx::query_as(&format!(
        "WITH filtered AS NOT MATERIALIZED (
            SELECT * FROM member_feedback_tickets
            WHERE ($1::text IS NULL OR status=$1)
              AND ($2::text IS NULL OR category=$2)
              AND ($3::text IS NULL OR lower(member_id)=lower($3))
              AND ($4::text IS NULL OR strpos(lower(title),lower($4))>0
                 OR strpos(lower(body),lower($4))>0 OR strpos(lower(member_id),lower($4))>0)
         ), page AS (
            SELECT * FROM filtered ORDER BY created_at DESC,ticket_id LIMIT $5 OFFSET $6
         )
         SELECT coalesce(jsonb_agg({TICKET} || jsonb_build_object(
                   'profile_version', coalesce((SELECT p.profile_version FROM member_planner_profiles p
                                              WHERE p.member_id=page.member_id),0))
                   ORDER BY created_at DESC,ticket_id),'[]'::jsonb),
                (SELECT count(*) FROM filtered) FROM page"
    ))
    .bind(&query.status)
    .bind(&query.category)
    .bind(&query.member_id)
    .bind(&query.q)
    .bind(query.limit)
    .bind(query.offset)
    .fetch_one(&mut *tx)
    .await?;
    let (planners, planner_total) = provisional(&mut tx, query).await?;
    tx.commit().await?;
    Ok(json!({
        "tickets":tickets,"total":total,"limit":query.limit,"offset":query.offset,
        "provisional_planners":planners,"planner_total":planner_total,
        "planner_limit":query.planner_limit,"planner_offset":query.planner_offset,
    }))
}

async fn provisional(db: &mut PgConnection, query: &QueueQuery) -> Result<(Value, i64), DataError> {
    // #1474, #1475 and points #8 can land independently. An absent source is unknown
    // (null), distinct from a deployed source reporting no risk (zero).
    let (has_split, has_points, has_reflector): (bool, bool, bool) = sqlx::query_as(
        "SELECT to_regclass(format('%I.planner_split_risk', current_schema())) IS NOT NULL,
                to_regclass(format('%I.points_split_risk', current_schema())) IS NOT NULL,
                to_regclass(format('%I.member_reflector_rejections', current_schema())) IS NOT NULL",
    )
    .fetch_one(&mut *db)
    .await?;
    let (split, split_join) = if has_split {
        (
            "coalesce(s.low_quality_split_count,0)",
            "LEFT JOIN planner_split_risk s ON s.member_id=lower(p.member_id)",
        )
    } else {
        ("NULL::bigint", "")
    };
    let (points, points_join) = if has_points {
        (
            "coalesce(r.low_quality_split_penalty,0)",
            "LEFT JOIN points_split_risk r ON r.member_id=lower(p.member_id)",
        )
    } else {
        ("NULL::bigint", "")
    };
    // The reflector view is grouped by member AND category. Aggregate once by
    // canonical member to keep a single planner row, even with mixed case.
    let (reflector, reflector_join) = if has_reflector {
        (
            "coalesce(m.rejections,0)",
            "LEFT JOIN (SELECT lower(member_id) AS member_key, sum(rejection_count)::bigint AS rejections
                FROM member_reflector_rejections
                WHERE lower(member_id) IN (SELECT lower(member_id) FROM page)
                GROUP BY lower(member_id)) m ON m.member_key=lower(p.member_id)",
        )
    } else {
        ("NULL::bigint", "")
    };
    // Only fixed SQL fragments are interpolated. Evaluate risk for the page,
    // never for the full queue, and keep its pagination independent of tickets.
    Ok(sqlx::query_as(&format!(
        "WITH page AS MATERIALIZED (
           SELECT p.member_id,g.login AS github_login,p.audit_status,p.applied_at,p.profile_version,
                  coalesce(p.hourly_task_limit,
                    (SELECT nullif(value,'null')::integer FROM runtime_settings WHERE name=$3),
                    $4::integer) AS hourly_task_limit,
                  p.hourly_task_limit IS NOT NULL AS is_custom_limit,
                  p.hourly_task_limit IS NOT NULL AS hourly_task_limit_overridden
           FROM member_planner_profiles p JOIN github_members g USING(member_id)
           WHERE p.audit_status='provisional'
           ORDER BY p.applied_at,p.member_id LIMIT $1 OFFSET $2
         )
         SELECT coalesce(jsonb_agg(to_jsonb(p) || jsonb_build_object(
                    'applied_at',floor(p.applied_at)::bigint,
                    'low_quality_split_count',{split}, 'low_quality_split_penalty',{points},
                    'reflector_rejection_count',{reflector})
                  ORDER BY p.applied_at,p.member_id),'[]'::jsonb),
                (SELECT count(*) FROM member_planner_profiles WHERE audit_status='provisional')
         FROM page p {split_join} {points_join} {reflector_join}"
    ))
    .bind(query.planner_limit)
    .bind(query.planner_offset)
    .bind(pm_domain::PLANNER_HOURLY_TASK_LIMIT_DEFAULT)
    .bind(pm_domain::DEFAULT_PLANNER_HOURLY_LIMIT)
    .fetch_one(db)
    .await?)
}

pub(super) async fn resolve(
    repo: &PgRepositories,
    actor: &str,
    id: &str,
    form: &Resolution,
    now: f64,
) -> Result<Value, DataError> {
    let mut tx = super::profile::begin_write(repo).await?;
    // Use the same member-first lock order as manual quota changes. Re-read
    // ticket state after waiting, so a second reviewer cannot replace a grant.
    let member: String = sqlx::query_scalar(
        "SELECT m.member_id FROM github_members m
         JOIN member_feedback_tickets t USING(member_id)
         WHERE t.ticket_id=$1 FOR UPDATE OF m",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let (status, category): (String, String) = sqlx::query_as(
        "SELECT status,category FROM member_feedback_tickets
         WHERE ticket_id=$1 AND member_id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(&member)
    .fetch_one(&mut *tx)
    .await?;
    if status != "pending" {
        return Err(DataError::Conflict("ticket already handled".into()));
    }
    if form.grant_hourly_limit.is_some()
        && (category != "quota_increase" || form.status != "approved")
    {
        return Err(DataError::InvalidInput(
            "grant requires an approved quota request".into(),
        ));
    }
    if form.grant_hourly_limit.is_some() {
        super::profile::check_version(&mut tx, &member, form.expected_profile_version).await?;
    }
    let ticket: Value = sqlx::query_scalar(&format!(
        "UPDATE member_feedback_tickets
         SET status=$2,admin_reply=$3,granted_hourly_limit=$4,handled_by=$5,
             handled_at=$6,updated_at=$6
         WHERE ticket_id=$1 RETURNING {TICKET}"
    ))
    .bind(id)
    .bind(&form.status)
    .bind(&form.admin_reply)
    .bind(form.grant_hourly_limit)
    .bind(actor)
    .bind(now)
    .fetch_one(&mut *tx)
    .await?;
    if let Some(limit) = form.grant_hourly_limit {
        set_quota(&mut tx, &member, Some(limit), now).await?;
        let detail = json!({"hourly_task_limit":limit,"ticket_id":id});
        super::profile::log_change(&mut tx, &member, actor, "quota", detail, now).await?;
    }
    tx.commit().await?;
    Ok(json!({"ticket":ticket}))
}

/// Caller holds the canonical github_members row lock. Never grant the role,
/// alter its audit status or erase an existing cooldown when changing a limit.
pub(super) async fn set_quota(
    db: &mut PgConnection,
    member: &str,
    limit: Option<i32>,
    now: f64,
) -> Result<(), DataError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended(lower($1),1471))")
        .bind(member)
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "INSERT INTO member_planner_profiles(member_id,audit_status,hourly_task_limit,updated_at)
         VALUES ($1,'none',$2,$3) ON CONFLICT(member_id) DO UPDATE
         SET hourly_task_limit=EXCLUDED.hourly_task_limit,updated_at=EXCLUDED.updated_at,
             profile_version=member_planner_profiles.profile_version+1",
    )
    .bind(member)
    .bind(limit)
    .bind(now)
    .execute(db)
    .await?;
    Ok(())
}
