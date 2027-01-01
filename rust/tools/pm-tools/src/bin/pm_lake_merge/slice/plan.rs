use super::{Approval, Flags};
use crate::builder::{DagNodeSpec, DagSpec};
use crate::{opt_usize, req_flag};
use pm_service::verifier::assembly::multi_file::{
    MultiFileManifestSummary, MULTI_FILE_FORMAT_VERSION,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;

// v1 stores one .olean per source. With our fixed Lean flags (no --setup),
// only the header's first token can enable multi-part module output. Check
// approved source even for cache hits, where sidecars are already absent.
pub(super) fn require_legacy_module(name: &str, src: &[u8]) -> Result<(), String> {
    let mut text = std::str::from_utf8(src).map_err(|_| "invalid UTF-8")?;
    loop {
        text = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if text.starts_with("--") {
            text = text.split_once('\n').map_or("", |(_, rest)| rest);
        } else if let Some(rest) = text.strip_prefix("/-") {
            // Lean.Parser.Basic.whitespace consumes the third character of
            // ordinary comments before scanning nested /- ... -/ pairs.
            if rest.starts_with(['-', '!']) {
                return Ok(()); // doc comments are themselves command tokens
            }
            let mut chars = rest.chars();
            chars.next();
            let mut depth = 1;
            while depth > 0 {
                match chars.next() {
                    Some('/') if chars.as_str().starts_with('-') => depth += 1,
                    Some('-') if chars.as_str().starts_with('/') => depth -= 1,
                    Some(_) => continue,
                    None => return Err(format!("unterminated header comment in {name}")),
                }
                chars.next();
            }
            text = chars.as_str();
        } else {
            break;
        }
    }
    if text.strip_prefix("module").is_some_and(|tail| {
        !tail
            .starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '\'' | '!' | '?'))
    }) {
        return Err(format!(
            "unsupported Lean module header in {name}: cache v1 cannot export .olean.server and .olean.private"
        ));
    }
    Ok(())
}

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

// One exact module per line. Do not treat a typo or an empty review as a prefix.
fn read_allowlist(path: &Path) -> Result<BTreeSet<String>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("allowlist: {e}"))?;
    if !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
        return Err("expected a regular allowlist file up to 16 MiB".into());
    }
    let file = fs::File::open(path).map_err(|e| format!("allowlist: {e}"))?;
    let mut names = BTreeSet::new();
    for line in BufReader::new(file).lines() {
        let name = line.map_err(|e| format!("allowlist: {e}"))?;
        if !valid_name(&name) || !names.insert(name) || names.len() > 100_000 {
            return Err("invalid, duplicate or excessive allowlist entries".into());
        }
    }
    if names.is_empty() {
        return Err("empty allowlist file".into());
    }
    Ok(names)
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
        && (flags.contains_key("--module-prefix")
            || flags.contains_key("--modules")
            || flags.contains_key("--allowlist-file"))
        || mode != "frozen-ancestors"
            && (flags.contains_key("--max-depth") || flags.contains_key("--min-fanout"))
    {
        return Err("selector not valid for this slice".into());
    }
    match mode {
        "base" => selected.extend(nodes.keys().copied().filter(|n| base(n))),
        "allowlist" => {
            let mut exact = if let Some(file) = flags.get("--allowlist-file") {
                read_allowlist(Path::new(file))?
            } else {
                BTreeSet::new()
            };
            if let Some(list) = flags.get("--modules") {
                exact.extend(list.split(',').map(str::to_owned));
            }
            for name in exact {
                let (&n, m) = nodes
                    .get_key_value(name.as_str())
                    .ok_or_else(|| format!("unknown module {name}"))?;
                if forbidden(n) || m.is_audit {
                    return Err(format!("excluded target {n}"));
                }
                selected.insert(n);
            }
            if let Some(list) = flags.get("--module-prefix") {
                for pat in list.split(',') {
                    if !valid_name(pat) {
                        return Err("expected dotted module names".into());
                    }
                    let mut found = false;
                    for (&n, m) in nodes.range(pat..).take_while(|(n, _)| n.starts_with(pat)) {
                        if n != pat && !n[pat.len()..].starts_with('.') {
                            continue;
                        }
                        if forbidden(n) || m.is_audit {
                            if n == pat {
                                return Err(format!("excluded target {n}"));
                            }
                            continue;
                        }
                        found = true;
                        selected.insert(n);
                    }
                    if !found {
                        return Err(format!("unknown or excluded module {pat}"));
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

#[cfg(test)]
#[test]
fn only_the_initial_lean_header_selects_module_mode() {
    for source in [
        "module",
        "module-- header\npublic def x := 1",
        "\u{feff}-- heading\r\n/- α /- β -/ -/module/- note -/\n",
        "/-/- comment -/module\nprelude",
    ] {
        assert!(
            require_legacy_module("M", source.as_bytes()).is_err(),
            "{source}"
        );
    }
    for source in [
        "-- module\n/- module -/\nimport Module",
        "import Demo.moduleName\n#check Nat",
        "/-! module -/\ndef test := \"module\"",
        "module_name",
        "-- module",
    ] {
        require_legacy_module("M", source.as_bytes()).unwrap();
    }
    assert!(require_legacy_module("M", b"/- broken").is_err());
}
