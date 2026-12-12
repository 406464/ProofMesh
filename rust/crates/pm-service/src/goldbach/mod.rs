//! Goldbach submission-gateway read surface (#416 A).
//!
//! Mirrors `proofmesh/goldbach_host.py::gateway_snapshot`: the plan view and
//! the per-gap detail view the submission gateway consumes. Settings defaults
//! mirror the retired `admin.py` (`goldbach_account=""`,
//! `goldbach_claim_mode="disabled"`, `goldbach_submit_format="source"`); the
//! `submit_format` validation set lives with the wire contract in pm-router.

use async_trait::async_trait;
use pm_data::{DataError, GoldbachReadRepository, RuntimeSettingsRepository};
use pm_domain::{DomainError, RuntimeSettingRecord};
use serde_json::{json, Value};
use std::collections::BTreeMap;

use pm_domain::CATALOGUE_PAUSE_TAG;

const SETTING_ACCOUNT: &str = "goldbach_account";
const SETTING_MODE: &str = "goldbach_claim_mode";
const SETTING_FORMAT: &str = "goldbach_submit_format";

/// Router-facing boundary for the gateway read surface.
#[async_trait]
pub trait GoldbachGatewaySurface: Send + Sync {
    async fn goldbach_plan(&self) -> Result<Value, DomainError>;

    async fn goldbach_gap(
        &self,
        gap: &str,
        submit_format: Option<&str>,
    ) -> Result<Value, DomainError>;
}

pub struct GoldbachGatewayService<R, S> {
    repo: R,
    settings: S,
    certificates_enabled: bool,
}

impl<R, S> GoldbachGatewayService<R, S>
where
    R: GoldbachReadRepository + 'static,
    S: RuntimeSettingsRepository + 'static,
{
    pub fn new(repo: R, settings: S, certificates_enabled: bool) -> Self {
        Self {
            repo,
            settings,
            certificates_enabled,
        }
    }

    async fn controls(&self) -> Result<(String, String, String), DomainError> {
        let map = self
            .settings
            .read_runtime_settings(&[SETTING_ACCOUNT, SETTING_MODE, SETTING_FORMAT])
            .await
            .map_err(DataError::into_domain)?;
        Ok((
            setting_text(&map, SETTING_ACCOUNT, ""),
            setting_text(&map, SETTING_MODE, "disabled"),
            setting_text(&map, SETTING_FORMAT, "source"),
        ))
    }
}

#[async_trait]
impl<R, S> GoldbachGatewaySurface for GoldbachGatewayService<R, S>
where
    R: GoldbachReadRepository + 'static,
    S: RuntimeSettingsRepository + 'static,
{
    async fn goldbach_plan(&self) -> Result<Value, DomainError> {
        let (account, mode, format) = self.controls().await?;
        let candidates = self
            .repo
            .goldbach_candidates()
            .await
            .map_err(DataError::into_domain)?
            .into_iter()
            .map(|candidate| candidate.task_id)
            .collect::<Vec<_>>();
        Ok(json!({
            "account": account,
            "mode": mode,
            "submit_format": format,
            "candidates": candidates,
        }))
    }

    async fn goldbach_gap(
        &self,
        gap: &str,
        submit_format: Option<&str>,
    ) -> Result<Value, DomainError> {
        let (account, mode, stored_format) = self.controls().await?;
        let format = submit_format.unwrap_or(stored_format.as_str());
        let snapshot = self
            .repo
            .goldbach_task_snapshot(gap)
            .await
            .map_err(DataError::into_domain)?;
        let Some(snapshot) = snapshot else {
            return Err(DomainError::NotFound(format!("task {gap}")));
        };
        let tags: Vec<String> = serde_json::from_str(&snapshot.tags).unwrap_or_default();
        let catalogue_paused = tags.iter().any(|tag| tag == CATALOGUE_PAUSE_TAG);
        // KProof submissions only carry source when the certificate queue is
        // live and this merge version already has a ready certificate.
        let mut source = snapshot.source.clone();
        if format == "kproof" && !(self.certificates_enabled && snapshot.certificate_ready) {
            source = None;
        }
        let imports: Value =
            serde_json::from_str(&snapshot.imports).unwrap_or(Value::Array(Vec::new()));
        Ok(json!({
            "account": account,
            "mode": mode,
            "submit_format": format,
            "task_id": snapshot.task_id,
            "backend": snapshot.backend,
            "frozen_statement": snapshot.frozen_statement,
            "shared_prelude": snapshot.shared_prelude,
            "module_name": snapshot.module_name,
            "merge_version": snapshot.merge_version,
            "status": snapshot.status,
            "dispatch_enabled": snapshot.dispatch_enabled,
            "root": snapshot.root,
            "progress": snapshot.progress,
            "certificate_ready": snapshot.certificate_ready,
            "source": source,
            "catalogue_paused": catalogue_paused,
            "imports": imports,
        }))
    }
}

fn setting_text(map: &BTreeMap<String, RuntimeSettingRecord>, name: &str, default: &str) -> String {
    map.get(name)
        .and_then(|record| serde_json::from_str::<String>(&record.value_json).ok())
        .unwrap_or_else(|| default.to_string())
}
