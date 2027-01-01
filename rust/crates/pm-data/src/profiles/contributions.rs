//! One bounded projection for the visible work of one contributor. Never
//! project a proof body, a raw Points decision or a private project.
use super::*;
use pm_domain::profiles::{Achievement, DailyScore};

const CONTRIBUTIONS: &str = concat!(
    "WITH owned AS MATERIALIZED (
        SELECT n.task_id,n.node_id,n.status,n.version,n.lease_epoch,t.module_name AS task_title
        FROM nodes n JOIN tasks t USING (task_id) WHERE ",accepted_node!(),"
    ), awards AS MATERIALIZED (
        SELECT o.node_id, o.settled_at,
               (o.decision->>'awarded_score')::numeric AS score
        FROM owned n JOIN points_claim_outbox o
          ON o.task_id=n.task_id AND o.node_id=n.node_id AND o.node_version=n.version
          AND o.member_id=$1
          AND o.claim_type=CASE n.status WHEN 'VERIFIED' THEN 'PROOF_SOLVED' ELSE 'DECOMP_ACCEPTED' END
        WHERE o.delivered_at IS NOT NULL AND o.decision->'granted'='true'::jsonb
          AND jsonb_typeof(o.decision->'awarded_score')='number'
          AND o.settled_at>0 AND o.settled_at<253402300800
    ), items AS MATERIALIZED (
        SELECT n.task_id,n.node_id,n.task_title,
               CASE n.status WHEN 'VERIFIED' THEN 'proof' ELSE 'decomposition' END AS source,
               a.score, CASE WHEN $3 THEN coalesce(s.ended_at,a.last_award) END AS completed_at
        FROM owned n
        LEFT JOIN (
            SELECT node_id,sum(score) AS score,max(settled_at) AS last_award
            FROM awards GROUP BY node_id
        ) a USING (node_id)
        LEFT JOIN LATERAL (
            SELECT max(c.ended_at) AS ended_at FROM contribution_sessions c
            WHERE c.node_id=n.node_id AND c.task_id=n.task_id AND c.node_version=n.version
              AND c.lease_epoch=n.lease_epoch AND c.member_key=$1 AND c.outcome=n.status
              AND c.ended_at>0 AND c.ended_at<253402300800
        ) s ON $3
    ), recent AS (
        SELECT * FROM items ORDER BY completed_at DESC NULLS LAST,task_id,node_id LIMIT 30
    ), days AS (
        SELECT to_char(to_timestamp(settled_at) AT TIME ZONE 'UTC','YYYY-MM-DD') AS day,
               sum(score) AS score FROM awards
        WHERE $3 AND settled_at >= EXTRACT(EPOCH FROM date_trunc('day',now() AT TIME ZONE 'UTC')) - 29*86400
                 AND settled_at <= EXTRACT(EPOCH FROM now())
        GROUP BY 1
    )
    SELECT CASE WHEN count(*)>0 THEN count(*) FILTER (WHERE source='proof') END AS completed_proofs,
           NULLIF(count(DISTINCT floor(completed_at/86400)),0) AS active_days,
           (SELECT jsonb_agg(r ORDER BY r.completed_at DESC NULLS LAST,r.task_id,r.node_id)
              FROM recent r) AS recent,
           (SELECT jsonb_agg(i ORDER BY f.ord) FROM jsonb_array_elements($2) WITH ORDINALITY f(ref,ord)
              JOIN items i ON i.task_id=f.ref->>'task_id' AND i.node_id=f.ref->>'node_id') AS featured,
           (SELECT jsonb_agg(d ORDER BY d.day) FROM days d) AS daily
    FROM items"
);

pub(super) async fn load(
    tx: &mut Transaction<'_, Postgres>,
    profile: &ProfileSettings,
) -> Result<ProfileContributions, DataError> {
    let row = sqlx::query(CONTRIBUTIONS)
        .bind(&profile.member_id)
        .bind(Json(&profile.featured_nodes))
        .bind(profile.show_trend)
        .fetch_one(&mut **tx)
        .await?;
    let achievements = |field: &str| -> Result<Vec<Achievement>, sqlx::Error> {
        Ok(row
            .try_get::<Option<Json<Vec<Achievement>>>, _>(field)?
            .map(|v| v.0)
            .unwrap_or_default())
    };
    Ok(ProfileContributions {
        completed_proofs: row.try_get("completed_proofs")?,
        active_days: row.try_get("active_days")?,
        featured: achievements("featured")?,
        recent: achievements("recent")?,
        daily: row
            .try_get::<Option<Json<Vec<DailyScore>>>, _>("daily")?
            .map(|v| v.0)
            .unwrap_or_default(),
    })
}
