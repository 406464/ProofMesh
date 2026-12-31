-- Partial and covering indexes for pushed-down /api/tasks?view=catalog
-- filters (attention=1, status=NEEDS_REPLAN, status pills) without
-- touching lease_expires_at (preserving HOT lease renewals).
CREATE INDEX IF NOT EXISTS nodes_attention_by_task
    ON nodes (task_id, status)
    WHERE status != 'PRUNED'
      AND (status = 'NEEDS_REPLAN'
           OR (dispatch_paused = 1 AND status IN ('OPEN', 'LEASED', 'NEEDS_REPLAN')));

CREATE INDEX IF NOT EXISTS tasks_status_dispatch
    ON tasks (status, dispatch_enabled, task_id);
