use super::*;
use pm_domain::CreateTaskDbParams;

/// Opt-in black-box check of the exact generated Lean files, no Host-side
/// compiler invocation in the runtime.
#[test]
#[ignore = "requires Lean 4.36 on PATH or PM_TEST_LEAN"]
fn admission_lean_black_box() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let lean = std::env::var_os("PM_TEST_LEAN").unwrap_or_else(|| "lean".into());
    let version = Command::new(&lean).arg("--version").output().unwrap();
    assert!(String::from_utf8_lossy(&version.stdout).contains("4.36."));
    for (stmt, admit) in [
        ("NodeStmt ↔ HB", false),
        ("∀ x, el x ≠ 0", false),
        ("Nat", false),
        ("1 + 1 = 2", false),
        ("(2 : Nat) + 2 = 4", false),
        ("∀ n : Nat, n + 1 = Nat.succ n", false),
        ("theorem law (a b : Nat) : a * b = b * a", true),
        (
            "∀ (m n : Nat), ProofMesh.Shared.foo m n = ProofMesh.Shared.foo n m",
            true,
        ),
        ("ProofMesh.Shared.foo 1 2 = 2", false),
    ] {
        let mut input = task();
        input.frozen_statement = stmt.into();
        if stmt.contains("Shared") {
            input.shared_prelude = "def foo (m n : Nat) := m * n".into();
        }
        let assembled = super::super::admission::assemble(&input).unwrap();
        let mut child = Command::new(&lean)
            .arg("--stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(assembled.source.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            output.status.success(),
            admit,
            "{stmt}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

fn task() -> CreateTaskDbParams {
    serde_json::from_value(json!({
        "task_id": "test", "root_node_id": "root", "module_name": "Demo.Root",
        "frozen_statement": "theorem law (a b : Nat) : a * b = b * a",
        "imports": ["Init"], "backend": "lean", "allowed_imports": ["Init"],
        "shared_prelude": "", "co_planners": [], "priority": 10,
        "tags": [], "dispatch_enabled": true
    }))
    .unwrap()
}

#[tokio::test]
async fn admission_uses_signed_l1_without_changing_nodes_or_registering_proofs() {
    let api = FakeApi::new(true, Ok(formal_result(true)));
    let repo = MemRepo::default();
    let bridge = ExternalVerifierBridge::new(repo.clone(), api.clone());
    bridge
        .verify_task_admission(&task(), Some("Ada"))
        .await
        .unwrap();
    assert!(api.trusted_enqueues.lock().unwrap().is_empty());
    let db = repo.0.lock().unwrap();
    assert!(db.jobs.is_empty());
    assert!(db.committed_nodes.is_empty());
}

#[tokio::test]
async fn admission_rejects_invalid_or_trivial_roots_and_never_assumes_timeout_means_hard() {
    let api = FakeApi::new(
        true,
        Ok(TrustedJobStatus::Completed {
            outcome: "failed".into(),
            trusted: true,
            failure_class: Some("proof_rejected".into()),
            verified: false,
            receipt_json: json!({}),
        }),
    );
    let bridge = ExternalVerifierBridge::new(MemRepo::default(), api.clone());
    assert!(matches!(
        bridge.verify_task_admission(&task(), Some("Ada")).await,
        Err(DomainError::BadRequest(_))
    ));
    for status in [
        TrustedJobStatus::Exhausted,
        TrustedJobStatus::Pending {
            state: "leased".into(),
        },
        TrustedJobStatus::DraftCompleted {
            outcome: "passed".into(),
            failure_class: None,
            detail: None,
            worker_id: None,
            peak_rss_mb: None,
        },
        TrustedJobStatus::Completed {
            outcome: "infra_fault".into(),
            trusted: false,
            failure_class: Some("timeout".into()),
            verified: false,
            receipt_json: json!({}),
        },
    ] {
        *api.trusted_status.lock().unwrap() = Ok(status);
        assert!(matches!(
            bridge.verify_task_admission(&task(), Some("Ada")).await,
            Err(DomainError::ServiceUnavailable(_))
        ));
    }
    assert!(api.trusted_enqueues.lock().unwrap().is_empty());
}

#[tokio::test]
async fn admission_retries_bind_content_creator_prelude_and_imports_not_generated_ids() {
    let api = FakeApi::new(true, Err(DomainError::NotFound("pending".into())));
    let bridge = ExternalVerifierBridge::new(MemRepo::default(), api.clone());
    let mut input = task();
    for n in 0..6 {
        match n {
            1 => {
                input.task_id = "other".into();
                input.root_node_id = "other_root".into();
            }
            2 => input.frozen_statement = "∀ n : Nat, 0 + n = n".into(),
            3 => input.shared_prelude = "def sample : Nat := 2".into(),
            4 => {
                input.imports = vec!["Mathlib".into()];
                input.allowed_imports = input.imports.clone();
            }
            _ => (),
        }
        let who = if n == 5 { "Bob" } else { "Ada" };
        assert!(matches!(
            bridge.verify_task_admission(&input, Some(who)).await,
            Err(DomainError::ServiceUnavailable(_))
        ));
    }
    let sent = api.enqueued_payloads.lock().unwrap();
    assert_eq!(sent.len(), 6);
    assert_eq!(sent[0], sent[1]);
    let distinct: HashSet<_> = sent.iter().map(|p| &p.request.request_id).collect();
    assert_eq!(distinct.len(), 5);
    assert!(!sent[0].allow_sorry);
    assert_eq!(sent[0].signatures, ["theorem goal : True"]);
    assert_eq!(sent[0].request.capability, "lean4:l1");
    assert!(sent[0].source.contains("∀ (a b : Nat), (a * b = b * a)"));
    assert!(sent[0].source.contains("fail_if_success"));
    assert!(!sent[0].source.contains("norm_num"));
    assert!(sent[3].source.contains("namespace ProofMesh.Shared"));
    assert!(sent[4].source.contains("norm_num"));
    assert_eq!(sent[5].submitter_member_id.as_deref(), Some("Bob"));
}

#[tokio::test]
async fn admission_rejects_invalid_fragments_before_remote_work() {
    let api = FakeApi::new(true, Err(DomainError::NotFound("missing".into())));
    let bridge = ExternalVerifierBridge::new(MemRepo::default(), api.clone());
    for text in [
        "theorem missing",
        "@[simp] theorem goal : True",
        "/- only -/",
    ] {
        let mut input = task();
        input.frozen_statement = text.into();
        assert!(matches!(
            bridge.verify_task_admission(&input, Some("Ada")).await,
            Err(DomainError::BadRequest(_))
        ));
    }
    assert!(api.trusted_enqueues.lock().unwrap().is_empty());
}
