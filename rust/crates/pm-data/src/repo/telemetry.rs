use super::*;
use sqlx::Row;

pub(super) async fn notes(db: &mut PgConnection) -> Result<Vec<TaskNote>, DataError> {
    let rows = sqlx::query(
        "SELECT note_id, task_id, node_id, author_member, author_role, kind, authority,
                content, created_at FROM task_notes ORDER BY note_id DESC LIMIT 20",
    )
    .fetch_all(db)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(TaskNote {
                note_id: r.try_get("note_id")?,
                task_id: r.try_get("task_id")?,
                node_id: r.try_get("node_id")?,
                author_member: r.try_get("author_member")?,
                author_role: r.try_get("author_role")?,
                kind: r.try_get("kind")?,
                authority: r.try_get("authority")?,
                content: r.try_get("content")?,
                created_at: r.try_get("created_at")?,
            })
        })
        .collect()
}
