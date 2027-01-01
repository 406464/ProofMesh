//! Authorization, grant accounting and asset link issuance.
//! A release is never streamed through Host, including on upstream errors.
use crate::auth::{AuthContext, ReadRoute};
use pm_data::{DataError, OleanRecord, OleanRepository};
use pm_domain::olean::{valid_id, Asset, Filter, Registration, Snapshot};
use serde::Serialize;
use std::{sync::Arc, time::Duration};

mod links;
#[cfg(test)]
mod tests;

#[derive(Debug, PartialEq)]
pub enum Error {
    Invalid,
    Forbidden,
    NotFound,
    Conflict,
    Unconfigured,
    Exhausted,
    Storage,
    Upstream,
}

impl From<DataError> for Error {
    fn from(error: DataError) -> Self {
        match error {
            DataError::NotFound(_) => Self::NotFound,
            DataError::Conflict(_) => Self::Conflict,
            _ => Self::Storage,
        }
    }
}

#[derive(Serialize)]
pub struct Grant {
    #[serde(flatten)]
    snapshot: Snapshot,
    assets: Vec<SignedAsset>,
}

#[derive(Serialize)]
struct SignedAsset {
    #[serde(flatten)]
    asset: Asset,
    url: String,
}

fn reader(auth: &AuthContext) -> Result<&str, Error> {
    auth.authorize(ReadRoute::OleanCache)
        .map_err(|_| Error::Forbidden)?;
    if !auth.planner() && !auth.trusted_verifier && !auth.roles.contains("prover") {
        return Err(Error::Forbidden);
    }
    auth.member_id
        .as_deref()
        .filter(|v| !v.trim().is_empty())
        .ok_or(Error::Forbidden)
}

fn administrator(auth: &AuthContext) -> Result<&str, Error> {
    if !auth.is_host_admin() || auth.instance_enabled.is_some() {
        return Err(Error::Forbidden);
    }
    Ok(auth.member_id.as_deref().unwrap_or("host"))
}

// Caller must already have passed reader(). Keep list and grant identical.
fn visible(auth: &AuthContext, row: &OleanRecord) -> bool {
    let scope = &row.release.snapshot;
    if scope.scope_kind == "base" || auth.roles.contains("admin") || auth.trusted_verifier {
        return true;
    }
    // A named planner is also a prover. A task they do not manage may
    // still authorize their active lease or project membership explicitly.
    if auth.roles.contains("planner")
        && ((scope.task_id.is_some() && row.task_planner)
            || (scope.task_id.is_none() && row.project_member))
    {
        return true;
    }
    pm_domain::member_allows_role(&auth.roles, "prover")
        && row.policy_current
        && match scope.access_policy.as_str() {
            "active_claimers" => row.active_claim,
            "project_members" => row.project_member,
            _ => false,
        }
}

pub struct OleanService {
    repo: Arc<dyn OleanRepository>,
    links: links::GitHub,
    grants_per_hour: u32,
}

impl OleanService {
    /// No configurable origin or real credentials on the fixture path.
    #[cfg(feature = "olean-loopback-test")]
    pub fn loopback_for_test(repo: Arc<dyn OleanRepository>, port: u16) -> Result<Self, String> {
        let mut service = Self::github(repo, Some("test_only_credential".into()), 30)?;
        service.links.mock(format!("http://127.0.0.1:{port}"));
        Ok(service)
    }

    pub fn github(
        repo: Arc<dyn OleanRepository>,
        token: Option<String>,
        grants_per_hour: u32,
    ) -> Result<Self, String> {
        Ok(Self {
            repo,
            links: links::GitHub::new(token)?,
            grants_per_hour,
        })
    }

    pub async fn register(&self, auth: &AuthContext, entry: &Registration) -> Result<(), Error> {
        let actor = administrator(auth)?;
        if !entry.valid() {
            return Err(Error::Invalid);
        }
        self.repo.register(actor, entry).await?;
        tracing::info!(target:"proofmesh.olean", actor, snapshot = %entry.snapshot.snapshot_id,
            policy = %entry.snapshot.access_policy, "snapshot registered");
        Ok(())
    }

    pub async fn revoke(&self, auth: &AuthContext, id: &str) -> Result<(), Error> {
        let actor = administrator(auth)?;
        if !valid_id(id, 128) {
            return Err(Error::Invalid);
        }
        self.repo.revoke_snapshot(id).await?;
        tracing::info!(target:"proofmesh.olean", actor, snapshot = id, "snapshot revoked");
        Ok(())
    }

    pub async fn set_task_access(
        &self,
        auth: &AuthContext,
        task: &str,
        policy: &str,
    ) -> Result<(), Error> {
        let actor = administrator(auth)?;
        if task.is_empty()
            || task.len() > 512
            || task.chars().any(char::is_control)
            || !matches!(
                policy,
                "planners_only" | "active_claimers" | "project_members"
            )
        {
            return Err(Error::Invalid);
        }
        self.repo.set_task_access(task, policy).await?;
        tracing::info!(target:"proofmesh.olean", actor, task, policy, "task cache access updated");
        Ok(())
    }

    pub async fn list(&self, auth: &AuthContext, filter: &Filter) -> Result<Vec<Snapshot>, Error> {
        let member = reader(auth)?;
        if filter
            .task_id
            .iter()
            .chain(&filter.project_id)
            .any(|id| id.is_empty() || id.len() > 512 || id.chars().any(char::is_control))
        {
            return Err(Error::Invalid);
        }
        let rows = self.repo.snapshots(member, filter, None).await?;
        Ok(rows
            .into_iter()
            .filter(|row| row.release.valid() && visible(auth, row))
            .map(|row| row.release.snapshot)
            .collect())
    }

    async fn lookup(
        &self,
        auth: &AuthContext,
        member: &str,
        id: &str,
    ) -> Result<Registration, Error> {
        let row = self
            .repo
            .snapshots(member, &Filter::default(), Some(id))
            .await?
            .pop()
            .ok_or(Error::NotFound)?;
        if !row.release.valid() || row.release.snapshot.snapshot_id != id || !visible(auth, &row) {
            return Err(Error::Forbidden);
        }
        Ok(row.release)
    }

    pub async fn grant(&self, auth: &AuthContext, id: &str) -> Result<Grant, Error> {
        let member = reader(auth)?;
        if !valid_id(id, 128) {
            return Err(Error::Invalid);
        }
        let result = self.issue(auth, member, id).await;
        let failure = result.as_ref().err();
        tracing::info!(target:"proofmesh.olean", member, snapshot = id, resolved = result.is_ok(), ?failure, "cache grant resolution");
        result
    }

    async fn issue(&self, auth: &AuthContext, member: &str, id: &str) -> Result<Grant, Error> {
        let release = self.lookup(auth, member, id).await?;
        if release.snapshot.visibility == "private" && !self.links.configured() {
            return Err(Error::Unconfigured);
        }
        let assets = tokio::time::timeout(Duration::from_secs(25), async {
            let first = if release.snapshot.visibility == "private" {
                Some(self.links.admit().await?)
            } else {
                None
            };
            // Reserve before contacting GitHub. An upstream failure still costs
            // one ticket, so repeated failures cannot amplify requests indefinitely.
            if !self
                .repo
                .reserve_ticket(member, self.grants_per_hour)
                .await?
            {
                return Err(Error::Exhausted);
            }
            self.links.resolve(&release, first).await
        })
        .await
        .map_err(|_| Error::Upstream)??;
        // Lease, membership or policy might have changed while obtaining links.
        if self.lookup(auth, member, id).await? != release {
            return Err(Error::Forbidden);
        }
        Ok(Grant {
            snapshot: release.snapshot,
            assets,
        })
    }
}
