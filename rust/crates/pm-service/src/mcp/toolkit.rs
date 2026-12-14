//! Deterministic, offline search over an operator-built toolkit snapshot
//! (`search_toolkit_catalog`), including reference-only research records.

use super::signatures::{
    contains_local_path, in_scope, is_valid_module_name, json_bytes, signature_index_ready,
    tokenize_needle, SignatureIndex, MAX_QUERY_BYTES, MAX_RESULTS, PAGE_BYTES,
};
use pm_domain::{DomainError, TaskScopeRecord};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::path::Path;

pub const SCHEMA_VERSION: i64 = 1;
pub const MAX_ENTRIES: usize = 2048;
pub const MAX_STRING_BYTES: usize = 4096;
pub const CATALOG_POLICY: &str = "This offline snapshot is reference material. \
Lean compilation remains the correctness authority. Import a module only when \
importable_in_task=true; direct_import also requires observed verifier_ready=true. \
Literature entries (literature_reference / literature_caveated) are ideas only and \
must never be treated as verified Lean axioms. Research entries are experimental \
records and cannot be imported as proofs.";

const UNAVAILABLE_HINT: &str = "No toolkit catalog is configured on this Host.";

#[derive(Debug, Clone, Default)]
pub struct ToolkitCatalog {
    pub available: bool,
    pub revision: Option<String>,
    pub source_repo: Option<String>,
    pub lean_toolchain: Option<String>,
    pub mathlib_rev: Option<String>,
    pub entries: Vec<Map<String, Value>>,
}

fn is_valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    (1..=128).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

fn is_hex40(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_source_repo(s: &str) -> bool {
    if let Some(rest) = s.strip_prefix("https://") {
        let b = rest.as_bytes();
        !b.is_empty()
            && b.len() <= 256
            && b[0].is_ascii_alphanumeric()
            && b.iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'/' | b'-'))
    } else {
        false
    }
}

fn is_valid_toolchain(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=128).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'/' | b'+' | b' ' | b'-')
        })
}

fn validate_text(
    val: &Value,
    field: &str,
    maximum: usize,
    allow_local_path: bool,
) -> Result<String, String> {
    let s = val
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= maximum)
        .ok_or_else(|| format!("invalid toolkit catalog {field}"))?;
    if !allow_local_path && contains_local_path(s) {
        return Err(format!("toolkit catalog {field} contains a local path"));
    }
    Ok(s.trim().to_string())
}

fn validate_relative_path(val: &Value, field: &str) -> Result<String, String> {
    let s = validate_text(val, field, 1024, false)?;
    let normalized = s.replace('\\', "/");
    if normalized.starts_with('/') || normalized.split('/').any(|p| p == "..") {
        return Err(format!("invalid toolkit catalog {field}"));
    }
    Ok(normalized)
}

fn validate_string_list(
    val: &Value,
    field: &str,
    maximum_items: usize,
    item_bytes: usize,
) -> Result<Vec<String>, String> {
    let arr = val
        .as_array()
        .filter(|a| a.len() <= maximum_items)
        .ok_or_else(|| format!("invalid toolkit catalog {field}"))?;
    let mut out = Vec::with_capacity(arr.len());
    let mut seen = BTreeSet::new();
    for item in arr {
        let s = item
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= item_bytes && !contains_local_path(s))
            .ok_or_else(|| format!("invalid toolkit catalog {field}"))?
            .trim()
            .to_string();
        if !seen.insert(s.clone()) {
            return Err(format!("duplicate toolkit catalog {field}"));
        }
        out.push(s);
    }
    Ok(out)
}

fn validate_entry(raw: &Value) -> Result<Map<String, Value>, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "toolkit catalog entry must be an object".to_string())?;
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .filter(|k| matches!(*k, "kit" | "barrier" | "literature" | "research"))
        .ok_or_else(|| {
            "toolkit catalog kind must be kit, barrier, literature, or research".to_string()
        })?;
    let (required, allowed): (&[&str], &[&str]) = match kind {
        "kit" => (
            &["id", "kind", "stage", "summary"],
            &[
                "id",
                "kind",
                "stage",
                "summary",
                "source_kind",
                "layer",
                "domain",
                "pure_mathlib",
                "symbols",
                "import",
                "imports",
                "axioms_ok",
                "doc_path",
                "path",
                "references",
                "checked_signature",
            ],
        ),
        "barrier" => (
            &["id", "kind", "category", "status", "title", "summary"],
            &[
                "id",
                "kind",
                "category",
                "status",
                "title",
                "summary",
                "quantitative_barrier",
                "tags",
                "toolkit_symbols",
            ],
        ),
        "research" => (
            &[
                "id",
                "kind",
                "title",
                "summary",
                "status",
                "target_task",
                "target_node",
                "deduction",
                "required_saving",
                "missing_inputs",
                "report_sha256",
            ],
            &[
                "id",
                "kind",
                "title",
                "summary",
                "status",
                "target_task",
                "target_node",
                "deduction",
                "required_saving",
                "missing_inputs",
                "report_sha256",
                "report_path",
                "tags",
                "probe_type",
                "rough_control_verdict",
                "config_sha256",
            ],
        ),
        _ => (
            &["id", "kind", "title", "summary"],
            &[
                "id",
                "kind",
                "title",
                "summary",
                "track",
                "year",
                "domains",
                "methods",
                "hypotheses",
                "related_barriers",
                "related_toolkit_modules",
                "audit_status",
                "provenance_tier",
                "unrefereed",
                "key_results",
                "digest_path",
                "tags",
            ],
        ),
    };
    if required.iter().any(|k| !obj.contains_key(*k))
        || obj.keys().any(|k| !allowed.contains(&k.as_str()))
    {
        return Err(format!("invalid {kind} fields"));
    }

    // Keep validated scalar flags (notably unrefereed) for ranking and compact replies.
    let mut entry = obj.clone();
    let id = obj["id"]
        .as_str()
        .filter(|s| is_valid_id(s))
        .ok_or_else(|| "invalid toolkit catalog id".to_string())?;
    entry.insert("id".into(), json!(id));
    entry.insert(
        "summary".into(),
        json!(validate_text(
            &obj["summary"],
            "summary",
            MAX_STRING_BYTES,
            false
        )?),
    );

    if kind == "kit" {
        for field in ["source_kind", "layer", "domain"] {
            if let Some(val) = obj.get(field) {
                if val.as_str().is_some_and(contains_local_path) {
                    entry.remove(field);
                } else {
                    entry.insert(
                        field.into(),
                        json!(validate_text(val, field, MAX_STRING_BYTES, false)?),
                    );
                }
            }
        }
        for field in ["doc_path", "path"] {
            if let Some(val) = obj.get(field) {
                entry.insert(field.into(), json!(validate_relative_path(val, field)?));
            }
        }
        entry.insert(
            "stage".into(),
            json!(validate_text(&obj["stage"], "stage", 128, false)?),
        );
        if let Some(val) = obj.get("symbols") {
            entry.insert(
                "symbols".into(),
                // Large kits (e.g. DIZeroFrequencyKit) export over 128 names.
                json!(validate_string_list(val, "symbols", 256, 1024)?),
            );
        }
        if let Some(val) = obj.get("references") {
            entry.insert(
                "references".into(),
                json!(validate_string_list(val, "references", 32, 1024)?),
            );
        }
        if let Some(val) = obj.get("checked_signature") {
            entry.insert(
                "checked_signature".into(),
                json!(validate_text(
                    val,
                    "checked_signature",
                    MAX_STRING_BYTES,
                    false
                )?),
            );
        }
        if let Some(val) = obj.get("import") {
            let imp = val
                .as_str()
                .filter(|s| is_valid_module_name(s))
                .ok_or_else(|| "invalid toolkit catalog import".to_string())?;
            entry.insert("import".into(), json!(imp));
        }
        if let Some(val) = obj.get("imports") {
            let imps = validate_string_list(val, "imports", 64, 256)?;
            if imps.iter().any(|m| !is_valid_module_name(m)) {
                return Err("invalid toolkit catalog imports".into());
            }
            entry.insert("imports".into(), json!(imps));
        }
        for field in ["pure_mathlib", "axioms_ok"] {
            if let Some(val) = obj.get(field) {
                if !val.is_boolean() {
                    return Err(format!("toolkit catalog {field} must be boolean"));
                }
            }
        }
    } else if kind == "barrier" {
        for field in ["category", "status"] {
            entry.insert(
                field.into(),
                json!(validate_text(&obj[field], field, 128, false)?),
            );
        }
        entry.insert(
            "title".into(),
            json!(validate_text(&obj["title"], "title", 512, false)?),
        );
        if let Some(val) = obj.get("quantitative_barrier") {
            if val.as_str().is_some_and(contains_local_path) {
                entry.remove("quantitative_barrier");
            } else {
                entry.insert(
                    "quantitative_barrier".into(),
                    json!(validate_text(
                        val,
                        "quantitative_barrier",
                        MAX_STRING_BYTES,
                        false
                    )?),
                );
            }
        }
        for field in ["tags", "toolkit_symbols"] {
            if let Some(val) = obj.get(field) {
                entry.insert(
                    field.into(),
                    json!(validate_string_list(val, field, 32, 1024)?),
                );
            }
        }
    } else if kind == "research" {
        let probe_fields = ["probe_type", "rough_control_verdict", "config_sha256"];
        if probe_fields.iter().any(|field| obj.contains_key(*field))
            && !probe_fields.iter().all(|field| obj.contains_key(*field))
        {
            return Err("research probe metadata must be complete".into());
        }
        for field in [
            "title",
            "target_task",
            "target_node",
            "deduction",
            "required_saving",
        ] {
            entry.insert(
                field.into(),
                json!(validate_text(&obj[field], field, MAX_STRING_BYTES, false)?),
            );
        }
        let status = validate_text(&obj["status"], "status", 128, false)?;
        if status != "numerical" && status != "conditional" && status != "lean_checked_reduction" {
            return Err("invalid research status".into());
        }
        entry.insert("status".into(), json!(status));
        let digest = obj["report_sha256"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| "invalid research report_sha256".to_string())?;
        entry.insert("report_sha256".into(), json!(digest));
        if let Some(value) = obj.get("probe_type") {
            let probe = value
                .as_str()
                .filter(|s| {
                    matches!(
                        *s,
                        "reflection_mobius" | "bilinear_type2" | "short_interval_entropy"
                    )
                })
                .ok_or_else(|| "invalid research probe_type".to_string())?;
            entry.insert("probe_type".into(), json!(probe));
        }
        if let Some(value) = obj.get("rough_control_verdict") {
            let verdict = value
                .as_str()
                .filter(|s| matches!(*s, "negative_finding" | "candidate_positive"))
                .ok_or_else(|| "invalid research rough_control_verdict".to_string())?;
            entry.insert("rough_control_verdict".into(), json!(verdict));
        }
        if let Some(value) = obj.get("config_sha256") {
            let hash = value
                .as_str()
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| "invalid research config_sha256".to_string())?;
            entry.insert("config_sha256".into(), json!(hash));
        }
        entry.insert(
            "missing_inputs".into(),
            json!(validate_string_list(
                &obj["missing_inputs"],
                "missing_inputs",
                32,
                1024
            )?),
        );
        if let Some(val) = obj.get("report_path") {
            entry.insert(
                "report_path".into(),
                json!(validate_relative_path(val, "report_path")?),
            );
        }
        if let Some(val) = obj.get("tags") {
            entry.insert(
                "tags".into(),
                json!(validate_string_list(val, "tags", 32, 256)?),
            );
        }
    } else {
        entry.insert(
            "title".into(),
            json!(validate_text(&obj["title"], "title", 512, false)?),
        );
        for field in ["track", "audit_status", "provenance_tier"] {
            if let Some(val) = obj.get(field) {
                entry.insert(field.into(), json!(validate_text(val, field, 128, false)?));
            }
        }
        if let Some(val) = obj.get("year") {
            let year = val
                .as_i64()
                .filter(|y| (1700..=2100).contains(y))
                .ok_or_else(|| "invalid toolkit catalog year".to_string())?;
            entry.insert("year".into(), json!(year));
        }
        if let Some(val) = obj.get("unrefereed") {
            if !val.is_boolean() {
                return Err("toolkit catalog unrefereed must be boolean".into());
            }
        }
        if let Some(val) = obj.get("digest_path") {
            entry.insert(
                "digest_path".into(),
                json!(validate_relative_path(val, "digest_path")?),
            );
        }
        for field in [
            "domains",
            "methods",
            "hypotheses",
            "related_barriers",
            "related_toolkit_modules",
            "tags",
        ] {
            if let Some(val) = obj.get(field) {
                entry.insert(
                    field.into(),
                    json!(validate_string_list(val, field, 32, 256)?),
                );
            }
        }
        if let Some(val) = obj.get("key_results") {
            entry.insert(
                "key_results".into(),
                json!(validate_string_list(val, "key_results", 16, 1024)?),
            );
        }
    }
    Ok(entry)
}

fn collapse_lower(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn str_list(entry: &Map<String, Value>, key: &str) -> Vec<String> {
    entry
        .get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn rank_entry(entry: &Map<String, Value>, needle: &str, tokens: &[String]) -> Option<(u8, String)> {
    let entry_id = entry
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let symbols_raw = if entry.contains_key("symbols") {
        str_list(entry, "symbols")
    } else if entry.contains_key("toolkit_symbols") {
        str_list(entry, "toolkit_symbols")
    } else {
        str_list(entry, "related_toolkit_modules")
    };
    let symbols: Vec<String> = symbols_raw.into_iter().map(|s| s.to_lowercase()).collect();

    if entry_id == needle {
        return Some((0, entry_id));
    }
    if symbols
        .iter()
        .any(|s| s == needle || s.ends_with(&format!(".{needle}")))
    {
        return Some((1, entry_id));
    }

    let mut modules = Vec::new();
    if let Some(imp) = entry.get("import").and_then(Value::as_str) {
        if !imp.is_empty() {
            modules.push(imp.to_string());
        }
    }
    modules.extend(str_list(entry, "imports"));
    if modules.iter().any(|m| {
        let ml = m.to_lowercase();
        ml == needle || ml.ends_with(&format!(".{needle}"))
    }) {
        return Some((2, entry_id));
    }

    let mut labels = Vec::new();
    for key in [
        "stage",
        "category",
        "status",
        "layer",
        "domain",
        "track",
        "audit_status",
        "provenance_tier",
        "target_task",
        "target_node",
        "report_path",
        "probe_type",
        "rough_control_verdict",
        "config_sha256",
    ] {
        if let Some(s) = entry.get(key).and_then(Value::as_str) {
            if !s.is_empty() {
                labels.push(s.to_string());
            }
        }
    }
    for key in [
        "tags",
        "domains",
        "methods",
        "hypotheses",
        "related_barriers",
    ] {
        labels.extend(str_list(entry, key));
    }
    labels.extend(modules);
    if labels.iter().any(|l| l.to_lowercase().contains(needle)) {
        return Some((3, entry_id));
    }
    if entry_id.contains(needle) || symbols.iter().any(|s| s.contains(needle)) {
        return Some((4, entry_id));
    }

    let mut descriptions: Vec<String> = ["title", "summary", "quantitative_barrier"]
        .iter()
        .filter_map(|k| entry.get(*k).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    descriptions.extend(str_list(entry, "key_results"));
    if descriptions
        .iter()
        .any(|d| d.to_lowercase().contains(needle))
    {
        return Some((5, entry_id));
    }

    let mut haystack_parts = vec![entry_id.clone()];
    haystack_parts.extend(symbols);
    haystack_parts.extend(labels);
    haystack_parts.extend(descriptions);
    let haystack = haystack_parts.join(" ").to_lowercase();
    if !tokens.is_empty() && tokens.iter().all(|t| haystack.contains(t.as_str())) {
        return Some((6, entry_id));
    }
    None
}

fn minimal_entry(entry: &Map<String, Value>) -> Value {
    let summary_full = entry
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let summary: String = summary_full.chars().take(512).collect();
    let mut out = Map::new();
    out.insert("id".into(), entry["id"].clone());
    out.insert("kind".into(), entry["kind"].clone());
    out.insert("summary".into(), json!(summary));
    out.insert("compacted".into(), json!(true));
    if let Some(imp) = entry
        .get("import")
        .filter(|v| !v.is_null() && v.as_str() != Some(""))
    {
        out.insert("import".into(), imp.clone());
    }
    for key in [
        "category",
        "status",
        "stage",
        "title",
        "track",
        "audit_status",
        "provenance_tier",
        "target_node",
        "report_path",
        "probe_type",
        "rough_control_verdict",
        "config_sha256",
        "unrefereed",
        "digest_path",
        "importable_in_task",
        "signature_index_ready",
        "verifier_ready_observed",
        "verifier_ready",
        "reuse_mode",
    ] {
        if let Some(v) = entry.get(key) {
            if !matches!(
                key,
                "category"
                    | "status"
                    | "stage"
                    | "title"
                    | "track"
                    | "audit_status"
                    | "provenance_tier"
                    | "digest_path"
            ) || v.as_str().is_some_and(|s| !s.is_empty())
            {
                out.insert(key.into(), v.clone());
            }
        }
    }
    Value::Object(out)
}

fn annotate_entry(
    entry: &Map<String, Value>,
    task: Option<&TaskScopeRecord>,
    sig_index: &SignatureIndex,
    verifier_ready: Option<&dyn Fn(&str) -> bool>,
) -> Map<String, Value> {
    let mut out = entry.clone();
    if out.get("kind").and_then(Value::as_str) == Some("barrier") {
        out.insert("reuse_mode".into(), json!("barrier_warning"));
        return out;
    }
    if out.get("kind").and_then(Value::as_str) == Some("literature") {
        let caveated = out.get("unrefereed").and_then(Value::as_bool) == Some(true)
            || out.get("audit_status").and_then(Value::as_str) == Some("VERIFIED_WITH_CAVEATS")
            || out.get("provenance_tier").and_then(Value::as_str)
                == Some("HIGH_RISK_PREPRINT_OR_AI");
        let mode = if caveated {
            "literature_caveated"
        } else {
            "literature_reference"
        };
        out.insert("reuse_mode".into(), json!(mode));
        return out;
    }
    if out.get("kind").and_then(Value::as_str) == Some("research") {
        out.insert("reuse_mode".into(), json!("research_reference"));
        return out;
    }
    let Some(module) = out
        .get("import")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        out.insert("reuse_mode".into(), json!("reference_or_request_import"));
        return out;
    };
    let importable = task.is_some_and(|t| in_scope(&module, &t.allowed_imports, &t.module_name));
    let sig_ready = signature_index_ready(sig_index, &module);
    let observed = verifier_ready.is_some();
    let v_ready = verifier_ready.is_some_and(|check| check(&module));
    let reuse_mode = if importable && observed && v_ready {
        "direct_import"
    } else {
        "reference_or_request_import"
    };
    out.insert("importable_in_task".into(), json!(importable));
    out.insert("signature_index_ready".into(), json!(sig_ready));
    out.insert("verifier_ready_observed".into(), json!(observed));
    out.insert("verifier_ready".into(), json!(v_ready));
    out.insert("reuse_mode".into(), json!(reuse_mode));
    out
}

impl ToolkitCatalog {
    pub fn empty_unavailable() -> Self {
        Self::default()
    }

    pub fn from_path(path: &Path) -> Result<Self, String> {
        let raw = super::read_catalog_file(path)?;
        Self::from_json_str(&raw)
    }

    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let payload: Value =
            serde_json::from_str(raw).map_err(|e| format!("invalid toolkit catalog json: {e}"))?;
        let obj = payload
            .as_object()
            .ok_or_else(|| "expected a toolkit catalog schema version 1 object".to_string())?;
        let expected_keys = [
            "schema_version",
            "revision",
            "source_repo",
            "lean_toolchain",
            "mathlib_rev",
            "entries",
        ];
        if obj.len() != expected_keys.len()
            || expected_keys.iter().any(|k| !obj.contains_key(*k))
            || obj["schema_version"].as_i64() != Some(SCHEMA_VERSION)
        {
            return Err("expected a toolkit catalog schema version 1 object".into());
        }
        let revision = obj["revision"]
            .as_str()
            .filter(|s| is_hex40(s))
            .ok_or_else(|| "invalid toolkit catalog revision".to_string())?
            .to_string();
        let source_repo = obj["source_repo"]
            .as_str()
            .filter(|s| is_valid_source_repo(s))
            .ok_or_else(|| "invalid toolkit catalog source_repo".to_string())?
            .to_string();
        let lean_toolchain = obj["lean_toolchain"]
            .as_str()
            .filter(|s| is_valid_toolchain(s))
            .ok_or_else(|| "invalid toolkit catalog lean_toolchain".to_string())?
            .to_string();
        let mathlib_rev = match &obj["mathlib_rev"] {
            Value::Null => None,
            Value::String(s) if is_hex40(s) => Some(s.clone()),
            _ => return Err("invalid toolkit catalog mathlib_rev".into()),
        };
        let raw_entries = obj["entries"]
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= MAX_ENTRIES)
            .ok_or_else(|| "invalid toolkit catalog entries".to_string())?;
        let mut entries = Vec::with_capacity(raw_entries.len());
        let mut seen_ids = BTreeSet::new();
        for raw_entry in raw_entries {
            let entry = validate_entry(raw_entry)?;
            let id = entry["id"].as_str().unwrap_or("").to_string();
            if !seen_ids.insert(id) {
                return Err("duplicate toolkit catalog id".into());
            }
            entries.push(entry);
        }
        Ok(Self {
            available: true,
            revision: Some(revision),
            source_repo: Some(source_repo),
            lean_toolchain: Some(lean_toolchain),
            mathlib_rev,
            entries,
        })
    }

    pub fn unavailable(&self, task_id: Option<&str>) -> Value {
        json!({
            "available": false,
            "task_id": task_id,
            "entries": [],
            "next_offset": Value::Null,
            "hint": UNAVAILABLE_HINT,
        })
    }

    pub(super) fn validate_search(
        query: &str,
        kind: Option<&str>,
        stage: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<(), DomainError> {
        if query.trim().is_empty() || query.len() > MAX_QUERY_BYTES {
            return Err(DomainError::BadRequest(format!(
                "query must be 1 to {MAX_QUERY_BYTES} UTF-8 bytes"
            )));
        }
        if let Some(k) = kind {
            if !matches!(k, "kit" | "barrier" | "literature" | "research") {
                return Err(DomainError::BadRequest(
                    "kind must be kit, barrier, literature, or research".into(),
                ));
            }
        }
        if let Some(st) = stage {
            if st.trim().is_empty() || st.len() > 128 {
                return Err(DomainError::BadRequest("invalid toolkit stage".into()));
            }
        }
        if !(1..=MAX_RESULTS).contains(&limit) {
            return Err(DomainError::BadRequest(format!(
                "limit must be an integer from 1 to {MAX_RESULTS}"
            )));
        }
        if offset < 0 {
            return Err(DomainError::BadRequest(
                "offset must be a nonnegative 63-bit integer".into(),
            ));
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn search(
        &self,
        query: &str,
        task_id: Option<&str>,
        task_scope: Option<&TaskScopeRecord>,
        sig_index: &SignatureIndex,
        verifier_ready: Option<&dyn Fn(&str) -> bool>,
        kind: Option<&str>,
        stage: Option<&str>,
        only_importable: bool,
        limit: i64,
        offset: i64,
    ) -> Result<Value, DomainError> {
        if !self.available {
            return Ok(self.unavailable(task_id));
        }
        Self::validate_search(query, kind, stage, limit, offset)?;
        let needle = collapse_lower(query);
        let tokens = tokenize_needle(&needle);
        let mut matches: Vec<(u8, String, &Map<String, Value>)> = Vec::new();
        for entry in &self.entries {
            if let Some(k) = kind {
                if entry.get("kind").and_then(Value::as_str) != Some(k) {
                    continue;
                }
            }
            if let Some(st) = stage {
                if entry.get("stage").and_then(Value::as_str) != Some(st) {
                    continue;
                }
            }
            if let Some((rank, entry_id)) = rank_entry(entry, &needle, &tokens) {
                matches.push((rank, entry_id, entry));
            }
        }
        matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let mut annotated = Vec::new();
        for (_, _, entry) in matches {
            let value = annotate_entry(entry, task_scope, sig_index, verifier_ready);
            if only_importable {
                let has_import = value
                    .get("import")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
                if !has_import {
                    continue;
                }
                if task_id.is_some()
                    && value.get("importable_in_task").and_then(Value::as_bool) != Some(true)
                {
                    continue;
                }
            }
            annotated.push(value);
        }

        let mut result = json!({
            "available": true,
            "schema_version": SCHEMA_VERSION,
            "revision": self.revision,
            "source_repo": self.source_repo,
            "lean_toolchain": self.lean_toolchain,
            "mathlib_rev": self.mathlib_rev,
            "task_id": task_id,
            "catalog_policy": CATALOG_POLICY,
            "entries": [],
            "next_offset": Value::Null,
        });
        let total = annotated.len();
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        if start >= total {
            return Ok(result);
        }
        let end = start.saturating_add(limit as usize).min(total);
        let mut page_entries: Vec<Value> = Vec::new();
        let mut next_cursor = Value::Null;
        for (idx, entry) in annotated[..end].iter().enumerate().skip(start) {
            let cursor = if idx + 1 < total {
                json!(idx + 1)
            } else {
                Value::Null
            };
            let entry_val = Value::Object(entry.clone());
            let mut candidate_entries = page_entries.clone();
            candidate_entries.push(entry_val.clone());
            let mut candidate = json!({
                "available": true,
                "schema_version": SCHEMA_VERSION,
                "revision": self.revision,
                "source_repo": self.source_repo,
                "lean_toolchain": self.lean_toolchain,
                "mathlib_rev": self.mathlib_rev,
                "task_id": task_id,
                "catalog_policy": CATALOG_POLICY,
                "entries": candidate_entries,
                "next_offset": cursor,
            });
            let mut chosen = entry_val;
            if json_bytes(&candidate) > PAGE_BYTES {
                if !page_entries.is_empty() {
                    break;
                }
                chosen = minimal_entry(entry);
                candidate = json!({
                    "available": true,
                    "schema_version": SCHEMA_VERSION,
                    "revision": self.revision,
                    "source_repo": self.source_repo,
                    "lean_toolchain": self.lean_toolchain,
                    "mathlib_rev": self.mathlib_rev,
                    "task_id": task_id,
                    "catalog_policy": CATALOG_POLICY,
                    "entries": [chosen.clone()],
                    "next_offset": cursor,
                });
            }
            if json_bytes(&candidate) > PAGE_BYTES {
                break;
            }
            page_entries.push(chosen);
            next_cursor = cursor;
        }
        result["entries"] = Value::Array(page_entries);
        result["next_offset"] = next_cursor;
        Ok(result)
    }
}

#[cfg(test)]
mod research_tests {
    use super::*;

    #[test]
    fn numerical_research_is_searchable_but_never_importable() {
        let raw = json!({
            "schema_version": 1,
            "revision": "a".repeat(40),
            "source_repo": "https://github.com/ProofMesh-org/ProofMesh",
            "lean_toolchain": "leanprover/lean4:v4.36.0",
            "mathlib_rev": null,
            "entries": [{
                "kind": "research", "id": "parity-control", "title": "Parity control",
                "summary": "Goldbach signed shift diagnostic", "status": "numerical",
                "target_task": "BlueLinnik", "target_node": "short2_simultaneous_peaks",
                "deduction": "No implication to the peak bound", "required_saving": "1.9 N D^2",
                "missing_inputs": ["uniform analytic estimate"],
                "report_sha256": "b".repeat(64),
                "probe_type": "reflection_mobius",
                "rough_control_verdict": "negative_finding",
                "config_sha256": "c".repeat(64)
            }]
        });
        let catalog = ToolkitCatalog::from_json_str(&raw.to_string()).unwrap();
        let result = catalog
            .search(
                "short2_simultaneous_peaks",
                None,
                None,
                &SignatureIndex::default(),
                None,
                Some("research"),
                None,
                false,
                5,
                0,
            )
            .unwrap();
        assert_eq!(result["entries"][0]["reuse_mode"], "research_reference");
        assert_eq!(result["entries"][0]["status"], "numerical");
        assert_eq!(result["entries"][0]["probe_type"], "reflection_mobius");
        assert_eq!(
            result["entries"][0]["rough_control_verdict"],
            "negative_finding"
        );
        assert_eq!(result["entries"][0]["config_sha256"], "c".repeat(64));
        assert_eq!(
            result["entries"][0]["deduction"],
            "No implication to the peak bound"
        );
        let importable = catalog
            .search(
                "parity",
                None,
                None,
                &SignatureIndex::default(),
                None,
                None,
                None,
                true,
                5,
                0,
            )
            .unwrap();
        assert_eq!(importable["entries"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn compacted_research_search_preserves_probe_metadata() {
        let inputs: Vec<String> = (0..12)
            .map(|i| format!("input-{i}-{}", "y".repeat(800)))
            .collect();
        let raw = json!({
            "schema_version": 1,
            "revision": "a".repeat(40),
            "source_repo": "https://github.com/ProofMesh-org/ProofMesh",
            "lean_toolchain": "leanprover/lean4:v4.36.0",
            "mathlib_rev": null,
            "entries": [{
                "kind": "research", "id": "parity-compact", "title": "Compact parity probe",
                "summary": "x".repeat(400), "status": "numerical",
                "target_task": "BlueLinnik", "target_node": "short2_simultaneous_peaks",
                "deduction": "No implication", "required_saving": "1.9 N D^2",
                "missing_inputs": inputs,
                "report_sha256": "b".repeat(64),
                "report_path": "docs/research/bilinear_type2.v02.report.json",
                "probe_type": "bilinear_type2",
                "rough_control_verdict": "negative_finding",
                "config_sha256": "c".repeat(64)
            }]
        });
        let catalog = ToolkitCatalog::from_json_str(&raw.to_string()).unwrap();
        let result = catalog
            .search(
                "bilinear_type2",
                None,
                None,
                &SignatureIndex::default(),
                None,
                Some("research"),
                None,
                false,
                5,
                0,
            )
            .unwrap();
        let hit = &result["entries"][0];
        assert_eq!(hit["compacted"], true);
        assert_eq!(hit["reuse_mode"], "research_reference");
        assert_eq!(hit["probe_type"], "bilinear_type2");
        assert_eq!(hit["rough_control_verdict"], "negative_finding");
        assert_eq!(hit["config_sha256"], "c".repeat(64));
        assert_eq!(hit["target_node"], "short2_simultaneous_peaks");
    }

    #[test]
    fn malformed_research_status_is_rejected() {
        let entry = json!({
            "kind": "research", "id": "bad", "title": "Bad", "summary": "Bad status",
            "status": "proved_by_samples", "target_task": "T", "target_node": "N",
            "deduction": "None", "required_saving": "Bound", "missing_inputs": [],
            "report_sha256": "a".repeat(64)
        });
        assert!(validate_entry(&entry).is_err());
    }

    #[test]
    fn malformed_research_probe_metadata_is_rejected() {
        let mut entry = json!({
            "kind": "research", "id": "bad", "title": "Bad", "summary": "Bad probe",
            "status": "numerical", "target_task": "T", "target_node": "N",
            "deduction": "None", "required_saving": "Bound", "missing_inputs": [],
            "report_sha256": "a".repeat(64), "probe_type": "arbitrary"
        });
        assert!(validate_entry(&entry).is_err());
        entry["probe_type"] = json!("reflection_mobius");
        entry["config_sha256"] = json!("c".repeat(64));
        entry["rough_control_verdict"] = json!("proved");
        assert!(validate_entry(&entry).is_err());
        entry["rough_control_verdict"] = json!("negative_finding");
        entry["config_sha256"] = json!("not-a-hash");
        assert!(validate_entry(&entry).is_err());
        entry["config_sha256"] = json!("c".repeat(64));
        assert!(validate_entry(&entry).is_ok());
        entry.as_object_mut().unwrap().remove("probe_type");
        assert!(validate_entry(&entry).is_err());
    }
}
