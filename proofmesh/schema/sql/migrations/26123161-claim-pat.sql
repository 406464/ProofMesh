-- Only the authenticated PAT record ID, never the bearer. Existing leases stay unattributed.
ALTER TABLE contribution_sessions ADD COLUMN IF NOT EXISTS claim_token_id TEXT;
