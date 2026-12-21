-- Migration 0021 (#876): move verifier_workers.active_jobs slot release from triggers
-- into explicit Rust transaction SQL across all job completion, reclaim, and retire paths.
DROP TRIGGER IF EXISTS release_certificate_slot ON certificate_jobs;
DROP TRIGGER IF EXISTS remove_certificate_slot ON certificate_jobs;
DROP TRIGGER IF EXISTS release_verifier_slot ON verification_jobs;
DROP TRIGGER IF EXISTS release_build_slot ON module_build_jobs;
DROP FUNCTION IF EXISTS pm_trg_release_worker_slot();
