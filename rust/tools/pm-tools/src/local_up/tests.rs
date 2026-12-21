use super::flow::demo_manifest;
use super::host::{host_env, make_tokens};
use super::process::process_start_token;
use super::state::state_host_pid_port;
#[cfg(unix)]
use super::util::{create_private_dir, write_private_file};
use super::util::{
    new_container_name, new_schema_name, owned_container_name_valid, owned_schema_name_valid,
    redact_dsn, state_owned_schema,
};
use super::{parse_args, Options, SCHEMA_HEX_LEN, SCHEMA_PREFIX};
use serde_json::json;
use std::path::Path;

fn parse(args: &[&str]) -> std::result::Result<Option<Options>, String> {
    let owned: Vec<String> = args.iter().map(|value| value.to_string()).collect();
    parse_args(&owned)
}

#[test]
fn schema_names_are_owned_random_identifiers() {
    let schema = new_schema_name().unwrap();
    assert!(owned_schema_name_valid(&schema), "{schema}");
    assert_eq!(schema.len(), SCHEMA_PREFIX.len() + SCHEMA_HEX_LEN);
    assert!(schema.starts_with(SCHEMA_PREFIX));
}

#[test]
fn owned_schema_rejects_existing_or_injected_names() {
    let valid = new_schema_name().unwrap();
    for bad in [
        "public".to_string(),
        "pg_catalog".to_string(),
        "information_schema".to_string(),
        "pm_localup_".to_string(),
        "pm_localup_xyz".to_string(),
        format!("{SCHEMA_PREFIX}{}", "A".repeat(SCHEMA_HEX_LEN)),
        format!("{SCHEMA_PREFIX}{}", "g".repeat(SCHEMA_HEX_LEN)),
        format!("{valid}\"; DROP SCHEMA public CASCADE; --"),
        format!("{valid}_x"),
        format!("{valid}x"),
        String::new(),
    ] {
        assert!(!owned_schema_name_valid(&bad), "must reject {bad:?}");
    }
}

#[test]
fn container_names_are_owned_and_strict() {
    let name = new_container_name().unwrap();
    assert!(owned_container_name_valid(&name), "{name}");
    assert_eq!(name.len(), "pm-localup-".len() + 16);
    for bad in [
        "pm-pg16".to_string(),
        "pm_pg16".to_string(),
        "pm-localup-".to_string(),
        "pm-localup-abc".to_string(),
        format!("pm-localup-{}", "a".repeat(15)),
        format!("pm-localup-{}", "a".repeat(33)),
        format!("pm-localup-{}", "A".repeat(16)),
        format!("pm-localup-{}", "g".repeat(16)),
        "--force".to_string(),
        "-f".to_string(),
        format!("pm-localup-{};docker rm -f pm-pg16", "a".repeat(16)),
        format!(" {}", "a".repeat(16)),
    ] {
        assert!(!owned_container_name_valid(&bad), "must reject {bad:?}");
    }
    for good in [
        format!("pm-localup-{}", "0123456789abcdef"),
        format!("pm-localup-{}", "a".repeat(32)),
    ] {
        assert!(owned_container_name_valid(&good), "must accept {good:?}");
    }
}

#[test]
fn state_host_pid_port_rejects_out_of_range_values() {
    assert_eq!(
        state_host_pid_port(&json!({"pid": 123, "port": 4567})).unwrap(),
        (123, 4567)
    );
    assert_eq!(state_host_pid_port(&json!({})).unwrap(), (0, 0));
    assert!(state_host_pid_port(&json!({"pid": 4294967296u64, "port": 1})).is_err());
    assert!(state_host_pid_port(&json!({"pid": 1, "port": 65536})).is_err());
}

#[test]
fn state_owned_schema_requires_flag_and_generated_name() {
    let valid = new_schema_name().unwrap();
    let good = json!({"schema": valid, "schema_owned": true});
    assert_eq!(state_owned_schema(&good).unwrap(), valid);
    for bad in [
        json!({"schema": "public", "schema_owned": true}),
        json!({"schema": valid, "schema_owned": false}),
        json!({"schema": valid}),
        json!({"schema_owned": true}),
        json!({"schema": valid, "schema_owned": "true"}),
    ] {
        assert!(state_owned_schema(&bad).is_err(), "must reject {bad}");
    }
}

#[test]
fn defaults_parse() {
    let opts = parse(&[]).unwrap().unwrap();
    assert_eq!(opts.container, "pm-pg16");
    assert_eq!(opts.image, "postgres:16-alpine");
    assert_eq!(opts.port, 0);
    assert_eq!(opts.project, "local-demo");
    assert_eq!(opts.bench, "local-demo");
    assert_eq!(opts.timeout, 10.0);
    assert!(!opts.keep);
    assert!(!opts.cleanup);
    assert!(!opts.json);
}

#[test]
fn help_returns_none() {
    assert!(parse(&["--help"]).unwrap().is_none());
    assert!(parse(&["-h"]).unwrap().is_none());
}

#[test]
fn rejects_schema_override_and_unsafe_combinations() {
    for args in [
        vec!["--schema", "public"],
        vec!["--schema=public"],
        vec!["--keep", "--cleanup", "--state-file", "state.json"],
        vec!["--keep", "--state-file", "state.json"],
        vec!["--cleanup"],
        vec!["--project", "../x"],
        vec!["--project", "bad id"],
        vec!["--project", ".."],
        vec!["--bench", "a/b"],
        vec!["--docker", "--dsn", "postgresql://u@127.0.0.1:5432/db"],
        vec!["--keep=1"],
        vec!["--port", "70000"],
        vec!["--timeout", "0"],
        vec!["--timeout", "601"],
        vec!["--unknown"],
    ] {
        assert!(parse(&args).is_err(), "must reject {args:?}");
    }
}

#[test]
fn parses_full_flag_set() {
    let opts = parse(&[
        "--keep",
        "--json",
        "--no-build",
        "--host",
        "rust/target/debug/pm-host",
        "--dsn",
        "postgresql://u:p@127.0.0.1:5432/db",
        "--port=8787",
        "--project",
        "alpha",
        "--bench",
        "bench-1",
        "--timeout=2.5",
    ])
    .unwrap()
    .unwrap();
    assert!(opts.keep && opts.json && opts.no_build);
    assert_eq!(
        opts.host.as_deref(),
        Some(Path::new("rust/target/debug/pm-host"))
    );
    assert_eq!(
        opts.dsn.as_deref(),
        Some("postgresql://u:p@127.0.0.1:5432/db")
    );
    assert_eq!(opts.port, 8787);
    assert_eq!(opts.project, "alpha");
    assert_eq!(opts.bench, "bench-1");
    assert_eq!(opts.timeout, 2.5);
}

#[test]
fn host_env_uses_capabilities_without_legacy_route_vars() {
    let tokens = make_tokens("secret");
    let envs = host_env(
        "postgresql://u@127.0.0.1:5432/db",
        "pm_localup_test",
        1234,
        &tokens,
    );
    let var = |name: &str| {
        envs.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(var("PROOFMESH_CAPABILITIES"), Some("health,projects"));
    assert_eq!(var("PROOFMESH_RUST_ROUTES"), None);
    assert_eq!(var("PROOFMESH_RUST_TAKEOVER"), None);
    assert_eq!(var("PROOFMESH_FALLBACK_UPSTREAM"), None);
    assert_eq!(var("PROOFMESH_RUST_BIND"), Some("127.0.0.1:1234"));
    assert_eq!(var("PROOFMESH_RUST_PG_SCHEMA"), Some("pm_localup_test"));
    assert_eq!(var("PROOFMESH_RUST_HOST_TOKEN"), Some("Host-secret"));
    assert_eq!(
        var("PROOFMESH_RUST_MEMBER_TOKENS"),
        Some(
            "Plan:Plan-secret:planner;Author:Author-secret:planner;Ada:Ada-secret:prover;Worker:Worker-secret:trusted_verifier;Admin:Admin-secret:admin"
        )
    );
}

#[test]
fn cleanup_requires_state_file() {
    assert!(parse(&["--cleanup"]).is_err());
    let opts = parse(&["--cleanup", "--state-file", "s.json", "--json"])
        .unwrap()
        .unwrap();
    assert!(opts.cleanup);
    assert_eq!(opts.state_file.as_deref(), Some(Path::new("s.json")));
}

#[test]
fn dsn_password_is_redacted() {
    assert_eq!(
        redact_dsn("postgresql://proofmesh:secret@127.0.0.1:5432/proofmesh"),
        "postgresql://proofmesh:***@127.0.0.1:5432/proofmesh"
    );
    assert_eq!(
        redact_dsn("postgresql://proofmesh@127.0.0.1:5432/proofmesh"),
        "postgresql://proofmesh@127.0.0.1:5432/proofmesh"
    );
    assert_eq!(
        redact_dsn("postgresql://u@127.0.0.1:5432/db?password=secret&sslmode=require"),
        "postgresql://u@127.0.0.1:5432/db?password=***&sslmode=require"
    );
    assert_eq!(
        redact_dsn("postgresql://u:p@127.0.0.1:5432/db?sslmode=require&Password=secret"),
        "postgresql://u:***@127.0.0.1:5432/db?sslmode=require&Password=***"
    );
}

#[test]
fn demo_manifest_passes_domain_validation() {
    let value = demo_manifest("local-demo");
    let manifest: pm_domain::projects::BenchManifest =
        serde_json::from_value(value).expect("manifest shape");
    assert!(manifest.validate_for("local-demo").is_ok());
    assert!(manifest.validate_for("other-bench").is_err());
}

#[tokio::test]
async fn own_process_start_token_is_stable() {
    let pid = std::process::id();
    let first = process_start_token(pid).await;
    let second = process_start_token(pid).await;
    assert!(first.is_some(), "process start identity unavailable");
    assert_eq!(first, second);
}

#[cfg(unix)]
#[test]
fn state_dir_and_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = create_private_dir().unwrap();
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let file = dir.join("state.json");
    write_private_file(&file, b"{}").unwrap();
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let _ = std::fs::remove_dir_all(&dir);
}
