-- Keep lease_expires_at out of all nodes indexes so renewals remain HOT-eligible.

-- Cover task_tree::OVERVIEW active node summary and pruned count without scanning
-- the 60+ MB nodes heap on wide proof trees.
CREATE INDEX IF NOT EXISTS nodes_tree_overview_by_task
    ON nodes (task_id)
    INCLUDE (node_id, parent_node_id, version, status, dispatch_paused)
    WHERE status <> 'PRUNED';

CREATE INDEX IF NOT EXISTS nodes_pruned_by_task
    ON nodes (task_id)
    WHERE status = 'PRUNED';

-- Support status-filtered task tree pagination in (seq, node_id) order without
-- scanning tens of thousands of already-verified sibling rows.
CREATE INDEX IF NOT EXISTS nodes_active_task_status_page
    ON nodes (task_id, status, seq, node_id)
    WHERE status <> 'PRUNED';

CREATE INDEX IF NOT EXISTS nodes_paused_task_page
    ON nodes (task_id, seq, node_id)
    WHERE status <> 'PRUNED' AND dispatch_paused = 1;

-- Cover GET /api/tasks/{id}/credits aggregation over terminal attributed nodes.
CREATE INDEX IF NOT EXISTS nodes_credits_by_task
    ON nodes (task_id, status)
    INCLUDE (contributor, model_id, model_family, harness, harness_version)
    WHERE status IN ('VERIFIED', 'DECOMPOSED') AND contributor IS NOT NULL;

-- Eliminate N x full-table sequential scans of verifications during single-file
-- task merge loads (merge::load::NODES).
CREATE INDEX IF NOT EXISTS verifications_node_epoch_tier_run
    ON verifications (node_id, lease_epoch, tier, run_id DESC)
    WHERE backend = 'lean' AND ok = 1 AND guard_ok = 1
      AND compiler_checked = 1 AND counts_toward_job_outcome = 1;

-- Eliminate wide index scans on external_verification_jobs during lease renewal
-- submission status checks (SELECT_LATEST_SUBMISSION_ATTEMPT).
CREATE INDEX IF NOT EXISTS ext_verif_jobs_node_agent_updated
    ON external_verification_jobs (node_id, agent_id, updated_at DESC)
    WHERE operation NOT IN ('propose_replan', 'replan_node');
