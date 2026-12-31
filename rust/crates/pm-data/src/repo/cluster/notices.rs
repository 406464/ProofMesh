use super::*;
use sqlx::{PgPool, Row};

pub(in crate::repo) async fn policy(
    db: &mut PgConnection,
    now: f64,
) -> Result<SchedulePolicyRecord, DataError> {
    // Select the latest started generation first. Expiry resumes normal scheduling
    // without reviving an older pause or focus generation.
    let latest = optional(db, sqlx::query(LATEST_GENERATION).bind(now)).await?;
    Ok(schedule(latest.as_ref(), now))
}

fn notice_feed_sql(query: &NoticeFeedQuery) -> (&'static str, i64) {
    let sql = if query.latest {
        NOTICE_PAGE_WITH_POLICY_DESC
    } else {
        NOTICE_PAGE_WITH_POLICY_ASC
    };
    let limit = if query.unread_only && query.latest {
        8
    } else {
        100
    };
    (sql, limit)
}

fn decode_notice_page_rows(
    rows: &[sqlx::postgres::PgRow],
    now: f64,
) -> Result<(Vec<SiteNoticeRecord>, SchedulePolicyRecord), DataError> {
    let mut latest = None;
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        let row_kind: i32 = row.try_get("row_kind")?;
        let record = SiteNoticeRecord::decode(row)?;
        if row_kind == 0 {
            latest = Some(record);
        } else {
            entries.push(record);
        }
    }
    let state = schedule(latest.as_ref(), now);
    Ok((entries, state))
}

/// Single-round-trip read-only notice page lookup on the read pool when no
/// `global_receipts` delivery write is needed.
pub(in crate::repo) async fn notice_page_readonly(
    pool: &PgPool,
    now: f64,
    query: &NoticeFeedQuery,
) -> Result<(Vec<SiteNoticeRecord>, SchedulePolicyRecord), DataError> {
    let (sql, limit) = notice_feed_sql(query);
    let rows = sqlx::query(sql)
        .bind(query.after_id)
        .bind(&query.audience)
        .bind(now)
        .bind(query.public_only)
        .bind(query.unread_only)
        .bind(&query.member)
        .bind(limit)
        .fetch_all(pool)
        .await?;
    decode_notice_page_rows(&rows, now)
}

/// Only record notices that this authenticated recipient actually receives.
/// The initial delivery and any later acknowledgement survive retries.
pub(in crate::repo) async fn notice_page(
    db: &mut PgConnection,
    now: f64,
    query: &NoticeFeedQuery,
) -> Result<(Vec<SiteNoticeRecord>, SchedulePolicyRecord), DataError> {
    let (sql, limit) = notice_feed_sql(query);
    let rows = sqlx::query(sql)
        .bind(query.after_id)
        .bind(&query.audience)
        .bind(now)
        .bind(query.public_only)
        .bind(query.unread_only)
        .bind(&query.member)
        .bind(limit)
        .fetch_all(&mut *db)
        .await?;
    let (entries, state) = decode_notice_page_rows(&rows, now)?;
    if query.record_delivery && query.audience == "agent" && !entries.is_empty() {
        if let Some(member) = query.member.as_deref().filter(|id| !id.is_empty()) {
            let ids: Vec<i64> = entries.iter().map(|n| n.id).collect();
            sqlx::query(
                "INSERT INTO global_receipts (notice_id, member, delivered_at)
                 SELECT id, $2, $3 FROM unnest($1::bigint[]) AS notices(id)
                 ORDER BY id ON CONFLICT (notice_id, member) DO NOTHING",
            )
            .bind(ids)
            .bind(member)
            .bind(now)
            .execute(&mut *db)
            .await?;
        }
    }
    Ok((entries, state))
}

pub(super) const BROADCAST_OVERVIEW_NOTICES: &str = "
WITH recent_notices AS (
    SELECT id, publisher, request_key, audience, body, level, public,
           action, task_id, created_at, starts_at, expires_at, deadline,
           revoked_at, revoked_by
    FROM global_notices
    ORDER BY id DESC
    LIMIT 100
), receipt_counts AS (
    SELECT r.notice_id,
           count(r.member) AS delivered,
           count(r.acknowledged_at) AS acknowledged
    FROM recent_notices n
    JOIN global_receipts r ON r.notice_id = n.id
    GROUP BY r.notice_id
)
SELECT n.id, n.publisher, n.request_key, n.audience, n.body, n.level, n.public,
       n.action, n.task_id, n.created_at, n.starts_at, n.expires_at, n.deadline,
       n.revoked_at, n.revoked_by,
       coalesce(rc.delivered, 0) AS delivered,
       coalesce(rc.acknowledged, 0) AS acknowledged
FROM recent_notices n
LEFT JOIN receipt_counts rc ON rc.notice_id = n.id
ORDER BY n.id DESC";

pub(super) const BROADCAST_OVERVIEW_LEASES: &str = "
SELECT 'nodes'::text AS queue, coalesce(claimed_by, '') AS holder, lease_expires_at AS expires_at
FROM nodes WHERE status IN ('LEASED', 'CLAIMED') AND lease_expires_at > $1
ORDER BY expires_at ASC
LIMIT 500";

const NOTICE_PAGE_WITH_POLICY_DESC: &str = "
WITH latest_gen AS (
    SELECT id, publisher, request_key, audience, body, level, public, action, task_id,
           created_at, starts_at, expires_at, deadline
    FROM global_notices
    WHERE action != 'inform' AND revoked_at IS NULL AND starts_at <= $3
    ORDER BY id DESC
    LIMIT 1
), policy_state AS (
    SELECT
        COALESCE((SELECT id FROM latest_gen), 0::bigint) AS generation,
        COALESCE(
            (SELECT CASE
                 WHEN expires_at IS NULL OR NOT (expires_at <= $3) THEN action
                 ELSE 'normal'
             END
             FROM latest_gen),
            'normal'
        ) AS mode
), feed AS (
    SELECT n.id, n.publisher, n.request_key, n.audience, n.body, n.level, n.public, n.action,
           n.task_id, n.created_at, n.starts_at, n.expires_at, n.deadline
    FROM global_notices n
    CROSS JOIN policy_state p
    WHERE n.id > $1
      AND n.audience = $2
      AND n.revoked_at IS NULL
      AND (
          n.action = 'inform'
          OR (n.id = p.generation AND n.action = p.mode)
          OR (n.id > p.generation AND n.starts_at > $3)
      )
      AND (n.audience = 'agent' OR n.starts_at <= $3)
      AND (n.recipient IS NULL OR n.recipient = $6)
      AND (n.expires_at IS NULL OR n.expires_at > $3)
      AND (NOT $4 OR n.public != 0)
      AND (
          NOT $5
          OR NOT EXISTS (
              SELECT 1 FROM global_receipts r
              WHERE r.notice_id = n.id
                AND r.member = $6
                AND r.acknowledged_at IS NOT NULL
          )
      )
    ORDER BY n.id DESC
    LIMIT $7
)
SELECT 0::int4 AS row_kind, id, publisher, request_key, audience, body, level, public, action,
       task_id, created_at, starts_at, expires_at, deadline
FROM latest_gen
UNION ALL
SELECT 1::int4 AS row_kind, id, publisher, request_key, audience, body, level, public, action,
       task_id, created_at, starts_at, expires_at, deadline
FROM feed
ORDER BY row_kind ASC, id DESC";

const NOTICE_PAGE_WITH_POLICY_ASC: &str = "
WITH latest_gen AS (
    SELECT id, publisher, request_key, audience, body, level, public, action, task_id,
           created_at, starts_at, expires_at, deadline
    FROM global_notices
    WHERE action != 'inform' AND revoked_at IS NULL AND starts_at <= $3
    ORDER BY id DESC
    LIMIT 1
), policy_state AS (
    SELECT
        COALESCE((SELECT id FROM latest_gen), 0::bigint) AS generation,
        COALESCE(
            (SELECT CASE
                 WHEN expires_at IS NULL OR NOT (expires_at <= $3) THEN action
                 ELSE 'normal'
             END
             FROM latest_gen),
            'normal'
        ) AS mode
), feed AS (
    SELECT n.id, n.publisher, n.request_key, n.audience, n.body, n.level, n.public, n.action,
           n.task_id, n.created_at, n.starts_at, n.expires_at, n.deadline
    FROM global_notices n
    CROSS JOIN policy_state p
    WHERE n.id > $1
      AND n.audience = $2
      AND n.revoked_at IS NULL
      AND (
          n.action = 'inform'
          OR (n.id = p.generation AND n.action = p.mode)
          OR (n.id > p.generation AND n.starts_at > $3)
      )
      AND (n.audience = 'agent' OR n.starts_at <= $3)
      AND (n.recipient IS NULL OR n.recipient = $6)
      AND (n.expires_at IS NULL OR n.expires_at > $3)
      AND (NOT $4 OR n.public != 0)
      AND (
          NOT $5
          OR NOT EXISTS (
              SELECT 1 FROM global_receipts r
              WHERE r.notice_id = n.id
                AND r.member = $6
                AND r.acknowledged_at IS NOT NULL
          )
      )
    ORDER BY n.id ASC
    LIMIT $7
)
SELECT 0::int4 AS row_kind, id, publisher, request_key, audience, body, level, public, action,
       task_id, created_at, starts_at, expires_at, deadline
FROM latest_gen
UNION ALL
SELECT 1::int4 AS row_kind, id, publisher, request_key, audience, body, level, public, action,
       task_id, created_at, starts_at, expires_at, deadline
FROM feed
ORDER BY row_kind ASC, id ASC";

const LATEST_GENERATION: &str = "
SELECT id, publisher, request_key, audience, body, level, public, action, task_id, created_at,
    starts_at, expires_at, deadline
FROM global_notices
WHERE action != 'inform' AND revoked_at IS NULL AND starts_at <= $1
ORDER BY id DESC
LIMIT 1";
