//! Phase 4 Slice 2 services for PG 16 `runtime_settings` (#336) and Planner write operations.
//!
//! Strictly free of SQL and HTTP dependencies; orchestrates domain rules exclusively
//! through `pm-data` repository traits.

use pm_data::{DataError, PlannerWriteRepository, RuntimeSettingsRepository, TaskRepository};
use pm_domain::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

mod admission;
pub use admission::{AdmissionMode, AdmissionPolicy};
mod credits;
mod decomposition;
mod nodes;
mod proposals;
mod release;
mod tasks;

pub use credits::task_credits;
pub use release::expected_release_epoch;

// ---------------------------------------------------------------------------
// 1. Operator settings service (`runtime_settings`)
// ---------------------------------------------------------------------------

/// Operator controls in `runtime_settings`.
const PLANNER_CAN_CREATE_TASKS: &str = "planner_can_create_tasks";

pub struct AdminSettingsService<R> {
    repo: R,
    startup: bool,
}

impl<R: RuntimeSettingsRepository> AdminSettingsService<R> {
    pub fn new(repo: R, planner_can_create_tasks: bool) -> Self {
        Self {
            repo,
            startup: planner_can_create_tasks,
        }
    }

    pub async fn planner_permission(&self) -> Result<AdminSetting, DomainError> {
        planner_permission(&self.repo, self.startup).await
    }

    /// Read both controls in a single snapshot for overview and settings.
    pub async fn planner_controls(&self) -> Result<(AdminSetting, AdminSetting<i32>), DomainError> {
        let rows = self
            .repo
            .read_runtime_settings(&[PLANNER_CAN_CREATE_TASKS, PLANNER_HOURLY_TASK_LIMIT_DEFAULT])
            .await
            .map_err(DataError::into_domain)?;
        let enabled = stored_setting(rows.get(PLANNER_CAN_CREATE_TASKS), self.startup)?;
        let limit = stored_setting(
            rows.get(PLANNER_HOURLY_TASK_LIMIT_DEFAULT),
            DEFAULT_PLANNER_HOURLY_LIMIT,
        )?;
        if !(0..=MAX_PLANNER_HOURLY_LIMIT).contains(&limit.value) {
            return Err(DomainError::Internal(
                "invalid stored planner_hourly_task_limit_default".into(),
            ));
        }
        Ok((enabled, limit))
    }

    pub async fn list_settings(
        &self,
    ) -> Result<BTreeMap<String, AdminSetting<Value>>, DomainError> {
        let (enabled, limit) = self.planner_controls().await?;
        Ok(BTreeMap::from([
            (PLANNER_CAN_CREATE_TASKS.into(), enabled.into_json_setting()),
            (
                PLANNER_HOURLY_TASK_LIMIT_DEFAULT.into(),
                limit.into_json_setting(),
            ),
        ]))
    }

    pub async fn set(
        &self,
        name: &str,
        expected: i64,
        value: &serde_json::Value,
    ) -> Result<AdminSetting<Value>, DomainError> {
        if expected < 0 {
            return Err(DomainError::BadRequest(
                "unknown operator setting or invalid version".into(),
            ));
        }
        let startup = match name {
            PLANNER_CAN_CREATE_TASKS => {
                if !value.is_null() && !value.is_boolean() {
                    return Err(DomainError::BadRequest(
                        "planner_can_create_tasks requires a boolean".into(),
                    ));
                }
                Value::from(self.startup)
            }
            PLANNER_HOURLY_TASK_LIMIT_DEFAULT => {
                if !value.is_null()
                    && !value
                        .as_i64()
                        .is_some_and(|n| (0..=i64::from(MAX_PLANNER_HOURLY_LIMIT)).contains(&n))
                {
                    return Err(DomainError::BadRequest(format!(
                        "{PLANNER_HOURLY_TASK_LIMIT_DEFAULT} requires an integer from 0 to {MAX_PLANNER_HOURLY_LIMIT}"
                    )));
                }
                Value::from(DEFAULT_PLANNER_HOURLY_LIMIT)
            }
            _ => {
                return Err(DomainError::BadRequest(
                    "unknown operator setting or invalid version".into(),
                ))
            }
        };
        if value.is_null() {
            let row = self
                .repo
                .read_runtime_setting(name)
                .await
                .map_err(DataError::into_domain)?;
            let version = row.as_ref().map_or(0, |r| r.version);
            if version == expected && row.as_ref().is_none_or(|r| r.value_json.trim() == "null") {
                return Ok(AdminSetting {
                    value: startup.clone(),
                    startup,
                    overridden: false,
                    version,
                });
            }
        }
        // A JSON null restores the process startup value while retaining the CAS generation.
        let record = self
            .repo
            .save_runtime_setting_cas(name, expected, &value.to_string())
            .await
            .map_err(DataError::into_domain)?;
        Ok(AdminSetting {
            value: if value.is_null() {
                startup.clone()
            } else {
                value.clone()
            },
            startup,
            overridden: !value.is_null(),
            version: record.version,
        })
    }
}

async fn planner_permission<R: RuntimeSettingsRepository>(
    repo: &R,
    startup: bool,
) -> Result<AdminSetting, DomainError> {
    let row = repo
        .read_runtime_setting(PLANNER_CAN_CREATE_TASKS)
        .await
        .map_err(DataError::into_domain)?;
    stored_setting(row.as_ref(), startup)
}

fn stored_setting<T: serde::de::DeserializeOwned + Copy>(
    row: Option<&RuntimeSettingRecord>,
    startup: T,
) -> Result<AdminSetting<T>, DomainError> {
    let (value, version) = match row {
        Some(row) => (
            serde_json::from_str::<Option<T>>(&row.value_json)
                .map_err(|_| DomainError::Internal(format!("invalid stored {}", row.name)))?,
            row.version,
        ),
        None => (None, 0),
    };
    Ok(AdminSetting {
        value: value.unwrap_or(startup),
        startup,
        overridden: value.is_some(),
        version,
    })
}

// ---------------------------------------------------------------------------
// 2. Planner write service (service.py Planner control-plane mutations)
// ---------------------------------------------------------------------------

/// Generate a CSPRNG-backed entity identifier (`"{prefix}_{32-hex}"`) matching
/// Python `f"{prefix}_{uuid.uuid4().hex}"`.
pub fn generate_entity_id(prefix: &str) -> Result<String, DomainError> {
    let mut bytes = [0_u8; 16];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| DomainError::Internal(format!("random id generation failed: {e}")))?;
    Ok(format!("{prefix}_{}", hex::encode(bytes)))
}

#[derive(Clone)]
pub struct PlannerWriteService<R> {
    repo: R,
    planner_can_create_tasks: bool,
    admission: crate::planner::AdmissionPolicy,
    external_verifier: Option<Arc<dyn crate::verifier::ExternalVerifierRuntime>>,
}

impl<R: PlannerWriteRepository> PlannerWriteService<R> {
    pub fn new(repo: R) -> Self {
        Self {
            repo,
            planner_can_create_tasks: true,
            admission: Default::default(),
            external_verifier: None,
        }
    }

    pub fn with_planner_can_create_tasks(mut self, allowed: bool) -> Self {
        self.planner_can_create_tasks = allowed;
        self
    }

    pub async fn task_credits(&self, task_id: &str) -> Result<Value, DomainError>
    where
        R: TaskRepository,
    {
        task_credits(&self.repo, task_id).await
    }

    pub fn with_admission_policy(mut self, policy: crate::planner::AdmissionPolicy) -> Self {
        self.admission = policy;
        self
    }

    pub fn with_external_verifier(
        mut self,
        verifier: Arc<dyn crate::verifier::ExternalVerifierRuntime>,
    ) -> Self {
        self.external_verifier = Some(verifier);
        self
    }

    pub fn with_external_verifier_opt(
        mut self,
        verifier: Option<Arc<dyn crate::verifier::ExternalVerifierRuntime>>,
    ) -> Self {
        self.external_verifier = verifier;
        self
    }
}

#[cfg(test)]
mod tests;
