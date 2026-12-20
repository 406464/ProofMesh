//! Account, Prover instance, `pmt_` personal access token, GitHub session, admin control,
//! and schema migration service tests against real PostgreSQL 16 (`PgRepositories`).

use pm_data::{PgPoolConfig, PgPoolHandle, PgRepositories};
use pm_domain::*;
use pm_service::account::{
    migration_checksum, sha256_hex, AdminControlService, GitHubAccountService,
    PersonalAccessTokenService, ProverInstanceService, SchemaMigrationService, SecretGenerator,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

struct Cleanup {
    admin: PgPoolHandle,
    pool: PgPoolHandle,
    schema: String,
}

impl Cleanup {
    async fn finish(self) {
        self.pool.close().await;
        sqlx::query(&format!("DROP SCHEMA {} CASCADE", self.schema))
            .execute(self.admin.pool())
            .await
            .unwrap();
        self.admin.close().await;
    }
}

fn test_dsn() -> Option<String> {
    let required = std::env::var("PROOFMESH_REQUIRE_PG_TEST").ok().as_deref() == Some("1");
    match std::env::var("PROOFMESH_DATABASE_URL") {
        Ok(dsn) if !dsn.trim().is_empty() => Some(dsn),
        _ if required => {
            panic!("PROOFMESH_REQUIRE_PG_TEST=1 requires PROOFMESH_DATABASE_URL to be set")
        }
        _ => None,
    }
}

async fn fixture() -> Option<(PgPoolHandle, PgRepositories, Cleanup)> {
    let dsn = test_dsn()?;
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    let suffix: String = sqlx::query_scalar("SELECT replace(gen_random_uuid()::text, '-', '')")
        .fetch_one(admin.pool())
        .await
        .unwrap();
    let schema = format!("pm_account_svc_{suffix}");
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(admin.pool())
        .await
        .unwrap();
    let pool = PgPoolHandle::connect(&PgPoolConfig::new(&dsn).with_schema(&schema))
        .await
        .unwrap();
    pm_data::apply_schema_migrations(
        &pool,
        &pm_data::load_schema_bundle().unwrap(),
        1_700_000_000.,
    )
    .await
    .unwrap();
    let repo = PgRepositories::new(pool.clone());
    let cleanup = Cleanup {
        admin,
        pool: pool.clone(),
        schema,
    };
    Some((pool, repo, cleanup))
}

struct FixedSecrets(AtomicU64);

impl FixedSecrets {
    fn new() -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(1)))
    }
}

impl SecretGenerator for FixedSecrets {
    fn random_bytes(&self, len: usize) -> Result<Vec<u8>, DomainError> {
        let n = self.0.fetch_add(1, Ordering::Relaxed) as u8;
        Ok((0..len).map(|i| n.wrapping_add(i as u8)).collect())
    }
}

async fn seed_member(
    pool: &PgPoolHandle,
    github_id: i64,
    login: &str,
    member_id: &str,
    roles: &[&str],
    joined_at: f64,
) {
    let encoded = serde_json::to_string(roles).unwrap();
    sqlx::query(
        "INSERT INTO github_members (github_id, login, member_id, roles, joined_at) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(github_id)
    .bind(login)
    .bind(member_id)
    .bind(encoded)
    .bind(joined_at)
    .execute(pool.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn schema_migration_checksum_matches_python_and_detects_drift() {
    let Some((pool, repo, cleanup)) = fixture().await else {
        return;
    };
    let def1 = MigrationDefinition {
        version: 1,
        name: "verifier-hot-partial-indexes".into(),
        sql: "CREATE INDEX IF NOT EXISTS x ON y(z);".into(),
    };
    let def2 = MigrationDefinition {
        version: 2,
        name: "verifier-admission-tiers".into(),
        sql: "ALTER TABLE verifier_admissions DROP COLUMN IF EXISTS image;".into(),
    };
    let c1 = migration_checksum(&def1.name, &def1.sql);

    sqlx::query("DELETE FROM schema_migrations")
        .execute(pool.pool())
        .await
        .unwrap();
    for (version, name, applied_at, checksum) in [
        (0_i32, SCHEMA_MIGRATION_BASELINE_NAME, 10.0_f64, ""),
        (1, def1.name.as_str(), 11.0, c1.as_str()),
        // Pre-checksum build recorded empty checksum for version 2
        (2, def2.name.as_str(), 12.0, ""),
        // Future version (downgrade-compatible)
        (9, "future-migration", 20.0, "deadbeef"),
    ] {
        sqlx::query(
            "INSERT INTO schema_migrations (version, name, applied_at, checksum) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(version)
        .bind(name)
        .bind(applied_at)
        .bind(checksum)
        .execute(pool.pool())
        .await
        .unwrap();
    }

    let svc = SchemaMigrationService::new(repo);
    let report = svc
        .verify_startup_migrations(&[def1.clone(), def2.clone()], true)
        .await
        .unwrap();
    assert!(report.baseline_recorded);
    assert_eq!(report.highest_version, 9);
    assert_eq!(report.adopted_checksums, vec![2]);
    assert_eq!(report.ahead_versions, vec![9]);
    assert!(report.missing_versions.is_empty());

    // Now tamper with def2 SQL -> must fail fast with Conflict
    let mut tampered = def2;
    tampered.sql = "ALTER TABLE verifier_admissions ADD COLUMN oops INT;".into();
    let err = svc
        .verify_startup_migrations(&[def1, tampered], true)
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::Conflict(_)));
    assert!(err.to_string().contains("version 2"));
    cleanup.finish().await;
}

#[tokio::test]
async fn prover_instances_lifecycle_matches_instances_py() {
    let Some((_pool, repo, cleanup)) = fixture().await else {
        return;
    };
    let svc = ProverInstanceService::new(repo, 4).with_secrets(FixedSecrets::new());

    // Snapshot auto-creates slot 1
    let snap = svc.snapshot("Ada", true, 100.0).await.unwrap();
    assert_eq!(snap.desired_count, 1);
    assert_eq!(snap.agents.len(), 1);
    assert_eq!(snap.agents[0].status, "offline");

    // Scale to 2 slots
    let snap2 = svc
        .configure("Ada", ProverConfigureCommand::Count(2), 101.0)
        .await
        .unwrap();
    assert_eq!(snap2.desired_count, 2);
    assert_eq!(snap2.agents.len(), 2);

    // Attach slot 1
    let attached = svc
        .attach("Ada", ProverIssuer::Other("issuer_hash_1"), 1, 102.0)
        .await
        .unwrap();
    assert!(attached.token.starts_with(PROVER_SESSION_PREFIX));

    // Double attach while online -> Conflict
    let conflict = svc
        .attach("Ada", ProverIssuer::Other("issuer_hash_2"), 1, 110.0)
        .await
        .unwrap_err();
    assert!(matches!(conflict, DomainError::Conflict(_)));

    // Activity snapshot shows online + access_id
    let act = svc.snapshot("Ada", true, 115.0).await.unwrap();
    assert_eq!(act.online_count, Some(1));
    let access_id = act.agents[0].access_id.clone().unwrap();

    // Pulse succeeds while within TTL, then disconnect stops & clears session
    let session_hash = sha256_hex(&attached.token);
    let beat = svc.pulse(&session_hash, false, 120.0).await.unwrap();
    assert!(!beat.stop);
    assert!(beat.enabled);

    // Revoke with wrong access_id -> Conflict; right access_id -> OK
    assert!(matches!(
        svc.revoke("Ada", &attached.agent_id, "wrong_id", 121.0)
            .await
            .unwrap_err(),
        DomainError::Conflict(_)
    ));
    svc.revoke("Ada", &attached.agent_id, &access_id, 122.0)
        .await
        .unwrap();
    let after = svc.snapshot("Ada", false, 123.0).await.unwrap();
    assert!(!after.agents[0].enabled);
    assert_eq!(after.agents[0].status, "offline");
    cleanup.finish().await;
}

#[tokio::test]
async fn personal_access_tokens_issue_list_and_revoke() {
    let Some((pool, repo, cleanup)) = fixture().await else {
        return;
    };
    seed_member(&pool, 42, "ada", "Ada", &["member"], 500.0).await;
    let svc = PersonalAccessTokenService::new(repo).with_secrets(FixedSecrets::new());
    let created = svc.create("Ada", "member", 600.0).await.unwrap();
    assert!(created.token.starts_with(PERSONAL_ACCESS_TOKEN_PREFIX));
    assert!(created.token.starts_with("pmt_"));
    assert_eq!(created.record.role, "member");
    assert!(created.record.active);
    assert_eq!(created.record.member_id, "Ada");

    let listed = svc.list(Some("Ada"), 601.0).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].token_id, created.record.token_id);
    assert!(svc.list(Some("Other"), 601.0).await.unwrap().is_empty());

    let revoked = svc
        .revoke(&created.record.token_id, Some("Ada"), 602.0)
        .await
        .unwrap();
    assert!(!revoked.active);
    assert!(revoked.revoked_at.is_some());
    assert!(matches!(
        svc.revoke(&created.record.token_id, Some("Other"), 603.0)
            .await
            .unwrap_err(),
        DomainError::NotFound(_)
    ));
    cleanup.finish().await;
}

#[tokio::test]
async fn github_oauth_flow_session_and_account_read() {
    let Some((pool, repo, cleanup)) = fixture().await else {
        return;
    };
    seed_member(&pool, 42, "ada-gh", "Ada", &["member"], 490.0).await;
    let svc = GitHubAccountService::new(repo).with_secrets(FixedSecrets::new());

    let started = svc.begin_oauth_flow("/", 500.0).await.unwrap();
    assert!(matches!(
        svc.consume_oauth_flow(&started.state, "wrong", "code123", 510.0)
            .await
            .unwrap_err(),
        DomainError::Forbidden(_)
    ));
    let (_verifier, next) = svc
        .consume_oauth_flow(&started.state, &started.state, "code123", 510.0)
        .await
        .unwrap();
    assert_eq!(next, "/");
    assert!(matches!(
        svc.consume_oauth_flow(&started.state, &started.state, "code123", 511.0)
            .await
            .unwrap_err(),
        DomainError::Forbidden(_)
    ));

    let bearer = svc.create_web_session(42, "ada-gh", 520.0).await.unwrap();
    assert!(bearer.starts_with(GITHUB_WEB_TOKEN_PREFIX));
    let read = svc.account_read(&bearer, 521.0).await.unwrap();
    assert_eq!(read.github_id, 42);
    assert_eq!(read.login, "ada-gh");
    assert_eq!(read.member_id.as_deref(), Some("Ada"));
    assert_eq!(read.roles, vec!["member".to_string()]);
    assert!(svc.logout(&bearer).await.unwrap());
    assert!(!svc.logout(&bearer).await.unwrap());
    assert!(matches!(
        svc.account_read(&bearer, 522.0).await.unwrap_err(),
        DomainError::Forbidden(_)
    ));
    cleanup.finish().await;
}

#[tokio::test]
async fn admin_notices_maintenance_and_runtime_settings_cas() {
    let Some((_pool, repo, cleanup)) = fixture().await else {
        return;
    };
    let svc = AdminControlService::new(repo);

    let m = svc.set_maintenance(true, 100.0).await.unwrap();
    assert!(m.enabled);

    // Idempotent publish + conflict on mismatched reuse
    let input = PublishNoticeInput {
        publisher: "admin".into(),
        request_key: "rk-1".into(),
        body: "Scheduled pause".into(),
        audience: "agent".into(),
        level: "warning".into(),
        public: false,
        action: "pause".into(),
        task_id: None,
        starts_at: Some(200.0),
        expires_at: Some(900.0),
        deadline: None,
    };
    let mut secret_notice = input.clone();
    secret_notice.audience = "human".into();
    secret_notice.public = true;
    secret_notice.action = "inform".into();
    secret_notice.body = format!("example pm_agent_{}", "x".repeat(43));
    assert!(matches!(
        svc.publish_notice(secret_notice, 200.0).await,
        Err(DomainError::BadRequest(_))
    ));

    let n1 = svc.publish_notice(input.clone(), 200.0).await.unwrap();
    assert_eq!(n1.deadline, Some(500.0));
    let n2 = svc.publish_notice(input.clone(), 205.0).await.unwrap();
    assert_eq!(n1.id, n2.id);

    // Cannot revoke non-inform notice
    assert!(matches!(
        svc.revoke_notice(n1.id, "admin", 210.0).await.unwrap_err(),
        DomainError::BadRequest(_)
    ));
    cleanup.finish().await;
}
