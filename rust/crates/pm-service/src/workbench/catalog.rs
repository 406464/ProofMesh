use super::*;
use pm_data::TaskCatalogueRows;
use pm_domain::{CatalogQuery, CatalogSort};

fn scope(auth: &AuthContext, flags: TaskQuery) -> Result<TaskListFilter, DomainError> {
    auth.authorize(ReadRoute::Tasks)?;
    if flags.managed_only && !auth.planner() {
        return Err(DomainError::Forbidden("planner role required".into()));
    }
    Ok(TaskListFilter {
        include_internal: flags.scope.include_internal,
        include_archived: flags.scope.include_archived,
        managed_member: if flags.managed_only && !auth.roles.contains("admin") {
            auth.member_id.clone()
        } else {
            None
        },
    })
}

fn matches(entry: &TaskCatalogueEntry, query: &CatalogQuery) -> bool {
    let t = &entry.task;
    if !t.listed(query.flags.scope)
        || (query.leased && t.leased_nodes == 0)
        || (query.attention
            && t.needs_replan_nodes == 0
            && t.paused_count == 0
            && t.dispatch_enabled)
    {
        return false;
    }
    let status = match query.status.as_deref() {
        Some("NEEDS_REPLAN") => t.needs_replan_nodes > 0,
        Some("PENDING_PROPOSALS") => t.pending_replan_proposals > 0,
        Some(status) => status == t.status,
        None => true,
    };
    if !status || query.q.is_empty() {
        return status;
    }
    // Match TaskDirectory's literal substring search, including computed tags.
    let mut fields = vec![
        t.task_id.as_str(),
        &t.module_name,
        t.owner_planner.as_deref().unwrap_or_default(),
    ];
    fields.extend(
        t.tags
            .iter()
            .chain(&entry.solvability_tags)
            .map(String::as_str),
    );
    fields.join(" ").to_lowercase().contains(&query.q)
}

impl<R: TaskRepository> WorkbenchService<R> {
    fn entries(
        &self,
        (tasks, nodes, failures): TaskCatalogueRows,
        ready_only: bool,
    ) -> impl Iterator<Item = TaskCatalogueEntry> + '_ {
        tasks.into_iter().filter_map(move |t| {
            let task_nodes = if t.open_nodes > 0 {
                nodes.get(&t.task_id).map(Vec::as_slice).unwrap_or(&[])
            } else {
                &[]
            };
            let history = failures.get(&t.task_id).map(Vec::as_slice).unwrap_or(&[]);
            let entry = summary(t, task_nodes, self.evidence.as_ref(), Some(history));
            (!ready_only || entry.solvability.ready_open_nodes > 0).then_some(entry)
        })
    }

    pub async fn list_tasks(
        &self,
        auth: &AuthContext,
        now: f64,
        query: TaskQuery,
    ) -> Result<Vec<Value>, DomainError> {
        let filter = scope(auth, query)?;
        let rows = self
            .repo
            .task_catalogue(now, &filter)
            .await
            .map_err(DataError::into_domain)?;
        Ok(self
            .entries(rows, query.ready_only)
            .filter(|entry| entry.task.listed(query.scope))
            .map(|entry| json!(entry))
            .collect())
    }

    pub async fn task_catalog(
        &self,
        auth: &AuthContext,
        now: f64,
        query: CatalogQuery,
    ) -> Result<Value, DomainError> {
        let filter = scope(auth, query.flags)?;
        let offset = query.offset();
        let limit = i64::from(query.limit);
        // Topic classification uses the domain's desk/module/tag precedence.
        // Like readiness and computed search tags, it must run before paging.
        let sql_pushdown =
            !query.flags.ready_only && query.q.is_empty() && query.flags.scope.topic.is_none();
        let (items, total, pill_counts) = if sql_pushdown {
            let (rows, total, counts) = self
                .repo
                .task_catalogue_filtered_page(now, &filter, &query)
                .await
                .map_err(DataError::into_domain)?;
            (self.entries(rows, false).collect::<Vec<_>>(), total, counts)
        } else {
            let (mut rows, mut counts) = self
                .repo
                .task_catalogue_for_search(now, &filter)
                .await
                .map_err(DataError::into_domain)?;
            if query.flags.scope.topic.is_some() {
                rows.0.retain(|task| task.listed(query.flags.scope));
                counts = Some(pm_data::compute_pill_counts(&rows.0));
            }
            let mut entries: Vec<_> = self
                .entries(rows, query.flags.ready_only)
                .filter(|entry| matches(entry, &query))
                .collect();
            match query.sort {
                CatalogSort::Recent => (),
                // Stable sort retains task_id as the final tie-breaker.
                CatalogSort::LeasedAsc => entries.sort_by_key(|e| e.task.leased_nodes),
                CatalogSort::LeasedDesc => {
                    entries.sort_by_key(|e| std::cmp::Reverse(e.task.leased_nodes))
                }
            }
            let total = entries.len() as i64;
            let mut page_entries: Vec<_> = entries
                .into_iter()
                .skip(offset as usize)
                .take(limit as usize)
                .collect();
            let mut page_tasks: Vec<_> = page_entries.iter().map(|e| e.task.clone()).collect();
            self.repo
                .populate_recent_activity(&mut page_tasks)
                .await
                .map_err(DataError::into_domain)?;
            for (entry, hydrated) in page_entries.iter_mut().zip(page_tasks) {
                entry.task.recent_activity_at = hydrated.recent_activity_at;
            }
            (page_entries, total, counts)
        };
        let mut response = json!({
            "items": items,
            "page": query.page,
            "limit": query.limit,
            "total": total,
            "has_more": offset + limit < total,
        });
        if let Some(c) = pill_counts {
            response["status_counts"] = json!({
                "ALL": c.all,
                "ACTIVE": c.active,
                "NEEDS_REPLAN": c.needs_replan,
                "PENDING_PROPOSALS": c.pending_proposals,
                "MERGED": c.merged,
                "MERGE_FAILED": c.merge_failed,
                "ARCHIVED": c.archived,
            });
            response["attention_count"] = json!(c.attention);
        }
        Ok(response)
    }

    /// MCP offsets need not align to the REST catalogue's page boundaries.
    pub(crate) async fn task_discovery_page(
        &self,
        auth: &AuthContext,
        now: f64,
        flags: TaskQuery,
        offset: i64,
        limit: i64,
        required_tags: &[String],
    ) -> Result<(Vec<TaskCatalogueEntry>, i64), DomainError> {
        let filter = scope(auth, flags)?;
        if !flags.ready_only && required_tags.is_empty() {
            let (rows, total) = self
                .repo
                .task_catalogue_page(now, &filter, None, offset, limit)
                .await
                .map_err(DataError::into_domain)?;
            return Ok((self.entries(rows, false).collect(), total));
        }

        // Evaluate live readiness and tags before paging. MCP summaries do not
        // expose recent activity, so avoid hydrating it for the whole catalogue.
        let (rows, _) = self
            .repo
            .task_catalogue_for_search(now, &filter)
            .await
            .map_err(DataError::into_domain)?;
        let mut page = Vec::new();
        let mut total = 0;
        for entry in self.entries(rows, flags.ready_only) {
            if required_tags
                .iter()
                .all(|tag| entry.task.tags.contains(tag))
            {
                if total >= offset && total < offset + limit {
                    page.push(entry);
                }
                total += 1;
            }
        }
        Ok((page, total))
    }
}
