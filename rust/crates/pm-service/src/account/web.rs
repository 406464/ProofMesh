//! Browser GitHub OAuth. Only the short-lived exchange needs GitHub credentials.
use super::{
    github::{GitHubApiError, GitHubProfile},
    sha256_hex, GitHubAccountService,
};
use async_trait::async_trait;
use pm_data::{AccountAdminRepository, AuthRepository, DataError};
use pm_domain::DomainError;
use reqwest::Url;
use std::sync::Arc;

pub(super) fn validate_next(next: &str) -> Result<(), DomainError> {
    let path = next.split(['?', '#']).next().unwrap_or_default();
    // Keep nested OAuth query escapes intact. Disallow encoded separators,
    // dot segments and ambiguous authorities in the path itself.
    if next.len() > 8192
        || !next.bytes().all(|b| b.is_ascii_graphic() && b != b'\\')
        || !path.starts_with('/')
        || path.starts_with("//")
        || path.contains('%')
        || path.split('/').any(|s| matches!(s, "." | ".."))
    {
        return Err(DomainError::BadRequest("invalid next".into()));
    }
    Ok(())
}

#[async_trait]
pub trait GitHubWebApi: Send + Sync {
    async fn identify(
        &self,
        secret: &str,
        callback: &str,
        code: &str,
        verifier: &str,
    ) -> Result<GitHubProfile, GitHubApiError>;
}

#[async_trait]
pub trait WebFlow: Send + Sync {
    fn origin(&self) -> &str;
    async fn start(&self, next: &str, now: f64) -> Result<(String, String), DomainError>;
    async fn finish(
        &self,
        state: &str,
        cookie: &str,
        code: &str,
        now: f64,
    ) -> Result<(String, String), DomainError>;
    async fn session(&self, bearer: &str, now: f64) -> Result<Option<(String, bool)>, DomainError>;
    async fn logout(&self, bearer: &str) -> Result<(), DomainError>;
}

pub struct GitHubWebService<R> {
    account: GitHubAccountService<R>,
    api: Arc<dyn GitHubWebApi>,
    id: String,
    secret: String,
    origin: String,
}

impl<R: AccountAdminRepository> GitHubWebService<R> {
    pub fn new(
        repo: R,
        api: Arc<dyn GitHubWebApi>,
        id: &str,
        secret: &str,
        origin: &str,
    ) -> Result<Self, String> {
        let invalid = "configure GitHub credentials and canonical HTTPS PROOFMESH_ORIGIN";
        let url = Url::parse(origin).map_err(|_| invalid)?;
        let canonical = url.origin().ascii_serialization();
        if id.trim().is_empty()
            || secret.trim().is_empty()
            || origin.trim_end_matches('/') != canonical
            || !(url.scheme() == "https"
                || url.scheme() == "http"
                    && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
        {
            return Err(invalid.into());
        }
        Ok(Self {
            account: GitHubAccountService::new(repo),
            api,
            id: id.into(),
            secret: secret.into(),
            origin: canonical,
        })
    }

    fn callback(&self) -> String {
        format!("{}/auth/github/callback", self.origin)
    }
}

#[async_trait]
impl<R: AccountAdminRepository + AuthRepository> WebFlow for GitHubWebService<R> {
    fn origin(&self) -> &str {
        &self.origin
    }
    async fn start(&self, next: &str, now: f64) -> Result<(String, String), DomainError> {
        let flow = self.account.begin_oauth_flow(next, now).await?;
        let mut url = Url::parse("https://github.com/login/oauth/authorize").unwrap();
        url.query_pairs_mut()
            .append_pair("client_id", &self.id)
            .append_pair("redirect_uri", &self.callback())
            .append_pair("state", &flow.state)
            .append_pair("code_challenge", &flow.code_challenge)
            .append_pair("code_challenge_method", "S256");
        Ok((flow.state, url.into()))
    }
    async fn finish(
        &self,
        state: &str,
        cookie: &str,
        code: &str,
        now: f64,
    ) -> Result<(String, String), DomainError> {
        let (verifier, next) = self
            .account
            .consume_oauth_flow(state, cookie, code, now)
            .await?;
        let profile = self
            .api
            .identify(&self.secret, &self.callback(), code, &verifier)
            .await
            .ok()
            .filter(|p| p.id > 0 && !p.login.is_empty())
            .ok_or_else(|| DomainError::ServiceUnavailable("GitHub login unavailable".into()))?;
        // Auto-initialize the minimal member state before issuing a session so a
        // signed-in browser can never be left without a membership row (#1016).
        self.account
            .ensure_member_for_profile(&profile, now)
            .await?;
        let token = self
            .account
            .create_web_session(profile.id, &profile.login, now)
            .await?;
        Ok((token, next))
    }
    async fn session(&self, bearer: &str, now: f64) -> Result<Option<(String, bool)>, DomainError> {
        let row = self
            .account
            .repo
            .github_session(&sha256_hex(bearer), now)
            .await
            .map_err(DataError::into_domain)?;
        Ok(row
            .filter(|s| !s.member.as_ref().is_some_and(|m| m.roles.is_empty()))
            .map(|s| (s.login, s.member.is_some())))
    }
    async fn logout(&self, bearer: &str) -> Result<(), DomainError> {
        self.account.logout(bearer).await.map(|_| ())
    }
}
