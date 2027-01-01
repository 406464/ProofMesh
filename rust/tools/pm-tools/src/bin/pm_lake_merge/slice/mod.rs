//! Offline export. Reviewers pin approvals independently of the cache.
mod pack;
mod plan;
#[cfg(test)]
mod tests;

use crate::builder::{lean, verify, DagSpec};
use crate::cache::{
    compute_env_fingerprint, is_verifiable_baseline_sha256, CacheKeyInput, OleanCache,
};
use crate::{build_verify_opts, opt_usize, req_flag};
use pm_service::verifier::assembly::multi_file::{sha256_hex, MultiFileManifestSummary};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
type Flags = BTreeMap<String, String>;
const MAX_BYTES: usize = 180 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    task_id: String,
    project_id: Option<String>,
    merge_version: i32,
    manifest_sha256: String,
    dag_sha256: String,
    lean_toolchain: String,
    lake_manifest_sha256: String,
    env_fingerprint_sha256: Option<String>,
    modules: BTreeMap<String, ApprovedModule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovedModule {
    status: String,
    kind: String,
    source_sha256: String,
    olean_sha256: Option<String>,
}

#[derive(Serialize)]
struct Module {
    module_name: String,
    approval_kind: String,
    // Client #142 reads path. Discussion #6 names the archive path rel_path.
    path: String,
    rel_path: String,
    shard_asset: String,
    size_bytes: u64,
    source_sha256: String,
    olean_sha256: String,
    deps_merkle_sha256: String,
    cache_key: String,
}

fn approved_digest(s: &str) -> bool {
    s.len() == 64 && is_verifiable_baseline_sha256(s) && !s.bytes().any(|b| b.is_ascii_uppercase())
}

fn read(root: &Path, relative: &str) -> Result<Vec<u8>, String> {
    let mut path = root.to_owned();
    for part in relative.split('/') {
        path.push(part);
        if fs::symlink_metadata(&path)
            .map_err(|e| format!("{relative}: {e}"))?
            .file_type()
            .is_symlink()
        {
            return Err(format!("symlink in {relative}"));
        }
    }
    if !path.is_file() {
        return Err(format!("expected regular file: {relative}"));
    }
    fs::read(path).map_err(|e| e.to_string())
}

fn save(root: &Path, path: &str, bytes: &[u8]) -> Result<(), String> {
    let target = root.join(path);
    fs::create_dir_all(target.parent().unwrap())
        .and_then(|_| fs::write(target, bytes))
        .map_err(|e| e.to_string())
}

fn checked_dir(path: &Path) -> Result<PathBuf, String> {
    if !fs::symlink_metadata(path)
        .map_err(|e| e.to_string())?
        .is_dir()
    {
        return Err("expected non-symlink directory".into());
    }
    path.canonicalize().map_err(|e| e.to_string())
}

fn approved_inputs(
    root: &Path,
    flags: &Flags,
) -> Result<(Approval, DagSpec, MultiFileManifestSummary), String> {
    let pin = req_flag(flags, "--approval-sha256")?;
    let approval_file = Path::new(req_flag(flags, "--approval")?);
    if !fs::symlink_metadata(approval_file)
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("approval must be a file".into());
    }
    let raw = fs::read(approval_file).map_err(|e| e.to_string())?;
    if sha256_hex(&raw) != pin {
        return Err("approval digest mismatch".into());
    }
    let approval: Approval = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let dag_bytes = read(root, "dag.json")?;
    let lake = read(root, "lake-manifest.json")?;
    let tc = read(root, "lean-toolchain")?;
    let invalid_id =
        |id: &str| id.trim().is_empty() || id.len() > 512 || id.chars().any(char::is_control);
    if invalid_id(&approval.task_id)
        || approval.project_id.as_deref().is_some_and(invalid_id)
        || approval.merge_version < 0
        || sha256_hex(&dag_bytes) != approval.dag_sha256
        || sha256_hex(&lake) != approval.lake_manifest_sha256
        || !serde_json::from_slice::<serde_json::Value>(&lake).is_ok_and(|v| v.is_object())
        || !regex::Regex::new(r"^leanprover/lean4:v[0-9][0-9A-Za-z.+-]{0,90}$")
            .unwrap()
            .is_match(&approval.lean_toolchain)
        || std::str::from_utf8(&tc).map(str::trim) != Ok(approval.lean_toolchain.as_str())
    {
        return Err("approval does not match DAG or Lake baseline".into());
    }
    let manifest: MultiFileManifestSummary =
        serde_json::from_slice(&read(root, "manifest.json")?).map_err(|e| e.to_string())?;
    verify::check_manifest_digest(&manifest)?;
    let dag: DagSpec = serde_json::from_slice(&dag_bytes).map_err(|e| e.to_string())?;
    Ok((approval, dag, manifest))
}

pub(super) fn run(flags: &Flags) -> Result<(), String> {
    for key in flags.keys() {
        if !matches!(
            key.as_str(),
            "--project-dir"
                | "--out-dir"
                | "--approval"
                | "--approval-sha256"
                | "--slice"
                | "--module-prefix"
                | "--modules"
                | "--allowlist-file"
                | "--min-fanout"
                | "--max-depth"
                | "--cache-dir"
                | "--lean-bin"
                | "--lean-path"
                | "--sandbox"
                | "--bwrap-bin"
                | "--shard-bytes"
        ) {
            return Err(format!("unexpected flag {key}"));
        }
    }
    let cap = opt_usize(flags, "--shard-bytes", MAX_BYTES)?;
    if !(1..=MAX_BYTES).contains(&cap) {
        return Err("invalid shard size".into());
    }
    let root = checked_dir(Path::new(req_flag(flags, "--project-dir")?))?;
    let out = PathBuf::from(req_flag(flags, "--out-dir")?);
    if out.file_name().is_none() || out.try_exists().map_err(|e| e.to_string())? || out.is_symlink()
    {
        return Err("output must be a new directory".into());
    }
    let parent = checked_dir(
        out.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    let out = parent.join(out.file_name().unwrap());
    let cache = flags
        .get("--cache-dir")
        .map(|p| checked_dir(Path::new(p)))
        .transpose()?;
    if parent.starts_with(&root)
        || cache
            .as_ref()
            .is_some_and(|c| parent.starts_with(c) || c.starts_with(&root) || root.starts_with(c))
    {
        return Err("separate project, cache and output roots required".into());
    }
    let (approval, dag, manifest) = approved_inputs(&root, flags)?;
    let selected = plan::plan(&dag, &manifest, &approval, flags)?;
    if selected.len() > 100_000 {
        return Err("too many modules in one snapshot".into());
    }
    let temp = tempfile::tempdir_in(parent).map_err(|e| e.to_string())?;
    let project = temp.path().join("src");
    let build = temp.path().join("build");
    let dest = temp.path().join("dist");
    for dir in [&project, &build] {
        fs::create_dir(dir).map_err(|e| e.to_string())?;
    }
    let forbidden = regex::Regex::new(r"\b(sorry|admit|sorryAx|bySorry)\b").unwrap();
    let sizes: BTreeMap<_, _> = manifest
        .files
        .iter()
        .map(|f| (&f.module_name, f.bytes))
        .collect();
    for m in &selected {
        let src = read(&root, &m.rel_path)?;
        if src.len() as u64 != sizes[&m.module_name]
            || sha256_hex(&src) != approval.modules[&m.module_name].source_sha256
            || forbidden.is_match(std::str::from_utf8(&src).map_err(|_| "invalid UTF-8")?)
        {
            return Err(format!("changed or draft module {}", m.module_name));
        }
        plan::require_legacy_module(&m.module_name, &src)?;
        // Check the entire closure before starting Lean. A source digest alone
        // cannot authorize compiler output, including in direct-unsafe mode.
        if !approval.modules[&m.module_name]
            .olean_sha256
            .as_deref()
            .is_some_and(approved_digest)
        {
            return Err(format!(
                "missing approved artifact digest or invalid digest for {}",
                m.module_name
            ));
        }
        save(&project, &m.rel_path, &src)?;
    }
    let mut compiler = None;
    let env = if cache.is_some() {
        if ["--lean-path", "--lean-bin", "--sandbox", "--bwrap-bin"]
            .iter()
            .any(|f| flags.contains_key(*f))
        {
            return Err("choose either offline cache or isolated build".into());
        }
        approval
            .env_fingerprint_sha256
            .clone()
            .filter(|s| approved_digest(s))
            .ok_or("missing approved cache environment")?
    } else {
        let opts = build_verify_opts(flags, vec![], None)?;
        let baseline = opts.resolve_lean_path(&root)?;
        crate::sandbox::probe_sandbox(
            &opts.sandbox,
            &opts.lean_bin,
            &baseline.joined(None)?,
            temp.path(),
        )?;
        let path = baseline.joined(Some(&build))?;
        let version =
            lean::probe_lean_version(&opts.sandbox, &opts.lean_bin, &path, &project, &build)?;
        let expected = approval
            .lean_toolchain
            .strip_prefix("leanprover/lean4:v")
            .ok_or("unsupported Lean toolchain")?;
        if version.split([' ', ',']).nth(2) != Some(expected) {
            return Err("Lean binary version mismatch".into());
        }
        let fp = compute_env_fingerprint(&opts.lean_bin, &version, baseline.cache_dirs()?)?;
        if approval
            .env_fingerprint_sha256
            .as_ref()
            .is_some_and(|s| s != &fp)
        {
            return Err("environment mismatch".into());
        }
        compiler = Some((opts, path, baseline, version));
        fp
    };
    let mut states: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut modules = Vec::new();
    let mut total = 0u64;
    for m in selected {
        let name = &m.module_name;
        let proof = &approval.modules[name];
        let mut deps: Vec<_> = m
            .deps
            .iter()
            .map(|d| (d.clone(), states[d].0.clone(), states[d].1.clone()))
            .collect();
        deps.sort_unstable();
        let key = OleanCache::compute_key(&CacheKeyInput {
            task_id: &dag.task_id,
            toolchain: &approval.lean_toolchain,
            baseline_manifest_sha256: &approval.lake_manifest_sha256,
            env_fingerprint_sha256: &env,
            lean_args: verify::LEAN_COMPILE_FLAGS,
            module_name: name,
            rel_path: &m.rel_path,
            source_sha256: &proof.source_sha256,
            dep_states: &deps,
        });
        let bytes = if let Some(root) = &cache {
            OleanCache::read_export(root, &key, name)?
        } else {
            let (opts, path, _, _) = compiler.as_ref().unwrap();
            // Only this invocation's output is mounted writable under bwrap.
            // The checked dependency tree stays on the read-only LEAN_PATH.
            let output = tempfile::tempdir_in(temp.path()).map_err(|e| e.to_string())?;
            lean::compile_one_module(
                &opts.sandbox,
                &opts.lean_bin,
                path,
                &project,
                output.path(),
                m,
                &dag.target,
                opts.lean_threads,
                opts.memory_mb,
                opts.module_timeout_secs,
            )
            .map_err(|(_, _, detail)| detail)?;
            // Double-check the compiler's actual output as well as the header.
            for suffix in ["server", "private"] {
                let sidecar = output.path().join(format!("{}.{suffix}", m.olean_rel_path));
                match fs::symlink_metadata(sidecar) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.to_string()),
                    Ok(_) => return Err(format!("unsupported multipart .olean for {name}")),
                }
            }
            read(output.path(), &m.olean_rel_path)?
        };
        let hash = sha256_hex(&bytes);
        total += bytes.len() as u64;
        if bytes.is_empty()
            || total > 8 * 1024 * 1024 * 1024
            || bytes.len() > 2 * 1024 * 1024 * 1024
            || proof.olean_sha256.as_ref() != Some(&hash)
        {
            return Err(format!("invalid or unapproved artifact {name}"));
        }
        // Promote only the reviewed bytes. Never copy auxiliary compiler output.
        save(&build, &m.olean_rel_path, &bytes)?;
        states.insert(
            name.clone(),
            (hash.clone(), OleanCache::compute_module_state(&key, &hash)),
        );
        modules.push(Module {
            module_name: name.clone(),
            approval_kind: proof.kind.clone(),
            path: m.olean_rel_path.clone(),
            rel_path: m.olean_rel_path.clone(),
            shard_asset: String::new(),
            size_bytes: bytes.len() as u64,
            source_sha256: proof.source_sha256.clone(),
            olean_sha256: hash,
            deps_merkle_sha256: sha256_hex(&serde_json::to_vec(&deps).map_err(|e| e.to_string())?),
            cache_key: key,
        });
    }
    if let Some((opts, _, baseline, version)) = compiler {
        if compute_env_fingerprint(&opts.lean_bin, &version, baseline.cache_dirs()?)? != env {
            return Err("environment changed during build".into());
        }
    }
    modules.sort_by(|a, b| a.path.cmp(&b.path));
    fs::create_dir(&dest).map_err(|e| e.to_string())?;
    let shards = pack::write(&build, &dest, &mut modules, cap)?;
    let result = serde_json::json!({
        "schema_version": 1,
        "artifact_layout": "single-olean-v1",
        "task_id": dag.task_id,
        "project_id": approval.project_id,
        "merge_version": dag.merge_version,
        "manifest_sha256": approval.manifest_sha256,
        "approval_sha256": req_flag(flags,"--approval-sha256")?,
        "dag_sha256": approval.dag_sha256,
        "lean_toolchain": approval.lean_toolchain,
        "lake_manifest_sha256": approval.lake_manifest_sha256,
        "env_fingerprint_sha256": env,
        "slice": req_flag(flags,"--slice")?,
        "module_count": modules.len(),
        "modules": modules,
        "shards": shards
    });
    let json = serde_json::to_vec_pretty(&result).map_err(|e| e.to_string())?;
    if json.len() > MAX_BYTES {
        return Err("manifest too large".into());
    }
    save(&dest, "olean-manifest.v1.json", &json)?;
    fs::rename(dest, out).map_err(|e| e.to_string())
}
