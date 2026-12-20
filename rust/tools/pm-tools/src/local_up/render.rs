use super::{Failure, Options, MANIFEST_VERSION};
use serde_json::{json, Value};

pub(super) fn print_summary(opts: &Options, summary: &Value) {
    if opts.json {
        match serde_json::to_string_pretty(summary) {
            Ok(rendered) => println!("{rendered}"),
            Err(_) => println!("{{\"ok\":false,\"error\":\"failed to serialize summary\"}}"),
        }
        return;
    }
    let host = summary.get("host").cloned().unwrap_or(Value::Null);
    let delivery = summary.get("delivery").cloned().unwrap_or(Value::Null);
    let followup = summary.get("followup").cloned().unwrap_or(Value::Null);
    let checks = summary.get("checks").cloned().unwrap_or(Value::Null);
    let binding = summary.get("binding").cloned().unwrap_or(Value::Null);
    let source = followup.get("source").cloned().unwrap_or(Value::Null);
    println!();
    println!("=== ProofMesh 本地一键跑通：PASS ===");
    println!(
        "host            {}  (pid {}, capabilities={})",
        host.get("base_url").and_then(Value::as_str).unwrap_or(""),
        host.get("pid").and_then(Value::as_u64).unwrap_or(0),
        host.get("capabilities")
            .and_then(Value::as_str)
            .unwrap_or("")
    );
    println!(
        "postgres        {}",
        summary
            .get("postgres_desc")
            .and_then(Value::as_str)
            .unwrap_or("")
    );
    println!(
        "schema          {}",
        summary.get("schema").and_then(Value::as_str).unwrap_or("")
    );
    println!(
        "migrate         {}",
        summary.get("migrate").and_then(Value::as_str).unwrap_or("")
    );
    println!(
        "project         {}  (owner={}; members=Author,Ada)",
        summary
            .get("project_id")
            .and_then(Value::as_str)
            .unwrap_or(""),
        summary
            .get("project")
            .and_then(|project| project.get("owner_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
    );
    println!(
        "manifest        {}@{}  revision={}",
        summary
            .get("bench_id")
            .and_then(Value::as_str)
            .unwrap_or(""),
        MANIFEST_VERSION,
        binding.get("revision").and_then(Value::as_i64).unwrap_or(0)
    );
    println!(
        "delivery        {}  v{}  sha256={}",
        delivery
            .get("delivery_id")
            .and_then(Value::as_str)
            .unwrap_or(""),
        delivery.get("version").and_then(Value::as_i64).unwrap_or(0),
        delivery
            .get("content_sha256")
            .and_then(Value::as_str)
            .unwrap_or("")
    );
    println!(
        "review          {} by {}  verification={}  evidence={}",
        delivery
            .get("review_status")
            .and_then(Value::as_str)
            .unwrap_or(""),
        delivery
            .get("reviewer_id")
            .and_then(Value::as_str)
            .unwrap_or(""),
        delivery
            .get("verification_status")
            .and_then(Value::as_str)
            .unwrap_or(""),
        delivery
            .get("evidence_level")
            .and_then(Value::as_str)
            .unwrap_or("")
    );
    println!(
        "reference       followup  status={}  verification={}  source={}:{}",
        followup.get("status").and_then(Value::as_str).unwrap_or(""),
        followup
            .get("verification_status")
            .and_then(Value::as_str)
            .unwrap_or(""),
        source.get("work_id").and_then(Value::as_str).unwrap_or(""),
        source
            .get("delivery_id")
            .and_then(Value::as_str)
            .unwrap_or("")
    );
    println!(
        "checks          {}",
        serde_json::to_string(&checks).unwrap_or_else(|_| "{}".to_string())
    );
    println!(
        "cleanup         {}",
        summary.get("cleanup").and_then(Value::as_str).unwrap_or("")
    );
    if let Some(state_file) = summary.get("state_file").and_then(Value::as_str) {
        println!("state_file      {state_file}");
    }
}

pub(super) fn render_cleanup_summary(summary: &Value) {
    println!(
        "[cleanup] 完成：schema={} 已清理。",
        summary.get("schema").and_then(Value::as_str).unwrap_or("")
    );
    println!(
        "host_killed={}  state_removed={}  state_file={}",
        summary
            .get("host_killed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        summary
            .get("state_removed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        summary
            .get("state_file")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    if let Some(log) = summary.get("log").and_then(Value::as_str) {
        if !log.is_empty() {
            println!("[cleanup] host 日志保留在：{log}");
        }
    }
}

pub(super) fn report_failure(opts: &Options, failure: &Failure) {
    if opts.json {
        let rendered = serde_json::to_string_pretty(&json!({
            "ok": false,
            "exit_code": failure.code,
            "error": failure.message,
        }))
        .unwrap_or_else(|_| "{\"ok\":false}".to_string());
        println!("{rendered}");
    } else {
        eprintln!("ERROR [{}]：{}", failure.code, failure.message);
        eprintln!("结果：FAIL");
    }
}
