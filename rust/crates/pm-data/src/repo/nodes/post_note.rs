//! `post_note` for the PostgreSQL node repository (#804): bounded per-task
//! note count, node ownership and a per-task advisory lock. Extracted from
//! `claim.rs` to keep that budgeted file within its architecture line cap.

use super::claim::{INSERT_TASK_NOTE, MAX_TASK_NOTES};
use crate::{DataError, PgRepositories};
use pm_domain::*;

pub(super) async fn post_note(
    repo: &PgRepositories,
    req: &PostNoteRequest,
) -> Result<TaskNoteRecord, DataError> {
    let mut tx = repo.pool.begin_read_write().await?;
    // Serialize note writers per task so the 500-row cap check and the insert
    // cannot race across concurrent post_note calls.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext(current_schema() || ':task_notes:' || $1))")
        .bind(&req.task_id)
        .execute(&mut *tx)
        .await?;
    let task_exists: Option<i32> = sqlx::query_scalar("SELECT 1 FROM tasks WHERE task_id = $1")
        .bind(&req.task_id)
        .fetch_optional(&mut *tx)
        .await?;
    if task_exists.is_none() {
        return Err(DataError::NotFound(format!("task {}", req.task_id)));
    }
    if let Some(node_id) = req.node_id.as_deref() {
        // ARCHITECTURE.md: node ownership is checked in the same write
        // transaction as the insert; a note cannot be attached to a node of
        // another task.
        let node_belongs: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM nodes WHERE node_id = $1 AND task_id = $2")
                .bind(node_id)
                .bind(&req.task_id)
                .fetch_optional(&mut *tx)
                .await?;
        if node_belongs.is_none() {
            return Err(DataError::NotFound(format!(
                "node {node_id} does not belong to task {}",
                req.task_id
            )));
        }
    }
    let note_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_notes WHERE task_id = $1")
        .bind(&req.task_id)
        .fetch_one(&mut *tx)
        .await?;
    if note_count >= MAX_TASK_NOTES {
        return Err(DataError::Conflict(format!(
            "task note limit reached ({MAX_TASK_NOTES})"
        )));
    }
    let note_id: i64 = sqlx::query_scalar(INSERT_TASK_NOTE)
        .bind(&req.task_id)
        .bind(&req.node_id)
        .bind(&req.author_member)
        .bind(&req.author_role)
        .bind(&req.kind)
        .bind(&req.authority)
        .bind(&req.content)
        .bind(req.now)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(TaskNoteRecord {
        note_id,
        task_id: req.task_id.clone(),
        node_id: req.node_id.clone(),
        author_member: req.author_member.clone(),
        author_role: req.author_role.clone(),
        kind: req.kind.clone(),
        authority: req.authority.clone(),
        content: req.content.clone(),
        created_at: req.now,
    })
}
