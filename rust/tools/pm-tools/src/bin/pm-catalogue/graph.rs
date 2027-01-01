//! Reconstruct candidate dependencies without interpreting mathematical text.
use super::{Entry, Options, Result, Task};
mod index;
use index::Index;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

fn hole(t: &Task) -> bool {
    t.task_id.starts_with("task_")
        && t.tags.iter().any(|s| {
            matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "zuochai" | "goldbach-mainline-hole"
            )
        })
}

fn category(t: &Task, evidence: &str) -> &'static str {
    if t.archived || t.status == "ARCHIVED" {
        return "archived";
    }
    if matches!(
        t.task_id.as_str(),
        "T-smoke-20261222-verify" | "smokeEvenSum20261211Prod"
    ) {
        return "smoke";
    }
    if t.module_name.starts_with("Conjectures.PmWave.")
        || t.tags
            .iter()
            .any(|s| s.trim().eq_ignore_ascii_case("low-value-archived"))
    {
        return "low_value";
    }
    if t.status == "MERGE_FAILED"
        && matches!(
            t.task_id.as_str(),
            "L-erdos-p787" | "L-erdos-p837" | "L-erdos-p616"
        )
    {
        return "external_merge";
    }
    if t.status == "ACTIVE"
        && t.task_id.starts_with("L-")
        && t.pause_reason.as_deref() == Some("catalogue_paused")
        && !t.enabled
    {
        return "retired";
    }
    if hole(t) {
        if t.suspect {
            return "statement_review";
        }
        if matches!(evidence, "missing" | "conflict" | "ambiguous" | "orphan") {
            return "parent_review";
        }
        if t.open_root && t.nodes == 1 && !t.enabled {
            return "shell";
        }
        return "internal";
    }
    "ordinary"
}

type Entries = BTreeMap<String, Entry>;

fn may_retire(e: &Entry, entries: &Entries) -> bool {
    let t = &e.before;
    if !hole(t) {
        return false;
    }
    if e.category == "archived" {
        return true;
    }
    if t.busy || t.nodes != 1 {
        return false;
    }
    match t.status.as_str() {
        "ACTIVE" => t.open_root && !t.enabled,
        // A recovered edge is not enough. Require a pre-existing structured
        // link and a finished parent before hiding a verified temporary leaf.
        "PREFLIGHT_PASSED" if t.verified == 1 => t
            .parent_task_id
            .as_ref()
            .and_then(|id| entries.get(id))
            .is_some_and(|parent| {
                !parent.before.busy
                    && parent.before.verified > 0
                    && matches!(parent.before.status.as_str(), "MERGED" | "PREFLIGHT_PASSED")
            }),
        _ => false,
    }
}

pub(super) fn classify(tasks: Vec<Task>, options: &Options) -> Result<(Entries, Vec<String>)> {
    let mut index = Index::new(&tasks);
    let mut entries = Entries::new();
    for t in tasks {
        let (parent, evidence) = index.parent(&t);
        let category = category(&t, evidence);
        entries.insert(
            t.task_id.clone(),
            Entry {
                before: t,
                parent,
                evidence,
                category,
                action: "keep",
                ..Entry::default()
            },
        );
    }
    for id in &options.archive_holes {
        let Some(e) = entries.get(id) else {
            return Err("unknown --archive-hole ID".into());
        };
        if !may_retire(e, &entries) {
            return Err("expected a reviewed idle single-root hole, paused or fully closed".into());
        }
    }
    let mut edges = BTreeMap::<String, Vec<String>>::new();
    for (id, e) in &entries {
        if let Some(p) = &e.parent {
            if entries.contains_key(p) {
                edges.entry(p.clone()).or_default().push(id.clone());
            }
        }
    }

    // Iterative traversal: cycles and all branches below them stay unmodified.
    let mut todo = VecDeque::new();
    for (id, e) in &mut entries {
        e.children = edges.get(id).map_or(0, Vec::len);
        if e.parent.as_ref().is_none_or(|p| !edges.contains_key(p)) {
            todo.push_back(id.clone());
        }
    }
    let mut order = Vec::new();
    while let Some(id) = todo.pop_front() {
        if let Some(cs) = edges.get(&id) {
            todo.extend(cs.iter().cloned());
        }
        order.push(id);
    }
    let mut safe_parents = BTreeMap::<String, String>::new();
    for id in &order {
        let e = entries.get_mut(id).unwrap();
        if e.evidence == "none" {
            safe_parents.insert(id.clone(), id.clone());
        } else if let Some(root) = e.parent.as_ref().and_then(|p| safe_parents.get(p)).cloned() {
            if let Some(gold) = index.roots.get(id).filter(|g| **g != root) {
                e.category = "parent_review";
                e.evidence = "root_conflict";
                index.uncertain_parents.insert(gold.clone());
                continue;
            }
            e.backfill = options.backfill
                && e.before.parent_task_id.is_none()
                && e.parent.is_some()
                && !e.before.busy
                && !e.before.archived
                && e.before.status != "ARCHIVED";
            safe_parents.insert(id.clone(), root);
        }
    }
    let mut ready = BTreeSet::new();
    let mut retired = BTreeSet::new();
    let mut queue = Vec::new();
    for id in order.iter().rev() {
        let children = edges.get(id).map_or(&[][..], Vec::as_slice);
        let height = children
            .iter()
            .map(|c| entries[c].height + 1)
            .max()
            .unwrap_or(0);
        let e = entries.get_mut(id).unwrap();
        e.height = height;
        let t = &e.before;
        let uncertain = index.uncertain_parents.contains(id) || e.evidence == "root_conflict";
        let idle_subtree = !uncertain && !t.busy && children.iter().all(|c| retired.contains(c));
        if idle_subtree {
            e.action = match e.category {
                "retired" | "smoke" | "low_value" if t.status == "ACTIVE" => "archive",
                "smoke" | "low_value"
                    if matches!(t.status.as_str(), "PREFLIGHT_PASSED" | "MERGED") =>
                {
                    "hide"
                }
                "external_merge"
                    if t.enabled || t.pause_reason.as_deref() != Some("catalogue_paused") =>
                {
                    "pause"
                }
                _ if options.archive_holes.contains(id) && e.category != "archived" => {
                    if t.status == "PREFLIGHT_PASSED" {
                        "hide"
                    } else {
                        "archive"
                    }
                }
                _ => "keep",
            };
        }
        if e.category == "archived" || matches!(e.action, "archive" | "hide") {
            // An existing archive flag says nothing about work below this task.
            if idle_subtree {
                retired.insert(id.clone());
            }
        } else if !uncertain
            && !t.busy
            && safe_parents.contains_key(id)
            && e.action == "keep"
            && !t.suspect
        {
            if t.status == "PREFLIGHT_PASSED"
                && t.verified > 0
                && children.iter().all(|c| ready.contains(c))
            {
                ready.insert(id.clone());
            } else if e.category == "shell"
                && t.status == "ACTIVE"
                && !children.is_empty()
                && children.iter().all(|c| ready.contains(c))
            {
                e.planner_review = true;
                queue.push(id.clone());
                ready.insert(id.clone());
            }
        }
    }
    if order.len() != entries.len() {
        let seen = order.into_iter().collect::<BTreeSet<_>>();
        for (id, e) in &mut entries {
            if !seen.contains(id) {
                e.category = "cycle_or_descendant";
            }
        }
    }
    if !options.archive_holes.is_subset(&retired) {
        return Err("reviewed hole has live descendants or unresolved cycle".into());
    }
    Ok((entries, queue))
}
