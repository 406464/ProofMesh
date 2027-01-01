-- Speed up per-node external verification job lookups (claim_node latest
-- submission attempt, replan preflight, and node-scoped settlement/retention)
-- and per-node submission receipt lookups without touching nodes.lease_expires_at.
CREATE INDEX IF NOT EXISTS ext_verif_jobs_node_agent_updated_all
    ON external_verification_jobs (node_id, agent_id, updated_at DESC);

CREATE INDEX IF NOT EXISTS submission_receipts_by_node_epoch
    ON submission_receipts (node_id, lease_epoch);
