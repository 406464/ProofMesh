-- Freeze the proposed expiry at reservation time for crash recovery.
-- Replans and pre-upgrade jobs (already credited at reservation) leave it NULL.
ALTER TABLE external_verification_jobs
    ADD COLUMN IF NOT EXISTS lease_extension_until DOUBLE PRECISION;
