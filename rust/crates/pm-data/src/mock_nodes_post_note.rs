//! Mock `post_note` (#804): node ownership and per-task 500-note cap.
//! Extracted from `mock/nodes.rs` to keep the mock file within its cap.

use crate::mock::nodes::MockNodeWriteRepo;
use crate::DataError;
use pm_domain::*;

pub(super) fn post_note(
    repo: &MockNodeWriteRepo,
    req: &PostNoteRequest,
) -> Result<TaskNoteRecord, DataError> {
    repo.with_state(|state| {
        if !state.tasks.contains_key(&req.task_id) {
            return Err(DataError::NotFound(format!("task {}", req.task_id)));
        }
        if let Some(node_id) = req.node_id.as_deref() {
            if !state
                .nodes
                .get(node_id)
                .is_some_and(|n| n.task_id == req.task_id)
            {
                return Err(DataError::NotFound(format!(
                    "node {node_id} does not belong to task {}",
                    req.task_id
                )));
            }
        }
        let note_count = state
            .notes
            .iter()
            .filter(|n| n.task_id == req.task_id)
            .count();
        if note_count >= 500 {
            return Err(DataError::Conflict("task note limit reached (500)".into()));
        }
        state.next_note_id += 1;
        let rec = TaskNoteRecord {
            note_id: state.next_note_id,
            task_id: req.task_id.clone(),
            node_id: req.node_id.clone(),
            author_member: req.author_member.clone(),
            author_role: req.author_role.clone(),
            kind: req.kind.clone(),
            authority: req.authority.clone(),
            content: req.content.clone(),
            created_at: req.now,
        };
        state.notes.push(rec.clone());
        Ok(rec)
    })
}
