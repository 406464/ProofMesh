//! Offline validation of a workbench `bench.json`.
//!
//! Uses the same `pm_domain::projects::BenchManifest` parser and validator as
//! the Host binding path, so a manifest that passes here is accepted by the
//! Host (assuming the same `bench_id` and schema). No database or Host
//! process is required.

use pm_domain::projects::BenchManifest;
use serde_json::json;
use std::collections::BTreeSet;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

const MAX_MANIFEST_BYTES: usize = 128 * 1024;

const USAGE: &str = "usage: check-bench-manifest [--bench-id ID] <bench.json>

Validate the manifest with the Host workbench rules and print a JSON summary.
--bench-id overrides the binding name checked against manifest.bench_id
(default: the manifest's own bench_id).";

fn read_manifest(path: &Path) -> io::Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    let mut limited = file.take((MAX_MANIFEST_BYTES + 1) as u64);
    let mut raw = Vec::new();
    limited.read_to_end(&mut raw)?;
    Ok(raw)
}

fn main() -> ExitCode {
    let mut bench_id: Option<String> = None;
    let mut file: Option<PathBuf> = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "--bench-id" => {
                let Some(value) = args.next() else {
                    eprintln!("check-bench-manifest: --bench-id expects one value");
                    return ExitCode::from(2);
                };
                if value.is_empty() || value.starts_with('-') {
                    eprintln!("check-bench-manifest: --bench-id expects one value");
                    return ExitCode::from(2);
                }
                if bench_id.replace(value).is_some() {
                    eprintln!("check-bench-manifest: --bench-id given more than once");
                    return ExitCode::from(2);
                }
            }
            _ if arg.starts_with("--bench-id=") => {
                let value = &arg["--bench-id=".len()..];
                if value.is_empty() || bench_id.replace(value.to_owned()).is_some() {
                    eprintln!("check-bench-manifest: invalid or repeated --bench-id");
                    return ExitCode::from(2);
                }
            }
            _ if arg.starts_with('-') => {
                eprintln!("check-bench-manifest: unrecognized argument {arg}");
                return ExitCode::from(2);
            }
            _ if file.is_none() => file = Some(PathBuf::from(arg)),
            _ => {
                eprintln!("check-bench-manifest: provide exactly one manifest path");
                return ExitCode::from(2);
            }
        }
    }
    let Some(file) = file else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let raw = match read_manifest(&file) {
        Ok(raw) => raw,
        Err(error) => {
            eprintln!(
                "check-bench-manifest: cannot read {}: {error}",
                file.display()
            );
            return ExitCode::FAILURE;
        }
    };
    if raw.len() > MAX_MANIFEST_BYTES {
        eprintln!(
            "check-bench-manifest: exceeds {MAX_MANIFEST_BYTES} bytes (project_body_too_large)"
        );
        return ExitCode::FAILURE;
    }
    let manifest: BenchManifest = match serde_json::from_slice(&raw) {
        Ok(manifest) => manifest,
        Err(error) => {
            eprintln!("check-bench-manifest: invalid manifest JSON: {error}");
            return ExitCode::FAILURE;
        }
    };
    let target = bench_id.as_deref().unwrap_or(&manifest.bench_id);
    if let Err(reason) = manifest.validate_for(target) {
        eprintln!("check-bench-manifest: invalid manifest: {reason}");
        return ExitCode::FAILURE;
    }
    let mut capabilities = BTreeSet::new();
    for kind in manifest.delivery_kinds.values() {
        if let Some(primary) = kind.get("auto_verify_capability").and_then(|v| v.as_str()) {
            capabilities.insert(primary.to_owned());
        }
        if let Some(extra) = kind.get("capabilities").and_then(|v| v.as_array()) {
            for capability in extra.iter().filter_map(|v| v.as_str()) {
                capabilities.insert(capability.to_owned());
            }
        }
    }
    println!(
        "{}",
        json!({
            "bench_id": manifest.bench_id,
            "version": manifest.version,
            "work_kinds": manifest.work_kinds.keys().collect::<Vec<_>>(),
            "delivery_kinds": manifest.delivery_kinds.keys().collect::<Vec<_>>(),
            "capabilities": capabilities,
        })
    );
    ExitCode::SUCCESS
}
