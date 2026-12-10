//! Dual-run parity driver: contract routes and probes against two Hosts.
//!
//! Drives the #326 contract route table and probe branches (invalid-parameter
//! 400s, verifier 403) at `BENCH_PYTHON_BASE` and `BENCH_RUST_BASE`, compares
//! both views with the parity rules in `pm_bench::parity`, and checks each
//! probe against the status the contract pins. Exits non-zero on any diff,
//! contract violation or unreachable Host.
//!
//! Usage:
//! `BENCH_PYTHON_BASE=http://127.0.0.1:8000 BENCH_RUST_BASE=http://127.0.0.1:9000 \
//!  cargo run -p pm-bench --bin parity_run`
//! Env knobs: `BENCH_MEMBER_TOKEN` and `BENCH_VERIFIER_TOKEN` (optional; the
//! verifier probe is skipped with a notice when the verifier token is absent).
//!
//! @author 署名：406464 — 大肥鱼 @ DeepSeek Harness

use pm_bench::parity::{compare_views, DiffKind, ParityDiff, ProbeToken, View, PROBES};

async fn fetch(client: &reqwest::Client, base: &str, path: &str, token: Option<&str>) -> View {
    let url = format!("{}{}", base.trim_end_matches('/'), path);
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

fn token_for<'a>(
    role: ProbeToken,
    member: Option<&'a str>,
    verifier: Option<&'a str>,
) -> Option<&'a str> {
    match role {
        ProbeToken::Anonymous => None,
        ProbeToken::Member => member,
        ProbeToken::Verifier => verifier,
    }
}

fn contract_check(label: &str, view: &View, expect: u16) -> Option<ParityDiff> {
    if view.reachable && view.status != expect {
        return Some(ParityDiff {
            kind: DiffKind::Status,
            detail: format!("{label} got {} but the contract pins {expect}", view.status),
        });
    }
    None
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let python_base = std::env::var("BENCH_PYTHON_BASE").expect("BENCH_PYTHON_BASE required");
    let rust_base = std::env::var("BENCH_RUST_BASE").expect("BENCH_RUST_BASE required");
    let member = std::env::var("BENCH_MEMBER_TOKEN")
        .ok()
        .filter(|t| !t.trim().is_empty());
    let verifier = std::env::var("BENCH_VERIFIER_TOKEN")
        .ok()
        .filter(|t| !t.trim().is_empty());
    // Per-request timeout: a wedged Host must surface as an unreachable view,
    // never hang the parity run.
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()?;

    let mut failures = 0usize;
    for route in pm_bench::READ_ROUTES {
        let py = fetch(&client, &python_base, route.path, member.as_deref()).await;
        let rs = fetch(&client, &rust_base, route.path, member.as_deref()).await;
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
    for probe in PROBES {
        let token = token_for(probe.token, member.as_deref(), verifier.as_deref());
        if token.is_none() && probe.token != ProbeToken::Anonymous {
            println!("PROBE SKIP  {} (token not set)", probe.path);
            continue;
        }
        let py = fetch(&client, &python_base, probe.path, token).await;
        let rs = fetch(&client, &rust_base, probe.path, token).await;
        let mut diffs = compare_views(&py, &rs);
        diffs.extend(contract_check("python Host", &py, probe.expect));
        diffs.extend(contract_check("rust Host", &rs, probe.expect));
        if diffs.is_empty() {
            println!("PROBE OK    {} (expect {})", probe.path, probe.expect);
        } else {
            failures += diffs.len();
            println!("PROBE DIFF  {}", probe.path);
            for diff in &diffs {
                println!("            {:?} {}", diff.kind, diff.detail);
            }
        }
    }
    if failures > 0 {
        eprintln!("parity_run: {failures} diff(s) across routes and probes");
        std::process::exit(1);
    }
    Ok(())
}
