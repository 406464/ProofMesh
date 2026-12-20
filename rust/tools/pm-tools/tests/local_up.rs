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
        vec!["--keep", "--state-file", "state.json"],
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

fn json_error(output: &std::process::Output) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let value: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("stdout must be JSON: {stdout:?}"));
    assert_eq!(value["ok"], false, "{stdout}");
    value
}

#[test]
fn json_argument_errors_emit_json_on_stdout() {
    for args in [
        vec!["--json", "--cleanup"],
        vec!["--json", "--schema", "public"],
        vec!["--json", "--keep", "--state-file", "state.json"],
    ] {
        let output = StdCommand::new(local_up())
            .args(&args)
            .output()
            .expect("run local-up");
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let value = json_error(&output);
        assert_eq!(value["exit_code"], 2, "{args:?}: {value}");
        assert!(
            value["error"].as_str().is_some_and(|text| !text.is_empty()),
            "{args:?}: {value}"
        );
    }
}

#[test]
fn occupied_explicit_port_fails_fast_with_json() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind probe port");
    let port = listener.local_addr().unwrap().port();
    let output = StdCommand::new(local_up())
        .args(["--port", &port.to_string(), "--json"])
        .output()
        .expect("run local-up");
    drop(listener);
    assert_eq!(
        output.status.code(),
        Some(5),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value = json_error(&output);
    assert_eq!(value["exit_code"], 5, "{value}");
    assert!(
        value["error"]
            .as_str()
            .is_some_and(|text| text.contains("--port")),
        "{value}"
    );
}

#[test]
fn cleanup_rejects_states_naming_foreign_containers() {
    let dir = tempfile::tempdir().expect("tempdir");
    for container in [
        "pm-pg16".to_string(),
        "--force".to_string(),
        format!("pm-localup-{}", "a".repeat(15)),
        format!("pm-localup-{}", "G".repeat(16)),
    ] {
        let state_path = dir.path().join("state.json");
        let state = serde_json::json!({
            "version": 1,
            "schema": format!("pm_localup_{}", "a".repeat(32)),
            "schema_owned": true,
            "dsn": "postgresql://proofmesh:proofmesh@127.0.0.1:5432/proofmesh",
            "pg_cleanup": {"kind": "docker", "container": container},
            "tokens": {},
            "host": {"pid": 0, "port": 0, "log": "", "start_token": null}
        });
        std::fs::write(&state_path, state.to_string()).unwrap();
        let output = StdCommand::new(local_up())
            .args(["--cleanup", "--state-file"])
            .arg(&state_path)
            .arg("--json")
            .output()
            .expect("run local-up --cleanup");
        assert_eq!(
            output.status.code(),
            Some(2),
            "{container}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value = json_error(&output);
        assert_eq!(value["exit_code"], 2, "{container}: {value}");
        assert!(
            value["error"]
                .as_str()
                .is_some_and(|text| text.contains("容器名")),
            "{container}: {value}"
        );
        assert!(state_path.is_file(), "invalid state must be left untouched");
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
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(
        state["host"]["base_url"], summary["host"]["base_url"],
        "state host.base_url must match the printed summary"
    );
    assert!(
        state["host"]["start_token"]
            .as_str()
            .is_some_and(|token| !token.is_empty()),
        "state must record a non-empty process start token"
    );

    // A tampered process identity must be refused without killing the live Host
    // or dropping its schema/state.
    let mut tampered = state.clone();
    tampered["host"]["start_token"] = serde_json::json!("tampered-start-token");
    let tampered_path = state_path.parent().unwrap().join("state-tampered.json");
    std::fs::write(&tampered_path, tampered.to_string()).unwrap();
    let refused = tokio::process::Command::new(local_up())
        .args(["--cleanup", "--state-file"])
        .arg(&tampered_path)
        .arg("--json")
        .output()
        .await
        .expect("run local-up --cleanup with tampered state");
    assert_eq!(
        refused.status.code(),
        Some(7),
        "stderr: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    let refused_json = json_error(&refused);
    assert_eq!(refused_json["exit_code"], 7, "{refused_json}");
    assert!(
        schema_exists(&dsn, &schema).await,
        "tampered cleanup must not drop the schema"
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .unwrap();
    let plan_token = state["tokens"]["Plan"]
        .as_str()
        .expect("Plan token in state");
    let base_url = state["host"]["base_url"]
        .as_str()
        .expect("base_url in state");
    let alive = client
        .get(base_url)
        .bearer_auth(plan_token)
        .send()
        .await
        .expect("probe kept Host");
    assert_eq!(
        alive.status().as_u16(),
        200,
        "tampered cleanup must not kill the Host"
    );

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
    assert_eq!(cleaned["host_killed"], true, "{cleanup_stdout}");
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
