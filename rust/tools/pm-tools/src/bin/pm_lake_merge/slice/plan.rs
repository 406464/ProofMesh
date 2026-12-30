use super::{Approval, Flags};
use crate::builder::{DagNodeSpec, DagSpec};
use crate::{opt_usize, req_flag};
use pm_service::verifier::assembly::multi_file::{
    MultiFileManifestSummary, MULTI_FILE_FORMAT_VERSION,
};
use std::collections::{BTreeMap, BTreeSet};

fn base(name: &str) -> bool {
    let leaf = name.rsplit('.').next().unwrap_or_default();
    matches!(leaf, "Shared" | "Contract") || leaf.starts_with("Vendor")
}

fn forbidden(name: &str) -> bool {
    name.split('.')
        .any(|v| v.eq_ignore_ascii_case("audit") || v.eq_ignore_ascii_case("root"))
}

pub(super) fn valid_name(name: &str) -> bool {
    name.len() <= 4089
        && name.split('.').count() <= 128
        && name.split('.').all(|part| {
            let upper = part.to_ascii_uppercase();
            part.len() <= 249
                && !matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !(upper.len() == 4
                    && (upper.starts_with("LPT") || upper.starts_with("COM"))
                    && upper.as_bytes()[3].is_ascii_digit())
                && part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

pub(super) fn plan<'a>(
    dag: &'a DagSpec,
    manifest: &MultiFileManifestSummary,
    approval: &Approval,
    flags: &Flags,
) -> Result<Vec<&'a DagNodeSpec>, String> {
    if dag.format_version != MULTI_FILE_FORMAT_VERSION
        || manifest.format_version != dag.format_version
        || dag.task_id != manifest.task_id
        || dag.merge_version != manifest.merge_version
        || dag.target != manifest.target
        || dag.task_id != approval.task_id
        || dag.merge_version != approval.merge_version
        || manifest.manifest_sha256 != approval.manifest_sha256
    {
        return Err("task, merge version or manifest mismatch".into());
    }
    let files: BTreeMap<_, _> = manifest.files.iter().map(|f| (&f.module_name, f)).collect();
    if files.len() != manifest.files.len() || files.len() != dag.modules.len() {
        return Err("manifest/DAG cardinality mismatch".into());
    }
    let mut nodes = BTreeMap::new();
    let mut paths = BTreeSet::new();
    let mut next: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut pending = BTreeMap::new();
    let mut ready = BTreeSet::new();
    for m in &dag.modules {
        let n = m.module_name.as_str();
        let path = n.replace('.', "/");
        let f = files
            .get(&m.module_name)
            .ok_or("module missing in manifest")?;
        if !valid_name(n)
            || m.rel_path != format!("{path}.lean")
            || m.olean_rel_path != format!("{path}.olean")
            || f.rel_path != m.rel_path
            || !paths.insert(path.to_ascii_lowercase())
            || nodes.insert(n, m).is_some()
            || m.deps.iter().collect::<BTreeSet<_>>().len() != m.deps.len()
        {
            return Err(format!("invalid or duplicate module {n}"));
        }
        pending.insert(n, m.deps.len());
        if m.deps.is_empty() {
            ready.insert(n);
        }
        for dep in &m.deps {
            next.entry(dep).or_default().push(n);
        }
    }
    let mut order = Vec::new();
    let mut depth = BTreeMap::new();
    while let Some(n) = ready.pop_first() {
        let m = nodes[n];
        order.push(m);
        depth.insert(
            n,
            m.deps
                .iter()
                .map(|d| depth[d.as_str()] + 1usize)
                .max()
                .unwrap_or(0),
        );
        for &child in next.get(n).into_iter().flatten() {
            let count = pending.get_mut(child).unwrap();
            *count -= 1;
            if *count == 0 {
                ready.insert(child);
            }
        }
    }
    if order.len() != nodes.len() {
        return Err("DAG has missing dependencies or cycles".into());
    }
    let mut selected = BTreeSet::new();
    let mode = req_flag(flags, "--slice")?;
    if mode != "allowlist"
        && (flags.contains_key("--module-prefix") || flags.contains_key("--modules"))
        || mode != "frozen-ancestors"
            && (flags.contains_key("--max-depth") || flags.contains_key("--min-fanout"))
    {
        return Err("selector not valid for this slice".into());
    }
    match mode {
        "base" => selected.extend(nodes.keys().copied().filter(|n| base(n))),
        "allowlist" => {
            for key in ["--module-prefix", "--modules"] {
                if let Some(list) = flags.get(key) {
                    for pat in list.split(',') {
                        if !valid_name(pat) {
                            return Err("expected dotted module names".into());
                        }
                        let mut found = false;
                        for &n in nodes.keys() {
                            if n == pat
                                || (key == "--module-prefix"
                                    && n.strip_prefix(pat).is_some_and(|s| s.starts_with('.')))
                            {
                                if forbidden(n) || nodes[n].is_audit {
                                    if n == pat || key == "--modules" {
                                        return Err(format!("excluded target {n}"));
                                    }
                                    continue;
                                }
                                found = true;
                                selected.insert(n);
                            }
                        }
                        if !found {
                            return Err(format!("unknown or excluded module {pat}"));
                        }
                    }
                }
            }
        }
        "frozen-ancestors" => {
            let min = opt_usize(flags, "--min-fanout", 2)?;
            if min == 0 {
                return Err("--min-fanout must be positive".into());
            }
            let max = opt_usize(flags, "--max-depth", 0)?;
            for (&n, m) in &nodes {
                if forbidden(n) || m.is_audit || base(n) {
                    continue;
                }
                let fanout = next
                    .get(n)
                    .into_iter()
                    .flatten()
                    .filter(|s| !forbidden(s) && !nodes[**s].is_audit)
                    .count();
                let wanted = if flags.contains_key("--max-depth") {
                    depth[n] <= max && (!flags.contains_key("--min-fanout") || fanout >= min)
                } else {
                    fanout >= min
                };
                if fanout > 0 && wanted {
                    selected.insert(n);
                }
            }
        }
        _ => return Err("invalid --slice".into()),
    }
    if selected.is_empty() {
        return Err("empty selection".into());
    }
    // One reverse pass computes the transitive closure without recursion.
    for m in order.iter().rev() {
        let n = m.module_name.as_str();
        if !selected.contains(n) {
            continue;
        }
        if forbidden(n) || m.is_audit || mode == "base" && !base(n) {
            return Err(format!("forbidden dependency {n}"));
        }
        let proof = approval
            .modules
            .get(n)
            .ok_or_else(|| format!("missing approval for {n}"))?;
        let approved_kind = match proof.kind.as_str() {
            "BASE" => base(n),
            "L1" | "GLUE" => mode != "base",
            _ => false,
        };
        if proof.status != "VERIFIED"
            || !approved_kind
            || proof.source_sha256 != files[&m.module_name].sha256
        {
            return Err(format!("unverified, pruned or stale module {n}"));
        }
        selected.extend(m.deps.iter().map(String::as_str));
    }
    order.retain(|m| selected.contains(m.module_name.as_str()));
    Ok(order)
}
