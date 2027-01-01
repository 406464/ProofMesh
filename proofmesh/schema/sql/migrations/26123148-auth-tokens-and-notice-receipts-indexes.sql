-- Case-insensitive member lookup indexes for personal token management and
-- prover slot queries (GET /api/me/tokens, GET /api/me/agents, manage_github).
CREATE INDEX IF NOT EXISTS member_tokens_member_lower_created
    ON member_tokens (lower(member_id), created_at DESC, token_id);

CREATE INDEX IF NOT EXISTS prover_instances_member_lower_slot
    ON prover_instances (lower(member_id), slot);

-- Eliminate sequential scans on global_receipts during unread notice checks
-- (GET /api/notices and MCP worker_broadcasts).
CREATE INDEX IF NOT EXISTS global_receipts_member_ack
    ON global_receipts (member, notice_id)
    WHERE acknowledged_at IS NOT NULL;

-- Accelerate single-node failure history pagination without scanning all versions.
CREATE INDEX IF NOT EXISTS negative_cache_node_id_desc
    ON negative_cache (node_id, id DESC);

-- Avoid in-memory sorts on GET /api/tasks/{id}/proposals with or without status filter.
CREATE INDEX IF NOT EXISTS replan_proposals_task_order
    ON replan_proposals (task_id, created_at DESC, seq DESC);

CREATE INDEX IF NOT EXISTS replan_proposals_task_status_order
    ON replan_proposals (task_id, status, created_at DESC, seq DESC);
