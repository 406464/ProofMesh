//! Lightweight Prometheus metrics exporter after built-in Verifier retirement
//! (migration 0025 / #985 / #1018).

use pm_data::{DataError, MetricsRepository};
use pm_domain::{render_prometheus_metrics, DomainError, HostRuntimeMetrics};

/// Service exposing `GET /metrics` from host runtime telemetry and any
/// remaining repository-level metrics snapshots.
#[derive(Debug, Clone)]
pub struct MetricsExportService<R> {
    repo: R,
}

impl<R> MetricsExportService<R> {
    pub fn new(repo: R) -> Self {
        Self { repo }
    }
}

impl<R: MetricsRepository> MetricsExportService<R> {
    pub async fn render_prometheus_metrics(
        &self,
        runtime: Option<&HostRuntimeMetrics>,
        _now: f64,
    ) -> Result<String, DomainError> {
        let db = self
            .repo
            .metrics_snapshot()
            .await
            .map_err(DataError::into_domain)?;
        Ok(render_prometheus_metrics(&db, None, runtime))
    }
}
