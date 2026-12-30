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

-- Request invalidation by split identity, even if the original decision is in
-- flight. The service tombstones that exact generation and reverses any grant.
CREATE FUNCTION points_invalidate_split(
    tid TEXT, nid TEXT, ver INTEGER, reason TEXT, observed_owner TEXT
) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    owner_id TEXT;
    remote_event BOOLEAN;
BEGIN
    SELECT COALESCE(e.split_member_id, o.member_id), TRUE INTO owner_id, remote_event
    FROM points_decomposition_evidence e
    LEFT JOIN points_claim_outbox o
      ON o.claim_type='DECOMP_ACCEPTED' AND o.task_id=e.task_id
     AND o.node_id=e.parent_node_id AND o.node_version=e.parent_version
     AND o.source_leaf=''
    WHERE e.parent_node_id=nid AND e.parent_version=ver AND e.task_id=tid;
    owner_id := COALESCE(NULLIF(btrim(owner_id), ''), NULLIF(btrim(observed_owner), ''));
    IF owner_id IS NULL THEN RETURN; END IF;
    INSERT INTO points_claim_outbox(
        claim_type, task_id, node_id, node_version, member_id, difficulty,
        settled_at, extra_evidence, delivered_at, decision
    ) VALUES (
        'SPLIT_INVALIDATED', tid, nid, ver, owner_id, 'normal',
        extract(epoch FROM clock_timestamp()), jsonb_build_object('reason', reason),
        CASE WHEN remote_event THEN NULL ELSE now() END,
        CASE WHEN remote_event THEN NULL ELSE '{"local_only":true}'::jsonb END
    ) ON CONFLICT (claim_type, task_id, node_id, node_version, source_leaf) DO NOTHING;
END $$;

-- Existing confirmed incidents can predate the upgrade. New reports call the
-- same function explicitly from the #1474 transaction, after confirmation only.
DO $$
BEGIN
    IF to_regclass(format('%I.split_risk_incidents', current_schema())) IS NOT NULL THEN
        PERFORM points_invalidate_split(
            task_id, parent_node_id, parent_version, 'TAUTOLOGICAL_SPLIT', splitter_member_id
        ) FROM split_risk_incidents;
    END IF;
END $$;

-- Legacy reads recompute scores. Freeze the risk factor once per successful
-- split generation, so a later incident cannot reprice unrelated past work.
-- Existing completed generations predate this policy and default to zero.
CREATE TABLE points_legacy_split_penalties (
    node_id TEXT NOT NULL,
    node_version INTEGER NOT NULL,
    low_quality_split_penalty BIGINT NOT NULL CHECK (low_quality_split_penalty >= 0),
    PRIMARY KEY (node_id, node_version)
);

CREATE FUNCTION points_freeze_legacy_penalties(tid TEXT) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO points_legacy_split_penalties(node_id, node_version, low_quality_split_penalty)
    SELECT n.node_id, n.version, COALESCE(r.low_quality_split_penalty, 0)
    FROM tasks t
    JOIN nodes n ON n.task_id=t.task_id
    LEFT JOIN points_split_risk r ON r.member_id=lower(btrim(split_part(n.contributor, ':', 1)))
    WHERE t.task_id=tid AND n.status='DECOMPOSED'
      AND t.status IN ('PREFLIGHT_PASSED', 'GOLDBACH_PROVED')
      AND (t.merged_source IS NOT NULL OR t.merged_manifest_json IS NOT NULL)
    ORDER BY n.node_id
    ON CONFLICT (node_id, node_version) DO NOTHING;
END $$;
