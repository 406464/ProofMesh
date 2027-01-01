//! Snapshot metadata and authorization facts are read from the primary, never
//! from a potentially stale read replica. Network requests hold no PG connection.
use super::PgRepositories;
use crate::DataError;
use async_trait::async_trait;
use pm_domain::olean::{Filter, Registration};
use sqlx::{types::Json, Row};

pub struct OleanRecord {
    pub release: Registration,
    pub task_planner: bool,
    pub active_claim: bool,
    pub project_member: bool,
    pub policy_current: bool,
}

#[async_trait]
pub trait OleanRepository: Send + Sync {
    async fn register(&self, actor: &str, entry: &Registration) -> Result<(), DataError>;
    async fn revoke_snapshot(&self, id: &str) -> Result<(), DataError>;
    async fn set_task_access(&self, task: &str, policy: &str) -> Result<(), DataError>;
    async fn snapshots(
        &self,
        member: &str,
        filter: &Filter,
        id: Option<&str>,
    ) -> Result<Vec<OleanRecord>, DataError>;
    async fn reserve_ticket(&self, member: &str, limit: u32) -> Result<bool, DataError>;
}

#[async_trait]
impl OleanRepository for PgRepositories {
    async fn register(&self, actor: &str, entry: &Registration) -> Result<(), DataError> {
        let s = &entry.snapshot;
        let mut tx = self.pool.begin_read_write().await?;
        if let Some(task_id) = &s.task_id {
            // Registration must neither widen a task nor interrupt another slice.
            let row = sqlx::query("SELECT 1 FROM tasks WHERE task_id=$1 FOR KEY SHARE")
                .bind(task_id)
                .fetch_optional(&mut *tx)
                .await?;
            if row.is_none() {
                return Err(DataError::NotFound("olean_task_not_found".into()));
            }
        }
        if let Some(project_id) = &s.project_id {
            let row = sqlx::query("SELECT 1 FROM pm_projects WHERE project_id=$1 FOR KEY SHARE")
                .bind(project_id)
                .fetch_optional(&mut *tx)
                .await?;
            if row.is_none() {
                return Err(DataError::NotFound("olean_project_not_found".into()));
            }
        }
        let result = sqlx::query(
            "INSERT INTO olean_cache_snapshots
             (snapshot_id,scope_kind,task_id,project_id,merge_version,toolchain,lake_manifest_sha256,
              env_fingerprint_sha256,slice,module_count,total_bytes,visibility,access_policy,
              github_repo,release_tag,assets,created_by)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)
             ON CONFLICT (snapshot_id) DO NOTHING")
            .bind(&s.snapshot_id).bind(&s.scope_kind).bind(&s.task_id).bind(&s.project_id)
            .bind(s.merge_version).bind(&s.toolchain).bind(&s.lake_manifest_sha256)
            .bind(&s.env_fingerprint_sha256).bind(&s.slice).bind(s.module_count)
            .bind(s.total_bytes).bind(&s.visibility).bind(&s.access_policy)
            .bind(&entry.github_repo).bind(&entry.release_tag).bind(Json(&entry.assets))
            .bind(actor).execute(&mut *tx).await?;
        if result.rows_affected() != 1 {
            return Err(DataError::Conflict("olean_snapshot_exists".into()));
        }
        tx.commit().await?;
        Ok(())
    }

    async fn revoke_snapshot(&self, id: &str) -> Result<(), DataError> {
        // Keep the row and its unique ID. Registration cannot revive it.
        let result =
            sqlx::query("UPDATE olean_cache_snapshots SET status='revoked' WHERE snapshot_id=$1")
                .bind(id)
                .execute(self.pool.pool())
                .await?;
        if result.rows_affected() != 1 {
            return Err(DataError::NotFound("olean_snapshot_not_found".into()));
        }
        Ok(())
    }

    async fn set_task_access(&self, task: &str, policy: &str) -> Result<(), DataError> {
        let result = sqlx::query("UPDATE tasks SET olean_access=$2 WHERE task_id=$1")
            .bind(task)
            .bind(policy)
            .execute(self.pool.pool())
            .await?;
        if result.rows_affected() != 1 {
            return Err(DataError::NotFound("olean_task_not_found".into()));
        }
        Ok(())
    }

    async fn snapshots(
        &self,
        member: &str,
        filter: &Filter,
        id: Option<&str>,
    ) -> Result<Vec<OleanRecord>, DataError> {
        let rows = sqlx::query(
            "SELECT to_jsonb(s)-'created_at'-'created_by'-'status' AS release,
                (s.task_id IS NULL OR s.access_policy='planners_only'
                    OR t.olean_access=s.access_policy) AS policy_current,
                (s.task_id IS NOT NULL AND (COALESCE(t.owner_planner=$1, FALSE) OR (
                        CASE WHEN jsonb_typeof(pm_json_extract_jsonb(t.co_planners, '$')) = 'array'
                            THEN pm_json_extract_jsonb(t.co_planners, '$')
                            ELSE '[]'::jsonb END
                    ) ? $1)) AS task_planner,
                COALESCE(p.owner_id=$1 OR $1=ANY(p.members), FALSE) AS project_member,
                EXISTS(SELECT 1 FROM nodes n WHERE n.task_id=s.task_id
                    AND n.status='LEASED' AND n.lease_member_key=$1 AND n.claimed_by IS NOT NULL
                    AND n.lease_expires_at > EXTRACT(EPOCH FROM clock_timestamp())
                    AND (n.session_deadline_at IS NULL OR n.session_deadline_at > EXTRACT(EPOCH FROM clock_timestamp()))
                    AND (n.initial_activity_deadline_at IS NULL OR n.initial_activity_deadline_at > EXTRACT(EPOCH FROM clock_timestamp()))
                ) AS active_claim
             FROM olean_cache_snapshots s
             LEFT JOIN tasks t ON s.task_id=t.task_id
             LEFT JOIN pm_projects p ON s.project_id=p.project_id
             WHERE s.status='active' AND ($2::text IS NULL OR s.task_id=$2)
               AND ($3::text IS NULL OR s.project_id=$3) AND ($4::text IS NULL OR s.snapshot_id=$4)
             ORDER BY s.created_at DESC, s.snapshot_id")
            .bind(member).bind(&filter.task_id).bind(&filter.project_id).bind(id)
            .fetch_all(self.pool.pool()).await?;
        rows.into_iter()
            .map(|row| {
                Ok(OleanRecord {
                    release: row.try_get::<Json<Registration>, _>("release")?.0,
                    task_planner: row.try_get("task_planner")?,
                    active_claim: row.try_get("active_claim")?,
                    project_member: row.try_get("project_member")?,
                    policy_current: row.try_get("policy_current")?,
                })
            })
            .collect()
    }

    async fn reserve_ticket(&self, member: &str, limit: u32) -> Result<bool, DataError> {
        // If a grant times out while waiting for the quota row, dropping the
        // transaction rolls back the pending UPSERT once the lock is released.
        // An autocommit statement would still charge the member after timeout.
        let mut tx = self.pool.begin_read_write().await?;
        // The upsert serializes concurrent grants even across Host replicas.
        // A delayed statement may never rewind the hour.
        let result = sqlx::query(
            "INSERT INTO olean_cache_grant_quota AS q(member_id,window_hour,tickets)
             VALUES ($1, floor(extract(epoch FROM clock_timestamp()) / 3600)::bigint, 1)
             ON CONFLICT (member_id) DO UPDATE SET
                 tickets=CASE WHEN q.window_hour<EXCLUDED.window_hour THEN 1 ELSE q.tickets+1 END,
                 window_hour=EXCLUDED.window_hour
             WHERE q.window_hour<EXCLUDED.window_hour OR
                 (q.window_hour=EXCLUDED.window_hour AND q.tickets<$2)",
        )
        .bind(member)
        .bind(i64::from(limit))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }
}
