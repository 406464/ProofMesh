-- First-proof escrow (#1476). No existing lease or receipt is rewritten.
ALTER TABLE nodes DROP CONSTRAINT nodes_status_check,
    ADD CONSTRAINT nodes_status_check CHECK (status IN
        ('OPEN','LEASED','VERIFYING','DECOMPOSED','VERIFIED','NEEDS_REPLAN','PRUNED','STAGED'));

-- Only live batches are kept here. The receipt, sessions and PRUNED children
-- remain available after rollback. The original imports predate glue assembly.
CREATE TABLE first_proof_batches (
    parent_node_id TEXT PRIMARY KEY REFERENCES nodes(node_id),
    parent_version INTEGER NOT NULL,
    parent_lease_epoch INTEGER NOT NULL,
    parent_imports TEXT NOT NULL,
    kept_node_id TEXT NOT NULL UNIQUE REFERENCES nodes(node_id),
    kept_lease_epoch INTEGER NOT NULL,
    member_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    expires_at DOUBLE PRECISION NOT NULL,
    child_ids TEXT[] NOT NULL,
    shared_ids TEXT[] NOT NULL,
    CHECK (kept_node_id = ANY(child_ids)),
    CHECK (parent_node_id <> kept_node_id)
);
CREATE INDEX first_proof_expiry ON first_proof_batches(expires_at);
