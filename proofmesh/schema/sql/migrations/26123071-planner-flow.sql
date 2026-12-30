-- Tasks did not record creation time before this migration. Keep those rows
-- uncharged, rather than treating the entire catalogue as newly created.
ALTER TABLE tasks ADD COLUMN created_at DOUBLE PRECISION;
ALTER TABLE tasks ALTER COLUMN created_at SET DEFAULT extract(epoch FROM clock_timestamp());
ALTER TABLE tasks ADD COLUMN planner_charged_to TEXT;
CREATE INDEX tasks_owner_created ON tasks(owner_planner, created_at DESC);
CREATE INDEX tasks_quota_window ON tasks(planner_charged_to, created_at DESC)
    WHERE planner_charged_to IS NOT NULL;

CREATE TABLE member_planner_profiles (
    member_id TEXT PRIMARY KEY REFERENCES github_members(member_id),
    audit_status TEXT NOT NULL DEFAULT 'none'
        CHECK (audit_status IN ('none','provisional','approved','revoked')),
    profile_version BIGINT NOT NULL DEFAULT 1 CHECK (profile_version > 0),
    was_prover BOOLEAN NOT NULL DEFAULT FALSE,
    applied_at DOUBLE PRECISION,
    reviewed_at DOUBLE PRECISION,
    reviewed_by TEXT,
    review_note TEXT,
    hourly_task_limit INTEGER CHECK (hourly_task_limit BETWEEN 0 AND 1000000),
    cooldown_until DOUBLE PRECISION,
    updated_at DOUBLE PRECISION NOT NULL
);
CREATE UNIQUE INDEX planner_profiles_member_lower ON member_planner_profiles(lower(member_id));
CREATE INDEX planner_review_queue ON member_planner_profiles(applied_at, member_id)
    WHERE audit_status = 'provisional';

CREATE TABLE member_planner_audit (
    audit_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    member_id TEXT NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    detail JSONB NOT NULL,
    created_at DOUBLE PRECISION NOT NULL
);

CREATE TABLE member_feedback_tickets (
    ticket_id TEXT PRIMARY KEY DEFAULT gen_random_uuid()::text,
    member_id TEXT NOT NULL REFERENCES github_members(member_id),
    category TEXT NOT NULL CHECK (category IN ('quota_increase','planner_appeal','planner_help','general')),
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','approved','rejected','resolved')),
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    requested_hourly_limit INTEGER CHECK (requested_hourly_limit BETWEEN 1 AND 1000000),
    granted_hourly_limit INTEGER CHECK (granted_hourly_limit BETWEEN 0 AND 1000000),
    admin_reply TEXT,
    handled_by TEXT,
    created_at DOUBLE PRECISION NOT NULL,
    updated_at DOUBLE PRECISION NOT NULL,
    handled_at DOUBLE PRECISION,
    CHECK (granted_hourly_limit IS NULL OR (status='approved' AND category='quota_increase'))
);
CREATE INDEX feedback_member_created ON member_feedback_tickets(member_id, created_at DESC);
CREATE INDEX feedback_status_created ON member_feedback_tickets(status, created_at DESC);
