//! #726 slice 3: task breaker for poison tasks and the catalogue-paused
//! population view.
//!
//! Two concerns, one pass:
//! - **Breaker**: per-task `STATEMENT_FALSE` failure counts from
//!   `negative_cache` (joined through `nodes`, which carries no task-side
//!   timestamp or failure column of its own) plus the active lease backlog.
//!   A task at or past the false-count threshold (default 10, the issue
//!   口径) trips; `LOCAL_STUCK` is a secondary signal recorded but never
//!   trips alone. Alerting dedupes against the snapshot's trip state: a
//!   tripped task alerts once, then only when its false count grows.
//! - **Paused population**: `ACTIVE` tasks carrying the catalogue pause tag
//!   versus the truly running population, computed live so the read route
//!   answers even while the breaker loop is switched off.
//!
//! The optional auto-pause action reuses the domain tag normalization
//! (`compute_updated_task_tags` / `is_goldbach_gap_id`) so only Goldbach gap
//! tasks ever receive the pause tag; it is idempotent and never removes a
//! tag — resuming a paused task stays a manual planner action. Issue #642
//! red line respected: failure counts are alert/trip signals, never
//! attribution or patrol input.

use crate::DataError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const SNAPSHOT_KEY: &str = "task_breaker_snapshot";
pub const ENABLED_KEY: &str = "task_breaker_enabled";
pub const AUTO_PAUSE_KEY: &str = "task_breaker_auto_pause";
pub const FALSE_THRESHOLD_KEY: &str = "task_breaker_false_threshold";
pub const LEASE_THRESHOLD_KEY: &str = "task_breaker_lease_threshold";
pub const DEFAULT_FALSE_THRESHOLD: i64 = 10;
pub const DEFAULT_LEASE_THRESHOLD: i64 = 5;
pub const FALSE_CLASS: &str = "STATEMENT_FALSE";
pub const STUCK_CLASS: &str = "LOCAL_STUCK";
const SNAPSHOT_SCHEMA_VERSION: u64 = 1;

/// Per-task facts one pass aggregates: failure classes from `negative_cache`
/// (via `nodes.task_id`) plus currently active leases.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskFailureFacts {
    pub task_id: String,
    pub false_count: i64,
    pub stuck_count: i64,
    pub active_leases: i64,
}

/// A tripped task: current facts plus the lease-backlog flag and the human
/// action hint. This module never dispatches or releases anything.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreakerRecord {
    pub task_id: String,
    pub false_count: i64,
    pub stuck_count: i64,
    pub active_leases: i64,
    pub lease_backlog: bool,
    /// Operator hint only; resuming or pruning stays a planner decision.
    pub recommended_action: String,
}

/// Snapshot-owned dedup memory for one tripped task. `tripped_at` stays the
/// first trip; `false_count_at_trip` tracks the count at the last alert so
/// only further growth re-alerts; `paused_by_breaker` is sticky once the
/// auto-pause action tagged the task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TripState {
    pub tripped_at: f64,
    pub false_count_at_trip: i64,
    pub paused_by_breaker: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreakerSnapshot {
    pub schema_version: u64,
    pub scanned_at: f64,
    pub false_threshold: i64,
    pub lease_threshold: i64,
    /// Tripped tasks with their current facts (sorted by task id).
    pub records: Vec<BreakerRecord>,
    /// task_id -> dedup state; carried across passes, dropped when the task
    /// stops tripping.
    pub trip_state: BTreeMap<String, TripState>,
}

impl BreakerSnapshot {
    pub fn empty() -> Self {
        Self {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            scanned_at: 0.,
            false_threshold: DEFAULT_FALSE_THRESHOLD,
            lease_threshold: DEFAULT_LEASE_THRESHOLD,
            records: Vec::new(),
            trip_state: BTreeMap::new(),
        }
    }

    pub fn read(value: &Value) -> Option<Self> {
        serde_json::from_value(value.clone()).ok()
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).ok().unwrap_or(Value::Null)
    }
}

/// What one pass produced: the persisted snapshot, the tasks that newly
/// alerted, and the tasks the auto-pause action just tagged.
#[derive(Debug)]
pub struct BreakerPassOutcome {
    pub snapshot: BreakerSnapshot,
    pub alerts: Vec<String>,
    pub paused_now: Vec<String>,
}

/// Pure trip gate: a task trips once its cumulative `STATEMENT_FALSE` count
/// reaches the threshold. `LOCAL_STUCK` never trips alone (secondary signal).
pub fn facts_trip(facts: &TaskFailureFacts, false_threshold: i64) -> bool {
    facts.false_count >= false_threshold
}

/// Alert dedup: alert on first trip, then only when the false count grew
/// beyond the count recorded at the previous trip.
pub fn should_alert(previous: Option<&TripState>, facts: &TaskFailureFacts) -> bool {
    match previous {
        None => true,
        Some(prev) => facts.false_count > prev.false_count_at_trip,
    }
}

/// Carry trip history forward: keep `tripped_at` for tasks that still trip
/// (refreshing the count watermark), stamp newly tripped tasks with `now`,
/// drop tasks that stopped tripping.
pub fn advance_trip_state(
    previous: &BTreeMap<String, TripState>,
    tripped: &[(String, i64)],
    now: f64,
) -> BTreeMap<String, TripState> {
    tripped
        .iter()
        .map(|(task_id, false_count)| {
            let entry = previous
                .get(task_id)
                .map(|prev| TripState {
                    tripped_at: prev.tripped_at,
                    false_count_at_trip: *false_count,
                    paused_by_breaker: prev.paused_by_breaker,
                })
                .unwrap_or(TripState {
                    tripped_at: now,
                    false_count_at_trip: *false_count,
                    paused_by_breaker: false,
                });
            (task_id.clone(), entry)
        })
        .collect()
}

fn breaker_record(facts: &TaskFailureFacts, lease_threshold: i64) -> BreakerRecord {
    BreakerRecord {
        task_id: facts.task_id.clone(),
        false_count: facts.false_count,
        stuck_count: facts.stuck_count,
        active_leases: facts.active_leases,
        lease_backlog: facts.active_leases >= lease_threshold,
        recommended_action: "planner-audit".to_string(),
    }
}

/// Parse a switch document (`{"enabled": true}`); missing or malformed stays
/// off. Mirrors the reflux slice's switch convention.
pub fn parse_breaker_switch(value: &str) -> bool {
    serde_json::from_str::<Value>(value)
        .ok()
        .and_then(|doc| doc.get("enabled").and_then(Value::as_bool))
        .unwrap_or(false)
}

async fn read_switch(pool: &crate::PgPoolHandle, key: &str) -> Result<Option<String>, DataError> {
    let row: Option<String> =
        sqlx::query_scalar("SELECT value FROM runtime_settings WHERE name=$1")
            .bind(key)
            .fetch_optional(pool.pool())
            .await?;
    Ok(row)
}

pub async fn task_breaker_enabled(pool: &crate::PgPoolHandle) -> Result<bool, DataError> {
    Ok(read_switch(pool, ENABLED_KEY)
        .await?
        .as_deref()
        .map(parse_breaker_switch)
        .unwrap_or(false))
}

pub async fn auto_pause_enabled(pool: &crate::PgPoolHandle) -> Result<bool, DataError> {
    Ok(read_switch(pool, AUTO_PAUSE_KEY)
        .await?
        .as_deref()
        .map(parse_breaker_switch)
        .unwrap_or(false))
}

async fn read_count_setting(
    pool: &crate::PgPoolHandle,
    key: &str,
    default: i64,
) -> Result<i64, DataError> {
    let row = read_switch(pool, key).await?;
    Ok(row
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|doc| doc.get("count").and_then(Value::as_i64))
        .filter(|v| *v >= 1)
        .unwrap_or(default))
}

/// Operator-configurable false-count trip threshold; malformed or absent
/// stays default (10, the issue 口径).
pub async fn false_threshold(pool: &crate::PgPoolHandle) -> Result<i64, DataError> {
    read_count_setting(pool, FALSE_THRESHOLD_KEY, DEFAULT_FALSE_THRESHOLD).await
}

/// Operator-configurable active-lease backlog threshold; malformed or absent
/// stays default (5).
pub async fn lease_threshold(pool: &crate::PgPoolHandle) -> Result<i64, DataError> {
    read_count_setting(pool, LEASE_THRESHOLD_KEY, DEFAULT_LEASE_THRESHOLD).await
}

pub async fn load_breaker_snapshot(
    pool: &crate::PgPoolHandle,
) -> Result<BreakerSnapshot, DataError> {
    let row = read_switch(pool, SNAPSHOT_KEY).await?;
    Ok(row
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|doc| BreakerSnapshot::read(&doc))
        .unwrap_or_else(BreakerSnapshot::empty))
}

pub async fn save_breaker_snapshot(
    pool: &crate::PgPoolHandle,
    snapshot: &BreakerSnapshot,
) -> Result<(), DataError> {
    let payload = serde_json::to_string(snapshot)
        .map_err(|_| DataError::Decode("invalid task breaker snapshot".into()))?;
    let mut tx = pool.begin_read_write().await?;
    sqlx::query(
        "INSERT INTO runtime_settings(name, value, version) VALUES($1, $2, 1)
         ON CONFLICT (name) DO UPDATE SET value = EXCLUDED.value, version = runtime_settings.version + 1",
    )
    .bind(SNAPSHOT_KEY)
    .bind(payload)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Idempotent catalogue-pause application for one task. Returns `true` only
/// when this call newly added the pause tag. Domain rule enforced here: the
/// tag applies to Goldbach gap tasks only (`is_goldbach_gap_id`), and the
/// tag list is rebuilt through `compute_updated_task_tags` so normalization
/// (dedup, caps, pause-tag placement) matches the planner API path. The
/// "admin" role argument satisfies that function's planner/admin gate; this
/// is the host-internal system path, never a user-credential route. Never
/// removes a tag: resuming stays manual.
pub async fn apply_catalogue_pause_tag(
    pool: &crate::PgPoolHandle,
    task_id: &str,
) -> Result<bool, DataError> {
    if !pm_domain::is_goldbach_gap_id(task_id) {
        return Ok(false);
    }
    let mut tx = pool.begin_read_write().await?;
    let row: Option<(String,)> =
        sqlx::query_as("SELECT tags FROM tasks WHERE task_id=$1 AND status='ACTIVE' FOR UPDATE")
            .bind(task_id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((raw,)) = row else {
        tx.commit().await?;
        return Ok(false);
    };
    let current: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
    if current
        .iter()
        .any(|tag| tag == pm_domain::CATALOGUE_PAUSE_TAG)
    {
        tx.commit().await?;
        return Ok(false);
    }
    let updated =
        pm_domain::compute_updated_task_tags("admin", task_id, &current, None, Some(true))
            .map_err(|error| DataError::Query(format!("breaker pause-tag normalize: {error}")))?;
    let payload = serde_json::to_string(&updated)
        .map_err(|error| DataError::Decode(format!("serialize pause tags: {error}")))?;
    sqlx::query("UPDATE tasks SET tags=$1 WHERE task_id=$2")
        .bind(payload)
        .bind(task_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// One breaker pass: aggregate per-task failure counts and active leases in
/// a single read-only transaction, evaluate the pure trip/alert rules, apply
/// the optional auto-pause action (tolerated per task), and persist the
/// snapshot with carried trip history.
pub async fn run_task_breaker_pass(
    pool: &crate::PgPoolHandle,
    now: f64,
    false_threshold: i64,
    lease_threshold: i64,
    auto_pause: bool,
) -> Result<BreakerPassOutcome, DataError> {
    if !now.is_finite() || now < 0. {
        return Err(DataError::Query("invalid breaker time".into()));
    }
    if false_threshold < 1 || lease_threshold < 1 {
        return Err(DataError::Query("invalid breaker thresholds".into()));
    }
    let previous = load_breaker_snapshot(pool).await?;
    let mut tx = pool.begin_read_only().await?;
    let failures: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT n.task_id,
                COUNT(*) FILTER (WHERE nc.failure_class = $1) AS false_count,
                COUNT(*) FILTER (WHERE nc.failure_class = $2) AS stuck_count
           FROM negative_cache nc JOIN nodes n ON n.node_id = nc.node_id
          GROUP BY n.task_id",
    )
    .bind(FALSE_CLASS)
    .bind(STUCK_CLASS)
    .fetch_all(&mut *tx)
    .await?;
    let leases: Vec<(String, i64)> = sqlx::query_as(
        "SELECT task_id, COUNT(*)
           FROM nodes
          WHERE status = 'LEASED'
            AND lease_expires_at IS NOT NULL
            AND lease_expires_at > $1
          GROUP BY task_id",
    )
    .bind(now)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let lease_map: BTreeMap<String, i64> = leases.into_iter().collect();
    let mut facts_list: Vec<TaskFailureFacts> = failures
        .into_iter()
        .map(|(task_id, false_count, stuck_count)| TaskFailureFacts {
            active_leases: *lease_map.get(&task_id).unwrap_or(&0),
            task_id,
            false_count,
            stuck_count,
        })
        .collect();
    facts_list.sort_by(|a, b| a.task_id.cmp(&b.task_id));

    let tripped: Vec<TaskFailureFacts> = facts_list
        .iter()
        .filter(|facts| facts_trip(facts, false_threshold))
        .cloned()
        .collect();
    let records: Vec<BreakerRecord> = tripped
        .iter()
        .map(|facts| breaker_record(facts, lease_threshold))
        .collect();
    let alerts: Vec<String> = tripped
        .iter()
        .filter(|facts| should_alert(previous.trip_state.get(&facts.task_id), facts))
        .map(|facts| facts.task_id.clone())
        .collect();
    let tripped_pairs: Vec<(String, i64)> = tripped
        .iter()
        .map(|facts| (facts.task_id.clone(), facts.false_count))
        .collect();
    let mut trip_state = advance_trip_state(&previous.trip_state, &tripped_pairs, now);

    let mut paused_now: Vec<String> = Vec::new();
    if auto_pause {
        for (task_id, _) in &tripped_pairs {
            match apply_catalogue_pause_tag(pool, task_id).await {
                Ok(true) => {
                    paused_now.push(task_id.clone());
                    if let Some(entry) = trip_state.get_mut(task_id) {
                        entry.paused_by_breaker = true;
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    // One unpausable task must not blind the whole pass; the
                    // snapshot still persists and the next pass retries.
                    tracing::warn!(
                        task_id,
                        error = %error,
                        "task breaker auto-pause failed for task"
                    );
                }
            }
        }
    }

    let snapshot = BreakerSnapshot {
        schema_version: SNAPSHOT_SCHEMA_VERSION,
        scanned_at: now,
        false_threshold,
        lease_threshold,
        records,
        trip_state,
    };
    save_breaker_snapshot(pool, &snapshot).await?;
    Ok(BreakerPassOutcome {
        snapshot,
        alerts,
        paused_now,
    })
}

/// Read-side repository boundary for `GET /api/goldbach/task-breaker`. The
/// breaker snapshot is written by the loop; the paused population is computed
/// live so the route answers even while the loop is off. Read-only either
/// way: it never re-evaluates or mutates state.
#[async_trait::async_trait]
pub trait TaskBreakerRepository: Send + Sync {
    async fn task_breaker(&self, now: f64) -> Result<Value, DataError>;
}

#[async_trait::async_trait]
impl TaskBreakerRepository for crate::repo::PgRepositories {
    async fn task_breaker(&self, now: f64) -> Result<Value, DataError> {
        if !now.is_finite() || now < 0. {
            return Err(DataError::Query("invalid breaker read time".into()));
        }
        let snapshot = load_breaker_snapshot(&self.pool).await?;
        let mut tx = self.pool.begin_read_only().await?;
        let (active_total, paused_total): (i64, i64) = sqlx::query_as(
            "SELECT COUNT(*) FILTER (WHERE status = 'ACTIVE'),
                    COUNT(*) FILTER (WHERE status = 'ACTIVE' AND tags::jsonb ? $1)
               FROM tasks",
        )
        .bind(pm_domain::CATALOGUE_PAUSE_TAG)
        .fetch_one(&mut *tx)
        .await?;
        let paused_tasks: Vec<String> = sqlx::query_scalar(
            "SELECT task_id FROM tasks
              WHERE status = 'ACTIVE' AND tags::jsonb ? $1
              ORDER BY task_id",
        )
        .bind(pm_domain::CATALOGUE_PAUSE_TAG)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let payload = serde_json::json!({
            "schema_version": snapshot.schema_version,
            "scanned_at": snapshot.scanned_at,
            "false_threshold": snapshot.false_threshold,
            "lease_threshold": snapshot.lease_threshold,
            "records": serde_json::to_value(&snapshot.records).unwrap_or(Value::Null),
            "tripped_tasks": serde_json::to_value(&snapshot.trip_state).unwrap_or(Value::Null),
            "paused_population": {
                "active_total": active_total,
                "paused_total": paused_total,
                "truly_running_total": active_total.saturating_sub(paused_total),
                "paused_task_ids": paused_tasks,
            },
            "scanned_age_seconds": serde_json::json!((if snapshot.scanned_at > 0. {
                now - snapshot.scanned_at
            } else {
                -1.
            })
            .max(-1.)),
        });
        Ok(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(task_id: &str, false_count: i64, stuck_count: i64, leases: i64) -> TaskFailureFacts {
        TaskFailureFacts {
            task_id: task_id.to_string(),
            false_count,
            stuck_count,
            active_leases: leases,
        }
    }

    #[test]
    fn trip_threshold_boundary() {
        let threshold = DEFAULT_FALSE_THRESHOLD;
        assert!(!facts_trip(&facts("t", 9, 0, 0), threshold));
        assert!(facts_trip(&facts("t", 10, 0, 0), threshold));
        assert!(facts_trip(&facts("t", 11, 0, 0), threshold));
    }

    #[test]
    fn stuck_only_never_trips() {
        // LOCAL_STUCK is a secondary signal: high counts never trip alone.
        assert!(!facts_trip(&facts("t", 0, 38, 0), DEFAULT_FALSE_THRESHOLD));
        assert!(!facts_trip(&facts("t", 9, 64, 17), DEFAULT_FALSE_THRESHOLD));
    }

    #[test]
    fn alert_dedup_only_on_growth() {
        let case = facts("t", 10, 0, 0);
        // First trip always alerts.
        assert!(should_alert(None, &case));
        // Same count after the first trip does not re-alert.
        let state = TripState {
            tripped_at: 100.,
            false_count_at_trip: 10,
            paused_by_breaker: false,
        };
        assert!(!should_alert(Some(&state), &case));
        // Further growth re-alerts.
        assert!(should_alert(Some(&state), &facts("t", 11, 0, 0)));
    }

    #[test]
    fn trip_state_carries_and_drops() {
        let previous: BTreeMap<String, TripState> = [(
            "old".to_string(),
            TripState {
                tripped_at: 100.,
                false_count_at_trip: 10,
                paused_by_breaker: true,
            },
        )]
        .into_iter()
        .collect();
        let next = advance_trip_state(
            &previous,
            &[("old".to_string(), 12), ("new".to_string(), 10)],
            500.,
        );
        // Still-tripped task keeps its first-trip stamp, refreshes the count,
        // and stays sticky-paused.
        let old = next.get("old").unwrap();
        assert_eq!(old.tripped_at, 100.);
        assert_eq!(old.false_count_at_trip, 12);
        assert!(old.paused_by_breaker);
        // Newly tripped task stamps now, unpaused.
        let new = next.get("new").unwrap();
        assert_eq!(new.tripped_at, 500.);
        assert!(!new.paused_by_breaker);
        // A task that stopped tripping drops out.
        assert_eq!(next.len(), 2);
        let next = advance_trip_state(&previous, &[], 500.);
        assert!(next.is_empty());
    }

    #[test]
    fn record_flags_lease_backlog_and_action() {
        let record = breaker_record(&facts("t", 12, 3, 5), DEFAULT_LEASE_THRESHOLD);
        assert!(record.lease_backlog);
        assert_eq!(record.recommended_action, "planner-audit");
        let record = breaker_record(&facts("t", 12, 3, 4), DEFAULT_LEASE_THRESHOLD);
        assert!(!record.lease_backlog);
    }

    #[test]
    fn switch_and_snapshot_round_trip() {
        assert!(!parse_breaker_switch(""));
        assert!(parse_breaker_switch(r#"{"enabled":true}"#));
        let snapshot = BreakerSnapshot {
            schema_version: 1,
            scanned_at: 10.,
            false_threshold: 10,
            lease_threshold: 5,
            records: vec![breaker_record(&facts("t", 10, 0, 6), 5)],
            trip_state: [(
                "t".to_string(),
                TripState {
                    tripped_at: 5.,
                    false_count_at_trip: 10,
                    paused_by_breaker: true,
                },
            )]
            .into_iter()
            .collect(),
        };
        let doc = snapshot.to_value();
        let back = BreakerSnapshot::read(&doc).unwrap();
        assert_eq!(back.scanned_at, 10.);
        assert_eq!(back.records.len(), 1);
        assert!(back.trip_state.get("t").unwrap().paused_by_breaker);
        assert!(BreakerSnapshot::read(&serde_json::json!({"schema_version": 99})).is_none());
    }
}
