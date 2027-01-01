-- Create full index on (node_id, agent_id, updated_at DESC) without colliding with partial index ext_verif_jobs_node_agent_updated in 26123147.
CREATE INDEX IF NOT EXISTS ext_verif_jobs_node_agent_updated_all
    ON external_verification_jobs (node_id, agent_id, updated_at DESC);
