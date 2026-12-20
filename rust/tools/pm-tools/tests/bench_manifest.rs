//! Exercise the offline `check-bench-manifest` CLI against the Host rules.

use serde_json::{json, Value};
use std::fs;
use std::process::{Command, Output};

fn manifest() -> Value {
    json!({
        "schema_version": 1,
        "bench_id": "config-demo",
        "display_name": "配置研究台示例",
        "version": "0.1.0",
        "work_kinds": {"config_probe": {"label": "config_probe"}},
        "delivery_kinds": {
            "audit_note": {
                "auto_verify_capability": "config-demo:audit-check",
                "capabilities": ["config-demo:audit-recheck"],
                "auto_accept_on_verify_pass": false
            }
        }
    })
}

fn run(manifest: &Value, extra: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bench.json");
    fs::write(&path, manifest.to_string()).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_check-bench-manifest"));
    command.args(extra).arg(&path).output().unwrap()
}

#[test]
fn accepts_capabilities_manifest_and_prints_summary() {
    let output = run(&manifest(), &[]);
    assert!(output.status.success(), "{output:?}");
    let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        summary,
        json!({
            "bench_id": "config-demo",
            "version": "0.1.0",
            "work_kinds": ["config_probe"],
            "delivery_kinds": ["audit_note"],
            "capabilities": ["config-demo:audit-check", "config-demo:audit-recheck"],
        })
    );
    assert!(run(&manifest(), &["--bench-id", "config-demo"])
        .status
        .success());
    assert!(run(&manifest(), &["--bench-id=config-demo"])
        .status
        .success());
}

#[test]
fn accepts_legacy_minimal_manifest() {
    let mut legacy = manifest();
    legacy["work_kinds"] = json!({"test": {}});
    legacy["delivery_kinds"] = json!({"report": {}});
    let output = run(&legacy, &[]);
    assert!(output.status.success(), "{output:?}");
    let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(summary["capabilities"], json!([]));
}

#[test]
fn rejects_malformed_manifest_with_reason() {
    let mut bad = manifest();
    bad["delivery_kinds"]["audit_note"]["capabilities"] = json!(["bad capability"]);
    let output = run(&bad, &[]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("delivery_kinds.audit_note.capabilities"),
        "{stderr}"
    );

    let mut unknown = manifest();
    unknown["delivery_kinds"]["audit_note"]["capabilites"] = json!(["config-demo:typo"]);
    let output = run(&unknown, &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unknown field"),
        "{output:?}"
    );

    let mut top_level = manifest();
    top_level["mode"] = json!("offline");
    let output = run(&top_level, &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unknown field"),
        "{output:?}"
    );
}

#[test]
fn rejects_invalid_bench_id_with_or_without_flag() {
    let too_long = "a".repeat(200);
    for bench_id in ["", ".", "..", "bad id", too_long.as_str(), "foo\0bar"] {
        let mut bad = manifest();
        bad["bench_id"] = json!(bench_id);
        let output = run(&bad, &[]);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("invalid bench_id"), "{stderr}");
    }
    for bench_id in [".", "..", "bad id", too_long.as_str()] {
        let mut bad = manifest();
        bad["bench_id"] = json!(bench_id);
        let inline = format!("--bench-id={bench_id}");
        for extra in [&["--bench-id", bench_id][..], &[inline.as_str()][..]] {
            let output = run(&bad, extra);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("invalid bench_id"), "{stderr}");
        }
    }
}

#[test]
fn rejects_oversized_manifest_file() {
    let dir = tempfile::tempdir().unwrap();
    let base = manifest().to_string();
    let max_bytes = 128 * 1024;
    let exact_path = dir.path().join("exact.json");
    let mut exact = base.clone();
    exact.push_str(&" ".repeat(max_bytes - exact.len()));
    assert_eq!(exact.len(), max_bytes);
    fs::write(&exact_path, exact).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_check-bench-manifest"))
        .arg(&exact_path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    let oversized_path = dir.path().join("oversized.json");
    let mut oversized = base;
    oversized.push_str(&" ".repeat(max_bytes + 1 - oversized.len()));
    assert_eq!(oversized.len(), max_bytes + 1);
    fs::write(&oversized_path, oversized).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_check-bench-manifest"))
        .arg(&oversized_path)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("project_body_too_large"), "{stderr}");
}

#[test]
fn rejects_bench_id_mismatch() {
    let output = run(&manifest(), &["--bench-id", "parity-725"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("does not match binding"), "{stderr}");
}

#[test]
fn usage_errors_exit_two() {
    let output = Command::new(env!("CARGO_BIN_EXE_check-bench-manifest"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let output = Command::new(env!("CARGO_BIN_EXE_check-bench-manifest"))
        .args(["--bench-id"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let output = run(&manifest(), &["--bench-id", ""]);
    assert_eq!(output.status.code(), Some(2));
    let output = run(&manifest(), &["--bench-id="]);
    assert_eq!(output.status.code(), Some(2));
    let output = run(&manifest(), &["--bench-id", "--other"]);
    assert_eq!(output.status.code(), Some(2));
    let output = Command::new(env!("CARGO_BIN_EXE_check-bench-manifest"))
        .arg("does-not-exist-bench.json")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
}
