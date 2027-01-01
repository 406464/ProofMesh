-- Covering indexes for node-scoped and kind-scoped task notes queries
-- (NodeInspector GET /api/tasks/{id}/notes?node_id=...&limit=5 and MCP task_notes).
CREATE INDEX IF NOT EXISTS task_notes_task_node
    ON task_notes (task_id, node_id, note_id ASC)
    WHERE node_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS task_notes_task_kind
    ON task_notes (task_id, kind, note_id ASC);

-- HOT-safe covering indexes on nodes (strictly excluding lease_expires_at)
-- for task failure-history rollups and open-node scans on large proof trees.
CREATE INDEX IF NOT EXISTS nodes_id_version_by_task
    ON nodes (task_id, node_id, version);

CREATE INDEX IF NOT EXISTS nodes_open_all_by_task
    ON nodes (task_id, seq, node_id, version)
    WHERE status = 'OPEN';

CREATE INDEX IF NOT EXISTS nodes_leased_all_by_task
    ON nodes (task_id, seq, node_id, version, dispatch_paused)
    WHERE status = 'LEASED';

-- Partial and GIN indexes for v4 research project work, pending delivery,
-- and tag-filtered knowledge endpoints (/api/v4/projects/{id}/*).
CREATE INDEX IF NOT EXISTS pm_work_items_project_claimable
    ON pm_work_items (project_id, work_id)
    WHERE status IN ('OPEN', 'LEASED');

CREATE INDEX IF NOT EXISTS pm_deliveries_project_pending
    ON pm_deliveries (project_id, delivery_id)
    WHERE review_status = 'pending';

CREATE INDEX IF NOT EXISTS pm_knowledge_entries_tags_gin
    ON pm_knowledge_entries USING gin (tags);
