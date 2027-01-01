use super::{hole, Task};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Index {
    ids: BTreeSet<String>,
    modules: BTreeMap<String, Option<String>>,
    suffix: Regex,
    note: Regex,
    pub(super) roots: BTreeMap<String, String>,
    pub(super) uncertain_parents: BTreeSet<String>,
}

impl Index {
    pub(super) fn new(tasks: &[Task]) -> Self {
        let mut modules = BTreeMap::new();
        for t in tasks {
            modules
                .entry(t.module_name.clone())
                .and_modify(|id| *id = None)
                .or_insert_with(|| Some(t.task_id.clone()));
        }
        Self {
            ids: tasks.iter().map(|t| t.task_id.clone()).collect(),
            modules,
            roots: BTreeMap::new(),
            uncertain_parents: BTreeSet::new(),
            suffix: Regex::new(r"[HZ][0-9]{2,}(?:_[0-9]+)?$").unwrap(),
            note: Regex::new(r"(?i)\bparent\s+(PM\s+task|gold)\b[\s:=#：\x60]*(task_[a-z0-9_-]+|L-[a-z0-9_-]+)\b").unwrap(),
        }
    }

    pub(super) fn parent(&mut self, t: &Task) -> (Option<String>, &'static str) {
        if let Some(id) = &t.parent_task_id {
            return (Some(id.clone()), "structured");
        }
        if !hole(t) {
            return (None, "none");
        }
        let mut pm = BTreeSet::new();
        let mut gold = BTreeSet::new();
        for text in &t.notes {
            for m in self.note.captures_iter(text) {
                let ids = if m[1].eq_ignore_ascii_case("gold") {
                    &mut gold
                } else {
                    &mut pm
                };
                ids.insert(m[2].to_owned());
            }
        }
        // A deep child may name both its immediate PM parent and its top-level task.
        let prefix = self
            .suffix
            .find(&t.module_name)
            .map(|m| &t.module_name[..m.start()]);
        let module = prefix.and_then(|s| self.modules.get(s));
        let by_module = module.and_then(Option::as_ref);
        let mark_uncertain = |set: &mut BTreeSet<String>| {
            set.extend(pm.iter().chain(gold.iter()).chain(by_module).cloned());
        };
        if matches!(module, Some(None)) || pm.len() > 1 || gold.len() > 1 {
            mark_uncertain(&mut self.uncertain_parents);
            return (None, "ambiguous");
        }
        if let Some(g) = gold.first() {
            self.roots.insert(t.task_id.clone(), g.clone());
        }
        let pair = match (pm.first(), by_module, gold.first()) {
            (Some(p), Some(m), _) if p != m => {
                mark_uncertain(&mut self.uncertain_parents);
                return (None, "conflict");
            }
            (Some(p), _, _) => (p, "parent_pm"),
            (None, Some(m), _) => (m, "module"),
            (None, None, Some(_)) if prefix.is_some_and(|p| self.suffix.is_match(p)) => {
                mark_uncertain(&mut self.uncertain_parents);
                return (None, "orphan");
            }
            (None, None, Some(g)) => (g, "parent_gold"),
            _ => return (None, "orphan"),
        };
        if !self.ids.contains(pair.0) {
            return (Some(pair.0.clone()), "missing");
        }
        (Some(pair.0.clone()), pair.1)
    }
}
