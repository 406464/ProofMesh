use crate::assembly::AssemblyNode;
use std::collections::{HashMap, HashSet};

/// Site limits, optionally overridden for a single task. Root depth is zero.
#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SplitPolicy {
    pub min_children: usize,
    pub max_children: usize,
    pub max_depth: usize,
}

impl Default for SplitPolicy {
    fn default() -> Self {
        Self {
            min_children: 2,
            max_children: 8,
            max_depth: 5,
        }
    }
}

impl SplitPolicy {
    pub fn validate(&self) -> Result<(), String> {
        if self.min_children == 0
            || self.min_children > self.max_children
            || self.max_children > 8
            || self.max_depth > 64
        {
            return Err("REFLECTOR_POLICY: require 1 <= min_children <= max_children <= 8 and max_depth <= 64".into());
        }
        Ok(())
    }

    pub fn check_fanout(&self, total: usize) -> Result<(), String> {
        if !(self.min_children..=self.max_children).contains(&total) {
            return Err(format!("REFLECTOR_FANOUT: require {} to {} distinct children; use submit_proof or replan_node instead", self.min_children, self.max_children));
        }
        Ok(())
    }

    pub fn check_parent(&self, difficulty: &str, paused: bool) -> Result<(), String> {
        if difficulty == "chore" {
            return Err("REFLECTOR_CHORE: prove a chore directly with submit_proof".into());
        }
        if paused {
            return Err("REFLECTOR_PAUSED: this branch is paused; contact a planner".into());
        }
        Ok(())
    }

    /// Only paths crossing proposed new edges count. Existing deep branches
    /// do not block unrelated work or pruning. Ignore prerequisite links.
    pub fn check_depth(
        &self,
        graph: &[AssemblyNode<'_>],
        parent: &str,
        children: &[&str],
    ) -> Result<(), String> {
        if children.is_empty() {
            return Ok(());
        }
        let mut up = HashMap::<_, Vec<_>>::new();
        let mut down = HashMap::<_, Vec<_>>::new();
        for node in graph {
            if let Some(p) = node.parent_node_id {
                up.entry(node.node_id).or_default().push(p);
                down.entry(p).or_default().push(node.node_id);
            }
            for &c in &node.shared_children {
                up.entry(c).or_default().push(node.node_id);
                down.entry(node.node_id).or_default().push(c);
            }
        }
        // Deduplicate within each level only. A shared node reached by paths
        // of different lengths must still contribute its longest path.
        let mut depth = 1;
        for (mut level, links) in [
            (HashSet::from([parent]), up),
            (children.iter().copied().collect(), down),
        ] {
            loop {
                if depth > self.max_depth {
                    return Err(format!("REFLECTOR_DEPTH: max_depth={} exceeded; submit_proof directly or replan an ancestor", self.max_depth));
                }
                level = level
                    .into_iter()
                    .flat_map(|id| links.get(id).into_iter().flatten().copied())
                    .collect();
                if level.is_empty() {
                    break;
                }
                depth += 1;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_bounds_and_defaults() {
        let policy = SplitPolicy::default();
        policy.validate().unwrap();
        for n in [0, 1, 9] {
            assert!(policy
                .check_fanout(n)
                .unwrap_err()
                .starts_with("REFLECTOR_FANOUT:"));
        }
        for n in 2..=8 {
            policy.check_fanout(n).unwrap();
        }
        assert!(policy
            .check_parent("chore", false)
            .unwrap_err()
            .starts_with("REFLECTOR_CHORE:"));
        assert!(policy
            .check_parent("hard", true)
            .unwrap_err()
            .starts_with("REFLECTOR_PAUSED:"));
        let narrower: SplitPolicy = serde_json::from_str(r#"{"max_children":3}"#).unwrap();
        narrower.validate().unwrap();
        assert!(narrower.check_fanout(4).is_err());
        assert!(SplitPolicy {
            max_children: 1,
            ..policy
        }
        .validate()
        .is_err());
    }

    #[test]
    fn shared_paths_use_longest_depth_above_and_below() {
        let policy = SplitPolicy::default();
        let graph = [
            ("a", None, vec!["c"]),
            ("b", Some("a"), vec![]),
            ("c", Some("b"), vec![]),
            ("d", Some("c"), vec!["x"]),
            ("x", None, vec!["y"]),
            ("y", None, vec!["z"]),
            ("z", None, vec![]),
            ("other", None, vec![]),
        ]
        .map(|(node_id, parent_node_id, shared_children)| AssemblyNode {
            node_id,
            parent_node_id,
            shared_children,
            status: "OPEN",
            depends_on: &[],
            has_assembly_body: false,
        });
        assert!(policy
            .check_depth(&graph, "d", &["x"])
            .unwrap_err()
            .starts_with("REFLECTOR_DEPTH:"));
        policy.check_depth(&graph, "d", &["y"]).unwrap();
        policy.check_depth(&graph, "other", &["z"]).unwrap();
        policy.check_depth(&graph, "z", &[]).unwrap();
    }
}
