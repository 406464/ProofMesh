-- Covering partial indexes for personal account solved-node pagination
-- (POST /auth/github/account github_activity), active/unverified graph
-- dependency scans, and dispatch queue skeleton-hole lookups.
-- None of these indexes touch lease_expires_at, preserving HOT-update
-- eligibility on lease renewals (0041/0043/0044 invariant).
CREATE INDEX IF NOT EXISTS nodes_verified_by_owner
    ON nodes (left(split_part(contributor, ':', 1), 64), task_id, node_id)
    WHERE status = 'VERIFIED';

CREATE INDEX IF NOT EXISTS nodes_unverified_scope
    ON nodes (task_id, node_id)
    INCLUDE (parent_node_id, depends_on)
    WHERE status NOT IN ('VERIFIED', 'PRUNED');

CREATE INDEX IF NOT EXISTS contrib_decomposed_by_task
    ON contribution_sessions (task_id, node_id, lease_epoch, session_id)
    INCLUDE (member_key, agent_id, model_id)
    WHERE outcome = 'DECOMPOSED';
