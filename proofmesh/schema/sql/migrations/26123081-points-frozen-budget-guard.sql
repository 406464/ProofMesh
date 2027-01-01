-- Distinguish a never-enrolled task (a direct proof retains its quote)
-- from an incomplete historical enrollment. Neither a changed live root
-- nor an event payload is an authoritative replacement for a missing cap.
-- A planner can freeze a cap before there is a payee or a single claim.
-- Keep a receipt of enrollment independent of the mutable graph and cap.
CREATE TABLE points_budget_enrollments (task_id TEXT PRIMARY KEY);
INSERT INTO points_budget_enrollments SELECT task_id FROM points_root_budgets;

CREATE INDEX points_frozen_owner_task ON points_decomposition_evidence(task_id)
    WHERE split_member_id IS NOT NULL;
CREATE INDEX points_frozen_event_task ON points_claim_outbox(task_id)
    WHERE extra_evidence ? 'root_budget_difficulty';

CREATE FUNCTION points_frozen_difficulty(tid TEXT) RETURNS TEXT LANGUAGE plpgsql AS $$
DECLARE
    frozen TEXT;
BEGIN
    SELECT difficulty INTO frozen FROM points_root_budgets
    WHERE task_id=tid FOR SHARE;
    IF FOUND THEN RETURN frozen; END IF;
    IF EXISTS (SELECT FROM points_budget_enrollments WHERE task_id=tid) OR EXISTS (
        SELECT 1 FROM points_decomposition_evidence
        WHERE task_id=tid AND split_member_id IS NOT NULL
    ) OR EXISTS (
        SELECT 1 FROM points_claim_outbox
        WHERE task_id=tid AND extra_evidence ? 'root_budget_difficulty'
    ) THEN
        RAISE EXCEPTION 'Points frozen root budget missing; reconcile before retrying'
            USING ERRCODE='PM001';
    END IF;
    RETURN NULL;
END $$;

CREATE OR REPLACE FUNCTION points_invalidate_split(
    tid TEXT, nid TEXT, ver INTEGER, reason TEXT
) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    owner_id TEXT;
    frozen_difficulty TEXT;
BEGIN
    IF reason IS NULL OR reason NOT IN ('REPLAN','TAUTOLOGICAL_SPLIT') THEN
        RAISE EXCEPTION 'unsupported split invalidation reason';
    END IF;
    -- Serialize concurrent confirmations and replans against the frozen owner.
    SELECT NULLIF(btrim(split_member_id),'') INTO owner_id
    FROM points_decomposition_evidence
    WHERE parent_node_id=nid AND parent_version=ver AND task_id=tid FOR UPDATE;
    IF owner_id IS NULL THEN RETURN; END IF;
    IF EXISTS (
        SELECT 1 FROM points_claim_outbox
        WHERE claim_type='SPLIT_INVALIDATED' AND task_id=tid AND node_id=nid AND node_version=ver
          AND member_id<>owner_id
    ) THEN
        RAISE EXCEPTION 'split owner differs from prior invalidation';
    END IF;
    IF reason='REPLAN' AND EXISTS (
        SELECT 1 FROM points_claim_outbox
        WHERE claim_type='SPLIT_INVALIDATED' AND task_id=tid AND node_id=nid AND node_version=ver
          AND event_phase='TAUTOLOGICAL_SPLIT'
    ) THEN RETURN; END IF;
    frozen_difficulty := points_frozen_difficulty(tid);
    INSERT INTO points_claim_outbox(
        claim_type, task_id, node_id, node_version, member_id, difficulty, settled_at,
        extra_evidence, wire_key_version
    ) VALUES (
        'SPLIT_INVALIDATED', tid, nid, ver, owner_id, 'normal',
        extract(epoch FROM clock_timestamp()),
        jsonb_build_object('reason', reason, 'root_budget_difficulty', frozen_difficulty), 3
    ) ON CONFLICT ON CONSTRAINT points_outbox_event_identity DO NOTHING;
END $$;
