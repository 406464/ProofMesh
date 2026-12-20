-- Migration 0023 (#1016): stop-the-world identity cutover.
-- Keep GitHub web sessions, minimal membership, OAuth state and audit; replace
-- invite/legacy/device credentials with a single pmt_ personal access token table.
DROP TABLE IF EXISTS github_devices;
DROP TABLE IF EXISTS github_requests;
DROP TABLE IF EXISTS github_legacy_usage;
DROP TABLE IF EXISTS member_tokens;
DROP TABLE IF EXISTS invite_codes;
DROP TABLE IF EXISTS github_policy;
ALTER TABLE github_members DROP COLUMN IF EXISTS legacy_blocked;
UPDATE github_members
   SET roles = jsonb_build_array(
           CASE
               WHEN roles::jsonb ? 'admin' THEN 'admin'
               WHEN roles::jsonb ? 'planner' THEN 'maintainer'
               ELSE 'member'
           END
       )::text
 WHERE roles::jsonb <> '[]'::jsonb
   AND (jsonb_array_length(roles::jsonb) <> 1
        OR roles::jsonb ->> 0 NOT IN ('member', 'maintainer', 'admin'));
CREATE TABLE IF NOT EXISTS personal_access_tokens (
    token_id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    token_hint TEXT NOT NULL,
    member_id TEXT NOT NULL REFERENCES github_members(member_id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('member', 'maintainer', 'admin')),
    created_at DOUBLE PRECISION NOT NULL,
    revoked_at DOUBLE PRECISION,
    last_used_at DOUBLE PRECISION
);
CREATE INDEX IF NOT EXISTS personal_access_tokens_member
    ON personal_access_tokens(member_id, revoked_at);
