#[test]
fn skeleton_accepts_hard_default_difficulty() {
    let expanded = expand_skeleton(
        "theorem demo : True := by\n  have h : True := by sorry\n  exact h",
        "hard",
        &[],
        "micro_test",
    )
    .unwrap();
    assert_eq!(expanded.children.len(), 1);
    assert_eq!(expanded.children[0].difficulty, "hard");
    assert!(!expanded.glue.contains("sorry"));
}

#[test]
fn skeleton_rejects_unknown_default_difficulty() {
    let result = expand_skeleton("have h : True := by sorry", "expert", &[], "micro_test");
    assert!(result.is_err());
}

#[test]
fn expand_skeleton_rejects_postfix_prime_masked_sorry_and_child_id_collision() {
    assert!(expand_skeleton(
        "by\n  have h : True := by sorry\n  let x := (f)'\n  sorry\n  let y := (g)'\n  exact h",
        "normal",
        &[],
        "micro_prime",
    )
    .is_err());

    assert!(expand_skeleton(
        "by\n  have h : True := by sorry\n  let micro_dup_1 := h\n  exact micro_dup_1",
        "normal",
        &[],
        "micro_dup",
    )
    .is_err());
}

#[test]
fn check_child_statement_attributes_rejects_attributes() {
    assert!(check_child_statement_attributes("True", "child statement").is_ok());
    assert!(check_child_statement_attributes("@[simp] True", "child statement").is_err());
    assert!(check_child_statement_attributes("@[inline] 1 = 1", "child statement").is_err());
}

#[test]
fn reserved_proofmesh_segments_are_rejected() {
    for invalid in [
        "namespace ProofMesh\nend ProofMesh",
        "namespace ProofMesh.Foo\nend ProofMesh.Foo",
        "namespace A.ProofMesh\nend A.ProofMesh",
        "namespace A.ProofMesh.B\nend A.ProofMesh.B",
        "section A.ProofMesh\nend A.ProofMesh",
        "namespace «ProofMesh»\nend «ProofMesh»",
        "namespace A.«ProofMesh.Sub»\nend A.«ProofMesh.Sub»",
        "namespace A\nend ProofMesh",
    ] {
        let err = check_scoped_fragment(invalid, "helpers", false)
            .expect_err(&format!(
                "expected reserved identifier rejection:\n{invalid}"
            ))
            .to_string();
        assert!(
            err.contains("reserved ProofMesh identifier"),
            "unexpected error for {invalid:?}: {err:?}"
        );
    }
}

#[test]
fn malformed_skeleton_holes_report_header_line_name_and_reason() {
    for (statement, reason) in [
        ("∀ n : Nat, have m := n + 0; m = n", "top-level `have`"),
        ("True; True", "top-level `;`"),
        ("\n  True", "indented past"),
        ("(True]", "mismatched closing delimiter"),
        ("(True", "unclosed delimiter"),
    ] {
        for prefix in ["by\n", "by\n  have ok : True := sorry\n"] {
            let proof = format!("{prefix}  have h1 : {statement} := by sorry\n  exact h1");
            let error = expand_skeleton(&proof, "normal", &[], "micro")
                .unwrap_err()
                .to_string();
            let line = prefix.lines().count() + 1;
            assert!(
                error.contains(&format!("h1 (line {line})")) && error.contains(reason),
                "{error}"
            );
        }
    }
}

#[test]
fn parenthesized_hole_and_ordinary_have_do_not_mask_stray_placeholders() {
    let proof = "by\n  have ordinary : ∀ n : Nat, have m := n; m = n := by intro n; rfl\n  have h1 : (∀ n : Nat, have m := n + 0; m = n) := by sorry\n  exact h1";
    let expanded = expand_skeleton(proof, "normal", &[], "micro").unwrap();
    assert_eq!(expanded.children.len(), 1);
    assert_eq!(expanded.children[0].hole_name.as_deref(), Some("h1"));
    assert!(expanded.glue.contains("by exact micro_1"));
    for extra in ["sorry", "-- := by sorry", "/- sorry -/", "exact sorry"] {
        let error = expand_skeleton(&format!("{proof}\n  {extra}"), "normal", &[], "micro")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("unexpected sorry outside a skeleton hole"),
            "{error}"
        );
    }
}

#[test]
fn oversized_unicode_skeleton_reports_actual_utf8_bytes() {
    let proof = "α".repeat(131073);
    let error = expand_skeleton(&proof, "normal", &[], "micro")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("262146") && error.contains("262144"),
        "{error}"
    );
}
