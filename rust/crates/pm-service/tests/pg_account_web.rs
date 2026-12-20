//! Browser GitHub OAuth (`GitHubWebService`) tests against real PostgreSQL 16
//! (`PgRepositories`), keeping the outbound `GitHubWebApi` HTTP test double.

use async_trait::async_trait;
use pm_data::{PgPoolConfig, PgPoolHandle, PgRepositories};
use pm_domain::DomainError;
use pm_service::account::base64url_no_pad;
use pm_service::account::github::{GitHubApiError, GitHubProfile};
use pm_service::account::web::{GitHubWebApi, GitHubWebService, WebFlow};
use pm_service::auth::{AuthService, Credentials, StaticTokenConfig};
use reqwest::Url;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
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
    let schema = format!("pm_account_web_{suffix}");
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

async fn fetch_member(pool: &PgPoolHandle, github_id: i64) -> Option<(String, Vec<String>)> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT member_id, roles FROM github_members WHERE github_id = $1")
            .bind(github_id)
            .fetch_optional(pool.pool())
            .await
            .unwrap();
    row.map(|(member_id, raw)| (member_id, serde_json::from_str(&raw).unwrap()))
}

async fn audit_actions(pool: &PgPoolHandle) -> Vec<String> {
    sqlx::query_scalar("SELECT action FROM github_audit ORDER BY id")
        .fetch_all(pool.pool())
        .await
        .unwrap()
}

struct MockGitHubWebApi;

#[async_trait]
impl GitHubWebApi for MockGitHubWebApi {
    async fn identify(
        &self,
        _: &str,
        _: &str,
        code: &str,
        verifier: &str,
    ) -> Result<GitHubProfile, GitHubApiError> {
        if code == "fail" {
            return Err(GitHubApiError::Unavailable);
        }
        assert_eq!(code, base64url_no_pad(&Sha256::digest(verifier.as_bytes())));
        Ok(GitHubProfile {
            id: 42,
            login: "octo".into(),
        })
    }
}

struct FixedProfile {
    id: i64,
    login: String,
}

#[async_trait]
impl GitHubWebApi for FixedProfile {
    async fn identify(
        &self,
        _: &str,
        _: &str,
        code: &str,
        verifier: &str,
    ) -> Result<GitHubProfile, GitHubApiError> {
        assert_eq!(code, base64url_no_pad(&Sha256::digest(verifier.as_bytes())));
        Ok(GitHubProfile {
            id: self.id,
            login: self.login.clone(),
        })
    }
}

fn flow_for(repo: PgRepositories, id: i64, login: &str) -> GitHubWebService<PgRepositories> {
    GitHubWebService::new(
        repo,
        Arc::new(FixedProfile {
            id,
            login: login.into(),
        }),
        "app",
        "fixture",
        "https://host.test",
    )
    .unwrap()
}

async fn complete_login(
    flow: &GitHubWebService<PgRepositories>,
    now: f64,
) -> Result<String, DomainError> {
    let (nonce, url) = flow.start("/", now).await.unwrap();
    let challenge = Url::parse(&url)
        .unwrap()
        .query_pairs()
        .find_map(|(k, v)| (k == "code_challenge").then(|| v.into_owned()))
        .unwrap();
    let (token, path) = flow.finish(&nonce, &nonce, &challenge, now + 1.).await?;
    assert_eq!(path, "/");
    Ok(token)
}

fn web_auth(repo: PgRepositories) -> AuthService<PgRepositories> {
    AuthService::new(
        repo,
        StaticTokenConfig {
            github_login: true,
            ..Default::default()
        },
    )
}

#[tokio::test]
async fn canonical_origins() {
    let Some((_pool, repo, cleanup)) = fixture().await else {
        return;
    };
    let valid = |origin: &str| {
        GitHubWebService::new(
            repo.clone(),
            Arc::new(MockGitHubWebApi),
            "app",
            "fixture",
            origin,
        )
        .is_ok()
    };
    for origin in [
        "https://host.test/",
        "http://localhost:8080",
        "http://127.0.0.1",
        "http://[::1]",
    ] {
        assert!(valid(origin));
    }
    for origin in [
        "",
        "http://host.test",
        "https://user@host.test",
        "https://host.test/path",
        "https://host.test?query",
        "https://host.test#fragment",
        "http://localhost.evil",
    ] {
        assert!(!valid(origin));
    }
    cleanup.finish().await;
}

#[tokio::test]
async fn pkce_expiry_and_current_membership() {
    let Some((pool, repo, cleanup)) = fixture().await else {
        return;
    };
    let flow = GitHubWebService::new(
        repo,
        Arc::new(MockGitHubWebApi),
        "app",
        "fixture",
        "https://host.test",
    )
    .unwrap();
    let (expired, _) = flow.start("/", 0.).await.unwrap();
    assert!(matches!(
        flow.finish(&expired, &expired, "code", 600.).await,
        Err(DomainError::Forbidden(_))
    ));
    let (failed, _) = flow.start("/", 600.).await.unwrap();
    assert!(matches!(
        flow.finish(&failed, &failed, "fail", 601.).await,
        Err(DomainError::ServiceUnavailable(_))
    ));
    assert!(matches!(
        flow.finish(&failed, &failed, "fail", 602.).await,
        Err(DomainError::Forbidden(_))
    ));
    let next = "/oauth/authorize?state=a%26b&redirect_uri=https%3A%2F%2Fexample.org";
    let (nonce, url) = flow.start(next, 700.).await.unwrap();
    let params = Url::parse(&url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect::<HashMap<_, _>>();
    assert_eq!(params["state"], nonce);
    assert!(!params.contains_key("next") && !params.contains_key("client_secret"));
    let (token, path) = flow
        .finish(&nonce, &nonce, &params["code_challenge"], 701.)
        .await
        .unwrap();
    assert_eq!(path, next);
    assert_eq!(
        flow.session(&token, 702.).await.unwrap(),
        Some(("octo".into(), true))
    );
    assert_eq!(flow.session(&token, 701. + 28800.).await.unwrap(), None);
    sqlx::query("UPDATE github_members SET roles='[]' WHERE github_id=42")
        .execute(pool.pool())
        .await
        .unwrap();
    assert_eq!(flow.session(&token, 703.).await.unwrap(), None);
    cleanup.finish().await;
}

#[tokio::test]
async fn first_login_auto_initializes_member_and_authenticates() {
    let Some((pool, repo, cleanup)) = fixture().await else {
        return;
    };
    let flow = flow_for(repo.clone(), 101, "new-user");
    let token = complete_login(&flow, 1000.).await.unwrap();

    assert_eq!(
        flow.session(&token, 1002.).await.unwrap(),
        Some(("new-user".into(), true))
    );
    let (member_id, roles) = fetch_member(&pool, 101).await.unwrap();
    assert_eq!(member_id, "new-user");
    assert_eq!(roles, vec!["member".to_string()]);
    assert_eq!(audit_actions(&pool).await, vec!["auto_init".to_string()]);

    let ctx = web_auth(repo)
        .resolve_identity(Credentials::Bearer(&token), 1002.)
        .await
        .unwrap();
    assert_eq!(ctx.member_id.as_deref(), Some("new-user"));
    assert_eq!(ctx.github_role(), Some("member"));
    assert_eq!(ctx.primary_role.as_deref(), Some("prover"));
    assert!(!ctx.trusted_verifier);
    cleanup.finish().await;
}

#[tokio::test]
async fn invalid_or_credential_like_login_uses_github_id_handle() {
    let Some((pool, repo, cleanup)) = fixture().await else {
        return;
    };
    let overlong = "a".repeat(33);
    let cred_like = "pmi_0123456789abcdefghijklmnop";
    for (idx, login) in [overlong.as_str(), "-bad-start", cred_like]
        .into_iter()
        .enumerate()
    {
        let id = 200 + idx as i64;
        let flow = flow_for(repo.clone(), id, login);
        let token = complete_login(&flow, 1000.).await.unwrap();
        assert_eq!(
            flow.session(&token, 1002.).await.unwrap(),
            Some((login.into(), true))
        );
        let (member_id, roles) = fetch_member(&pool, id).await.unwrap();
        assert_eq!(member_id, format!("gh-{id}"));
        assert_eq!(roles, vec!["member".to_string()]);
    }
    cleanup.finish().await;
}

#[tokio::test]
async fn colliding_member_id_falls_back_to_github_id() {
    let Some((pool, repo, cleanup)) = fixture().await else {
        return;
    };
    seed_member(&pool, 10, "octo-orig", "Octo", &["maintainer"], 100.).await;

    let collide_flow = flow_for(repo, 21, "octo");
    let collide_token = complete_login(&collide_flow, 1010.).await.unwrap();
    assert_eq!(
        collide_flow.session(&collide_token, 1012.).await.unwrap(),
        Some(("octo".into(), true))
    );
    let (member_id, roles) = fetch_member(&pool, 21).await.unwrap();
    assert_eq!(member_id, "gh-21");
    assert_eq!(roles, vec!["member".to_string()]);

    let (existing_id, existing_roles) = fetch_member(&pool, 10).await.unwrap();
    assert_eq!(existing_id, "Octo");
    assert_eq!(existing_roles, vec!["maintainer".to_string()]);
    cleanup.finish().await;
}

#[tokio::test]
async fn removed_member_cannot_log_in_or_be_reinitialized() {
    let Some((pool, repo, cleanup)) = fixture().await else {
        return;
    };
    seed_member(&pool, 30, "ex-member", "ex-member", &[], 100.).await;

    let flow = flow_for(repo, 30, "ex-member");
    assert!(matches!(
        complete_login(&flow, 1000.).await,
        Err(DomainError::Forbidden(_))
    ));
    let (_, roles) = fetch_member(&pool, 30).await.unwrap();
    assert!(roles.is_empty());
    assert!(audit_actions(&pool).await.is_empty());
    cleanup.finish().await;
}

#[tokio::test]
async fn existing_roles_are_preserved_across_login() {
    let Some((pool, repo, cleanup)) = fixture().await else {
        return;
    };
    seed_member(&pool, 50, "ada", "Ada", &["maintainer"], 100.).await;
    seed_member(&pool, 51, "member", "plain", &["member"], 100.).await;

    let ada_flow = flow_for(repo.clone(), 50, "ada");
    let ada_token = complete_login(&ada_flow, 1000.).await.unwrap();
    assert_eq!(
        ada_flow.session(&ada_token, 1002.).await.unwrap(),
        Some(("ada".into(), true))
    );

    let member_flow = flow_for(repo, 51, "member");
    let member_token = complete_login(&member_flow, 1010.).await.unwrap();
    assert_eq!(
        member_flow.session(&member_token, 1012.).await.unwrap(),
        Some(("member".into(), true))
    );

    let (ada_id, ada_roles) = fetch_member(&pool, 50).await.unwrap();
    assert_eq!(ada_id, "Ada");
    assert_eq!(ada_roles, vec!["maintainer".to_string()]);
    let (_, member_roles) = fetch_member(&pool, 51).await.unwrap();
    assert_eq!(member_roles, vec!["member".to_string()]);
    assert!(audit_actions(&pool).await.is_empty());
    cleanup.finish().await;
}
