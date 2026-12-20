CREATE TABLE IF NOT EXISTS github_members (
    github_id BIGINT PRIMARY KEY, login TEXT NOT NULL, member_id TEXT NOT NULL UNIQUE,
    roles TEXT NOT NULL, joined_at DOUBLE PRECISION NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS github_members_member_lower ON github_members (LOWER(member_id));
