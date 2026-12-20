//! Read-only PostgreSQL metrics repository.
//!
//! Built-in Verifier metrics tables (`proofmesh_metrics`, `verification_jobs`,
//! `verification_attempts`, `verifier_consistency`) were retired in migration
//! 0025 (#985 / #1018). Host runtime and HTTP telemetry continue to be exposed
//! by `pm-host` on `/metrics`.

use async_trait::async_trait;
use pm_domain::DbMetricsSnapshot;

use super::PgRepositories;
use crate::DataError;

#[async_trait]
pub trait MetricsRepository: Send + Sync {
    async fn metrics_snapshot(&self) -> Result<DbMetricsSnapshot, DataError>;
}

#[async_trait]
impl MetricsRepository for PgRepositories {
    async fn metrics_snapshot(&self) -> Result<DbMetricsSnapshot, DataError> {
        Ok(DbMetricsSnapshot::default())
    }
}
