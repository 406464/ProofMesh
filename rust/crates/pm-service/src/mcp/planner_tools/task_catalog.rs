//! Bounded MCP task discovery. Never serialize the full catalogue or node bodies.
use super::{
    optional_bool, optional_i64, optional_str_list, reject_embedded_credentials, McpSession,
};
use crate::workbench::WorkbenchService;
use pm_data::TaskRepository;
use pm_domain::{CatalogQuery, DomainError};
use serde_json::{json, Value};

pub(super) async fn page<R: TaskRepository>(
    workbench: &WorkbenchService<R>,
    session: &McpSession,
    args: &Value,
    now: f64,
) -> Result<Value, DomainError> {
    let limit = optional_i64(args, "limit")?.unwrap_or(20);
    let offset = optional_i64(args, "offset")?.unwrap_or(0);
    if !(1..=100).contains(&limit) || !(0..=i64::from(u32::MAX)).contains(&offset) {
        return Err(DomainError::BadRequest(
            "tasks requires limit 1–100 and offset 0–4294967295".into(),
        ));
    }
    if args.get("task_id").is_some() || args.get("after_node_id").is_some() {
        return Err(DomainError::BadRequest(
            "use offset for tasks; task_id and after_node_id belong to open_nodes".into(),
        ));
    }
    let tags = optional_str_list(args, "required_tags")?;
    if tags.len() > 32 || tags.iter().any(|tag| tag.chars().count() > 512) {
        return Err(DomainError::BadRequest(
            "required_tags accepts at most 32 task tags of 512 characters each".into(),
        ));
    }
    reject_embedded_credentials(args)?;
    let mut query = CatalogQuery::parse(&[
        ("view".into(), "catalog".into()),
        ("limit".into(), limit.to_string()),
    ])?;
    query.flags.ready_only = optional_bool(args, "ready_only")?.unwrap_or(false);
    query.flags.managed_only = optional_bool(args, "managed_only")?.unwrap_or(false);
    let (entries, total) = workbench
        .task_discovery_page(&session.auth, now, query.flags, offset, limit, &tags)
        .await?;
    let items: Vec<_> = entries
        .into_iter()
        .map(|entry| {
            let task = entry.task;
            json!({
                "task_id": task.task_id, "module_name": task.module_name,
                "status": task.status, "tags": task.tags, "dispatch_enabled": task.dispatch_enabled,
                "catalogue_paused": entry.catalogue_paused, "open_nodes": task.open_nodes,
                "ready_open_nodes": entry.solvability.ready_open_nodes
            })
        })
        .collect();
    let next = offset + items.len() as i64;
    Ok(json!({
        "items": items, "total": total, "offset": offset, "limit": limit,
        "has_more": next < total, "next_offset": (next < total).then_some(next)
    }))
}
