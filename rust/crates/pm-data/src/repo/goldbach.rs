//! Read-side projection for the Goldbach submission gateway (#416 A).
//!
//! The wire contract mirrors `proofmesh/goldbach_host.py::gateway_snapshot`
//! and the retired `server.py` admin routes: the submission gateway reads a
//! plan view (eligible lean tasks) and a per-gap detail view with readiness
//! flags. The SQL below is a verbatim port of the production Python queries;
//! bind parameters keep the KProof artifact bounds explicit so the projection
//! stays reviewable against `goldbach_contract`.

use super::rows::DecodeRow;
use super::{list, optional, PgRepositories};
use crate::DataError;
use async_trait::async_trait;
use sqlx::{postgres::PgRow, Row};

/// `goldbach_contract.KPROOF_MAGIC` is five bytes (`KPRF\x01`).
pub const KPROOF_MAGIC: [u8; 5] = [0x4B, 0x50, 0x52, 0x46, 0x01];
/// `goldbach_contract.MAX_KPROOF_BYTES`.
pub const KPROOF_MAX_BYTES: i64 = 8 * 1024 * 1024;
/// A valid artifact is at least the magic plus one payload byte.
pub const KPROOF_ARTIFACT_MIN_LEN: i64 = KPROOF_MAGIC.len() as i64 + 1;

/// One plan-view candidate row.
#[derive(Debug, Clone, PartialEq)]
pub struct GoldbachCandidate {
    pub task_id: String,
}

/// One lean task row of the gateway detail view.
#[derive(Debug, Clone, PartialEq)]
pub struct GoldbachTaskSnapshot {
    pub task_id: String,
    pub backend: String,
    pub frozen_statement: String,
    pub shared_prelude: String,
    pub module_name: String,
    pub imports: String,
    pub merge_version: String,
    pub status: String,
    pub dispatch_enabled: bool,
    pub tags: String,
    pub root: String,
    pub progress: bool,
    pub certificate_ready: bool,
    pub source: Option<String>,
}

#[async_trait]
pub trait GoldbachReadRepository: Send + Sync {
    /// Plan-view candidate task ids: lean `L-*` tasks with a decomposed or
    /// verified root node, merged sources first, then by id.
    async fn goldbach_candidates(&self) -> Result<Vec<GoldbachCandidate>, DataError>;

    /// Detail-view row for one task, or `None` when the task is unknown.
    async fn goldbach_task_snapshot(
        &self,
        task_id: &str,
    ) -> Result<Option<GoldbachTaskSnapshot>, DataError>;
}

const CANDIDATES: &str = "SELECT t.task_id FROM tasks t JOIN nodes n USING(task_id)
                    WHERE t.backend='lean' AND t.task_id LIKE 'L-%' AND n.status IN ('DECOMPOSED','VERIFIED')
                    GROUP BY t.task_id ORDER BY (t.merged_source IS NOT NULL) DESC,t.task_id";

const SNAPSHOT: &str = "WITH snapshot AS MATERIALIZED (
                SELECT t.task_id,t.backend,t.frozen_statement,t.shared_prelude,t.module_name,t.imports,
                    t.merge_version,t.status,t.dispatch_enabled,t.tags,t.merged_source,n.node_id AS root,
                    EXISTS(SELECT 1 FROM nodes p WHERE p.task_id=t.task_id
                           AND p.status IN ('DECOMPOSED','VERIFIED') AND
                           (SELECT v.backend='lean' AND v.compiler_checked!=0 AND v.ok!=0 FROM verifications v
                            WHERE v.node_id=p.node_id AND v.tier='L1' ORDER BY v.run_id DESC LIMIT 1)) AS progress,
                    EXISTS(SELECT 1 FROM certificate_jobs c WHERE c.task_id=t.task_id AND c.status='READY'
                           AND c.merge_version=t.merge_version
                           AND t.merged_source<>''
                           AND c.source_sha256=encode(sha256(convert_to(t.merged_source,'UTF8')),'hex')
                           AND c.dependency_json IS JSON ARRAY
                           AND CASE WHEN octet_length(c.artifact) BETWEEN $1 AND $2
                                    AND substring(c.artifact from 1 for $3)=$4
                               THEN c.artifact_sha256=encode(sha256(c.artifact),'hex')
                               ELSE FALSE END) AS certificate_ready,
                    (t.status='PREFLIGHT_PASSED' AND
                       (SELECT v.backend='docker' AND v.compiler_checked!=0 AND v.ok!=0 FROM verifications v
                        WHERE v.node_id=n.node_id AND v.tier='L2' ORDER BY v.run_id DESC LIMIT 1)) AS preflight_ready
                FROM tasks t JOIN nodes n ON n.task_id=t.task_id AND n.parent_node_id IS NULL
                WHERE t.task_id=$5
            )
            SELECT task_id,backend,frozen_statement,shared_prelude,module_name,imports,merge_version,
                status,dispatch_enabled,tags,root,progress,certificate_ready,
                CASE WHEN backend='lean' AND (preflight_ready OR certificate_ready) THEN merged_source END AS source
            FROM snapshot";

impl DecodeRow for GoldbachCandidate {
    fn decode(row: &PgRow) -> Result<Self, DataError> {
        Ok(Self {
            task_id: row.try_get("task_id")?,
        })
    }
}

impl DecodeRow for GoldbachTaskSnapshot {
    fn decode(row: &PgRow) -> Result<Self, DataError> {
        Ok(Self {
            task_id: row.try_get("task_id")?,
            backend: row.try_get("backend")?,
            frozen_statement: row.try_get("frozen_statement")?,
            shared_prelude: row.try_get("shared_prelude")?,
            module_name: row.try_get("module_name")?,
            imports: row.try_get("imports")?,
            merge_version: row.try_get("merge_version")?,
            status: row.try_get("status")?,
            dispatch_enabled: row.try_get::<i32, _>("dispatch_enabled")? != 0,
            tags: row.try_get("tags")?,
            root: row.try_get("root")?,
            progress: row.try_get::<bool, _>("progress")?,
            certificate_ready: row.try_get::<bool, _>("certificate_ready")?,
            source: row.try_get("source")?,
        })
    }
}

#[async_trait]
impl GoldbachReadRepository for PgRepositories {
    async fn goldbach_candidates(&self) -> Result<Vec<GoldbachCandidate>, DataError> {
        let mut tx = self.pool.begin_read_only().await?;
        let value = list(&mut tx, sqlx::query(CANDIDATES)).await?;
        tx.commit().await?;
        Ok(value)
    }

    async fn goldbach_task_snapshot(
        &self,
        task_id: &str,
    ) -> Result<Option<GoldbachTaskSnapshot>, DataError> {
        let mut tx = self.pool.begin_read_only().await?;
        let value = optional(
            &mut tx,
            sqlx::query(SNAPSHOT)
                .bind(KPROOF_ARTIFACT_MIN_LEN)
                .bind(KPROOF_MAX_BYTES)
                .bind(KPROOF_MAGIC.len() as i64)
                .bind(KPROOF_MAGIC.as_slice())
                .bind(task_id),
        )
        .await?;
        tx.commit().await?;
        Ok(value)
    }
}
