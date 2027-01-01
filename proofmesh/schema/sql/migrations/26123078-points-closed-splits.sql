-- Freeze ownership separately from the mutable contributor display field.
ALTER TABLE points_decomposition_evidence
    ADD COLUMN split_member_id TEXT;

ALTER TABLE points_claim_outbox
    DROP CONSTRAINT points_claim_outbox_claim_type_check,
    ADD CONSTRAINT points_claim_outbox_claim_type_check
        CHECK (claim_type IN ('PROOF_SOLVED', 'DECOMP_ACCEPTED', 'SPLIT_INVALIDATED'));

-- One lifetime count per user, monotonically advanced by authenticated replies.
CREATE TABLE points_split_penalties (
    member_id TEXT PRIMARY KEY,
    low_quality_split_penalty BIGINT NOT NULL CHECK (low_quality_split_penalty >= 0)
);

-- A single incident may be observed in both stores. Do not add the counters.
CREATE VIEW points_split_risk AS
SELECT member_id, max(low_quality_split_penalty) AS low_quality_split_penalty
FROM (
    SELECT lower(member_id) AS member_id, count(*) AS low_quality_split_penalty
    FROM points_claim_outbox WHERE claim_type = 'SPLIT_INVALIDATED'
    GROUP BY lower(member_id)
    UNION ALL
    SELECT member_id, low_quality_split_penalty FROM points_split_penalties
) risk GROUP BY member_id;

-- Opt in only after draining legacy events and installing the new consumer.
CREATE TABLE points_subtree_policy (
    singleton BOOLEAN PRIMARY KEY CHECK (singleton),
    enabled BOOLEAN NOT NULL DEFAULT FALSE
);
INSERT INTO points_subtree_policy (singleton) VALUES (TRUE);

-- A replan can change the live root's difficulty. Delivery retries must
-- never allow the first event to arrive to choose a new, larger budget.
CREATE TABLE points_root_budgets (
    task_id TEXT PRIMARY KEY,
    difficulty TEXT NOT NULL CHECK (difficulty IN ('chore', 'normal', 'hard'))
);

CREATE INDEX points_claim_pending_order ON points_claim_outbox(task_id, event_id)
    WHERE delivered_at IS NULL;

-- Risk reports await review and must never be backfilled as confirmations.
-- Only new microservice splits carry a frozen owner.
CREATE FUNCTION points_invalidate_split(
    tid TEXT, nid TEXT, ver INTEGER, reason TEXT
) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    owner_id TEXT;
    frozen_difficulty TEXT;
BEGIN
    IF reason IS NULL OR reason NOT IN ('REPLAN','TAUTOLOGICAL_SPLIT') THEN
        RAISE EXCEPTION 'unsupported split invalidation reason';
    END IF;
    -- Frozen ownership proves enrollment. Disabling new enrollment cannot
    -- cancel reversals for an already-paid generation.
    SELECT NULLIF(btrim(split_member_id),'') INTO owner_id
    FROM points_decomposition_evidence
    WHERE parent_node_id=nid AND parent_version=ver AND task_id=tid;
    IF owner_id IS NULL THEN RETURN; END IF;
    SELECT difficulty INTO STRICT frozen_difficulty
    FROM points_root_budgets WHERE task_id=tid;
    INSERT INTO points_claim_outbox(
        claim_type, task_id, node_id, node_version, member_id, difficulty, settled_at, extra_evidence
    ) VALUES (
        'SPLIT_INVALIDATED', tid, nid, ver, owner_id, 'normal',
        extract(epoch FROM clock_timestamp()),
        jsonb_build_object('reason', reason, 'root_budget_difficulty', frozen_difficulty)
    ) ON CONFLICT (claim_type, task_id, node_id, node_version, source_leaf) DO NOTHING;
END $$;
