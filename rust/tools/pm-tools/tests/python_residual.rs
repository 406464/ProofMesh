//! Current Git index, independent of the historical #493 and #499 snapshots.
use regex::Regex;
use std::{collections::BTreeSet, fs, path::Path, process::Command, sync::LazyLock};

const MANIFEST: &str = include_str!("../../../../docs/505-python-residual.tsv");
const HEADER: &str = "path\tcategory\towner\tretirement_precondition";

/// Ratchet ceiling (#505): existing Python files may only be retired (deleted),
/// never expanded. New validation, deploy, or E2E tools belong in `rust/tools/pm-tools`.
const FROZEN_PYTHON_CEILING: &[&str] = &[
    "contracts/runner-v1/reference_runner.py",
    "deploy/production/plan.py",
    "deploy/production/receive.py",
    "scripts/check_dev_compose.py",
    "scripts/check_image_pull.py",
    "scripts/check_production_health.py",
    "scripts/e2e_participant.py",
    "scripts/e2e_project_workbenches.py",
    "scripts/e2e_verifier_lanes.py",
    "scripts/participant_candidate.py",
    "scripts/release_prep.py",
    "tests/closure_proto/per_node.py",
    "tests/test_cross_repo_pin.py",
    "tests/test_image_pull_preflight.py",
    "tests/test_participant_candidate.py",
    "tests/test_participant_compose.py",
    "tests/test_production_health.py",
    "tests/test_production_release.py",
    "tests/test_publish_decoupled.py",
    "tests/test_release_prep.py",
    "tests/test_runner_contract.py",
];

fn inventory_with_ceiling(
    text: &str,
    tracked: &BTreeSet<&str>,
    ceiling: Option<&BTreeSet<&str>>,
) -> Result<usize, String> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return Err("invalid header".into());
    }
    let mut listed = BTreeSet::new();
    for row in lines {
        let fields: Vec<_> = row.split('\t').collect();
        let [path, category, owner, condition] = fields.as_slice() else {
            return Err(format!("invalid row: {row}"));
        };
        if !path.ends_with(".py")
            || !matches!(
                *category,
                "worker_zipapp"
                    | "legacy_test"
                    | "pg_reader_migration"
                    | "goldbach_gateway"
                    | "maintenance_script"
                    | "participant_e2e"
                    | "cli_retained"
                    | "legacy_runtime"
            )
            || !owner.split('/').all(|s| {
                s.strip_prefix('#')
                    .is_some_and(|id| id.parse::<u32>().is_ok())
            })
            || matches!(condition.trim(), "" | "-")
        {
            return Err(format!("invalid classification: {row}"));
        }
        if let Some(allowed) = ceiling {
            if !allowed.contains(path) {
                return Err(format!(
                    "new Python file '{path}' is forbidden (#505 ratchet: docs/505-python-residual.tsv is shrink-only; implement new checks/E2E tools in rust/tools/pm-tools)"
                ));
            }
        }
        if !listed.insert(*path) {
            return Err(format!("duplicate: {path}"));
        }
    }
    if let Some(allowed) = ceiling {
        let disallowed_tracked: Vec<_> = tracked.difference(allowed).copied().collect();
        if !disallowed_tracked.is_empty() {
            return Err(format!(
                "new Python files {:?} are forbidden (#505 ratchet: implement new tools/tests in rust/tools/pm-tools)",
                disallowed_tracked
            ));
        }
    }
    if listed != *tracked {
        return Err(format!(
            "unregistered: {:?}, stale: {:?}",
            tracked.difference(&listed).collect::<Vec<_>>(),
            listed.difference(tracked).collect::<Vec<_>>()
        ));
    }
    Ok(listed.len())
}

fn inventory(text: &str, tracked: &BTreeSet<&str>) -> Result<usize, String> {
    inventory_with_ceiling(text, tracked, None)
}

fn files() -> String {
    let out = Command::new("git")
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."))
        .args(["ls-files", "-z"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn tracked_python_matches_manifest() {
    let files = files();
    let tracked = files
        .split_terminator('\0')
        .filter(|p| p.ends_with(".py"))
        .collect();
    let ceiling: BTreeSet<&str> = FROZEN_PYTHON_CEILING.iter().copied().collect();
    println!(
        "{} tracked Python files",
        inventory_with_ceiling(MANIFEST, &tracked, Some(&ceiling)).unwrap()
    );
}

#[test]
fn ratchet_rejects_new_python_even_when_added_to_manifest() {
    let ceiling = BTreeSet::from(["a.py"]);
    let tracked = BTreeSet::from(["a.py", "scripts/new_helper.py"]);
    let expanded = format!(
        "{HEADER}\na.py\tlegacy_test\t#499\tport fixture\nscripts/new_helper.py\tmaintenance_script\t#999\tretire later"
    );
    let err = inventory_with_ceiling(&expanded, &tracked, Some(&ceiling)).unwrap_err();
    assert!(err.contains("forbidden (#505 ratchet"), "{err}");

    // Retiring an existing Python file (removing from both git and TSV) is allowed.
    let empty_tracked = BTreeSet::new();
    assert_eq!(
        inventory_with_ceiling(HEADER, &empty_tracked, Some(&ceiling)),
        Ok(0)
    );
}

#[test]
fn detects_drift_and_invalid_metadata() {
    let tracked = BTreeSet::from(["a.py"]);
    let good = format!("{HEADER}\na.py\tlegacy_test\t#499\tport fixture");
    assert_eq!(inventory(&good, &tracked), Ok(1));
    let drift = inventory(&good.replace("a.py", "b.py"), &tracked).unwrap_err();
    assert!(drift.contains("unregistered: [\"a.py\"]") && drift.contains("stale: [\"b.py\"]"));
    for bad in [
        good.replace("#499", ""),
        good.replace("legacy_test", "unknown"),
        good.replace("port fixture", " "),
        format!("{good}\n{}", good.lines().last().unwrap()),
    ] {
        assert!(inventory(&bad, &tracked).is_err());
    }
}

const CRATES: &[&str] = &["rust/crates/pm-host/", "rust/tools/pm-tools/"];

fn runtime_file(path: &str) -> bool {
    if path.contains("/tests/") || path.ends_with("/tests.rs") {
        return false;
    }
    path.starts_with("deploy/pm-host")
        || path.rsplit('/').next().unwrap().starts_with("Dockerfile")
        || matches!(path, "rust/Cargo.toml" | "rust/Cargo.lock")
        || CRATES.iter().any(|prefix| {
            path.strip_prefix(prefix).is_some_and(|p| {
                matches!(p, "Cargo.toml" | "build.rs")
                    || (p.starts_with("src/") && p.ends_with(".rs"))
            })
        })
}

// Rust runtime sources and Dockerfiles have zero Python exceptions.
fn forbidden(path: &str, line: &str) -> bool {
    static PY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:libpython|python|pypy|pip|pyo3|cpython|rustpython|virtualenv)[\d.]*\b|\.py[zc]?\b").unwrap()
    });
    let line = line.trim();
    if path.ends_with(".rs") {
        if line.starts_with("//") {
            return false;
        }
        static EXEC: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?:["' /]|^)(?:python|pypy|pip)[\d.]*(?:\.exe)?(?:["' ]|$)|\b(?:pyo3|cpython|libpython|rustpython)\b"#).unwrap()
        });
        return EXEC.is_match(line);
    }
    if line.starts_with('#') && !line.starts_with("#!") {
        return false;
    }
    PY.is_match(line)
}

#[test]
fn engine_runtime_stays_native() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut errors = vec![];
    for path in files().split_terminator('\0').filter(|p| runtime_file(p)) {
        let source = fs::read_to_string(root.join(path)).unwrap();
        for (n, line) in source.lines().enumerate() {
            if forbidden(path, line) {
                errors.push(format!("{path}:{}", n + 1));
            }
        }
    }
    assert!(errors.is_empty(), "Python runtime references: {errors:?}");
}

#[test]
fn catches_runtime_regressions() {
    for (path, line) in [
        (
            "rust/crates/pm-host/src/main.rs",
            r#"Command::new("/usr/bin/python3")"#,
        ),
        ("rust/crates/pm-host/build.rs", r#"Command::new("python")"#),
        (
            "rust/tools/pm-tools/src/bin/check-verifier-image.rs",
            r#"cmd.arg("python3");"#,
        ),
        (
            "rust/tools/pm-tools/Cargo.toml",
            r#"bridge = { package = "pyo3" }"#,
        ),
        (
            "deploy/pm-host.service.example",
            "ExecStartPre=/usr/bin/python3",
        ),
        ("Dockerfile", "RUN apt install python3"),
        ("deploy/Dockerfile.verifier", "COPY worker.pyz /opt/"),
    ] {
        assert!(runtime_file(path) && forbidden(path, line), "{path}");
    }
}
