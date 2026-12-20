//! Outbound GitHub OAuth client used by the browser login flow.
use super::web::GitHubWebApi;
use async_trait::async_trait;
use serde_json::Value;
use std::fmt;
use std::time::Duration;

/// A validated `api.github.com/user` profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubProfile {
    pub id: i64,
    pub login: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitHubApiError {
    Unavailable,
    InvalidProfile,
}

impl fmt::Display for GitHubApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("GitHub login unavailable"),
            Self::InvalidProfile => f.write_str("invalid GitHub profile"),
        }
    }
}
impl std::error::Error for GitHubApiError {}

pub struct GitHubWebHttpClient {
    http: reqwest::Client,
    client_id: String,
}

impl GitHubWebHttpClient {
    pub fn new(client_id: impl Into<String>) -> Result<Self, GitHubApiError> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| GitHubApiError::Unavailable)?;
        Ok(Self {
            http,
            client_id: client_id.into(),
        })
    }

    async fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<Value, GitHubApiError> {
        let response = self
            .http
            .post(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::USER_AGENT, "ProofMesh")
            .form(form)
            .send()
            .await
            .map_err(|_| GitHubApiError::Unavailable)?;
        Self::read_json(response).await
    }

    async fn read_json(mut response: reqwest::Response) -> Result<Value, GitHubApiError> {
        const LIMIT: usize = 64 * 1024;
        if !response.status().is_success()
            || response.content_length().is_some_and(|n| n > LIMIT as u64)
        {
            return Err(GitHubApiError::Unavailable);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| GitHubApiError::Unavailable)?
        {
            if chunk.len() > LIMIT - bytes.len() {
                return Err(GitHubApiError::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| GitHubApiError::Unavailable)
    }

    async fn profile(&self, access_token: &str) -> Result<GitHubProfile, GitHubApiError> {
        let response = self
            .http
            .get("https://api.github.com/user")
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::USER_AGENT, "ProofMesh")
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|_| GitHubApiError::Unavailable)?;
        let value = Self::read_json(response).await?;
        let id = value.get("id").and_then(Value::as_i64).filter(|id| *id > 0);
        let login = value
            .get("login")
            .and_then(Value::as_str)
            .filter(|login| !login.is_empty());
        match (id, login) {
            (Some(id), Some(login)) => Ok(GitHubProfile {
                id,
                login: login.to_string(),
            }),
            _ => Err(GitHubApiError::InvalidProfile),
        }
    }
}

#[async_trait]
impl GitHubWebApi for GitHubWebHttpClient {
    async fn identify(
        &self,
        secret: &str,
        callback: &str,
        code: &str,
        verifier: &str,
    ) -> Result<GitHubProfile, GitHubApiError> {
        let value = self
            .post_form(
                "https://github.com/login/oauth/access_token",
                &[
                    ("client_id", &self.client_id),
                    ("client_secret", secret),
                    ("redirect_uri", callback),
                    ("code", code),
                    ("code_verifier", verifier),
                ],
            )
            .await?;
        let token = value["access_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(GitHubApiError::Unavailable)?;
        self.profile(token).await
    }
}
