use pm_domain::{canonical_member, ContributionNode, DomainError};
use regex_automata::meta::Regex;
use std::{borrow::Cow, collections::BTreeMap, sync::LazyLock};

// Match the Python guard's visible_source, including fallback to the original
// statement when a block comment is unbalanced. Whitespace separates tokens.
fn visible_source(statement: &str) -> Cow<'_, str> {
    if !statement.contains("/-") && !statement.contains("--") && !statement.contains("-/") {
        return Cow::Borrowed(statement);
    }
    let mut source = String::new();
    let mut rest = statement;
    let mut depth = 0usize;
    while !rest.is_empty() {
        if depth == 0 && rest.starts_with("/-") {
            depth = 1;
            source.push(' ');
            let after = &rest[2..];
            let Some(third) = after.chars().next() else {
                return Cow::Borrowed(statement);
            };
            rest = &after[third.len_utf8()..];
        } else if depth > 0 && rest.starts_with("/-") {
            depth += 1;
            rest = &rest[2..];
        } else if rest.starts_with("-/") {
            if depth == 0 {
                return Cow::Borrowed(statement);
            }
            depth -= 1;
            rest = &rest[2..];
        } else if depth == 0 && rest.starts_with("--") {
            source.push(' ');
            rest = rest.find('\n').map_or("", |end| &rest[end..]);
        } else {
            let ch = rest.chars().next().expect("nonempty source");
            if depth == 0 {
                source.push(ch);
            }
            rest = &rest[ch.len_utf8()..];
        }
    }
    if depth == 0 {
        Cow::Owned(source)
    } else {
        Cow::Borrowed(statement)
    }
}

fn template(visible: &str) -> impl Iterator<Item = Option<&str>> {
    // Python's Unicode \w accepts letters, numeric characters and underscore.
    static TOKEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\pL\pN_]+|[^\s\x1c-\x1f\pL\pN_]").unwrap());
    static DECIMAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{Nd}+$").unwrap());
    TOKEN.find_iter(visible).map(move |m| {
        let token = &visible[m.range()];
        (!DECIMAL.is_match(token)).then_some(token)
    })
}

fn repeated_template(siblings: &[&ContributionNode]) -> bool {
    if siblings.len() < 2 {
        return false;
    }
    let visible = visible_source(&siblings[0].statement);
    let first: Vec<_> = template(&visible).collect();
    siblings[1..]
        .iter()
        .all(|child| template(&visible_source(&child.statement)).eq(first.iter().copied()))
}

#[derive(Clone, Copy, Default)]
enum Solvers<'a> {
    #[default]
    None,
    One(&'a str),
    Mixed,
}

impl<'a> Solvers<'a> {
    fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::None, x) | (x, Self::None) => x,
            (Self::One(a), Self::One(b)) if a.eq_ignore_ascii_case(b) => self,
            _ => Self::Mixed,
        }
    }
}

fn author(node: &ContributionNode) -> Option<&str> {
    node.contributor
        .as_deref()
        .map(canonical_member)
        .filter(|s| !s.is_empty())
}

fn cap_cents(node: &ContributionNode) -> Result<u64, DomainError> {
    match node.difficulty.as_str() {
        "chore" => Ok(200),
        "normal" => Ok(600),
        "hard" => Ok(1400),
        _ => Err(DomainError::Internal(
            "invalid scored node difficulty".into(),
        )),
    }
}

#[derive(Default)]
pub(super) struct Impact<'a> {
    pub earned: BTreeMap<&'a str, u64>,
    pub pending: BTreeMap<&'a str, u64>,
}

/// Use the owning tree, never DAG references. Each root funds just one budget.
/// Integer cents and rounding down at each fork prevent a many-way split from
/// minting points. Unclaimed or discounted reserves are never redistributed.
pub(super) fn proof_impact<'a>(
    nodes: &'a [ContributionNode],
    by_id: &BTreeMap<&str, &'a ContributionNode>,
) -> Result<Impact<'a>, DomainError> {
    if nodes.len() != by_id.len() {
        return Err(DomainError::Internal("duplicate contribution node".into()));
    }
    let mut children = BTreeMap::new();
    let mut root_counts = BTreeMap::new();
    for child in nodes.iter().filter(|n| n.status != "PRUNED") {
        if let Some(parent) = child.parent_node_id.as_deref() {
            if by_id
                .get(parent)
                .is_some_and(|p| p.task_id == child.task_id)
            {
                children.entry(parent).or_insert_with(Vec::new).push(child);
            }
        } else if !child.task_id.is_empty() {
            *root_counts.entry(child.task_id.as_str()).or_insert(0usize) += 1;
        }
    }
    let mut result = Impact::default();
    // Only start at physical roots. An orphan, a cycle or a reference to a
    // pruned parent cannot start a fresh budget. Keep deep trees off the stack.
    for root in nodes
        .iter()
        .filter(|n| n.parent_node_id.is_none() && n.status != "PRUNED")
    {
        if root_counts
            .get(root.task_id.as_str())
            .is_some_and(|&n| n != 1)
        {
            continue;
        }
        let mut visits = Vec::new();
        let mut pending = vec![(root, u64::MAX)];
        let mut closed = root.root_merge_verified;
        while let Some((node, inherited)) = pending.pop() {
            let kids = children
                .get(node.node_id.as_str())
                .map_or(&[][..], Vec::as_slice);
            if kids.is_empty() {
                if node.status != "VERIFIED" {
                    closed = false;
                    continue;
                }
                if let Some(member) = author(node) {
                    *result.earned.entry(member).or_default() += inherited.min(cap_cents(node)?);
                }
                visits.push((node, 0));
            } else {
                closed &= node.status == "DECOMPOSED";
                let budget = inherited.min(cap_cents(node)?);
                let branch = if kids.len() == 1 {
                    budget
                } else {
                    budget * 4 / 5 / kids.len() as u64
                };
                pending.extend(kids.iter().map(|&child| (child, branch)));
                visits.push((node, budget));
            }
        }
        if !closed {
            // At most this reserve can pay after a full merge. Solver identity
            // may still change, so do not forecast a self-only discount.
            for (node, budget) in visits {
                if node.status != "DECOMPOSED" || node.split_invalidated || budget < 5 {
                    continue;
                }
                let Some(member) = author(node) else { continue };
                let kids = &children[node.node_id.as_str()];
                if kids.len() > 1 && !repeated_template(kids) {
                    *result.pending.entry(member).or_default() +=
                        budget / 5 / node.low_quality_split_penalty.saturating_add(1);
                }
            }
            continue;
        }
        // Fold once from leaves back to the root, keeping just enough evidence
        // to distinguish self-only work from independent collaboration.
        let mut solvers = BTreeMap::new();
        for (node, budget) in visits.into_iter().rev() {
            let id = node.node_id.as_str();
            let Some(kids) = children.get(id) else {
                solvers.insert(id, author(node).map(Solvers::One).unwrap_or_default());
                continue;
            };
            let group = kids.iter().fold(Solvers::None, |group, child| {
                group.combine(solvers[child.node_id.as_str()])
            });
            solvers.insert(id, group);
            let Some(member) = author(node) else { continue };
            if kids.len() < 2
                || node.split_invalidated
                || matches!(group, Solvers::None)
                || repeated_template(kids)
            {
                continue;
            }
            let self_only = matches!(group, Solvers::One(s) if s.eq_ignore_ascii_case(member));
            let reserve = budget / 5 / if self_only { 4 } else { 1 };
            *result.earned.entry(member).or_default() +=
                reserve / node.low_quality_split_penalty.saturating_add(1);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::{template, visible_source};

    #[test]
    fn templates_ignore_decimal_values_and_comments_but_keep_token_boundaries() {
        let same = |a: &str, b: &str| {
            let a = visible_source(a);
            let b = visible_source(b);
            let equal = template(&a).eq(template(&b));
            equal
        };
        assert!(same("∀ x, x = 42", "∀ /- note -/ x, x = ٣ -- comment"));
        assert!(!same("a1 = 1", "a2 = 1"));
        assert!(!same("x = 2", "x = 3 + 1"));
        assert!(!same("x = 3 + 1", "x = 2"));
    }

    #[test]
    fn visible_source_follows_basic_lean_third_char_rule() {
        let hidden = "/-/- -/\nTrue\n-- -/";
        assert!(visible_source(hidden).contains("True"));
        assert_eq!(visible_source("/-"), "/-");
        assert_eq!(visible_source("/-/"), "/-/");
        assert_eq!(visible_source("/--/"), "/--/");
        assert!(visible_source("/- /--/ -/").trim().is_empty());
        assert!(visible_source("/--/- -/ -/").trim().is_empty());
    }
}
