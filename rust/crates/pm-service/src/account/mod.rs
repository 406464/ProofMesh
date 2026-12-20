//! Account, Prover instance, `pmt_` personal access token, GitHub Session, admin control,
//! and schema migration handover services.
//!
//! Strictly free of SQL; orchestrates domain rules through `pm-data` repository traits.
//! The [`github`] and [`web`] submodules hold the injected GitHub HTTP client.

mod admin;
pub mod github;
pub mod web;

pub use admin::AdminControlService;

use pm_data::{AccountAdminRepository, AuthRepository, DataError, SchemaMigrationRepository};
use pm_domain::*;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Hashing, base64url, and pluggable secret generation (zero extra crates)
// ---------------------------------------------------------------------------

/// Compute `sha256(secret)` in lowercase hex, matching `proofmesh/invites.py::digest`.
pub fn sha256_hex(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

/// Compute `sha256(name + "\0" + sql)` in lowercase hex, matching `proofmesh/migrations.py::checksum_for`.
pub fn migration_checksum(name: &str, sql: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(name.as_bytes());
    hasher.update(b"\0");
    hasher.update(sql.as_bytes());
    hex::encode(hasher.finalize())
}

/// RFC 4648 URL-safe base64 without padding (matches Python `secrets.token_urlsafe` & PKCE S256).
pub fn base64url_no_pad(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        let b1 = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
        let b2 = if i + 2 < bytes.len() { bytes[i + 2] } else { 0 };
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        }
        if i + 2 < bytes.len() {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        }
        i += 3;
    }
    out
}

/// Constant-time byte comparison for state/token equality checks.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub trait SecretGenerator: Send + Sync {
    fn random_bytes(&self, len: usize) -> Result<Vec<u8>, DomainError>;

    fn token_hex(&self, nbytes: usize) -> Result<String, DomainError> {
        Ok(hex::encode(self.random_bytes(nbytes)?))
    }

    fn token_urlsafe(&self, nbytes: usize) -> Result<String, DomainError> {
        Ok(base64url_no_pad(&self.random_bytes(nbytes)?))
    }
}

/// OS CSPRNG-backed secret generator via `getrandom` (cross-platform, fail-closed:
/// never falls back to non-cryptographic randomness).
#[derive(Debug, Default)]
pub struct SystemSecretGenerator;

impl SecretGenerator for SystemSecretGenerator {
    fn random_bytes(&self, len: usize) -> Result<Vec<u8>, DomainError> {
        let mut buf = vec![0u8; len];
        getrandom::getrandom(&mut buf)
            .map_err(|e| DomainError::Internal(format!("OS CSPRNG unavailable: {e}")))?;
        Ok(buf)
    }
}

// ---------------------------------------------------------------------------
// 1. Schema migration handover verification (proofmesh/migrations.py)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct SchemaMigrationService<R> {
    repo: R,
}

impl<R: SchemaMigrationRepository> SchemaMigrationService<R> {
    pub fn new(repo: R) -> Self {
        Self { repo }
    }

    /// Verify `schema_migrations` against this build's expected ordered migrations.
    ///
    /// Mirrors `proofmesh/migrations.py`:
    /// - Validates `expected` versions are strictly increasing positive integers;
    /// - Checks `sha256(name + "\0" + sql)` against recorded checksums, failing fast with
    ///   `DomainError::Conflict` on any drift;
    /// - Optionally adopts empty checksums recorded by pre-checksum builds (`adopt_empty`);
    /// - Records versions above this build's highest known migration in `ahead_versions`
    ///   (downgrade-compatible startup, never reverting);
    /// - Reports unapplied versions in `missing_versions`.
    pub async fn verify_startup_migrations(
        &self,
        expected: &[MigrationDefinition],
        adopt_empty: bool,
    ) -> Result<MigrationCheckReport, DomainError> {
        let mut prev_ver = SCHEMA_MIGRATION_BASELINE_VERSION;
        for m in expected {
            if m.version <= prev_ver {
                return Err(DomainError::BadRequest(format!(
                    "migration versions must be strictly increasing after {prev_ver}: got {} ({})",
                    m.version, m.name
                )));
            }
            if m.name.trim().is_empty() {
                return Err(DomainError::BadRequest(format!(
                    "migration {} needs a non-empty name",
                    m.version
                )));
            }
            prev_ver = m.version;
        }

        let recorded = self
            .repo
            .list_recorded_migrations()
            .await
            .map_err(DataError::into_domain)?;

        let mut recorded_map: BTreeMap<i32, RecordedMigrationRecord> = BTreeMap::new();
        for row in &recorded {
            recorded_map.insert(row.version, row.clone());
        }

        let baseline_recorded = recorded_map.contains_key(&SCHEMA_MIGRATION_BASELINE_VERSION);
        let highest_version = recorded_map
            .keys()
            .next_back()
            .copied()
            .unwrap_or(SCHEMA_MIGRATION_BASELINE_VERSION);

        let mut adopted_checksums = Vec::new();
        let mut missing_versions = Vec::new();
        let expected_versions: BTreeSet<i32> = expected.iter().map(|m| m.version).collect();

        for def in expected {
            let current_checksum = migration_checksum(&def.name, &def.sql);
            match recorded_map.get(&def.version) {
                None => missing_versions.push(def.version),
                Some(rec) if rec.checksum.is_empty() && adopt_empty => {
                    if self
                        .repo
                        .adopt_migration_checksum(def.version, &current_checksum)
                        .await
                        .map_err(DataError::into_domain)?
                    {
                        adopted_checksums.push(def.version);
                    }
                }
                Some(rec) if rec.checksum == current_checksum => {}
                Some(rec) => {
                    return Err(DomainError::Conflict(format!(
                        "schema_migrations version {} was applied as '{}' (checksum {}) \
                         but this build defines it as '{}' (checksum {}). \
                         An applied migration must never be edited or renamed.",
                        def.version, rec.name, rec.checksum, def.name, current_checksum
                    )));
                }
            }
        }

        let ahead_versions = recorded_map
            .keys()
            .copied()
            .filter(|&v| v > SCHEMA_MIGRATION_BASELINE_VERSION && !expected_versions.contains(&v))
            .collect();

        Ok(MigrationCheckReport {
            baseline_recorded,
            highest_version,
            recorded,
            adopted_checksums,
            ahead_versions,
            missing_versions,
        })
    }
}

// ---------------------------------------------------------------------------
// 2. Prover instances service (/api/me/agents/*) — proofmesh/instances.py
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct ProverInstanceService<R> {
    repo: R,
    lease_limit: i64,
    secrets: Arc<dyn SecretGenerator>,
}

impl<R: AccountAdminRepository> ProverInstanceService<R> {
    pub fn new(repo: R, lease_limit: i64) -> Self {
        Self {
            repo,
            lease_limit,
            secrets: Arc::new(SystemSecretGenerator),
        }
    }

    pub fn with_secrets(mut self, secrets: Arc<dyn SecretGenerator>) -> Self {
        self.secrets = secrets;
        self
    }

    fn make_agent_id(&self, member_id: &str, slot: i32) -> Result<String, DomainError> {
        Ok(format!(
            "{member_id}:prover-{slot}-{}",
            self.secrets.token_hex(4)?
        ))
    }

    pub async fn snapshot(
        &self,
        member_id: &str,
        activity: bool,
        now: f64,
    ) -> Result<ProverInstancesSnapshot, DomainError> {
        let default_agent = self.make_agent_id(member_id, 1)?;
        let raw = self
            .repo
            .prover_snapshot_raw(member_id, &default_agent, activity, now)
            .await
            .map_err(DataError::into_domain)?;

        let mut lease_by_agent: BTreeMap<&str, &str> = BTreeMap::new();
        for l in &raw.active_leases {
            lease_by_agent.insert(l.claimed_by.as_str(), l.node_id.as_str());
        }

        let mut agents = Vec::with_capacity(raw.instances.len());
        let mut desired_count = 0usize;
        let mut online_count = 0usize;
        let mut solved_total = 0i64;

        for row in &raw.instances {
            if row.enabled {
                desired_count += 1;
            }
            let node_id = lease_by_agent
                .get(row.agent_id.as_str())
                .map(|s| (*s).to_string());
            let online = row.session_hash.is_some()
                && row
                    .last_seen_at
                    .is_some_and(|seen| seen > now - PROVER_HEARTBEAT_TTL_SECS);
            let status = if online {
                online_count += 1;
                if node_id.is_some() {
                    "working"
                } else {
                    "idle"
                }
            } else {
                "offline"
            };
            let (solved_hour, access_id) = if activity {
                let solved = raw
                    .solved_last_hour
                    .get(&row.agent_id)
                    .copied()
                    .unwrap_or(0);
                solved_total += solved;
                let aid = row.session_hash.as_deref().map(sha256_hex);
                (Some(solved), aid)
            } else {
                (None, None)
            };
            agents.push(ProverAgentView {
                slot: row.slot,
                agent_id: row.agent_id.clone(),
                enabled: row.enabled,
                status: status.to_string(),
                node_id,
                last_seen_at: row.last_seen_at,
                solved_hour,
                access_id,
            });
        }

        Ok(ProverInstancesSnapshot {
            goldbach_points: raw.goldbach_points,
            desired_count,
            max_instances: PROVER_MAX_INSTANCES,
            lease_limit: self.lease_limit,
            active_leases: raw.active_leases.len(),
            agents,
            online_count: activity.then_some(online_count),
            solved_hour: activity.then_some(solved_total),
        })
    }

    pub async fn configure(
        &self,
        member_id: &str,
        cmd: ProverConfigureCommand,
        now: f64,
    ) -> Result<ProverInstancesSnapshot, DomainError> {
        let mut pre_generated = Vec::new();
        match &cmd {
            ProverConfigureCommand::Count(count) => {
                if !(0..=PROVER_MAX_INSTANCES).contains(count) {
                    return Err(DomainError::BadRequest(format!(
                        "count must be an integer from 0 to {PROVER_MAX_INSTANCES}"
                    )));
                }
                for slot in 1..=(*count) {
                    pre_generated.push(self.make_agent_id(member_id, slot)?);
                }
            }
            ProverConfigureCommand::Stop(slots) => {
                if slots.is_empty() || slots.len() > PROVER_MAX_INSTANCES as usize {
                    return Err(DomainError::BadRequest(
                        "expected count or a list of slots to stop".into(),
                    ));
                }
                for &s in slots {
                    validate_prover_slot(s)?;
                }
            }
        }
        let default_agent = self.make_agent_id(member_id, 1)?;
        self.repo
            .prover_configure(member_id, &cmd, &default_agent, &pre_generated)
            .await
            .map_err(|e| match e {
                DataError::NotFound(msg) => DomainError::BadRequest(msg),
                other => other.into_domain(),
            })?;
        self.snapshot(member_id, false, now).await
    }

    pub async fn attach(
        &self,
        member_id: &str,
        issuer: ProverIssuer<'_>,
        slot: i32,
        now: f64,
    ) -> Result<ProverAttachResult, DomainError> {
        let slot = validate_prover_slot(slot)?;
        let token = format!("{PROVER_SESSION_PREFIX}{}", self.secrets.token_urlsafe(32)?);
        let session_hash = sha256_hex(&token);
        let default_agent = self.make_agent_id(member_id, 1)?;
        let agent_id = self
            .repo
            .prover_attach(member_id, issuer, slot, &default_agent, &session_hash, now)
            .await
            .map_err(DataError::into_domain)?;
        Ok(ProverAttachResult { agent_id, token })
    }

    pub async fn revoke(
        &self,
        member_id: &str,
        agent_id: &str,
        access_id: &str,
        now: f64,
    ) -> Result<(), DomainError> {
        if agent_id.is_empty() || access_id.is_empty() {
            return Err(DomainError::BadRequest(
                "expected agent_id and access_id".into(),
            ));
        }
        let current = self
            .repo
            .prover_session_hash(member_id, agent_id)
            .await
            .map_err(DataError::into_domain)?;
        let Some(maybe_hash) = current else {
            return Err(DomainError::NotFound(agent_id.to_string()));
        };
        let Some(session_hash) = maybe_hash else {
            return Err(DomainError::Conflict("节点会话已变化，请刷新后重试".into()));
        };
        if !constant_time_eq(&sha256_hex(&session_hash), access_id) {
            return Err(DomainError::Conflict("节点会话已变化，请刷新后重试".into()));
        }
        self.repo
            .prover_revoke(member_id, agent_id, &session_hash, now)
            .await
            .map_err(DataError::into_domain)
    }

    pub async fn pulse(
        &self,
        session_hash: &str,
        disconnect: bool,
        now: f64,
    ) -> Result<ProverPulseResult, DomainError> {
        self.repo
            .prover_pulse(session_hash, disconnect, now)
            .await
            .map_err(|e| match e {
                DataError::NotFound(msg) => DomainError::Forbidden(msg),
                other => other.into_domain(),
            })
    }
}

// ---------------------------------------------------------------------------
// 3. Personal access tokens (`pmt_`)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct PersonalAccessTokenService<R> {
    repo: R,
    secrets: Arc<dyn SecretGenerator>,
}

impl<R: AccountAdminRepository> PersonalAccessTokenService<R> {
    pub fn new(repo: R) -> Self {
        Self {
            repo,
            secrets: Arc::new(SystemSecretGenerator),
        }
    }

    pub fn with_secrets(mut self, secrets: Arc<dyn SecretGenerator>) -> Self {
        self.secrets = secrets;
        self
    }

    pub async fn create(
        &self,
        member_id: &str,
        role: &str,
        now: f64,
    ) -> Result<CreatedPersonalAccessToken, DomainError> {
        let role = validate_github_role(role)?;
        let token_id = format!("pat_{}", self.secrets.token_hex(6)?);
        let token = format!(
            "{PERSONAL_ACCESS_TOKEN_PREFIX}{}",
            self.secrets.token_urlsafe(32)?
        );
        let hint = secret_hint(&token);
        let record = self
            .repo
            .create_personal_access_token(
                &token_id,
                &sha256_hex(&token),
                &hint,
                member_id,
                &role,
                now,
            )
            .await
            .map_err(DataError::into_domain)?;
        Ok(CreatedPersonalAccessToken { record, token })
    }

    pub async fn list(
        &self,
        member_id: Option<&str>,
        now: f64,
    ) -> Result<Vec<PersonalAccessTokenRecord>, DomainError> {
        self.repo
            .list_personal_access_tokens(member_id, now)
            .await
            .map_err(DataError::into_domain)
    }

    pub async fn revoke(
        &self,
        token_id: &str,
        owner: Option<&str>,
        now: f64,
    ) -> Result<PersonalAccessTokenRecord, DomainError> {
        self.repo
            .revoke_personal_access_token(token_id, owner, now)
            .await
            .map_err(DataError::into_domain)
    }
}

// ---------------------------------------------------------------------------
// 4. GitHub OAuth flow, session, membership & account control
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedGitHubFlow {
    pub state: String,
    pub code_challenge: String,
}

#[derive(Clone)]
pub struct GitHubAccountService<R> {
    repo: R,
    secrets: Arc<dyn SecretGenerator>,
}

impl<R: AccountAdminRepository> GitHubAccountService<R> {
    pub fn new(repo: R) -> Self {
        Self {
            repo,
            secrets: Arc::new(SystemSecretGenerator),
        }
    }

    pub fn with_secrets(mut self, secrets: Arc<dyn SecretGenerator>) -> Self {
        self.secrets = secrets;
        self
    }

    pub async fn begin_oauth_flow(
        &self,
        next: &str,
        now: f64,
    ) -> Result<StartedGitHubFlow, DomainError> {
        web::validate_next(next)?;
        let state = self.secrets.token_urlsafe(32)?;
        let verifier = self.secrets.token_urlsafe(48)?;
        let state_hash = sha256_hex(&state);
        self.repo
            .create_github_flow(
                &state_hash,
                &format!("{verifier}\n{next}"),
                now,
                now + GITHUB_FLOW_TTL_SECS,
            )
            .await
            .map_err(DataError::into_domain)?;
        let code_challenge = base64url_no_pad(&Sha256::digest(verifier.as_bytes()));
        Ok(StartedGitHubFlow {
            state,
            code_challenge,
        })
    }

    pub async fn consume_oauth_flow(
        &self,
        state: &str,
        cookie_state: &str,
        code: &str,
        now: f64,
    ) -> Result<(String, String), DomainError> {
        if state.is_empty()
            || cookie_state.is_empty()
            || !constant_time_eq(state, cookie_state)
            || code.is_empty()
        {
            return Err(DomainError::Forbidden("GitHub login state mismatch".into()));
        }
        let verifier = self
            .repo
            .consume_github_flow(&sha256_hex(state), now)
            .await
            .map_err(DataError::into_domain)?;
        let record = verifier
            .ok_or_else(|| DomainError::Forbidden("GitHub login expired or already used".into()))?;
        let (verifier, next) = record.split_once('\n').unwrap_or((&record, "/"));
        web::validate_next(next)?;
        Ok((verifier.into(), next.into()))
    }

    /// First successful GitHub login initializes a minimal member row. A tombstoned
    /// (`roles = []`) membership is returned as-is and rejected by the caller.
    pub async fn ensure_member_for_profile(
        &self,
        profile: &github::GitHubProfile,
        now: f64,
    ) -> Result<(), DomainError> {
        let preferred = validate_member_id(&profile.login)
            .ok()
            .filter(|member| !contains_proofmesh_secret(member))
            .unwrap_or_else(|| format!("gh-{}", profile.id));
        let fallback = format!("gh-{}", profile.id);
        let member = self
            .repo
            .ensure_github_member(profile.id, &profile.login, &preferred, &fallback, now)
            .await
            .map_err(DataError::into_domain)?;
        if member.roles.is_empty() {
            return Err(DomainError::Forbidden("team membership was removed".into()));
        }
        Ok(())
    }

    pub async fn create_web_session(
        &self,
        github_id: i64,
        login: &str,
        now: f64,
    ) -> Result<String, DomainError> {
        if github_id <= 0 || login.is_empty() {
            return Err(DomainError::BadRequest("invalid GitHub profile".into()));
        }
        let bearer = format!(
            "{GITHUB_WEB_TOKEN_PREFIX}{}",
            self.secrets.token_urlsafe(32)?
        );
        self.repo
            .create_github_session(
                &sha256_hex(&bearer),
                github_id,
                login,
                now,
                now + GITHUB_SESSION_TTL_SECS,
            )
            .await
            .map_err(DataError::into_domain)?;
        Ok(bearer)
    }

    pub async fn logout(&self, bearer: &str) -> Result<bool, DomainError> {
        if bearer.is_empty() {
            return Ok(false);
        }
        self.repo
            .delete_github_session(&sha256_hex(bearer))
            .await
            .map_err(DataError::into_domain)
    }

    pub async fn manage_github(
        &self,
        actor: &str,
        body: serde_json::Value,
        now: f64,
    ) -> Result<serde_json::Value, DomainError> {
        let data = body
            .as_object()
            .ok_or_else(|| DomainError::BadRequest("expected JSON object".into()))?;
        let action = if data.is_empty() {
            GitHubManagement::List
        } else {
            let uid = body["github_id"]
                .as_i64()
                .filter(|id| *id > 0)
                .ok_or_else(|| DomainError::BadRequest("invalid GitHub ID".into()))?;
            match body["action"].as_str() {
                Some("remove") => GitHubManagement::Remove { uid },
                Some("roles") => {
                    let role = if let Some(role) = body["role"].as_str() {
                        validate_github_role(role)?
                    } else {
                        let roles: Vec<String> = serde_json::from_value(body["roles"].clone())
                            .map_err(|_| DomainError::BadRequest("invalid member roles".into()))?;
                        if roles.len() != 1 {
                            return Err(DomainError::BadRequest(
                                "exactly one role is required".into(),
                            ));
                        }
                        validate_github_role(&roles[0])?
                    };
                    GitHubManagement::Roles { uid, role }
                }
                _ => return Err(DomainError::BadRequest("unknown account action".into())),
            }
        };
        self.repo
            .manage_github(actor, action, now)
            .await
            .map_err(DataError::into_domain)
    }
}

impl<R: AccountAdminRepository + AuthRepository> GitHubAccountService<R> {
    pub async fn account_read(
        &self,
        bearer: &str,
        now: f64,
    ) -> Result<GitHubAccountRead, DomainError> {
        let session = self
            .repo
            .github_session(&sha256_hex(bearer), now)
            .await
            .map_err(DataError::into_domain)?
            .ok_or_else(|| DomainError::Forbidden("GitHub session expired".into()))?;
        let member = session.member.ok_or_else(|| {
            DomainError::Forbidden("GitHub membership was not initialized".into())
        })?;
        if member.roles.is_empty() {
            return Err(DomainError::Forbidden("team membership was removed".into()));
        }
        let role = github_role_from_roles(&member.roles)
            .ok_or_else(|| DomainError::Internal("invalid member roles".into()))?;
        let (work, verifier_history) = self
            .repo
            .github_activity(&member.member_id, now, 90.0)
            .await
            .map_err(DataError::into_domain)?;
        Ok(GitHubAccountRead {
            work,
            verifier_history,
            verifier_mode: "remote".into(),
            github_id: session.github_id,
            login: session.login,
            member_id: Some(member.member_id),
            roles: vec![role.to_string()],
        })
    }
}
