// Dispatch queue projection (#416 E): ACTIVE, dispatch-enabled tasks for one backend.
pub(super) const DISPATCH_TASKS: &str = "
SELECT t.task_id, t.module_name, t.owner_planner, t.priority, t.tags
FROM tasks t
WHERE t.status = 'ACTIVE' AND t.dispatch_enabled = 1 AND t.backend = $1
  AND ($2::text[] IS NULL OR t.task_id = ANY($2::text[]))
ORDER BY t.task_id";

// No per-node probes. Failure pressure is computed in the existing batch
// read below. Unknown release time gets no age credit.
macro_rules! pressure {
    () => {
        "n.lease_epoch,
             GREATEST(0.0::double precision, $1 - CASE WHEN n.status = 'LEASED'
                 THEN n.lease_expires_at ELSE n.lease_released_at END) AS open_seconds,"
    };
}

// Queue-preview node rows: an expired, unreclaimed lease reads as OPEN
// (retired READ_NODE_STATUS), and has_assembly_body mirrors the retired
// ASSEMBLY_BODY CASE (verified body / glue proof presence).
// Uses octet_length to test non-empty proofs without decompressing TOASTed bodies,
// and joins pre-aggregated shared_children once instead of a correlated subquery.
pub(super) const DISPATCH_NODES: &str = concat!(
    "
WITH shared_children AS (
    SELECT e.task_id, e.parent_id, array_agg(e.child_id ORDER BY e.seq) AS children
    FROM node_edges e
    JOIN nodes c ON c.node_id = e.child_id AND (c.task_id || '') = e.task_id
    WHERE e.task_id = ANY($2::text[]) AND c.status != 'PRUNED'
    GROUP BY e.task_id, e.parent_id
)
SELECT n.task_id, n.seq, n.node_id, n.parent_node_id,
    CASE WHEN (n.status = 'OPEN' OR (n.status = 'LEASED' AND n.lease_expires_at <= $1))
              AND EXISTS (SELECT 1 FROM first_proof_batches b WHERE b.kept_node_id=n.node_id)
         THEN 'STAGED'
         WHEN n.status = 'LEASED' AND n.lease_expires_at <= $1 THEN 'OPEN'
         WHEN n.status = 'OPEN' AND n.session_deadline_at <= $1 THEN 'EXPIRED'
         ELSE n.status END AS status,
    n.imports, n.lease_expires_at, n.depends_on,
    CASE n.status WHEN 'VERIFIED' THEN CASE WHEN octet_length(n.verified_body) > 0 THEN 1 ELSE 0 END
         WHEN 'DECOMPOSED' THEN CASE WHEN octet_length(n.glue_proof) > 0 THEN 1 ELSE 0 END
         ELSE 0 END AS has_assembly_body,
    n.first_false_family, n.first_false_version, n.difficulty, n.min_tier, n.preferred_tier,",
    pressure!(),
    "
    n.version, n.dispatch_paused, n.draft_checkpoint IS NOT NULL AS has_checkpoint,
    coalesce(sc.children, '{}'::text[]) AS shared_children
FROM nodes n
LEFT JOIN shared_children sc ON sc.task_id = n.task_id AND sc.parent_id = n.node_id
WHERE n.task_id = ANY($2::text[]) AND n.status != 'PRUNED'
ORDER BY n.task_id, n.seq"
);

// All non-pruned rows contribute to load, parents, dependency imports or
// unblock counts. Only an effective OPEN, unpaused node needs a leaf test.
// Join precomputed shared_parents once instead of probing node_edges per row.
pub(super) const CLAIM_NODES: &str = concat!(
    "
WITH shared_parents AS (
    SELECT DISTINCT e.task_id, e.parent_id
    FROM node_edges e
    JOIN nodes c ON c.node_id = e.child_id AND (c.task_id || '') = e.task_id
    WHERE e.task_id = ANY($2::text[]) AND c.status != 'PRUNED'
)
SELECT ranked.*,
    CASE WHEN ranked.status = 'OPEN' AND ranked.dispatch_paused = 0
        THEN (sp.parent_id IS NOT NULL)
        ELSE false END AS has_unlisted_shared_children
FROM (
    SELECT n.task_id, n.seq, n.node_id, n.parent_node_id,
        CASE WHEN (n.status = 'OPEN' OR (n.status = 'LEASED' AND n.lease_expires_at <= $1))
                  AND EXISTS (SELECT 1 FROM first_proof_batches b WHERE b.kept_node_id=n.node_id)
             THEN 'STAGED'
             WHEN n.status = 'LEASED' AND n.lease_expires_at <= $1 THEN 'OPEN'
             WHEN n.status = 'OPEN' AND n.session_deadline_at <= $1 THEN 'EXPIRED'
             ELSE n.status END AS status,
        n.imports, n.depends_on,
        n.first_false_family, n.first_false_version, n.difficulty, n.min_tier, n.preferred_tier,",
    pressure!(),
    "
        n.version, n.dispatch_paused, n.draft_checkpoint IS NOT NULL AS has_checkpoint
    FROM nodes n
    WHERE n.task_id = ANY($2::text[]) AND n.status != 'PRUNED'
) ranked
LEFT JOIN shared_parents sp ON sp.task_id = ranked.task_id AND sp.parent_id = ranked.node_id
ORDER BY ranked.task_id, ranked.seq"
);

// Read all current-version reports, including expired leases and
// counterexamples for streaks. Diversity still only counts families
// without a counterexample receipt on physically OPEN nodes.
pub(super) const CACHE_FAMILIES: &str = "
SELECT n.node_id, c.id, c.failure_class = 'LOCAL_STUCK' AS stuck,
    CASE WHEN n.status = 'OPEN' AND c.count_counterexample IS NULL THEN c.model_family END AS family
FROM negative_cache c JOIN nodes n ON n.node_id = c.node_id AND n.version = c.version
WHERE n.task_id = ANY($1::text[])
  AND (n.status = 'OPEN' OR (n.status = 'LEASED' AND n.lease_expires_at <= $2))";

// Retired `_higher_tier_skeleton_holes`: one receipt per (node, lease epoch)
// — the submit_skeleton receipt of the earliest decomposing session — with
// raw result_json parsed once in Rust instead of repeated PL/pgSQL savepoints.
pub(in crate::repo) const SKELETON_HOLES: &str = "
SELECT s.task_id,
       r.result_json,
       s.model_id, s.member_key
FROM contribution_sessions s
JOIN submission_receipts r
  ON r.operation = 'submit_skeleton' AND r.member_id = s.member_key
 AND r.agent_id = s.agent_id AND r.node_id = s.node_id
 AND r.lease_epoch = s.lease_epoch
WHERE s.task_id = ANY($1::text[]) AND s.outcome = 'DECOMPOSED' AND s.session_id = (
    SELECT min(original.session_id) FROM contribution_sessions original
    WHERE original.node_id = s.node_id AND original.lease_epoch = s.lease_epoch)";

// No sort or per-candidate SQL probes: count only reports after each
// node's latest interruption, regardless of the result row order.
#[derive(Default)]
pub(super) struct History {
    latest_reset: i64,
    stuck: Vec<i64>,
    pub(super) families: std::collections::BTreeSet<String>,
}

impl History {
    pub(super) fn streak(&self) -> i64 {
        self.stuck
            .iter()
            .filter(|&&id| id > self.latest_reset)
            .count() as i64
    }
}

pub(super) fn histories(
    rows: Vec<sqlx::postgres::PgRow>,
) -> Result<std::collections::HashMap<String, History>, sqlx::Error> {
    use sqlx::Row;
    let mut histories = std::collections::HashMap::<String, History>::new();
    for row in rows {
        let history = histories.entry(row.try_get("node_id")?).or_default();
        let id = row.try_get("id")?;
        if row.try_get("stuck")? {
            history.stuck.push(id);
        } else {
            history.latest_reset = history.latest_reset.max(id);
        }
        if let Some(family) = row.try_get("family")? {
            history.families.insert(family);
        }
    }
    Ok(histories)
}

#[cfg(test)]
#[path = "dispatch_bench.rs"]
mod bench;
