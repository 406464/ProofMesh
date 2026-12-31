-- Partial covering index for pending single-file and multi-file Lean task merges.
-- Out of 17k+ tasks in production, typically 0-2 rows have merge_version > 0;
-- this eliminates the 17k-row Parallel Seq Scan + worker fork on every single-file
-- merge poll (`merge::load::NEXT`) and Seq Scan on every multi-file merge poll
-- (`LIST_PENDING_MULTI_MERGE`).
CREATE INDEX IF NOT EXISTS tasks_pending_merge_candidates
    ON tasks (merge_mode, priority DESC, task_id ASC)
    WHERE backend = 'lean'
      AND status IN ('ACTIVE', 'MERGED')
      AND merge_version > 0;
