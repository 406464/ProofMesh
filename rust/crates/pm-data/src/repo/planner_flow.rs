//! Transactional storage for self-service Planner accounts and feedback.
use super::{DataError, PgRepositories};
use async_trait::async_trait;
use pm_domain::planner_flow::*;
use serde_json::{json, Value};

mod feedback;
mod profile;
pub(super) use profile::{release_planner_leases, sync_github_roles};

#[async_trait]
pub trait PlannerFlowRepository: Send + Sync {
    async fn status(&self, member: &str) -> Result<Value, DataError>;
    async fn apply(&self, member: &str, now: f64) -> Result<Value, DataError>;
    async fn audit(&self, actor: &str, form: &Audit, now: f64) -> Result<Value, DataError>;
    async fn quota(
        &self,
        actor: &str,
        member: &str,
        form: &QuotaOverride,
        now: f64,
    ) -> Result<Value, DataError>;
    async fn submit(&self, member: &str, form: &NewTicket, now: f64) -> Result<Value, DataError>;
    async fn list(&self, member: &str, query: &MemberTicketsQuery) -> Result<Value, DataError>;
    async fn queue(&self, query: &QueueQuery) -> Result<Value, DataError>;
    async fn resolve(
        &self,
        actor: &str,
        id: &str,
        form: &Resolution,
        now: f64,
    ) -> Result<Value, DataError>;
}

#[async_trait]
impl PlannerFlowRepository for PgRepositories {
    async fn status(&self, member: &str) -> Result<Value, DataError> {
        profile::status(self, member).await
    }
    async fn apply(&self, member: &str, now: f64) -> Result<Value, DataError> {
        profile::apply(self, member, now).await
    }
    async fn audit(&self, actor: &str, form: &Audit, now: f64) -> Result<Value, DataError> {
        profile::audit(self, actor, form, now).await
    }
    async fn quota(
        &self,
        actor: &str,
        member: &str,
        form: &QuotaOverride,
        now: f64,
    ) -> Result<Value, DataError> {
        profile::quota(self, actor, member, form, now).await
    }
    async fn submit(&self, member: &str, form: &NewTicket, now: f64) -> Result<Value, DataError> {
        feedback::submit(self, member, form, now).await
    }
    async fn list(&self, member: &str, query: &MemberTicketsQuery) -> Result<Value, DataError> {
        feedback::list(self, member, query).await
    }
    async fn queue(&self, query: &QueueQuery) -> Result<Value, DataError> {
        feedback::queue(self, query).await
    }
    async fn resolve(
        &self,
        actor: &str,
        id: &str,
        form: &Resolution,
        now: f64,
    ) -> Result<Value, DataError> {
        feedback::resolve(self, actor, id, form, now).await
    }
}
