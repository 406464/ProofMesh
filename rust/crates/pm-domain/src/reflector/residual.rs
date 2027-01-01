use std::collections::HashSet;
use std::ops::Range;

/// Index balanced groups once. Do not repeatedly clone and re-scan the remaining
/// formula for deeply nested right-associative implications.
fn closing_tokens(tokens: &[&str]) -> Option<Vec<usize>> {
    let mut closes = vec![0; tokens.len()];
    let mut stack = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        match *token {
            "(" => stack.push((i, ")")),
            "[" => stack.push((i, "]")),
            "{" => stack.push((i, "}")),
            ")" | "]" | "}" => {
                let (start, expected) = stack.pop()?;
                if expected != *token {
                    return None;
                }
                closes[start] = i;
            }
            _ => {}
        }
    }
    stack.is_empty().then_some(closes)
}

fn ungroup(tokens: &[&str], closes: &[usize], mut range: Range<usize>) -> Range<usize> {
    while !range.is_empty() && tokens[range.start] == "(" && closes[range.start] + 1 == range.end {
        range.start += 1;
        range.end -= 1;
    }
    range
}

fn trivial(premise: &[&str]) -> bool {
    if matches!(premise, ["True"] | ["_root_", ".", "True"]) {
        return true;
    }
    // Reflexivity only, with no holes or binders. Leave semantic judgments
    // (e.g. provability by simplification) to Lean.
    let mid = premise.len() / 2;
    mid > 0
        && premise.len() % 2 == 1
        && premise[mid] == "="
        && premise[..mid] == premise[mid + 1..]
        && !premise[..mid].iter().any(|t| {
            matches!(
                *t,
                "_" | "=" | "¬" | "∀" | "∃" | "→" | "↔" | "∧" | "∨" | "," | "fun" | "let" | "by"
            )
        })
}

fn binder_name(name: &str) -> bool {
    name.starts_with(|c: char| c == '_' || c.is_alphabetic())
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '\'' | '?' | '!'))
}

/// Stop at the next top-level arrow (or comma for a quantified binder).
/// A group immediately after ∀ is one binder of a possibly longer list.
fn premise_end(
    tokens: &[&str],
    closes: &[usize],
    body: Range<usize>,
    forall: bool,
) -> Option<usize> {
    let mut i = body.start;
    while i < body.end {
        match tokens[i] {
            "(" if forall && i == body.start => return Some(closes[i] + 1),
            "(" | "{" | "[" => i = closes[i] + 1,
            "→" if !forall => return Some(i),
            "," if forall => return Some(i),
            "," | "∀" | "∃" | "fun" | "let" | "match" | "by" => return None,
            _ => i += 1,
        }
    }
    None
}

/// Peel off only **nondependent** premises until the exact parent is reached.
/// Stop there even if the parent itself starts with a quantifier or implication.
/// Unknown binder forms and dependent implications are left to Lean.
fn added_premises<'a>(parent: &[&str], tokens: &'a [&'a str]) -> Option<Vec<&'a [&'a str]>> {
    let closes = closing_tokens(tokens)?;
    let mut body = 0..tokens.len();
    let mut bound = HashSet::new();
    let mut premises = Vec::new();
    let mut forall = false;
    while !body.is_empty() {
        if !forall && &tokens[body.clone()] == parent {
            if body.start == 0 || parent.iter().any(|t| bound.contains(t)) {
                return None;
            }
            return Some(premises);
        }
        if !forall && matches!(tokens[body.start], "∀" | "forall") {
            body.start += 1;
            forall = true;
        }
        let start = body.start;
        let i = premise_end(tokens, &closes, body.clone(), forall)?;
        if i == start || i >= body.end {
            return None;
        }
        let wrapped = ungroup(tokens, &closes, start..i);
        let mut premise = wrapped.clone();
        let mut name = None;
        if let (true, [id, ":", rest @ ..]) =
            (forall || wrapped.start != start, &tokens[wrapped.clone()])
        {
            if rest.is_empty() || !binder_name(id) {
                return None;
            }
            name = Some(*id);
            premise = ungroup(tokens, &closes, wrapped.start + 2..wrapped.end);
        } else if forall {
            return None;
        }
        let premise = &tokens[premise];
        if premise.is_empty() || premise.iter().any(|t| bound.contains(t)) {
            return None;
        }
        if !trivial(premise) {
            premises.push(premise);
        }
        if let Some(name) = name.filter(|name| *name != "_") {
            bound.insert(name);
        }
        if forall && tokens[i] == "(" {
            body.start = i;
            continue;
        }
        if forall && tokens[i] != "," {
            return None;
        }
        forall = false;
        body = ungroup(tokens, &closes, i + 1..body.end);
    }
    None
}

/// The original policy split only on top-level Unicode arrows. Follow the
/// entire right-associated chain before comparing the final conclusion, even
/// when the parent is itself an implication. Keep trivial premises as written.
fn legacy_premises<'a>(parent: &[&str], tokens: &'a [&'a str]) -> Option<Vec<&'a [&'a str]>> {
    let closes = closing_tokens(tokens)?;
    let mut body = 0..tokens.len();
    let mut premises = Vec::new();
    let mut i = 0;
    while i < body.end {
        match tokens[i] {
            "(" | "{" | "[" => i = closes[i] + 1,
            "→" => {
                if i == body.start || i + 1 == body.end {
                    return None;
                }
                premises.push(&tokens[ungroup(tokens, &closes, body.start..i)]);
                body = ungroup(tokens, &closes, i + 1..body.end);
                i = body.start;
            }
            _ => i += 1,
        }
    }
    (!premises.is_empty() && &tokens[body] == parent).then_some(premises)
}

/// Reject a residual if every nontrivial premise is supplied by the same split.
/// Conditional branches Q → P and ¬Q → P are valid when Q is not supplied.
/// A chain of only trivial premises still just restates the parent.
pub(super) fn residual_goal_error(
    parent: &[&str],
    children: &[(&str, Vec<&str>)],
    strict: bool,
) -> Option<String> {
    for (residual_id, residual) in children {
        let extracted = if strict {
            added_premises(parent, residual)
        } else {
            legacy_premises(parent, residual)
        };
        let Some(premises) = extracted else {
            continue;
        };
        let mut premise_ids = Vec::new();
        let supplied = premises.iter().all(|premise| {
            let Some((id, _)) = children
                .iter()
                .find(|(id, statement)| id != residual_id && statement.as_slice() == *premise)
            else {
                return false;
            };
            if !strict || !premise_ids.contains(id) {
                premise_ids.push(*id);
            }
            true
        });
        if supplied {
            if !strict {
                let rendered = premises
                    .iter()
                    .map(|tokens| tokens.join(" "))
                    .collect::<Vec<_>>()
                    .join("; ");
                return Some(format!(
                    "REFLECTOR_RESIDUAL_GOAL: child {residual_id:?} concludes the parent after adding premise(s) [{rendered}] supplied by child ID(s) {premise_ids:?}; submit the independent lemma separately or revise the split"
                ));
            }
            return Some(format!(
                "REFLECTOR_RESIDUAL_GOAL: child {residual_id:?} concludes the parent after adding only trivial premises or premises supplied by child ID(s) {premise_ids:?}; submit the independent lemma separately or revise the split"
            ));
        }
    }
    None
}
