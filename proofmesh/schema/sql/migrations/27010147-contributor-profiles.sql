-- Contributor opt-in is independent of score history and never implied by a claim.
-- Static roster members do not have a github_members row.
CREATE TABLE IF NOT EXISTS contributor_profiles (
    member_id TEXT PRIMARY KEY,
    github_id BIGINT REFERENCES github_members(github_id) ON DELETE CASCADE,
    display_name TEXT CHECK (char_length(display_name) BETWEEN 1 AND 40),
    bio TEXT CHECK (char_length(bio) BETWEEN 1 AND 160),
    profile_public BOOLEAN NOT NULL DEFAULT FALSE,
    show_rank BOOLEAN NOT NULL DEFAULT TRUE,
    show_trend BOOLEAN NOT NULL DEFAULT TRUE,
    featured_nodes JSONB NOT NULL DEFAULT '[]'::jsonb
        CHECK (jsonb_typeof(featured_nodes) = 'array' AND jsonb_array_length(featured_nodes) <= 6),
    updated_at DOUBLE PRECISION NOT NULL DEFAULT EXTRACT(EPOCH FROM clock_timestamp())
);
CREATE UNIQUE INDEX IF NOT EXISTS contributor_profiles_member_lower
    ON contributor_profiles (LOWER(member_id));

-- Index accepted contributions by the member portion of the agent identity.
CREATE INDEX IF NOT EXISTS nodes_profile_contributor
    ON nodes (split_part(contributor, ':', 1), task_id, node_id)
    WHERE status IN ('VERIFIED', 'DECOMPOSED') AND contributor IS NOT NULL;
