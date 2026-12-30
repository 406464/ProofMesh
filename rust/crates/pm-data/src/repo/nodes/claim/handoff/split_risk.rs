//! Corroboration belongs to the direct owning parent and its current version.
//! Shared references in node_edges must not freeze an unrelated branch.
use crate::{notify::emit_notify, DataError, PgRepositories};
use pm_domain::ReportFailureRequest;
use sqlx::PgConnection;

pub(super) struct Scope {
    parent: String,
    version: i32,
    ids: Vec<String>,
}

// UNION (not UNION ALL) terminates even on a bad historical cycle. The
// (task_id, parent_node_id) index bounds descent to the affected branch.
const SUBTREE: &str = "
WITH RECURSIVE branch(task_id, node_id) AS (
    SELECT task_id, node_id FROM nodes
    WHERE node_id=$1 AND version=$2 AND status IN ('DECOMPOSED','NEEDS_REPLAN')
    UNION
    SELECT c.task_id, c.node_id FROM nodes c
    JOIN branch p ON p.task_id=c.task_id AND c.parent_node_id=p.node_id
    WHERE c.status<>'PRUNED'
)
SELECT n.node_id FROM nodes n JOIN branch b ON b.node_id=n.node_id
WHERE n.status <> 'VERIFIED'
ORDER BY n.node_id";

pub(super) async fn lock_scope(
    tx: &mut PgConnection,
    req: &ReportFailureRequest,
) -> Result<Option<Scope>, DataError> {
    // Don't let arbitrary non-owners force recursive locks via a node ID.
    // Replays, including ones after pruning, are still resolved by the caller.
    let parent: Option<(String, i32)> = sqlx::query_as(
        "SELECT p.node_id,p.version FROM nodes c JOIN nodes p
           ON p.node_id=c.parent_node_id AND p.task_id=c.task_id
         WHERE c.node_id=$1 AND c.status='LEASED' AND c.claimed_by=$2
           AND ($3::integer IS NULL OR c.lease_epoch=$3)
           AND ($4::integer IS NULL OR c.version=$4)",
    )
    .bind(&req.node_id)
    .bind(&req.agent_id)
    .bind(req.lease_epoch)
    .bind(req.expected_version)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((parent, version)) = parent else {
        return Ok(None);
    };
    let ids: Vec<String> = sqlx::query_scalar(&format!("{SUBTREE} FOR UPDATE OF n"))
        .bind(&parent)
        .bind(version)
        .fetch_all(tx)
        .await?;
    Ok(Some(Scope {
        parent,
        version,
        ids,
    }))
}

impl Scope {
    pub(super) async fn record(
        self,
        tx: &mut PgConnection,
        repo: &PgRepositories,
        req: &ReportFailureRequest,
        failure_id: i64,
        now: f64,
    ) -> Result<(), DataError> {
        if req.member_key.trim().is_empty() {
            return Err(DataError::InvalidInput("named_member_required".into()));
        }
        // Under READ COMMITTED a split can finish while we wait for its node
        // lock. Re-read the scope and fail atomically rather than leave new
        // children dispatchable or take more locks out of order.
        let current: Vec<String> = sqlx::query_scalar(SUBTREE)
            .bind(&self.parent)
            .bind(self.version)
            .fetch_all(&mut *tx)
            .await?;
        if current != self.ids || !current.contains(&req.node_id) {
            return Err(DataError::Conflict("split scope changed; retry".into()));
        }
        let vote = sqlx::query(
            "INSERT INTO split_risk_votes(parent_node_id,parent_version,reporter,
                                          child_node_id,failure_id,created_at)
             VALUES ($1,$2,LOWER($3),$4,$5,$6)
             ON CONFLICT DO NOTHING",
        )
        .bind(&self.parent)
        .bind(self.version)
        .bind(req.member_key.trim())
        .bind(&req.node_id)
        .bind(failure_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        if vote.rows_affected() == 0 {
            return Ok(());
        }
        // The parent row serializes sibling votes. The incident key makes
        // downstream accounting idempotent even with more than two voters.
        let incident: Option<(String, Option<String>, bool)> = sqlx::query_as(
            "INSERT INTO split_risk_incidents(parent_node_id,parent_version,
                                             task_id,splitter_member_id,created_at)
             SELECT p.node_id,p.version,p.task_id,
                COALESCE(NULLIF(BTRIM(p.split_author_member),''),
                    (SELECT s.member_key FROM contribution_sessions s
                     WHERE s.node_id=p.node_id AND s.node_version=p.version
                       AND s.lease_epoch=p.lease_epoch AND s.outcome='DECOMPOSED'
                     ORDER BY s.session_id DESC LIMIT 1),
                    (SELECT r.proposer_member FROM replan_proposals r
                     WHERE r.target_node_id=p.node_id AND r.target_version=p.version-1
                       AND r.status='APPROVED' ORDER BY r.seq DESC LIMIT 1),
                    NULLIF(BTRIM(split_part(p.contributor,':',1)),'')), $3
             FROM nodes p WHERE p.node_id=$1 AND p.version=$2
               AND p.status='DECOMPOSED'
               AND (SELECT count(*) FROM split_risk_votes
                    WHERE parent_node_id=$1 AND parent_version=$2) >= 2
             ON CONFLICT DO NOTHING
             RETURNING task_id,splitter_member_id,
                to_regprocedure('points_invalidate_split(text,text,integer,text,text)') IS NOT NULL",
        )
        .bind(&self.parent)
        .bind(self.version)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((task_id, member, has_points)) = incident else {
            return Ok(());
        };
        // Preserve manual pauses, existing leases and verified proofs.
        // Split credit invalidation, if installed, is recorded below.
        sqlx::query("UPDATE nodes SET status='NEEDS_REPLAN' WHERE node_id=$1 AND version=$2")
            .bind(&self.parent)
            .bind(self.version)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "WITH paused AS (
                UPDATE nodes SET dispatch_paused=1,dispatch_pause_origin='TAUTOLOGICAL_SPLIT',
                    pause_category='TAUTOLOGICAL_SPLIT',pause_reason='Two distinct members reported a low-quality split. Planner review required.'
                WHERE node_id=ANY($1) AND status NOT IN ('PRUNED','VERIFIED')
                  AND (dispatch_paused=0 OR dispatch_pause_origin LIKE 'AUTO%')
                RETURNING node_id,pause_category,pause_reason
             )
             INSERT INTO dispatch_events(node_id,actor,paused,category,reason,created_at)
             SELECT node_id,'system',1,pause_category,pause_reason,$2 FROM paused",
        )
        .bind(&self.ids)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        // Optional points #8 integration. Keep invalidation atomic with the
        // pause, never silently skip an installed function's failure.
        if has_points {
            sqlx::query("SELECT points_invalidate_split($1,$2,$3,'TAUTOLOGICAL_SPLIT',$4)")
                .bind(task_id)
                .bind(&self.parent)
                .bind(self.version)
                .bind(member)
                .execute(&mut *tx)
                .await?;
        }
        emit_notify(
            tx,
            &repo.notify_channel,
            &format!("needs_replan:{}", self.parent),
        )
        .await
    }
}
