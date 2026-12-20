CREATE TABLE IF NOT EXISTS personal_access_tokens (
    token_id TEXT PRIMARY KEY, token_hash TEXT NOT NULL UNIQUE, token_hint TEXT NOT NULL,
    member_id TEXT NOT NULL REFERENCES github_members(member_id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('member', 'maintainer', 'admin')),
    created_at DOUBLE PRECISION NOT NULL, revoked_at DOUBLE PRECISION, last_used_at DOUBLE PRECISION
);
CREATE INDEX IF NOT EXISTS personal_access_tokens_member ON personal_access_tokens(member_id, revoked_at);
