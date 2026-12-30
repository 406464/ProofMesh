-- Do not rewrite a v2 key while its delivery may already have succeeded.
-- A FULL receipt and an old acceptance, or two distinct invalidation reasons,
-- must coexist even for the very same node generation.
ALTER TABLE points_claim_outbox
    DROP CONSTRAINT points_claim_outbox_wire_key_version_check,
    ADD CONSTRAINT points_claim_outbox_wire_key_version_check CHECK (
        wire_key_version = 2 OR (wire_key_version = 3 AND source_leaf = '' AND
            ((claim_type = 'DECOMP_ACCEPTED' AND extra_evidence @> '{"merged":true}')
             OR (claim_type = 'SPLIT_INVALIDATED' AND
                 COALESCE(extra_evidence->>'reason','') IN ('REPLAN','TAUTOLOGICAL_SPLIT'))))
    ),
    ADD COLUMN event_phase TEXT GENERATED ALWAYS AS (
        CASE WHEN claim_type = 'SPLIT_INVALIDATED' THEN extra_evidence->>'reason'
             WHEN claim_type = 'DECOMP_ACCEPTED' AND extra_evidence @> '{"merged":true}' THEN 'FULL'
             ELSE '' END
    ) STORED NOT NULL;

-- 26123005 used a PostgreSQL-generated, potentially truncated constraint name.
DO $$
DECLARE old_name text;
BEGIN
    SELECT c.conname INTO STRICT old_name FROM pg_constraint c
    WHERE c.conrelid = 'points_claim_outbox'::regclass AND c.contype = 'u'
      AND (SELECT array_agg(a.attname::text ORDER BY k.ord)
           FROM unnest(c.conkey) WITH ORDINALITY AS k(num,ord)
           JOIN pg_attribute a ON a.attrelid=c.conrelid AND a.attnum=k.num)
        = ARRAY['claim_type','task_id','node_id','node_version','source_leaf'];
    EXECUTE format('ALTER TABLE points_claim_outbox DROP CONSTRAINT %I', old_name);
END $$;
ALTER TABLE points_claim_outbox ADD CONSTRAINT points_outbox_event_identity
    UNIQUE (claim_type, task_id, node_id, node_version, source_leaf, event_phase);

-- Historical high-water marks may include normal replans. Keep them for
-- reconciliation but seed the new projection only from confirmed incidents.
ALTER TABLE points_split_penalties
    RENAME COLUMN low_quality_split_penalty TO unclassified_count_v2;
ALTER TABLE points_split_penalties
    ALTER COLUMN unclassified_count_v2 SET DEFAULT 0,
    ADD COLUMN low_quality_split_penalty BIGINT NOT NULL DEFAULT 0 CHECK (low_quality_split_penalty >= 0);
CREATE OR REPLACE VIEW points_split_risk AS
SELECT member_id, max(low_quality_split_penalty) AS low_quality_split_penalty
FROM (
    SELECT lower(member_id) AS member_id, count(*) AS low_quality_split_penalty
    FROM points_claim_outbox
    WHERE claim_type = 'SPLIT_INVALIDATED' AND event_phase = 'TAUTOLOGICAL_SPLIT'
    GROUP BY lower(member_id)
    UNION ALL
    SELECT member_id, low_quality_split_penalty FROM points_split_penalties
    WHERE low_quality_split_penalty > 0
) risk GROUP BY member_id;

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
    SELECT difficulty INTO STRICT frozen_difficulty
    FROM points_root_budgets WHERE task_id=tid;
    INSERT INTO points_claim_outbox(
        claim_type, task_id, node_id, node_version, member_id, difficulty, settled_at,
        extra_evidence, wire_key_version
    ) VALUES (
        'SPLIT_INVALIDATED', tid, nid, ver, owner_id, 'normal',
        extract(epoch FROM clock_timestamp()),
        jsonb_build_object('reason', reason, 'root_budget_difficulty', frozen_difficulty), 3
    ) ON CONFLICT ON CONSTRAINT points_outbox_event_identity DO NOTHING;
END $$;
