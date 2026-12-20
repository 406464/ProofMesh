//! Account, Prover instance, GitHub Session/PAT, admin control, and schema migration domain types.
//!
//! Strictly I/O-free and framework-free. The external identity contract is intentionally small:
//! GitHub web session, `pmt_` personal access token, and three roles (`member` / `maintainer` /
//! `admin`). Existing Prover/Verifier services keep their internal capability names; helpers here
//! map the three public roles onto those names without touching Verifier/Goldbach/Projects logic.

use crate::DomainError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

// ---------------------------------------------------------------------------
// Schema migration handover contract
// ---------------------------------------------------------------------------

/// Baseline version recorded when base DDL is installed. Ordered migrations start at 1.
pub const SCHEMA_MIGRATION_BASELINE_VERSION: i32 = 0;
pub const SCHEMA_MIGRATION_BASELINE_NAME: &str = "base-ddl";
pub const SCHEMA_MIGRATION_BASELINE_CHECKSUM: &str = "";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedMigrationRecord {
    pub version: i32,
    pub name: String,
    pub applied_at: f64,
    pub checksum: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationDefinition {
    pub version: i32,
    pub name: String,
    pub sql: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MigrationCheckReport {
    pub baseline_recorded: bool,
    pub highest_version: i32,
    pub recorded: Vec<RecordedMigrationRecord>,
    pub adopted_checksums: Vec<i32>,
    pub ahead_versions: Vec<i32>,
    pub missing_versions: Vec<i32>,
}

/// One ordered migration embedded in the Rust schema bundle.
///
/// `checksum` is the Python-compatible `sha256(name + "\0" + sql)` fingerprint;
/// the Rust migrator recomputes it before trusting the bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaMigrationDefinition {
    pub version: i32,
    pub name: String,
    pub sql: String,
    pub checksum: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaMigrationBaseline {
    pub version: i32,
    pub name: String,
    pub checksum: String,
}

/// Portable snapshot of the PostgreSQL schema and ordered migration history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaMigrationBundle {
    pub format: u32,
    pub base_schema: String,
    pub triggers: String,
    pub migration_table_sql: String,
    pub migration_table_upgrade_sql: String,
    pub baseline: SchemaMigrationBaseline,
    pub migrations: Vec<SchemaMigrationDefinition>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationApplyReport {
    pub applied_versions: Vec<i32>,
    pub adopted_versions: Vec<i32>,
    pub highest_version: i32,
    pub baseline_recorded: bool,
}

// ---------------------------------------------------------------------------
// Prover instances (/api/me/agents/*)
// ---------------------------------------------------------------------------

pub const PROVER_MAX_INSTANCES: i32 = 32;
pub const PROVER_HEARTBEAT_TTL_SECS: f64 = 60.0;
pub const PROVER_HANDOFF_COOLDOWN_SECS: f64 = 60.0;
pub const PROVER_SESSION_PREFIX: &str = "pm_agent_";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProverInstanceRow {
    pub member_id: String,
    pub slot: i32,
    pub agent_id: String,
    pub enabled: bool,
    pub session_hash: Option<String>,
    pub issuer_hash: Option<String>,
    pub last_seen_at: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProverLeaseEntry {
    pub claimed_by: String,
    pub node_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProverSnapshotRaw {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goldbach_points: Option<serde_json::Value>,
    pub instances: Vec<ProverInstanceRow>,
    pub active_leases: Vec<ProverLeaseEntry>,
    pub solved_last_hour: std::collections::BTreeMap<String, i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProverAgentView {
    pub slot: i32,
    pub agent_id: String,
    pub enabled: bool,
    pub status: String,
    pub node_id: Option<String>,
    pub last_seen_at: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub solved_hour: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProverInstancesSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goldbach_points: Option<serde_json::Value>,
    pub desired_count: usize,
    pub max_instances: i32,
    pub lease_limit: i64,
    pub active_leases: usize,
    pub agents: Vec<ProverAgentView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub online_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub solved_hour: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProverConfigureCommand {
    Count(i32),
    Stop(Vec<i32>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProverAttachResult {
    pub agent_id: String,
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProverPulseResult {
    #[serde(skip)]
    pub agent_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broadcasts: Option<serde_json::Value>,
    pub stop: bool,
    pub enabled: bool,
    pub node_id: Option<String>,
}

/// A Prover instance can only be attached by an ordinary issuer credential; the old
/// device-issuer special case is retired with the device flow.
#[derive(Clone, Copy)]
pub enum ProverIssuer<'a> {
    Other(&'a str),
}

// ---------------------------------------------------------------------------
// GitHub Session + Personal Access Token (pmt_) + three public roles
// ---------------------------------------------------------------------------

pub const GITHUB_SESSION_COOKIE: &str = "__Host-proofmesh_session";
pub const GITHUB_WEB_TOKEN_PREFIX: &str = "pm_web_";
pub const PERSONAL_ACCESS_TOKEN_PREFIX: &str = "pmt_";
pub const GITHUB_FLOW_TTL_SECS: f64 = 600.0;
pub const GITHUB_SESSION_TTL_SECS: f64 = 8.0 * 3600.0;

pub const GITHUB_ROLE_MEMBER: &str = "member";
pub const GITHUB_ROLE_MAINTAINER: &str = "maintainer";
pub const GITHUB_ROLE_ADMIN: &str = "admin";
pub const GITHUB_ROLES: [&str; 3] = [
    GITHUB_ROLE_MEMBER,
    GITHUB_ROLE_MAINTAINER,
    GITHUB_ROLE_ADMIN,
];

/// Validate the public three-role vocabulary. Old capability names are never accepted
/// from an admin request or a join request; migration 0023 normalizes stored rows.
pub fn validate_github_role(raw: &str) -> Result<String, DomainError> {
    if GITHUB_ROLES.contains(&raw) {
        Ok(raw.to_string())
    } else {
        Err(DomainError::BadRequest(
            "role must be member, maintainer, or admin".into(),
        ))
    }
}

/// Normalize a stored role (including pre-cutover rows in tests) to the public role.
pub fn normalize_github_role(raw: &str) -> Option<&'static str> {
    match raw {
        "admin" => Some(GITHUB_ROLE_ADMIN),
        "maintainer" | "planner" => Some(GITHUB_ROLE_MAINTAINER),
        "member" | "prover" | "verifier" | "draft_verifier" | "trusted_verifier" => {
            Some(GITHUB_ROLE_MEMBER)
        }
        _ => None,
    }
}

/// Read the highest public role from a stored JSON role list. Empty means the
/// membership was removed (tombstone) and returns None.
pub fn github_role_from_roles(roles: &[String]) -> Option<&'static str> {
    let mut best: Option<&'static str> = None;
    for raw in roles {
        let Some(role) = normalize_github_role(raw) else {
            continue;
        };
        if best.is_none_or(|current| role_rank(role) > role_rank(current)) {
            best = Some(role);
        }
    }
    best
}

fn role_rank(role: &str) -> u8 {
    match role {
        GITHUB_ROLE_ADMIN => 3,
        GITHUB_ROLE_MAINTAINER => 2,
        GITHUB_ROLE_MEMBER => 1,
        _ => 0,
    }
}

/// Translate a public role to the internal capability names consumed by existing
/// Prover/Verifier/Planner services. This is deliberately confined to the auth
/// boundary so Verifier/Goldbach/Projects business logic remains unchanged.
pub fn internal_roles_for_github_role(role: &str) -> Result<Vec<String>, DomainError> {
    let roles: &[&str] = match role {
        GITHUB_ROLE_MEMBER => &["prover", "draft_verifier"],
        GITHUB_ROLE_MAINTAINER => &["planner", "trusted_verifier"],
        GITHUB_ROLE_ADMIN => &["admin", "trusted_verifier"],
        _ => {
            return Err(DomainError::BadRequest(
                "role must be member, maintainer, or admin".into(),
            ))
        }
    };
    Ok(roles.iter().map(|r| (*r).to_string()).collect())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitHubManagement {
    List,
    Roles { uid: i64, role: String },
    Remove { uid: i64 },
}

/// Account snapshot returned after reads and writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubAccountRead {
    pub work: serde_json::Value,
    pub verifier_history: Vec<serde_json::Value>,
    pub verifier_mode: String,
    pub github_id: i64,
    pub login: String,
    pub member_id: Option<String>,
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitHubAuditEntry {
    pub id: i64,
    pub actor: String,
    pub action: String,
    pub github_id: Option<i64>,
    pub member_id: Option<String>,
    pub at: f64,
}

// ---------------------------------------------------------------------------
// Personal access tokens (`pmt_`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersonalAccessTokenRecord {
    pub token_id: String,
    pub token_hint: String,
    pub member_id: String,
    pub role: String,
    pub created_at: f64,
    pub revoked_at: Option<f64>,
    pub last_used_at: Option<f64>,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreatedPersonalAccessToken {
    #[serde(flatten)]
    pub record: PersonalAccessTokenRecord,
    pub token: String,
}

// ---------------------------------------------------------------------------
// Global notices
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublishNoticeInput {
    pub publisher: String,
    pub request_key: String,
    pub body: String,
    pub audience: String,
    pub level: String,
    pub public: bool,
    pub action: String,
    pub task_id: Option<String>,
    pub starts_at: Option<f64>,
    pub expires_at: Option<f64>,
    pub deadline: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublishNoticeDbParams {
    pub publisher: String,
    pub request_key: String,
    pub body: String,
    pub audience: String,
    pub level: String,
    pub public: bool,
    pub action: String,
    pub task_id: Option<String>,
    pub starts_at: Option<f64>,
    pub expires_at: Option<f64>,
    pub deadline: Option<f64>,
    pub now: f64,
}

// ---------------------------------------------------------------------------
// Pure contract validators
// ---------------------------------------------------------------------------

/// Validate `member_id`: `^[A-Za-z0-9][A-Za-z0-9._-]{0,31}$` (ASCII, trimmed).
pub fn validate_member_id(raw: &str) -> Result<String, DomainError> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= 32
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !valid {
        return Err(DomainError::BadRequest(
            "invalid member_id (expected 1 to 32 ASCII letters, digits, dots, underscores or hyphens)"
                .into(),
        ));
    }
    Ok(trimmed.to_string())
}

pub fn validate_prover_slot(slot: i32) -> Result<i32, DomainError> {
    if !(1..=PROVER_MAX_INSTANCES).contains(&slot) {
        return Err(DomainError::BadRequest(format!(
            "slot must be an integer from 1 to {PROVER_MAX_INSTANCES}"
        )));
    }
    Ok(slot)
}

/// Format a credential hint as `<first 6 chars>…<last 4 chars>`.
pub fn secret_hint(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() <= 10 {
        return format!("{secret}…");
    }
    let prefix: String = chars[..6].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}…{suffix}")
}

/// True if `role` is one of the internal verifier capability names kept for
/// Verifier service compatibility.
pub fn is_verifier_role(role: &str) -> bool {
    matches!(role, "verifier" | "trusted_verifier" | "draft_verifier")
}

/// Internal capability-list validator retained for Verifier/Goldbach compatibility.
pub fn validate_member_roles(
    roles: &[String],
    declared_primary: Option<&str>,
) -> Result<(String, Vec<String>), DomainError> {
    if roles.is_empty() {
        return Err(DomainError::BadRequest("invalid member roles".into()));
    }
    let mut unique = BTreeSet::new();
    for r in roles {
        if !matches!(
            r.as_str(),
            "prover" | "planner" | "admin" | "verifier" | "trusted_verifier" | "draft_verifier"
        ) {
            return Err(DomainError::BadRequest("invalid member roles".into()));
        }
        unique.insert(r.clone());
    }
    let verifier_count = unique.iter().filter(|r| is_verifier_role(r)).count();
    let primary_roles: Vec<&String> = unique.iter().filter(|r| !is_verifier_role(r)).collect();
    if verifier_count > 1 {
        return Err(DomainError::BadRequest("conflicting verifier roles".into()));
    }
    if primary_roles.len() > 1 {
        return Err(DomainError::BadRequest("conflicting primary roles".into()));
    }
    let primary = primary_roles
        .first()
        .copied()
        .or_else(|| unique.iter().next())
        .cloned()
        .ok_or_else(|| DomainError::BadRequest("invalid member roles".into()))?;
    if let Some(declared) = declared_primary {
        if declared != primary {
            return Err(DomainError::BadRequest(
                "role must match the primary role".into(),
            ));
        }
    }
    Ok((primary, unique.into_iter().collect()))
}

/// Detect ProofMesh credential patterns, including retired prefixes retained for log scrubbing.
pub fn contains_proofmesh_secret(text: &str) -> bool {
    const PREFIXES: &[(&str, usize)] = &[
        ("pmi_", 24),
        ("pm_device_", 43),
        ("pm_dev_", 43),
        ("pm_setup_", 43),
        ("pm_recovery_", 43),
        ("pm_web_", 43),
        ("pm_agent_", 43),
        ("pm_inst_", 43),
        ("pmx_", 43),
        ("pmt_", 43),
        ("pm_", 43),
    ];
    let bytes = text.as_bytes();
    for &(prefix, suffix_len) in PREFIXES {
        let pbytes = prefix.as_bytes();
        let total = pbytes.len() + suffix_len;
        if bytes.len() < total {
            continue;
        }
        let mut idx = 0;
        while idx + total <= bytes.len() {
            if &bytes[idx..idx + pbytes.len()] == pbytes {
                let tail = &bytes[idx + pbytes.len()..idx + total];
                if tail
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    return true;
                }
            }
            idx += 1;
        }
    }
    false
}

/// Strip Cc control characters (keeping newlines/tabs) plus invisible bidi/zero-width/tag format characters.
pub fn clean_peer_text(value: &str) -> String {
    value
        .chars()
        .filter(|&c| {
            c == '\n' || c == '\t' || !c.is_control() && !crate::is_unsafe_invisible_char(c)
        })
        .collect()
}

/// Build the `__Host-proofmesh_session` Set-Cookie header value.
pub fn format_github_web_cookie(value: &str, max_age_secs: i64) -> String {
    format!(
        "{GITHUB_SESSION_COOKIE}={value}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={max_age_secs}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_roles_map_to_internal_capabilities() {
        assert_eq!(
            internal_roles_for_github_role("member").unwrap(),
            ["prover", "draft_verifier"]
        );
        assert_eq!(
            internal_roles_for_github_role("maintainer").unwrap(),
            ["planner", "trusted_verifier"]
        );
        assert_eq!(
            internal_roles_for_github_role("admin").unwrap(),
            ["admin", "trusted_verifier"]
        );
        assert!(validate_github_role("planner").is_err());
    }

    #[test]
    fn stored_legacy_roles_normalize_to_three_public_roles() {
        assert_eq!(
            github_role_from_roles(&["prover".into(), "draft_verifier".into()]),
            Some("member")
        );
        assert_eq!(
            github_role_from_roles(&["planner".into()]),
            Some("maintainer")
        );
        assert_eq!(
            github_role_from_roles(&["admin".into(), "trusted_verifier".into()]),
            Some("admin")
        );
        assert_eq!(github_role_from_roles(&[]), None);
    }

    #[test]
    fn goldbach_draft_roles_preserve_the_primary_member_role() {
        let draft = "draft_verifier";
        assert!(is_verifier_role(draft));
        let (primary, roles) = validate_member_roles(&[draft.into()], Some(draft)).unwrap();
        assert_eq!(primary, draft);
        assert_eq!(roles, [draft]);
        let (primary, _) = validate_member_roles(&["prover".into(), draft.into()], None).unwrap();
        assert_eq!(primary, "prover");
    }

    #[test]
    fn member_id_matches_ascii_32_contract() {
        assert_eq!(validate_member_id("  Ada_01-x.y ").unwrap(), "Ada_01-x.y");
        assert!(validate_member_id("").is_err());
        assert!(validate_member_id("-bad").is_err());
        assert!(validate_member_id(&"a".repeat(33)).is_err());
        assert!(validate_member_id("中文名").is_err());
    }

    #[test]
    fn secret_pattern_detects_tokens_and_ignores_normal_text() {
        let fake_pat = format!("pmt_{}", "a".repeat(43));
        assert!(contains_proofmesh_secret(&fake_pat));
        assert!(!contains_proofmesh_secret("pm_short_token"));
    }

    #[test]
    fn secret_hint_matches_python_format() {
        assert_eq!(secret_hint("pmt_1234567890abcdef"), "pmt_12…cdef");
    }
}
