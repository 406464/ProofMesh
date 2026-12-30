//! Per-task overrides for independent, opt-in decomposition pilots.
use crate::DataError;
use sqlx::PgConnection;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SplitSwitches {
    pub topology: bool,
    pub first_proof: bool,
    pub reports: bool,
    pub observe: bool,
}

/// A task-specific false also overrides a site-wide true. Only a literal
/// JSON true enables a pilot. Invalid values must not change existing work.
pub(super) async fn split_switches(
    db: &mut PgConnection,
    task: &str,
) -> Result<SplitSwitches, DataError> {
    let keys = [
        "split_topology_enabled",
        "split_first_proof_enabled",
        "split_reports_enabled",
        "split_observe_enabled",
    ];
    let rows = sqlx::query_as::<_, (String, String)>(
        "SELECT DISTINCT ON (k.name) k.name,s.value
           FROM unnest($1::text[]) AS k(name)
           JOIN runtime_settings s ON s.name IN (k.name,k.name || ':' || $2)
          ORDER BY k.name,(s.name=k.name) ASC",
    )
    .bind(&keys[..])
    .bind(task)
    .fetch_all(db)
    .await?;
    let on = |key: &str| {
        rows.iter()
            .any(|(name, value)| name == key && value.trim() == "true")
    };
    Ok(SplitSwitches {
        topology: on(keys[0]),
        first_proof: on(keys[1]),
        reports: on(keys[2]),
        observe: on(keys[3]),
    })
}

impl SplitSwitches {
    pub(super) fn gate(
        &self,
        task: &str,
        phase: &str,
        check: Result<(), String>,
    ) -> Result<(), DataError> {
        if self.observe {
            let code = check
                .as_ref()
                .err()
                .and_then(|s| s.split_once(':').map(|(code, _)| code))
                .unwrap_or(if check.is_ok() { "PASS" } else { "INVALID" });
            tracing::info!(target: "proofmesh.split", task_id=task, phase, code,
                enforced=self.topology, "split pilot observation");
        }
        if self.topology {
            check.map_err(DataError::Conflict)
        } else {
            Ok(())
        }
    }
}
