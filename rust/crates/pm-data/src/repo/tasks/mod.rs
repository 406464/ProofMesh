mod catalogue_sql;
mod postgres;

use self::catalogue_sql::{
    CATALOG_COUNT, CATALOG_FILTER_COUNT, CATALOG_FILTER_SUMMARIES, RECENT_ACTIVITY_FOR_TASKS,
    SUMMARIES, SUMMARIES_LIVE, SUMMARIES_WITHOUT_ACTIVITY,
};
use super::*;
use async_trait::async_trait;
use sqlx::Row;
use std::collections::BTreeMap;

/// One credits aggregation row of `GET /api/tasks/<id>/credits` and MCP `get_task_credits`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCreditRow {
    pub contributor: String,
    pub model_id: String,
    pub model_family: String,
    pub harness: String,
    pub harness_version: Option<String>,
    pub verified_leaves: i64,
    pub decompositions: i64,
}

impl DecodeRow for TaskCreditRow {
    fn decode(row: &sqlx::postgres::PgRow) -> Result<Self, DataError> {
        Ok(Self {
            contributor: row.try_get("contributor")?,
            model_id: row.try_get("model_id")?,
            model_family: row.try_get("model_family")?,
            harness: row.try_get("harness")?,
            harness_version: row.try_get("harness_version")?,
            verified_leaves: row.try_get("verified_leaves")?,
            decompositions: row.try_get("decompositions")?,
        })
    }
}

pub type TaskCatalogueRows = (
    Vec<TaskSummaryRecord>,
    BTreeMap<String, Vec<NodeSummaryRecord>>,
    BTreeMap<String, Vec<TaskFailureClassRecord>>,
);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogPillCounts {
    pub all: i64,
    pub active: i64,
    pub needs_replan: i64,
    pub pending_proposals: i64,
    pub merged: i64,
    pub merge_failed: i64,
    pub archived: i64,
    pub attention: i64,
}

#[async_trait]
pub trait TaskRepository: Send + Sync {
    async fn task_summaries(
        &self,
        now: f64,
        filter: &TaskListFilter,
    ) -> Result<Vec<TaskSummaryRecord>, DataError>;
    async fn task_switcher(&self, now: f64) -> Result<Vec<(String, String)>, DataError> {
        Ok(self
            .task_summaries(now, &TaskListFilter::default())
            .await?
            .into_iter()
            .map(|task| (task.task_id, task.module_name))
            .collect())
    }
    async fn get_task(&self, task_id: &str) -> Result<Option<TaskRecord>, DataError>;
    async fn get_task_summary(&self, task_id: &str) -> Result<Option<TaskRecord>, DataError> {
        self.get_task(task_id).await
    }
    async fn task_failure_history(
        &self,
        task_id: &str,
        now: f64,
    ) -> Result<Vec<TaskFailureClassRecord>, DataError>;

    async fn task_catalogue(
        &self,
        now: f64,
        filter: &TaskListFilter,
    ) -> Result<TaskCatalogueRows, DataError>;

    /// For filters determined entirely by task columns. Keep the legacy task_id order.
    async fn task_catalogue_page(
        &self,
        now: f64,
        filter: &TaskListFilter,
        status: Option<&str>,
        offset: i64,
        limit: i64,
    ) -> Result<(TaskCatalogueRows, i64), DataError> {
        let (mut tasks, nodes, failures) = self.task_catalogue(now, filter).await?;
        tasks.retain(|t| status.is_none_or(|s| t.status == s));
        let total = tasks.len() as i64;
        let page = tasks
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect();
        Ok(((page, nodes, failures), total))
    }

    async fn task_catalogue_filtered_page(
        &self,
        now: f64,
        filter: &TaskListFilter,
        query: &CatalogQuery,
    ) -> Result<(TaskCatalogueRows, i64, Option<CatalogPillCounts>), DataError> {
        let (mut tasks, nodes, failures) = self.task_catalogue(now, filter).await?;
        let pill_counts = compute_pill_counts(&tasks);
        tasks.retain(|t| {
            if query.leased && t.leased_nodes == 0 {
                return false;
            }
            if query.attention
                && t.needs_replan_nodes == 0
                && t.paused_count == 0
                && t.dispatch_enabled
            {
                return false;
            }
            match query.status.as_deref() {
                Some("NEEDS_REPLAN") => t.needs_replan_nodes > 0,
                Some("PENDING_PROPOSALS") => t.pending_replan_proposals > 0,
                Some(status) => t.status == status,
                None => true,
            }
        });
        match query.sort {
            CatalogSort::Recent => (),
            CatalogSort::LeasedAsc => tasks.sort_by_key(|t| t.leased_nodes),
            CatalogSort::LeasedDesc => tasks.sort_by_key(|t| std::cmp::Reverse(t.leased_nodes)),
        }
        let total = tasks.len() as i64;
        let offset = query.offset() as usize;
        let limit = query.limit as usize;
        let page = tasks.into_iter().skip(offset).take(limit).collect();
        Ok(((page, nodes, failures), total, Some(pill_counts)))
    }

    async fn task_catalogue_for_search(
        &self,
        now: f64,
        filter: &TaskListFilter,
    ) -> Result<(TaskCatalogueRows, Option<CatalogPillCounts>), DataError> {
        let (tasks, nodes, failures) = self.task_catalogue(now, filter).await?;
        let pill_counts = compute_pill_counts(&tasks);
        Ok(((tasks, nodes, failures), Some(pill_counts)))
    }

    async fn populate_recent_activity(
        &self,
        _tasks: &mut [TaskSummaryRecord],
    ) -> Result<(), DataError> {
        Ok(())
    }

    async fn list_task_nodes(
        &self,
        task_id: &str,
        now: f64,
    ) -> Result<Vec<NodeSummaryRecord>, DataError>;

    /// Compact selector rows. Only identity, version, status, pause and lease fields are used.
    async fn editor_nodes(
        &self,
        task_id: &str,
        now: f64,
    ) -> Result<Vec<NodeSummaryRecord>, DataError> {
        let mut rows = self.list_task_nodes(task_id, now).await?;
        rows.retain(|n| n.status != "PRUNED");
        Ok(rows)
    }

    /// The second field is absent when current-version failures were not read.
    async fn list_workbench_nodes(
        &self,
        task_id: &str,
        now: f64,
        _include_failure_history: bool,
    ) -> Result<Vec<(NodeSummaryRecord, Option<bool>)>, DataError> {
        Ok(self
            .list_task_nodes(task_id, now)
            .await?
            .into_iter()
            .map(|node| (node, None))
            .collect())
    }

    async fn tree_overview(
        &self,
        _task_id: &str,
        _now: f64,
        _history: bool,
        _context: bool,
    ) -> Result<TreeOverview, DataError> {
        Err(DataError::Unavailable("task tree is not wired".into()))
    }

    async fn tree_page(
        &self,
        _task_id: &str,
        _now: f64,
        _history: bool,
        _query: &TreePageQuery,
        _cursor: Option<&TreeCursor>,
    ) -> Result<(Vec<TreeNode>, Option<TreeCursor>), DataError> {
        Err(DataError::Unavailable("task tree is not wired".into()))
    }

    async fn tree_path(
        &self,
        _task_id: &str,
        _now: f64,
        _history: bool,
        _node_id: &str,
        _limit: i64,
    ) -> Result<(Vec<TreeNode>, Option<String>), DataError> {
        Err(DataError::Unavailable("task tree is not wired".into()))
    }

    async fn node_detail(
        &self,
        task_id: &str,
        node_id: &str,
    ) -> Result<Option<NodeDetailRecord>, DataError>;

    /// Retired `task_notes()` listing, ascending by note id: the newest
    /// `limit` notes when `since_id` is None, otherwise the next `limit`
    /// after it. `kind` / `node_id` filters mirror the retired dynamic WHERE.
    async fn list_task_notes(
        &self,
        task_id: &str,
        limit: i64,
        since_id: Option<i64>,
        kind: Option<&str>,
        node_id: Option<&str>,
    ) -> Result<(Vec<pm_domain::TaskNote>, i64), DataError>;

    /// The task a node belongs to (retired `validate_note_scope`); None when
    /// the node id is unknown.
    async fn note_node_task(&self, node_id: &str) -> Result<Option<String>, DataError>;

    /// Pending replan proposals attached to a task for `GET /api/tasks/{task_id}` (`C-019`).
    async fn list_pending_replan_proposals(
        &self,
        task_id: &str,
    ) -> Result<Vec<pm_domain::ReplanProposalDetail>, DataError> {
        let _ = task_id;
        Ok(Vec::new())
    }

    /// True when the `tasks` table contains `task_id`.
    async fn task_exists(&self, task_id: &str) -> Result<bool, DataError> {
        Ok(self.get_task(task_id).await?.is_some())
    }

    /// Credits aggregation rows for one task (empty when uncredited).
    async fn task_credit_rows(&self, _task_id: &str) -> Result<Vec<TaskCreditRow>, DataError> {
        Ok(Vec::new())
    }
}

pub(super) async fn summaries(
    db: &mut PgConnection,
    now: f64,
    filter: &TaskListFilter,
) -> Result<Vec<TaskSummaryRecord>, DataError> {
    run_summaries(
        db,
        sqlx::query(SUMMARIES)
            .bind(&filter.managed_member)
            .bind(None::<&str>)
            .bind(filter.include_archived)
            .bind(filter.include_internal)
            .bind(now)
            .bind(None::<i64>)
            .bind(0_i64),
    )
    .await
}

/// Fast summary query for `/api/cluster/live` which does not expose
/// `recent_activity_at` and therefore avoids scanning `task_notes`,
/// `contribution_sessions`, `dispatch_events`, and `external_verification_jobs`.
pub(super) async fn summaries_for_live(
    db: &mut PgConnection,
    now: f64,
) -> Result<Vec<TaskSummaryRecord>, DataError> {
    run_summaries(db, sqlx::query(SUMMARIES_LIVE).bind(now).bind(None::<&str>)).await
}

pub(super) async fn live_rollup(
    db: &mut PgConnection,
    now: f64,
    private: bool,
) -> Result<LiveTaskRollup, DataError> {
    // Derive counts and alert order from the exact row projection. This keeps
    // lease expiry, shared parents and task visibility in one place.
    static SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
    "WITH task_rows AS (
        SELECT task_id, status, open_nodes, leased_nodes, needs_replan_nodes,
               paused_count, pending_replan_proposals FROM ({SUMMARIES_LIVE}) AS summaries
    )
    SELECT (SELECT coalesce(jsonb_object_agg(status, n), jsonb_build_object())
            FROM (SELECT status, count(*) AS n FROM task_rows GROUP BY status) AS counts) AS status_counts,
           coalesce(sum(open_nodes), 0)::bigint AS open_nodes,
           coalesce(sum(leased_nodes), 0)::bigint AS leased_nodes,
           coalesce(sum(needs_replan_nodes), 0)::bigint AS needs_replan_nodes,
           coalesce(sum(paused_count), 0)::bigint AS paused_count,
           coalesce(sum(pending_replan_proposals), 0)::bigint AS pending_replan_proposals,
           coalesce(array_agg(task_id ORDER BY task_id)
               FILTER (WHERE $3 AND needs_replan_nodes > 0), ARRAY[]::text[]) AS replan_task_ids
    FROM task_rows"
    )
    });
    let row = sqlx::query(&SQL)
        .bind(now)
        .bind(None::<&str>)
        .bind(private)
        .fetch_one(db)
        .await?;
    Ok(LiveTaskRollup {
        status_counts: row.try_get::<sqlx::types::Json<_>, _>("status_counts")?.0,
        open_nodes: row.try_get("open_nodes")?,
        leased_nodes: row.try_get("leased_nodes")?,
        needs_replan_nodes: row.try_get("needs_replan_nodes")?,
        paused_count: row.try_get("paused_count")?,
        pending_replan_proposals: row.try_get("pending_replan_proposals")?,
        replan_task_ids: row.try_get("replan_task_ids")?,
    })
}

async fn run_summaries(
    db: &mut PgConnection,
    query: Query<'_, Postgres, PgArguments>,
) -> Result<Vec<TaskSummaryRecord>, DataError> {
    let rows = query.fetch_all(db).await.map_err(|e| match &e {
        sqlx::Error::Database(db) if matches!(db.code().as_deref(), Some("22P02" | "22023")) => {
            // Corrupt task JSON (tags / co_planners) reaches workbench and the
            // native MCP list_tasks. Keep the PostgreSQL detail in the
            // internal log only; the wire-facing error is a fixed string
            // (#807 review).
            tracing::warn!(target: "proofmesh.data", error = %e, "task summary JSON conversion failed");
            DataError::Decode("decode failed".into())
        }
        _ => e.into(),
    })?;
    rows.iter().map(TaskSummaryRecord::decode).collect()
}

pub(super) enum TaskDetails {
    Catalogue,
    Live { private: bool },
}

pub(super) async fn task_details(
    db: &mut PgConnection,
    now: f64,
    tasks: &[TaskSummaryRecord],
    view: TaskDetails,
) -> Result<
    (
        BTreeMap<String, Vec<NodeSummaryRecord>>,
        BTreeMap<String, Vec<TaskFailureClassRecord>>,
    ),
    DataError,
> {
    let mut nodes = BTreeMap::new();
    let mut failures = BTreeMap::new();
    let open_tasks: Vec<_> = tasks
        .iter()
        .filter(|t| t.open_nodes > 0)
        .map(|t| t.task_id.as_str())
        .collect();
    if !open_tasks.is_empty() {
        for node in list::<NodeSummaryRecord>(
            db,
            sqlx::query(NODES).bind(now).bind(open_tasks).bind(false),
        )
        .await?
        {
            nodes
                .entry(node.task_id.clone())
                .or_insert_with(Vec::new)
                .push(node);
        }
    }
    if !matches!(view, TaskDetails::Live { private: false }) && !tasks.is_empty() {
        let task_ids: Vec<_> = tasks.iter().map(|t| t.task_id.as_str()).collect();
        for row in sqlx::query(FAILURE_HISTORY)
            .bind(task_ids)
            .bind(now)
            .fetch_all(db)
            .await?
        {
            failures
                .entry(row.try_get::<String, _>("task_id")?)
                .or_insert_with(Vec::new)
                .push(TaskFailureClassRecord::decode(&row)?);
        }
    }
    Ok((nodes, failures))
}

/// Count a visible set of summaries before applying transient directory filters.
pub fn compute_pill_counts(tasks: &[TaskSummaryRecord]) -> CatalogPillCounts {
    let mut counts = CatalogPillCounts {
        all: tasks.len() as i64,
        ..Default::default()
    };
    for t in tasks {
        match t.status.as_str() {
            "ACTIVE" => counts.active += 1,
            "MERGED" => counts.merged += 1,
            "MERGE_FAILED" => counts.merge_failed += 1,
            "ARCHIVED" => counts.archived += 1,
            _ => (),
        }
        if t.needs_replan_nodes > 0 {
            counts.needs_replan += 1;
        }
        if t.pending_replan_proposals > 0 {
            counts.pending_proposals += 1;
        }
        if !t.dispatch_enabled || t.needs_replan_nodes > 0 || t.paused_count > 0 {
            counts.attention += 1;
        }
    }
    counts
}

pub(super) const TASK: &str = "
SELECT task_id, module_name, status, backend, owner_planner, co_planners, priority, tags,
    dispatch_enabled, pause_reason, frozen_statement, imports, merged_source, merge_mode, single_file_recovery,
    merged_manifest_json, merge_error, merge_version, allowed_imports, trusted_module_versions,
    shared_prelude, overlay_pins
FROM tasks
WHERE task_id = $1";

pub(super) const TASK_SUMMARY: &str = "
SELECT task_id, module_name, status, backend, owner_planner, co_planners, priority, tags,
    dispatch_enabled, pause_reason, frozen_statement, imports, NULL::text AS merged_source, merge_mode, single_file_recovery,
    NULL::text AS merged_manifest_json, merge_error, merge_version, allowed_imports, trusted_module_versions,
    shared_prelude, overlay_pins
FROM tasks
WHERE task_id = $1";

// Match the open status visible to a reader after lease reclamation, without
// changing leases. Split OPEN (covered by nodes_open_by_task) and expired
// LEASED (covered by nodes_leased_by_id) so neither branch scans the wide heap.
pub(super) const FAILURE_HISTORY: &str = "
WITH open_or_expired AS (
    SELECT task_id, node_id, version
    FROM nodes
    WHERE task_id = ANY($1::text[]) AND status = 'OPEN'
      AND NOT EXISTS (SELECT 1 FROM first_proof_batches b WHERE b.kept_node_id=nodes.node_id)
    UNION ALL
    SELECT task_id, node_id, version
    FROM nodes
    WHERE task_id = ANY($1::text[]) AND status = 'LEASED' AND lease_expires_at <= $2 AND NOT EXISTS (SELECT 1 FROM first_proof_batches b WHERE b.kept_node_id=nodes.node_id)
)
SELECT n.task_id, n.node_id, c.failure_class, count(*) AS count, max(c.id) AS latest_id
FROM open_or_expired n
JOIN negative_cache c ON c.node_id = n.node_id AND c.version = n.version
GROUP BY n.task_id, n.node_id, c.failure_class
ORDER BY n.task_id, n.node_id COLLATE \"C\", c.failure_class COLLATE \"C\"";

// Catalogue solvability uses imports and dependencies, never statement text.
// Keep the shared row shape without transferring large statements for the batch.
// Precompute shared_parents once (hitting nodes_active_summary) instead of a
// per-row correlated EXISTS subquery; stays valid inside FROM ({NODES}) n.
const NODES: &str = concat!("
WITH shared_parents AS (
    SELECT DISTINCT e.task_id, e.parent_id
    FROM node_edges e
    JOIN nodes c ON c.node_id = e.child_id AND (c.task_id || '') = e.task_id
    WHERE e.task_id = ANY($2::text[]) AND c.status != 'PRUNED'
)
SELECT n.task_id, n.node_id, n.parent_node_id, CASE WHEN $3 THEN n.statement ELSE '' END AS statement,
    n.imports, n.depends_on, n.version,
    ", crate::repo::rows::visible_node_status!("n", "n.lease_expires_at <= $1"), " AS status, n.dispatch_paused,
    n.difficulty, n.min_tier, n.preferred_tier, n.claimed_by, n.model_id, n.model_family, n.harness,
    n.lease_expires_at, n.lease_epoch, n.seq,
    (sp.parent_id IS NOT NULL) AS has_active_shared_children
FROM nodes n
LEFT JOIN shared_parents sp ON sp.task_id = n.task_id AND sp.parent_id = n.node_id
WHERE n.task_id = ANY($2::text[])
ORDER BY n.task_id, n.seq");
