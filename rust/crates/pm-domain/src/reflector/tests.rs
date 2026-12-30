use super::*;

fn tokens(s: &str) -> Vec<&str> {
    syntax::tokens(s, true)
}

fn shape(s: &str) -> Vec<String> {
    syntax::shape(s, true)
}

#[test]
fn rejects_copies_but_preserves_tokens() {
    let parent = "theorem Demo.parent : f x = 3";
    for child in [
        "f x=3",
        "lemma other : ((f x = 3))",
        "f /- a /- b -/ -/ x = 3 -- note",
    ] {
        assert!(check_child(parent, child)
            .unwrap_err()
            .contains("PARENT_COPY"));
    }
    for child in ["fx = 3", "f x = 4", "f X = 3", "True → f x = 3"] {
        check_child(parent, child).unwrap();
    }
    check_child("s = \"a b\"", "s = \"ab\"").unwrap();
    assert_eq!(tokens("((x)+(y))"), tokens("(x)+(y)"));
}

#[test]
fn rejects_only_bare_constants() {
    for child in [
        "True",
        "((False))",
        "⊤",
        "⊥",
        "theorem stub : _root_.True",
        "/- note -/",
        "/-/- -/\nTrue\n-- -/",
    ] {
        assert!(check_child("G", child).unwrap_err().contains("EMPTY_GOAL"));
    }
    check_child("G", "P → False").unwrap();
    check_child("G", "True ∧ P").unwrap();
}

#[test]
fn type_ascriptions_do_not_rename_numbers_or_constants() {
    assert_ne!(shape("(0 : ℕ) < n"), shape("(1 : ℕ) < n"));
    assert_ne!(shape("(2 : ℤ) = 2"), shape("(3 : ℤ) = 3"));
    assert_ne!(shape("(pi : ℝ) < n"), shape("(tau : ℝ) < n"));
    assert_ne!(shape("(⊤ : Prop)"), shape("(⊥ : Prop)"));
    assert_eq!(
        shape("∀ (num : Nat), P num"),
        shape("∀ (next : Nat), P next")
    );
}

#[test]
fn counts_consecutive_nodes_through_shared_edges() {
    let mut statements = HashMap::from([
        ("a", "P x"),
        ("b", "P y"),
        ("c", "P z"),
        ("d", "P w"),
        ("e", "Q x"),
    ]);
    let edges = [("a", "b"), ("b", "c"), ("c", "d"), ("e", "b")];
    check_split("b", &["c"], &statements, edges[..2].iter().copied()).unwrap();
    for (parent, child) in [("a", "b"), ("b", "c"), ("c", "d")] {
        assert!(
            check_split(parent, &[child], &statements, edges.into_iter())
                .unwrap_err()
                .contains("SHAPE_LIMIT")
        );
    }
    statements.insert("b", "Different y");
    check_split("c", &["d"], &statements, edges.into_iter()).unwrap();
    assert_eq!(shape("∀ num : Nat, P num"), shape("∀ next : Nat, P next"));
    assert_ne!(shape("P x x"), shape("P x y"));
    assert_ne!(shape("P 2"), shape("P 3"));
}

#[test]
fn rejects_residual_parent_after_supplied_lemma() {
    let p = "∀ n : ℕ, ∃ m : ℕ, n < m";
    let q = "∀ n : ℕ, n = n";
    let qp = "(∀ n : ℕ, n = n) → (∀ n : ℕ, ∃ m : ℕ, n < m)";
    let statements = HashMap::from([("parent", p), ("lemma", q), ("residual", qp)]);
    let error = check_split(
        "parent",
        &["lemma", "residual"],
        &statements,
        [("parent", "lemma"), ("parent", "residual")].into_iter(),
    )
    .unwrap_err();
    assert!(error.contains("REFLECTOR_RESIDUAL_GOAL"));
    assert!(error.contains("residual"));
    assert!(error.contains("lemma"));
    assert!(error.contains("submit the independent lemma separately"));
}

#[test]
fn rejects_multiple_supplied_premises_and_shared_references() {
    let statements = HashMap::from([
        ("parent", "P"),
        ("shared_q", "Q"),
        ("new_r", "R"),
        ("residual", "R → (Q → P)"),
    ]);
    let error = check_split(
        "parent",
        &["shared_q", "new_r", "residual"],
        &statements,
        [
            ("parent", "shared_q"),
            ("parent", "new_r"),
            ("parent", "residual"),
        ]
        .into_iter(),
    )
    .unwrap_err();
    assert!(error.contains("REFLECTOR_RESIDUAL_GOAL"));
    assert!(error.contains("shared_q"));
    assert!(error.contains("new_r"));
}

#[test]
fn allows_conditional_implications_and_unsupplied_premises() {
    let statements = HashMap::from([
        ("parent", "P"),
        ("positive", "Q → P"),
        ("negative", "¬ Q → P"),
    ]);
    check_split(
        "parent",
        &["positive", "negative"],
        &statements,
        [("parent", "positive"), ("parent", "negative")].into_iter(),
    )
    .unwrap();

    let statements = HashMap::from([("parent", "P"), ("residual", "Q → P")]);
    check_split(
        "parent",
        &["residual"],
        &statements,
        [("parent", "residual")].into_iter(),
    )
    .unwrap();
}

fn residual_check(parent: &str, lemma: &str, residual: &str) -> Result<(), String> {
    let statements = HashMap::from([("p", parent), ("q", lemma), ("r", residual)]);
    check_split(
        "p",
        &["q", "r"],
        &statements,
        [("p", "q"), ("p", "r")].into_iter(),
    )
}

#[test]
fn rejects_named_universal_and_padded_residuals() {
    for residual in [
        "(h : Q) → P",
        "∀ (_ : Q), P",
        "∀ h : Q, P",
        "forall (hq : (Q)), (P)",
        "Q -> P",
        "True -> (h : Q) → (x = x → P)",
        "∀ (_ : Q), (h : True) -> ((Q) → P)",
        "∀ (h : Q) (_ : True), P",
        "True → P",
        "x = x → P",
    ] {
        let error = residual_check("P", "Q", residual).unwrap_err();
        assert!(
            error.starts_with("REFLECTOR_RESIDUAL_GOAL:"),
            "{residual}: {error}"
        );
    }
    let error = residual_check("P → R", "S → T", "(h : S -> T) → P -> R").unwrap_err();
    assert!(error.starts_with("REFLECTOR_RESIDUAL_GOAL:"));
}

#[test]
fn preserves_case_splits_dependencies_and_nontrivial_premises() {
    for (parent, lemma, residual) in [
        ("P", "(h : Q) → P", "∀ (_ : ¬ Q), P"),
        ("P", "Q", "∀ (_ : Q), R → P"),
        ("P", "Q", "Q → (x = y) → P"),
        ("P", "Q", "Q → (x ≠ x) → P"),
        ("P", "Q", "(h : Q) → R h → P"),
        ("P h", "Q", "∀ (h : Q), P h"),
        ("P", "Q", "(0 : Q) → P"),
        ("P", "Q", "∀ x, Q → P"),
        ("P", "Q", "∃ x, Q → P"),
        ("P", "Q", "((h : Q] → P"),
        ("P", "s = \"->\"", "(h : s = \"→\") → P"),
        ("P", "«->»", "«→» → P"),
    ] {
        residual_check(parent, lemma, residual).unwrap_or_else(|e| panic!("{residual}: {e}"));
    }
}

#[test]
fn nested_implications_do_not_require_recursive_descent() {
    let padded = format!("{}Q -> P{}", "True → (".repeat(4096), ")".repeat(4096));
    let error = residual_check("P", "Q", &padded).unwrap_err();
    assert!(error.starts_with("REFLECTOR_RESIDUAL_GOAL:"));
}

#[test]
fn legacy_keeps_copy_shape_and_supplied_residual_guards() {
    let statements = HashMap::from([
        ("a", "P x"),
        ("b", "P y"),
        ("c", "P z"),
        ("d", "P w"),
        ("copy", "P x"),
        ("empty", "True"),
        ("q", "Q"),
        ("r", "R"),
        ("residual", "Q → (R → P x)"),
    ]);
    let links = [("a", "b"), ("b", "c"), ("c", "d")];
    for (ids, code) in [
        (&["copy"][..], "REFLECTOR_PARENT_COPY:"),
        (&["empty"][..], "REFLECTOR_EMPTY_GOAL:"),
        (&["b"][..], "REFLECTOR_SHAPE_LIMIT:"),
        (&["missing"][..], "REFLECTOR_MISSING_NODE:"),
        (&["q", "r", "residual"][..], "REFLECTOR_RESIDUAL_GOAL:"),
    ] {
        let error = check_split_legacy("a", ids, &statements, links.into_iter()).unwrap_err();
        assert!(error.starts_with(code), "{error}");
        if ids.len() == 3 {
            assert!(error.contains("premise(s) [Q; R]"));
        }
    }
    check_split_legacy("a", &["q", "residual"], &statements, links.into_iter()).unwrap();
}

#[test]
fn legacy_does_not_apply_new_residual_forms_or_normalize_arrows() {
    for (parent, child) in [
        ("P", "Q -> P"),
        ("P", "True → P"),
        ("P", "Q → x = x → P"),
        ("P", "(h : Q) → P"),
        ("P", "∀ (h : Q), P"),
        ("P → R", "Q → P → R"),
        ("P → R", "P -> R"),
    ] {
        let statements = HashMap::from([("p", parent), ("q", "Q"), ("r", child)]);
        let links = [("p", "q"), ("p", "r")];
        check_split_legacy("p", &["q", "r"], &statements, links.into_iter())
            .unwrap_or_else(|error| panic!("{child}: {error}"));
        assert!(
            check_split("p", &["q", "r"], &statements, links.into_iter()).is_err(),
            "{child}"
        );
    }
}
