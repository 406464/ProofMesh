-- The attribution must survive contributor reassignment. It is not a score.
ALTER TABLE nodes ADD COLUMN IF NOT EXISTS split_author_member TEXT;

-- Keep votes independently of negative_cache (which is capped and evicted).
CREATE TABLE IF NOT EXISTS split_risk_votes (
    parent_node_id TEXT NOT NULL,
    parent_version INTEGER NOT NULL,
    reporter TEXT NOT NULL CHECK (reporter <> '' AND reporter = LOWER(reporter)),
    child_node_id TEXT NOT NULL,
    failure_id BIGINT NOT NULL,
    created_at DOUBLE PRECISION NOT NULL,
    PRIMARY KEY (parent_node_id, parent_version, reporter)
);
CREATE TABLE IF NOT EXISTS split_risk_incidents (
    parent_node_id TEXT NOT NULL,
    parent_version INTEGER NOT NULL,
    task_id TEXT NOT NULL,
    -- Historical nodes can lack a reliable author. Never blame the task owner.
    splitter_member_id TEXT,
    created_at DOUBLE PRECISION NOT NULL,
    PRIMARY KEY (parent_node_id, parent_version)
);
CREATE INDEX IF NOT EXISTS split_risk_by_member ON split_risk_incidents(LOWER(splitter_member_id));
CREATE OR REPLACE VIEW planner_split_risk AS
    SELECT LOWER(splitter_member_id) AS member_id, COUNT(*) AS low_quality_split_count
    FROM split_risk_incidents
    WHERE splitter_member_id IS NOT NULL
    GROUP BY LOWER(splitter_member_id);
