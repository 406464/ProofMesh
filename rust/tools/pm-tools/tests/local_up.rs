//! @author 署名：406464 — 大肥鱼 @ DeepSeek Harness
//!
//! Contract tests for the `local-up` binary. The PostgreSQL round-trip tests run
//! only when `PROOFMESH_DATABASE_URL` is set and a `pm-host` binary sits next to
//! `local-up`; set `PROOFMESH_REQUIRE_PG_TEST=1` to make missing prerequisites an
//! error instead of a skip (matching the repo's PG test convention).
use std::path::PathBuf;
use std::process::Command as StdCommand;

fn local_up() -> &'static str {
    env!("CARGO_BIN_EXE_local-up")
}

#[test]
fn help_prints_usage_and_exits_zero() {
    let output = StdCommand::new(local_up())
        .arg("--help")
        .output()
        .expect("run local-up --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("本地一键跑通"), "{stdout}");
    assert!(stdout.contains("--state-file"), "{stdout}");
}

#[test]
fn rejects_dangerous_or_incomplete_arguments() {
    for args in [
        vec!["--schema", "public"],
        vec!["--schema=public"],
        vec!["--keep", "--cleanup", "--state-file", "state.json"],
        vec!["--cleanup"],
        vec!["--project", "../x"],
        vec!["--project", "bad id"],
        vec!["--bench", "a/b"],
        vec!["--docker", "--dsn", "postgresql://u@127.0.0.1:5432/db"],
        vec!["--port", "70000"],
        vec!["--timeout", "0"],
        vec!["--unknown"],
    ] {
        let output = StdCommand::new(local_up())
            .args(&args)
            .output()
            .expect("run local-up");
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn pg_dsn() -> Option<String> {
    match std::env::var("PROOFMESH_DATABASE_URL") {
        Ok(dsn) if !dsn.trim().is_empty() => Some(dsn),
        _ => {
            if std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref() == Ok("1") {
                panic!("PROOFMESH_DATABASE_URL is required for the local-up PostgreSQL tests");
            }
            eprintln!("skipping local-up PostgreSQL tests: PROOFMESH_DATABASE_URL is not set");
            None
        }
    }
}

fn pm_host_next_to_binary() -> Option<PathBuf> {
    let exe = PathBuf::from(local_up());
    let name = if cfg!(windows) {
        "pm-host.exe"
    } else {
        "pm-host"
    };
    let host = exe.parent()?.join(name);
    if host.is_file() {
        return Some(host);
    }
    if std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref() == Ok("1") {
        panic!(
            "pm-host binary not built next to local-up: {} (run cargo build -p pm-host --bin pm-host)",
            host.display()
        );
    }
    eprintln!(
        "skipping local-up PostgreSQL tests: {} is not built (run cargo build --locked -p pm-host --bin pm-host)",
        host.display()
    );
    None
}

async fn schema_exists(dsn: &str, schema: &str) -> bool {
    use sqlx::Connection;
    let mut conn = sqlx::PgConnection::connect(dsn)
        .await
        .expect("connect PostgreSQL");
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_namespace WHERE nspname = $1)")
            .bind(schema)
            .fetch_one(&mut conn)
            .await
            .expect("query schema existence");
    let _ = conn.close().await;
    exists
}

#[tokio::test]
async fn quickstart_round_trip_cleans_up() {
    let Some(dsn) = pg_dsn() else {
        return;
    };
    let Some(host) = pm_host_next_to_binary() else {
        return;
    };
    let output = tokio::process::Command::new(local_up())
        .args(["--dsn", &dsn, "--host"])
        .arg(&host)
        .arg("--json")
        .output()
        .await
        .expect("run local-up");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stderr:\n{stderr}\nstdout:\n{stdout}"
    );
    // stdout must be exactly one JSON document (progress goes to stderr).
    let summary: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must be exactly one JSON document");
    assert_eq!(summary["ok"], true);
    assert_eq!(summary["project_id"], "local-demo");
    assert_eq!(summary["bench_id"], "local-demo");
    assert_eq!(summary["checks"]["anonymous_health_401"], true);
    assert_eq!(summary["checks"]["plan_health_200"], true);
    assert_eq!(summary["checks"]["host_token_requires_named_member"], true);
    assert_eq!(summary["checks"]["self_review_forbidden"], true);
    assert_eq!(summary["checks"]["delivery_replay_identical"], true);
    assert_eq!(summary["delivery"]["review_status"], "accepted");
    assert_eq!(summary["delivery"]["reviewer_id"], "Plan");
    assert_eq!(summary["delivery"]["verification_status"], "unverified");
    assert_eq!(summary["followup"]["status"], "OPEN");
    assert_eq!(summary["followup"]["verification_status"], "unverified");
    let schema = summary["schema"]
        .as_str()
        .expect("summary carries the temporary schema name");
    assert!(schema.starts_with("pm_localup_"), "{schema}");
    assert_eq!(schema.len(), "pm_localup_".len() + 32);
    assert!(!schema_exists(&dsn, schema).await, "schema must be dropped");
    assert!(stderr.contains("[migrate]"), "progress must go to stderr");
}

#[tokio::test]
async fn keep_then_cleanup_removes_schema_state_and_host() {
    let Some(dsn) = pg_dsn() else {
        return;
    };
    let Some(host) = pm_host_next_to_binary() else {
        return;
    };
    let output = tokio::process::Command::new(local_up())
        .args(["--dsn", &dsn, "--host"])
        .arg(&host)
        .args(["--keep", "--json"])
        .output()
        .await
        .expect("run local-up --keep");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stderr:\n{stderr}\nstdout:\n{stdout}"
    );
    let summary: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must be exactly one JSON document");
    let schema = summary["schema"].as_str().expect("schema").to_string();
    let state_file = summary["state_file"]
        .as_str()
        .expect("--keep output includes state_file");
    assert!(state_file.contains("proofmesh-local-up-"), "{state_file}");
    let state_path = PathBuf::from(state_file);
    assert!(state_path.is_file(), "state file must exist");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&state_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "state file must be private");
        let dir_mode = std::fs::metadata(state_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "state directory must be private");
    }
    assert!(schema_exists(&dsn, &schema).await, "kept schema must exist");

    let cleanup = tokio::process::Command::new(local_up())
        .args(["--cleanup", "--state-file"])
        .arg(&state_path)
        .arg("--json")
        .output()
        .await
        .expect("run local-up --cleanup");
    let cleanup_stdout = String::from_utf8_lossy(&cleanup.stdout);
    let cleanup_stderr = String::from_utf8_lossy(&cleanup.stderr);
    assert!(
        cleanup.status.success(),
        "stderr:\n{cleanup_stderr}\nstdout:\n{cleanup_stdout}"
    );
    let cleaned: serde_json::Value =
        serde_json::from_str(&cleanup_stdout).expect("cleanup stdout must be JSON");
    assert_eq!(cleaned["ok"], true);
    assert_eq!(cleaned["state_removed"], true, "{cleanup_stdout}");
    assert_eq!(cleaned["schema"], schema.as_str());
    assert!(
        !state_path.exists(),
        "state file must be removed after cleanup"
    );
    assert!(
        !schema_exists(&dsn, &schema).await,
        "schema must be dropped after cleanup"
    );
}
