// A leaf has no active children through either the primary parent or a shared edge.
// Isolate expired leases via nodes_leased_by_id so the active scan reads only
// nodes_active_summary (Index-Only Scan, preserving HOT updates on lease_expires_at).
// Latest activity across task_notes, contribution_sessions, and external_verification_jobs
// uses per-task LATERAL single-row Index-Only probes instead of full history scans.
// Use one visibility predicate for counts, legacy reads and paged reads.
macro_rules! planner_scope {
    () => {
        "($1::text IS NULL OR t.owner_planner IS NULL OR t.owner_planner = $1 OR EXISTS (
        SELECT 1 FROM jsonb_array_elements_text(
            CASE WHEN jsonb_typeof(pm_json_extract_jsonb(t.co_planners, '$')) = 'array'
                 THEN pm_json_extract_jsonb(t.co_planners, '$')
                 ELSE '[]'::jsonb END
        ) AS planner WHERE planner = $1))"
    };
}
macro_rules! unarchived {
    () => {
        "(NOT t.catalogue_archived AND t.status <> 'ARCHIVED')"
    };
}
macro_rules! external {
    () => {
        "(t.parent_task_id IS NULL AND NOT EXISTS (
        SELECT 1 FROM jsonb_array_elements_text(
            CASE WHEN jsonb_typeof(pm_json_extract_jsonb(t.tags, '$')) = 'array'
                 THEN pm_json_extract_jsonb(t.tags, '$')
                 ELSE '[]'::jsonb END
        ) AS tag WHERE lower(trim(tag)) IN ('zuochai', 'goldbach-mainline-hole')
    ))"
    };
}
macro_rules! catalog_scope {
    () => {
        catalog_scope!("$3", "$4")
    };
    ($archive:literal, $internal:literal) => {
        concat!(
            " WHERE ",
            planner_scope!(),
            " AND ($2::text IS NULL OR t.status = $2)",
            " AND (",
            $archive,
            " OR ",
            unarchived!(),
            ")",
            " AND (",
            $internal,
            " OR ",
            external!(),
            ")"
        )
    };
}

pub(super) const SWITCHER: &str = concat!(
    "SELECT t.task_id, t.module_name FROM tasks t",
    catalog_scope!(),
    " ORDER BY t.task_id"
);

pub(super) const CATALOG_COUNT: &str = concat!("SELECT count(*) FROM tasks t", catalog_scope!());

pub(super) const SUMMARIES: &str = concat!("
WITH expired_leases AS MATERIALIZED (
    SELECT node_id
    FROM nodes
    WHERE status = 'LEASED' AND lease_expires_at <= $5
), matched_tasks AS MATERIALIZED (
    SELECT t.task_id, t.module_name, t.status, t.backend, t.owner_planner, t.co_planners,
        t.parent_task_id, t.catalogue_archived, t.priority, t.tags, t.dispatch_enabled, t.pause_reason
    FROM tasks t
", catalog_scope!(), "
    ORDER BY t.task_id LIMIT $6 OFFSET $7
), active AS MATERIALIZED (
    SELECT n.task_id, n.node_id, n.parent_node_id, n.dispatch_paused,
        ", crate::repo::rows::visible_node_status!("n", "e.node_id IS NOT NULL"), " AS status
    FROM nodes n
    JOIN matched_tasks mt ON mt.task_id = n.task_id
    LEFT JOIN expired_leases e ON e.node_id = n.node_id
    WHERE n.status != 'PRUNED'
), parents AS (
    SELECT task_id, parent_node_id FROM active WHERE parent_node_id IS NOT NULL
    UNION
    SELECT edge.task_id, edge.parent_id FROM node_edges edge
    JOIN active child ON child.task_id = edge.task_id AND child.node_id = edge.child_id
), counts AS (
    SELECT n.task_id,
        count(*) FILTER (WHERE n.status = 'OPEN' AND n.dispatch_paused = 0 AND p.parent_node_id IS NULL) AS open_leaf_nodes,
        count(*) FILTER (WHERE n.status = 'LEASED') AS leased_nodes,
        count(*) FILTER (WHERE n.status = 'VERIFIED' AND p.parent_node_id IS NULL) AS verified_leaves,
        count(n.node_id) FILTER (WHERE p.parent_node_id IS NULL) AS total_leaves,
        count(*) FILTER (WHERE n.status = 'NEEDS_REPLAN') AS needs_replan_nodes,
        count(*) FILTER (WHERE n.dispatch_paused = 1 AND n.status IN ('OPEN','LEASED','NEEDS_REPLAN')) AS paused_count
    FROM active n
    LEFT JOIN parents p ON p.task_id = n.task_id AND p.parent_node_id = n.node_id
    GROUP BY n.task_id
), listed AS (
    SELECT t.task_id, t.module_name, t.status, t.backend, t.owner_planner, t.co_planners,
        t.parent_task_id, t.catalogue_archived, t.priority, t.tags, t.dispatch_enabled, t.pause_reason,
        CASE WHEN t.status = 'ACTIVE' AND t.dispatch_enabled = 1 THEN coalesce(c.open_leaf_nodes, 0) ELSE 0 END AS open_nodes,
        coalesce(c.leased_nodes, 0) AS leased_nodes,
        coalesce(c.verified_leaves, 0) AS verified_leaves,
        coalesce(c.total_leaves, 0) AS total_leaves,
        coalesce(c.needs_replan_nodes, 0) AS needs_replan_nodes,
        coalesce(c.paused_count, 0) AS paused_count
    FROM matched_tasks t
    LEFT JOIN counts c USING(task_id)
), dispatches AS (
    SELECT n.task_id, max(d.created_at) AS latest
    FROM dispatch_events d
    JOIN nodes n USING(node_id)
    JOIN matched_tasks mt USING(task_id)
    GROUP BY n.task_id
), proposals AS (
    SELECT rp.task_id, max(rp.created_at) AS latest, count(*) FILTER (WHERE rp.status = 'PENDING') AS pending
    FROM replan_proposals rp
    JOIN matched_tasks mt USING(task_id)
    GROUP BY rp.task_id
)
SELECT listed.*, coalesce(proposals.pending, 0) AS pending_replan_proposals,
    greatest(notes.latest, sessions.latest, dispatches.latest, proposals.latest, jobs.latest) AS recent_activity_at
FROM listed
LEFT JOIN LATERAL (
    SELECT tn.created_at AS latest
    FROM task_notes tn
    WHERE tn.task_id = listed.task_id
    ORDER BY tn.created_at DESC
    LIMIT 1
) notes ON TRUE
LEFT JOIN LATERAL (
    SELECT cs.last_activity_at AS latest
    FROM contribution_sessions cs
    WHERE cs.task_id = listed.task_id
    ORDER BY cs.last_activity_at DESC
    LIMIT 1
) sessions ON TRUE
LEFT JOIN dispatches USING(task_id)
LEFT JOIN proposals USING(task_id)
LEFT JOIN LATERAL (
    SELECT j.updated_at AS latest
    FROM external_verification_jobs j
    WHERE j.task_id = listed.task_id
    ORDER BY j.updated_at DESC
    LIMIT 1
) jobs ON TRUE
ORDER BY listed.task_id");

pub(super) const SUMMARIES_LIVE: &str = concat!("
WITH expired_leases AS MATERIALIZED (
    SELECT node_id
    FROM nodes
    WHERE status = 'LEASED' AND lease_expires_at <= $1
), active AS MATERIALIZED (
    SELECT n.task_id, n.node_id, n.parent_node_id, n.dispatch_paused,
        ", crate::repo::rows::visible_node_status!("n", "e.node_id IS NOT NULL"), " AS status
    FROM nodes n
    LEFT JOIN expired_leases e ON e.node_id = n.node_id
    WHERE n.status != 'PRUNED'
), parents AS (
    SELECT task_id, parent_node_id FROM active WHERE parent_node_id IS NOT NULL
    UNION
    SELECT edge.task_id, edge.parent_id FROM node_edges edge
    JOIN active child ON child.task_id = edge.task_id AND child.node_id = edge.child_id
), counts AS (
    SELECT n.task_id,
        count(*) FILTER (WHERE n.status = 'OPEN' AND n.dispatch_paused = 0 AND p.parent_node_id IS NULL) AS open_leaf_nodes,
        count(*) FILTER (WHERE n.status = 'LEASED') AS leased_nodes,
        count(*) FILTER (WHERE n.status = 'VERIFIED' AND p.parent_node_id IS NULL) AS verified_leaves,
        count(n.node_id) FILTER (WHERE p.parent_node_id IS NULL) AS total_leaves,
        count(*) FILTER (WHERE n.status = 'NEEDS_REPLAN') AS needs_replan_nodes,
        count(*) FILTER (WHERE n.dispatch_paused = 1 AND n.status IN ('OPEN','LEASED','NEEDS_REPLAN')) AS paused_count
    FROM active n
    LEFT JOIN parents p ON p.task_id = n.task_id AND p.parent_node_id = n.node_id
    GROUP BY n.task_id
), listed AS (
    SELECT t.task_id, t.module_name, t.status, t.backend, t.owner_planner, t.co_planners,
        t.parent_task_id, t.catalogue_archived, t.priority, t.tags, t.dispatch_enabled, t.pause_reason,
        CASE WHEN t.status = 'ACTIVE' AND t.dispatch_enabled = 1 THEN coalesce(c.open_leaf_nodes, 0) ELSE 0 END AS open_nodes,
        coalesce(c.leased_nodes, 0) AS leased_nodes,
        coalesce(c.verified_leaves, 0) AS verified_leaves,
        coalesce(c.total_leaves, 0) AS total_leaves,
        coalesce(c.needs_replan_nodes, 0) AS needs_replan_nodes,
        coalesce(c.paused_count, 0) AS paused_count
    FROM tasks t
    LEFT JOIN counts c USING(task_id)
    WHERE $2::text IS NULL OR t.owner_planner IS NULL OR t.owner_planner = $2
), proposals AS (
    SELECT rp.task_id, count(*) AS pending
    FROM replan_proposals rp
    WHERE rp.status = 'PENDING' AND rp.task_id IN (SELECT task_id FROM listed)
    GROUP BY rp.task_id
)
SELECT listed.*, coalesce(proposals.pending, 0) AS pending_replan_proposals,
    NULL::double precision AS recent_activity_at
FROM listed
LEFT JOIN proposals USING(task_id)
ORDER BY listed.task_id");

macro_rules! catalog_filter_where {
    () => {
        concat!(
            catalog_scope!("$8", "$9"),
            "
    AND (NOT $4 OR coalesce(ll.cnt, 0) > 0)
    AND (NOT $5 OR t.dispatch_enabled = 0 OR EXISTS (
        SELECT 1 FROM nodes an
        WHERE an.task_id = t.task_id AND an.status != 'PRUNED'
          AND (an.status = 'NEEDS_REPLAN'
               OR (an.dispatch_paused = 1 AND an.status IN ('OPEN', 'LEASED')
               AND (",
            crate::repo::rows::visible_node_status!("an", "an.lease_expires_at <= $3"),
            ") <> 'STAGED'))
    ))
    AND (NOT $6 OR EXISTS (
        SELECT 1 FROM nodes nr
        WHERE nr.task_id = t.task_id AND nr.status != 'PRUNED' AND nr.status = 'NEEDS_REPLAN'
    ))
    AND (NOT $7 OR EXISTS (
        SELECT 1 FROM replan_proposals rp
        WHERE rp.task_id = t.task_id AND rp.status = 'PENDING'
    ))"
        )
    };
}

pub(super) const CATALOG_FILTER_COUNT: &str = concat!(
    "WITH live_leases AS MATERIALIZED (
    SELECT task_id, count(*) AS cnt
    FROM nodes
    WHERE status = 'LEASED' AND (lease_expires_at IS NULL OR lease_expires_at > $3)
    GROUP BY task_id
)
SELECT count(*)
FROM tasks t
LEFT JOIN live_leases ll USING(task_id)
",
    catalog_filter_where!()
);

pub(super) const CATALOG_FILTER_SUMMARIES: &str = concat!(
    "WITH live_leases AS MATERIALIZED (
    SELECT task_id, count(*) AS cnt
    FROM nodes
    WHERE status = 'LEASED' AND (lease_expires_at IS NULL OR lease_expires_at > $3)
    GROUP BY task_id
), expired_leases AS MATERIALIZED (
    SELECT node_id
    FROM nodes
    WHERE status = 'LEASED' AND lease_expires_at <= $3
), matched_tasks AS MATERIALIZED (
    SELECT t.task_id, t.module_name, t.status, t.backend, t.owner_planner, t.co_planners,
        t.parent_task_id, t.catalogue_archived, t.priority, t.tags, t.dispatch_enabled, t.pause_reason
    FROM tasks t
    LEFT JOIN live_leases ll USING(task_id)
",
    catalog_filter_where!(),
    "
    ORDER BY
        CASE WHEN $12 = 1 THEN coalesce(ll.cnt, 0) END ASC,
        CASE WHEN $12 = 2 THEN coalesce(ll.cnt, 0) END DESC,
        t.task_id ASC
    LIMIT $10 OFFSET $11
), active AS MATERIALIZED (
    SELECT n.task_id, n.node_id, n.parent_node_id, n.dispatch_paused,
        ", crate::repo::rows::visible_node_status!("n", "e.node_id IS NOT NULL"), " AS status
    FROM nodes n
    JOIN matched_tasks mt ON mt.task_id = n.task_id
    LEFT JOIN expired_leases e ON e.node_id = n.node_id
    WHERE n.status != 'PRUNED'
), parents AS (
    SELECT task_id, parent_node_id FROM active WHERE parent_node_id IS NOT NULL
    UNION
    SELECT edge.task_id, edge.parent_id FROM node_edges edge
    JOIN active child ON child.task_id = edge.task_id AND child.node_id = edge.child_id
), counts AS (
    SELECT n.task_id,
        count(*) FILTER (WHERE n.status = 'OPEN' AND n.dispatch_paused = 0 AND p.parent_node_id IS NULL) AS open_leaf_nodes,
        count(*) FILTER (WHERE n.status = 'LEASED') AS leased_nodes,
        count(*) FILTER (WHERE n.status = 'VERIFIED' AND p.parent_node_id IS NULL) AS verified_leaves,
        count(n.node_id) FILTER (WHERE p.parent_node_id IS NULL) AS total_leaves,
        count(*) FILTER (WHERE n.status = 'NEEDS_REPLAN') AS needs_replan_nodes,
        count(*) FILTER (WHERE n.dispatch_paused = 1 AND n.status IN ('OPEN','LEASED','NEEDS_REPLAN')) AS paused_count
    FROM active n
    LEFT JOIN parents p ON p.task_id = n.task_id AND p.parent_node_id = n.node_id
    GROUP BY n.task_id
), listed AS (
    SELECT t.task_id, t.module_name, t.status, t.backend, t.owner_planner, t.co_planners,
        t.parent_task_id, t.catalogue_archived, t.priority, t.tags, t.dispatch_enabled, t.pause_reason,
        CASE WHEN t.status = 'ACTIVE' AND t.dispatch_enabled = 1 THEN coalesce(c.open_leaf_nodes, 0) ELSE 0 END AS open_nodes,
        coalesce(c.leased_nodes, 0) AS leased_nodes,
        coalesce(c.verified_leaves, 0) AS verified_leaves,
        coalesce(c.total_leaves, 0) AS total_leaves,
        coalesce(c.needs_replan_nodes, 0) AS needs_replan_nodes,
        coalesce(c.paused_count, 0) AS paused_count
    FROM matched_tasks t
    LEFT JOIN counts c USING(task_id)
), dispatches AS (
    SELECT n.task_id, max(d.created_at) AS latest
    FROM dispatch_events d
    JOIN nodes n USING(node_id)
    JOIN matched_tasks mt USING(task_id)
    GROUP BY n.task_id
), proposals AS (
    SELECT rp.task_id, max(rp.created_at) AS latest, count(*) FILTER (WHERE rp.status = 'PENDING') AS pending
    FROM replan_proposals rp
    JOIN matched_tasks mt USING(task_id)
    GROUP BY rp.task_id
)
SELECT listed.*, coalesce(proposals.pending, 0) AS pending_replan_proposals,
    greatest(notes.latest, sessions.latest, dispatches.latest, proposals.latest, jobs.latest) AS recent_activity_at
FROM listed
LEFT JOIN LATERAL (
    SELECT tn.created_at AS latest FROM task_notes tn WHERE tn.task_id = listed.task_id ORDER BY tn.created_at DESC LIMIT 1
) notes ON TRUE
LEFT JOIN LATERAL (
    SELECT cs.last_activity_at AS latest FROM contribution_sessions cs WHERE cs.task_id = listed.task_id ORDER BY cs.last_activity_at DESC LIMIT 1
) sessions ON TRUE
LEFT JOIN dispatches USING(task_id)
LEFT JOIN proposals USING(task_id)
LEFT JOIN LATERAL (
    SELECT j.updated_at AS latest FROM external_verification_jobs j WHERE j.task_id = listed.task_id ORDER BY j.updated_at DESC LIMIT 1
) jobs ON TRUE
ORDER BY
    CASE WHEN $12 = 1 THEN listed.leased_nodes END ASC,
    CASE WHEN $12 = 2 THEN listed.leased_nodes END DESC,
    listed.task_id ASC"
);

const CATALOG_PILL_COUNTS: &str = concat!(
    "WITH node_flags AS (
    SELECT an.task_id,
           bool_or(an.status = 'NEEDS_REPLAN') AS has_replan
    FROM nodes an
    WHERE an.status != 'PRUNED'
      AND (an.status = 'NEEDS_REPLAN'
           OR (an.dispatch_paused = 1 AND an.status IN ('OPEN', 'LEASED')
               AND (",
    crate::repo::rows::visible_node_status!("an", "an.lease_expires_at <= $2"),
    ") <> 'STAGED'))
    GROUP BY an.task_id
), pending_props AS (
    SELECT DISTINCT rp.task_id
    FROM replan_proposals rp
    WHERE rp.status = 'PENDING'
)
SELECT
    count(*) AS total_all,
    count(*) FILTER (WHERE t.status = 'ACTIVE') AS active_cnt,
    count(*) FILTER (WHERE t.status = 'MERGED') AS merged_cnt,
    count(*) FILTER (WHERE t.status = 'MERGE_FAILED') AS merge_failed_cnt,
    count(*) FILTER (WHERE t.status = 'ARCHIVED') AS archived_cnt,
    count(*) FILTER (WHERE coalesce(nf.has_replan, false)) AS needs_replan_cnt,
    count(*) FILTER (WHERE pp.task_id IS NOT NULL) AS pending_proposals_cnt,
    count(*) FILTER (WHERE t.dispatch_enabled = 0 OR nf.task_id IS NOT NULL) AS attention_cnt
FROM tasks t
LEFT JOIN node_flags nf USING(task_id)
LEFT JOIN pending_props pp USING(task_id)
WHERE ",
    planner_scope!()
);

// Only the four static visibility combinations are possible. Keep user-supplied
// values (the managed member) bound as parameters.
pub(super) fn pill_counts_sql(filter: &pm_domain::TaskListFilter) -> String {
    let mut sql = CATALOG_PILL_COUNTS.to_owned();
    if !filter.include_archived {
        sql.push_str(concat!(" AND ", unarchived!()));
    }
    if !filter.include_internal {
        sql.push_str(concat!(" AND ", external!()));
    }
    sql
}

pub(super) const SUMMARIES_WITHOUT_ACTIVITY: &str = concat!(
    "WITH expired_leases AS MATERIALIZED (
    SELECT node_id
    FROM nodes
    WHERE status = 'LEASED' AND lease_expires_at <= $5
), matched_tasks AS MATERIALIZED (
    SELECT t.task_id, t.module_name, t.status, t.backend, t.owner_planner, t.co_planners,
        t.parent_task_id, t.catalogue_archived, t.priority, t.tags, t.dispatch_enabled, t.pause_reason
    FROM tasks t
",
    catalog_scope!(),
    "
), active AS MATERIALIZED (
    SELECT n.task_id, n.node_id, n.parent_node_id, n.dispatch_paused,
        ", crate::repo::rows::visible_node_status!("n", "e.node_id IS NOT NULL"), " AS status
    FROM nodes n
    JOIN matched_tasks mt ON mt.task_id = n.task_id
    LEFT JOIN expired_leases e ON e.node_id = n.node_id
    WHERE n.status != 'PRUNED'
), parents AS (
    SELECT task_id, parent_node_id FROM active WHERE parent_node_id IS NOT NULL
    UNION
    SELECT edge.task_id, edge.parent_id FROM node_edges edge
    JOIN active child ON child.task_id = edge.task_id AND child.node_id = edge.child_id
), counts AS (
    SELECT n.task_id,
        count(*) FILTER (WHERE n.status = 'OPEN' AND n.dispatch_paused = 0 AND p.parent_node_id IS NULL) AS open_leaf_nodes,
        count(*) FILTER (WHERE n.status = 'LEASED') AS leased_nodes,
        count(*) FILTER (WHERE n.status = 'VERIFIED' AND p.parent_node_id IS NULL) AS verified_leaves,
        count(n.node_id) FILTER (WHERE p.parent_node_id IS NULL) AS total_leaves,
        count(*) FILTER (WHERE n.status = 'NEEDS_REPLAN') AS needs_replan_nodes,
        count(*) FILTER (WHERE n.dispatch_paused = 1 AND n.status IN ('OPEN','LEASED','NEEDS_REPLAN')) AS paused_count
    FROM active n
    LEFT JOIN parents p ON p.task_id = n.task_id AND p.parent_node_id = n.node_id
    GROUP BY n.task_id
), proposals AS (
    SELECT rp.task_id, count(*) AS pending
    FROM replan_proposals rp
    JOIN matched_tasks mt USING(task_id)
    WHERE rp.status = 'PENDING'
    GROUP BY rp.task_id
)
SELECT t.task_id, t.module_name, t.status, t.backend, t.owner_planner, t.co_planners,
    t.parent_task_id, t.catalogue_archived, t.priority, t.tags, t.dispatch_enabled, t.pause_reason,
    CASE WHEN t.status = 'ACTIVE' AND t.dispatch_enabled = 1 THEN coalesce(c.open_leaf_nodes, 0) ELSE 0 END AS open_nodes,
    coalesce(c.leased_nodes, 0) AS leased_nodes,
    coalesce(c.verified_leaves, 0) AS verified_leaves,
    coalesce(c.total_leaves, 0) AS total_leaves,
    coalesce(c.needs_replan_nodes, 0) AS needs_replan_nodes,
    coalesce(c.paused_count, 0) AS paused_count,
    coalesce(proposals.pending, 0) AS pending_replan_proposals,
    NULL::double precision AS recent_activity_at
FROM matched_tasks t
LEFT JOIN counts c USING(task_id)
LEFT JOIN proposals USING(task_id)
ORDER BY t.task_id"
);

pub(super) const RECENT_ACTIVITY_FOR_TASKS: &str = "
WITH target_tasks AS (
    SELECT unnest($1::text[]) AS task_id
), dispatches AS (
    SELECT n.task_id, max(d.created_at) AS latest
    FROM dispatch_events d
    JOIN nodes n USING(node_id)
    JOIN target_tasks mt USING(task_id)
    GROUP BY n.task_id
), proposals AS (
    SELECT rp.task_id, max(rp.created_at) AS latest
    FROM replan_proposals rp
    JOIN target_tasks mt USING(task_id)
    GROUP BY rp.task_id
)
SELECT t.task_id,
    greatest(notes.latest, sessions.latest, dispatches.latest, proposals.latest, jobs.latest) AS recent_activity_at
FROM target_tasks t
LEFT JOIN LATERAL (
    SELECT tn.created_at AS latest FROM task_notes tn WHERE tn.task_id = t.task_id ORDER BY tn.created_at DESC LIMIT 1
) notes ON TRUE
LEFT JOIN LATERAL (
    SELECT cs.last_activity_at AS latest FROM contribution_sessions cs WHERE cs.task_id = t.task_id ORDER BY cs.last_activity_at DESC LIMIT 1
) sessions ON TRUE
LEFT JOIN dispatches USING(task_id)
LEFT JOIN proposals USING(task_id)
LEFT JOIN LATERAL (
    SELECT j.updated_at AS latest FROM external_verification_jobs j WHERE j.task_id = t.task_id ORDER BY j.updated_at DESC LIMIT 1
) jobs ON TRUE";
