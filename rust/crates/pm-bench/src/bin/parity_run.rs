//! Dual-run parity driver: the same route requests against two running Hosts.
//!
//! Drives the #326 contract route table at `BENCH_PYTHON_BASE` and
//! `BENCH_RUST_BASE` and compares both views with the parity rules in
//! `pm_bench::parity`. Exits non-zero on any diff or unreachable Host.
//!
//! Usage:
//! `BENCH_PYTHON_BASE=http://127.0.0.1:8000 BENCH_RUST_BASE=http://127.0.0.1:9000 \
//!  cargo run -p pm-bench --bin parity_run`
//! Env knobs: `BENCH_MEMBER_TOKEN` (optional; auth routes then probe the 200
//! branch, otherwise the contract's anonymous 401 branch).
//!
//! @author 署名：406464 — 大肥鱼 @ DeepSeek Harness

use pm_bench::parity::{compare_views, View};
use pm_bench::RouteSpec;

async fn fetch(
    client: &reqwest::Client,
    base: &str,
    route: RouteSpec,
    token: Option<&str>,
) -> View {
    let url = format!("{}{}", base.trim_end_matches('/'), route.path);
    let mut request = client
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(t) = token {
        request = request.bearer_auth(t);
    }
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let body = response.bytes().await.unwrap_or_default();
            let parsed = serde_json::from_slice::<serde_json::Value>(&body);
            let body_ok = status == 200
                && content_type
                    .as_deref()
                    .is_some_and(|v| v.starts_with("application/json"))
                && parsed.is_ok();
            View {
                reachable: true,
                unreachable_reason: None,
                status,
                content_type,
                body: parsed.unwrap_or(serde_json::Value::Null),
                body_ok,
            }
        }
        Err(err) => View::unreachable(err.to_string()),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let python_base = std::env::var("BENCH_PYTHON_BASE").expect("BENCH_PYTHON_BASE required");
    let rust_base = std::env::var("BENCH_RUST_BASE").expect("BENCH_RUST_BASE required");
    let token = std::env::var("BENCH_MEMBER_TOKEN")
        .ok()
        .filter(|t| !t.trim().is_empty());
    // Per-request timeout: a wedged Host must surface as an unreachable view,
    // never hang the parity run.
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()?;

    let mut failures = 0usize;
    for route in pm_bench::READ_ROUTES {
        let py = fetch(&client, &python_base, *route, token.as_deref()).await;
        let rs = fetch(&client, &rust_base, *route, token.as_deref()).await;
        let diffs = compare_views(&py, &rs);
        if diffs.is_empty() {
            println!("PARITY OK   {}", route.path);
        } else {
            failures += diffs.len();
            println!("PARITY DIFF {}", route.path);
            for diff in &diffs {
                println!("            {:?} {}", diff.kind, diff.detail);
            }
        }
    }
    if failures > 0 {
        eprintln!("parity_run: {failures} diff(s) across the phase-one routes");
        std::process::exit(1);
    }
    Ok(())
}
