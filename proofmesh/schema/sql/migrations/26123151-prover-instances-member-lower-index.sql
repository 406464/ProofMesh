-- Speed up case-insensitive member slot lookups on prover_instances
-- (GET /api/me/agents every 15s, POST /api/me/agents, attach, and revoke)
-- while preserving HOT updates on prover_instances.last_seen_at.
CREATE INDEX IF NOT EXISTS prover_instances_member_lower_slot
    ON prover_instances (LOWER(member_id), slot);
