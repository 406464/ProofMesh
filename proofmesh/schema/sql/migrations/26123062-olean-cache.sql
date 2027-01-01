-- The task switch is a second gate: never widen older, more restrictive snapshots.
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS olean_access TEXT NOT NULL DEFAULT 'planners_only'
    CHECK (olean_access IN ('planners_only','active_claimers','project_members'));

CREATE TABLE IF NOT EXISTS olean_cache_snapshots (
    snapshot_id TEXT PRIMARY KEY,
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('task','project','base')),
    task_id TEXT REFERENCES tasks(task_id) ON DELETE CASCADE,
    project_id TEXT REFERENCES pm_projects(project_id) ON DELETE CASCADE,
    merge_version INTEGER NOT NULL CHECK (merge_version >= 0),
    toolchain TEXT NOT NULL,
    lake_manifest_sha256 TEXT NOT NULL CHECK (lake_manifest_sha256 ~ '^[0-9a-f]{64}$'),
    env_fingerprint_sha256 TEXT NOT NULL CHECK (env_fingerprint_sha256 ~ '^[0-9a-f]{64}$'),
    slice TEXT NOT NULL CHECK (slice IN ('base','allowlist','frozen-ancestors')),
    module_count INTEGER NOT NULL CHECK (module_count > 0),
    total_bytes BIGINT NOT NULL CHECK (total_bytes > 0),
    visibility TEXT NOT NULL CHECK (visibility IN ('public','private')),
    access_policy TEXT NOT NULL CHECK (access_policy IN ('planners_only','active_claimers','project_members')),
    github_repo TEXT NOT NULL,
    release_tag TEXT NOT NULL,
    assets JSONB NOT NULL CHECK (jsonb_typeof(assets)='array' AND jsonb_array_length(assets) BETWEEN 1 AND 64),
    created_by TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active','revoked')),
    CHECK ((scope_kind='task') = (task_id IS NOT NULL)),
    CHECK (scope_kind <> 'project' OR project_id IS NOT NULL),
    CHECK (scope_kind <> 'base' OR (project_id IS NULL AND slice='base')),
    CHECK ((scope_kind='base') = (visibility='public')),
    CHECK (access_policy <> 'active_claimers' OR task_id IS NOT NULL),
    CHECK (access_policy <> 'project_members' OR project_id IS NOT NULL)
);
CREATE INDEX IF NOT EXISTS olean_cache_task_idx ON olean_cache_snapshots(task_id, created_at DESC);
CREATE INDEX IF NOT EXISTS olean_cache_project_idx ON olean_cache_snapshots(project_id, created_at DESC);

-- One row per named member, shared by all replicas, credentials and snapshot IDs.
CREATE TABLE IF NOT EXISTS olean_cache_grant_quota (
    member_id TEXT PRIMARY KEY,
    window_hour BIGINT NOT NULL,
    tickets INTEGER NOT NULL CHECK (tickets > 0)
);
