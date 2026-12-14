//! #726 slice 1: periodic incremental gap discovery for the Goldbach host
//! catalogue.
//!
//! The catalogue-status listing is the only upstream read here: one request
//! per scan, no per-detail fetches, so the discovery loop stays inside the
//! site's rate-limit contract (the detail endpoint must not be scanned).
//! The pass diffs the upstream `gaps` array against local tasks, persists the
//! discovered-missing list and a small health snapshot under
//! [`HEALTH_KEY`], and never writes business rows. Task creation remains the
//! authenticated selective-import path ([`super::import`]); this module only
//! makes discovery visible and tiered so that path has a bounded, queryable
//! selection basis.
use crate::{DataError, PgPoolHandle};
use async_trait::async_trait;
use pm_domain::is_goldbach_gap_id;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// `runtime_settings` key holding the health snapshot document.
pub const HEALTH_KEY: &str = "goldbach_sync_health";
/// Snapshot document version; a future writer's version is rejected, not merged.
pub const SNAPSHOT_VERSION: u8 = 1;
/// Persisted discovered-item cap. The current catalogue scale (~1.5k) fits;
/// `truncated` records when a larger catalogue exceeds it.
pub const MAX_MISSING_ITEMS: usize = 2000;
/// "Today" counters use a rolling 24h window (no timezone assumption).
pub const DAY_SECONDS: f64 = 86_400.;

/// Tier labels for discovered gaps.
pub const STAGE_CANDIDATE: &str = "candidate";
pub const STAGE_OBSERVE: &str = "observe";

/// One gap row of a catalogue-status response. The incremental listing only
/// guarantees `id` and `proved`; `statement_sha256` is optional drift signal.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogueGap {
    pub id: String,
    pub proved: bool,
    pub statement_sha256: Option<String>,
}

/// One discovered gap that is open upstream but absent locally.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredGap {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement_sha256: Option<String>,
    pub stage: String,
    pub first_seen_at: f64,
    pub last_seen_at: f64,
}

/// Persisted health snapshot document (also the wire shape of the read route).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SyncHealthSnapshot {
    pub schema_version: u8,
    /// Unix seconds of the last successful scan; 0 before the first success.
    pub scanned_at: f64,
    /// Unix seconds of the last scan attempt (success or failure).
    pub last_attempt_at: f64,
    /// Upstream catalogue revision reported by the CLI, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue_revision: Option<String>,
    /// Open (not proved) gaps in the last successful catalogue.
    pub open_gaps: u64,
    /// Catalogue gaps (any state) that exist locally.
    pub imported_gaps: u64,
    /// Open upstream gaps with no local task.
    pub missing_total: u64,
    /// Discovered gaps matching the staging allow-list.
    pub candidates: u64,
    /// Gap ids skipped as malformed during the last parse.
    pub invalid_skipped: u64,
    /// True when `missing_total` exceeds the persisted item cap.
    pub truncated: bool,
    pub missing_items: Vec<DiscoveredGap>,
    /// Last failure detail; null after a successful scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Rate-limit deadline carried from the last failure, 0 when clear.
    pub retry_after: f64,
}

impl SyncHealthSnapshot {
    /// Parse a stored document. Unknown versions and malformed shapes are
    /// rejected so a future writer cannot be silently downgraded.
    pub fn read(raw: &Value) -> Option<Self> {
        if raw.get("schema_version").and_then(Value::as_u64)? != SNAPSHOT_VERSION as u64 {
            return None;
        }
        serde_json::from_value(raw.clone()).ok()
    }
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }
    /// Empty document for a Host that has never scanned.
    pub fn empty() -> Self {
        Self {
            schema_version: SNAPSHOT_VERSION,
            scanned_at: 0.,
            last_attempt_at: 0.,
            catalogue_revision: None,
            open_gaps: 0,
            imported_gaps: 0,
            missing_total: 0,
            candidates: 0,
            invalid_skipped: 0,
            truncated: false,
            missing_items: Vec::new(),
            last_error: None,
            retry_after: 0.,
        }
    }
}

/// Parse the `gaps` array of a catalogue-status response. Identity is strict
/// (bounded official gap ids, no duplicates, boolean `proved`); a malformed
/// row is skipped and counted instead of failing the whole discovery pass.
pub fn parse_catalogue_gaps(catalogue: &Value) -> Result<(Vec<CatalogueGap>, u64), DataError> {
    let rows = catalogue["gaps"]
        .as_array()
        .ok_or_else(|| DataError::Conflict("incomplete catalogue".into()))?;
    let mut gaps = Vec::with_capacity(rows.len());
    let mut seen = std::collections::BTreeSet::new();
    let mut invalid = 0u64;
    for row in rows {
        let id = row["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 200 && is_goldbach_gap_id(id));
        let proved = row["proved"].as_bool();
        let Some(id) = id else {
            invalid = invalid
                .checked_add(1)
                .ok_or_else(|| DataError::Conflict("catalogue overflow".into()))?;
            continue;
        };
        let Some(proved) = proved else {
            invalid = invalid
                .checked_add(1)
                .ok_or_else(|| DataError::Conflict("catalogue overflow".into()))?;
            continue;
        };
        if !seen.insert(id) {
            return Err(DataError::Conflict("duplicate catalogue gap".into()));
        }
        let statement_sha256 = row["statement_sha256"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .map(str::to_owned);
        gaps.push(CatalogueGap {
            id: id.to_owned(),
            proved,
            statement_sha256,
        });
    }
    Ok((gaps, invalid))
}

/// Tier one discovered gap. A non-empty allow-list marks staging candidates
/// by id prefix; everything else stays observation-only. The allow-list is
/// operator config, never derived from upstream content.
pub fn stage_of(id: &str, allow: &[String]) -> &'static str {
    if allow.is_empty() {
        return STAGE_OBSERVE;
    }
    if allow
        .iter()
        .any(|prefix| !prefix.is_empty() && id.starts_with(prefix.as_str()))
    {
        STAGE_CANDIDATE
    } else {
        STAGE_OBSERVE
    }
}

/// Merge one scan's discovered gaps into the previous snapshot's items,
/// preserving `first_seen_at` for gaps that stay missing and dropping ids
/// that are no longer missing. Deterministic id order, capped size.
pub fn merge_discovered(
    previous: &SyncHealthSnapshot,
    gaps: &[CatalogueGap],
    open: bool,
    allow: &[String],
    now: f64,
) -> (Vec<DiscoveredGap>, u64, bool) {
    let mut prior: BTreeMap<&str, &DiscoveredGap> = previous
        .missing_items
        .iter()
        .map(|item| (item.id.as_str(), item))
        .collect();
    let mut items = Vec::new();
    let mut candidates = 0u64;
    for gap in gaps {
        // `open` selects the openness to keep: discovery passes `true` and
        // keeps only unproved (open) gaps.
        if gap.proved == open {
            continue;
        }
        let stage = stage_of(&gap.id, allow);
        if stage == STAGE_CANDIDATE {
            candidates = candidates.saturating_add(1);
        }
        let first_seen_at = prior
            .remove(gap.id.as_str())
            .map_or(now, |old| old.first_seen_at);
        items.push(DiscoveredGap {
            id: gap.id.clone(),
            statement_sha256: gap.statement_sha256.clone(),
            stage: stage.to_owned(),
            first_seen_at,
            last_seen_at: now,
        });
    }
    items.sort_by(|a, b| a.id.cmp(&b.id));
    let truncated = items.len() > MAX_MISSING_ITEMS;
    items.truncate(MAX_MISSING_ITEMS);
    (items, candidates, truncated)
}

/// Outcome of one discovery pass.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanReport {
    pub scanned_at: f64,
    pub catalogue_revision: Option<String>,
    pub open_gaps: u64,
    pub imported_gaps: u64,
    pub missing_total: u64,
    pub candidates: u64,
    pub invalid_skipped: u64,
    pub truncated: bool,
    pub persisted_items: usize,
}

/// Run one discovery pass against a freshly read catalogue document: diff
/// against local tasks, merge first-seen timestamps, and persist the health
/// snapshot. Tasks are read-only here; the only write is [`HEALTH_KEY`].
pub async fn run_goldbach_sync_scan(
    pool: &PgPoolHandle,
    catalogue: &Value,
    now: f64,
    allow: &[String],
) -> Result<ScanReport, DataError> {
    if !now.is_finite() || now < 0. {
        return Err(DataError::Query("invalid scan time".into()));
    }
    let (gaps, invalid_skipped) = parse_catalogue_gaps(catalogue)?;
    let catalogue_revision = catalogue["catalogue_revision"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(str::to_owned);
    let ids: Vec<&str> = gaps.iter().map(|gap| gap.id.as_str()).collect();
    let mut tx = pool.begin_read_only().await?;
    let local: Vec<String> =
        sqlx::query_scalar("SELECT task_id FROM tasks WHERE task_id=ANY($1::text[])")
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;
    let local: std::collections::BTreeSet<String> = local.into_iter().collect();
    let open_gaps = gaps.iter().filter(|gap| !gap.proved).count() as u64;
    let imported_gaps = gaps.iter().filter(|gap| local.contains(&gap.id)).count() as u64;
    let discovered: Vec<CatalogueGap> = gaps
        .iter()
        .filter(|gap| !gap.proved && !local.contains(&gap.id))
        .cloned()
        .collect();
    let missing_total = discovered.len() as u64;

    let previous = load_snapshot_doc(pool).await?;
    let (items, candidates, truncated) = merge_discovered(&previous, &discovered, true, allow, now);
    let snapshot = SyncHealthSnapshot {
        schema_version: SNAPSHOT_VERSION,
        scanned_at: now,
        last_attempt_at: now,
        catalogue_revision,
        open_gaps,
        imported_gaps,
        missing_total,
        candidates,
        invalid_skipped,
        truncated,
        missing_items: items,
        last_error: None,
        retry_after: 0.,
    };
    save_snapshot(pool, &snapshot).await?;
    Ok(ScanReport {
        scanned_at: now,
        catalogue_revision: snapshot.catalogue_revision,
        open_gaps,
        imported_gaps,
        missing_total,
        candidates,
        invalid_skipped,
        truncated,
        persisted_items: snapshot.missing_items.len(),
    })
}

/// Record a failed scan attempt (upstream unavailable or rate limited) without
/// touching the last successful counts. The snapshot keeps its previous
/// `scanned_at`; `last_error` and `retry_after` carry the failure forward.
pub async fn record_goldbach_sync_error(
    pool: &PgPoolHandle,
    error: &str,
    retry_after: f64,
    now: f64,
) -> Result<(), DataError> {
    if !now.is_finite() || now < 0. {
        return Err(DataError::Query("invalid scan time".into()));
    }
    let mut snapshot = load_snapshot_doc(pool).await?;
    snapshot.last_attempt_at = now;
    snapshot.last_error = Some(error.chars().take(500).collect());
    snapshot.retry_after = if retry_after.is_finite() && retry_after > now {
        retry_after
    } else {
        0.
    };
    save_snapshot(pool, &snapshot).await
}

/// Retry window persisted by the last failed attempt. The sync loop seeds its
/// in-memory backoff from this so a restarted process honors the upstream
/// window instead of issuing its first tick immediately.
pub async fn goldbach_sync_health_retry_after(pool: &PgPoolHandle) -> f64 {
    load_snapshot_doc(pool)
        .await
        .ok()
        .and_then(|snapshot| {
            (snapshot.retry_after.is_finite() && snapshot.retry_after > 0.)
                .then_some(snapshot.retry_after)
        })
        .unwrap_or(0.)
}

async fn load_snapshot_doc(pool: &PgPoolHandle) -> Result<SyncHealthSnapshot, DataError> {
    let mut tx = pool.begin_read_only().await?;
    let row: Option<String> =
        sqlx::query_scalar("SELECT value FROM runtime_settings WHERE name=$1")
            .bind(HEALTH_KEY)
            .fetch_optional(&mut *tx)
            .await?;
    tx.commit().await?;
    let Some(raw) = row else {
        return Ok(SyncHealthSnapshot::empty());
    };
    let value: Value = serde_json::from_str(&raw)
        .map_err(|_| DataError::Decode("invalid sync health document".into()))?;
    SyncHealthSnapshot::read(&value)
        .ok_or_else(|| DataError::Decode("unknown sync health version".into()))
}

async fn save_snapshot(
    pool: &PgPoolHandle,
    snapshot: &SyncHealthSnapshot,
) -> Result<(), DataError> {
    let payload = serde_json::to_string(snapshot)
        .map_err(|_| DataError::Decode("invalid sync health document".into()))?;
    let mut tx = pool.begin_read_write().await?;
    // Single-writer loop document: last successful scan wins, so a plain
    // upsert is sufficient and does not need the scheduler's version fence.
    sqlx::query(
        "INSERT INTO runtime_settings(name,value,version) VALUES($1,$2,1)
         ON CONFLICT(name) DO UPDATE SET value=EXCLUDED.value,version=runtime_settings.version+1",
    )
    .bind(HEALTH_KEY)
    .bind(payload)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Read-side repository boundary for `GET /api/goldbach/sync-health`. The
/// snapshot is written by the discovery loop; this method only reads it and
/// adds rolling-window local counters. It never contacts the upstream.
#[async_trait]
pub trait GoldbachSyncHealthRepository: Send + Sync {
    async fn goldbach_sync_health(&self, now: f64) -> Result<Value, DataError>;
}

#[async_trait]
impl GoldbachSyncHealthRepository for crate::repo::PgRepositories {
    async fn goldbach_sync_health(&self, now: f64) -> Result<Value, DataError> {
        if !now.is_finite() || now < 0. {
            return Err(DataError::Query("invalid health time".into()));
        }
        let snapshot = load_snapshot_doc(&self.pool).await?;
        let mut tx = self.pool.begin_read_only().await?;
        let (created, paused): (i64, i64) = sqlx::query_as(
            "SELECT
               (SELECT count(*) FROM task_notes WHERE kind='goldbach_created' AND created_at>$1),
               (SELECT count(*) FROM task_notes WHERE kind='goldbach_grace_period' AND created_at>$1)",
        )
        .bind(now - DAY_SECONDS)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut payload = snapshot.to_value();
        payload["created_last_24h"] = json!(created);
        payload["paused_last_24h"] = json!(paused);
        payload["scanned_age_seconds"] = json!((if snapshot.scanned_at > 0. {
            now - snapshot.scanned_at
        } else {
            -1.
        })
        .max(-1.));
        Ok(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn gap(id: &str, proved: bool) -> CatalogueGap {
        CatalogueGap {
            id: id.into(),
            proved,
            statement_sha256: None,
        }
    }

    #[test]
    fn parse_requires_gaps_array_and_boolean_proved() {
        assert!(parse_catalogue_gaps(&json!({})).is_err());
        let (gaps, invalid) = parse_catalogue_gaps(&json!({"gaps":[
            {"id":"L-a","proved":false},
            {"id":"L-b","proved":true,"statement_sha256":"ab"},
            {"id":"Bad","proved":false},
            {"id":"L-c","proved":"yes"},
            {"id":"","proved":false}
        ]}))
        .unwrap();
        assert_eq!(invalid, 3);
        assert_eq!(gaps.len(), 2);
        assert_eq!(gaps[1].statement_sha256.as_deref(), Some("ab"));
    }

    #[test]
    fn parse_rejects_duplicate_ids() {
        assert!(parse_catalogue_gaps(&json!({"gaps":[
            {"id":"L-a","proved":false},{"id":"L-a","proved":true}
        ]}))
        .is_err());
    }

    #[test]
    fn stage_allowlist_marks_candidates_only() {
        let allow = vec!["L-goldbach-linnik-".to_string()];
        assert_eq!(stage_of("L-goldbach-linnik-a", &allow), STAGE_CANDIDATE);
        assert_eq!(stage_of("L-goldbach-other", &allow), STAGE_OBSERVE);
        // Empty allow-list keeps everything observation-only.
        assert_eq!(stage_of("L-goldbach-linnik-a", &[]), STAGE_OBSERVE);
    }

    #[test]
    fn merge_preserves_first_seen_and_drops_reappeared() {
        let previous = SyncHealthSnapshot {
            missing_items: vec![
                DiscoveredGap {
                    id: "L-stay".into(),
                    statement_sha256: None,
                    stage: STAGE_OBSERVE.into(),
                    first_seen_at: 100.,
                    last_seen_at: 100.,
                },
                DiscoveredGap {
                    id: "L-gone".into(),
                    statement_sha256: None,
                    stage: STAGE_OBSERVE.into(),
                    first_seen_at: 100.,
                    last_seen_at: 200.,
                },
            ],
            ..SyncHealthSnapshot::empty()
        };
        let gaps = vec![gap("L-new", false), gap("L-stay", false)];
        let (items, candidates, _truncated) = merge_discovered(&previous, &gaps, true, &[], 300.);
        assert_eq!(candidates, 0);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "L-new");
        assert_eq!(items[0].first_seen_at, 300.);
        assert_eq!(items[1].id, "L-stay");
        assert_eq!(items[1].first_seen_at, 100.);
        assert_eq!(items[1].last_seen_at, 300.);
    }

    #[test]
    fn merge_counts_candidates_and_truncates() {
        let allow = vec!["L-cand-".to_string()];
        let gaps: Vec<CatalogueGap> = (0..MAX_MISSING_ITEMS + 5)
            .map(|i| gap(&format!("L-cand-{i:05}"), false))
            .collect();
        let (items, candidates, truncated) =
            merge_discovered(&SyncHealthSnapshot::empty(), &gaps, true, &allow, 1.);
        assert_eq!(candidates, (MAX_MISSING_ITEMS + 5) as u64);
        assert!(truncated);
        assert_eq!(items.len(), MAX_MISSING_ITEMS);
    }

    #[test]
    fn snapshot_roundtrip_rejects_unknown_version() {
        let snapshot = SyncHealthSnapshot::empty();
        let value = snapshot.to_value();
        assert_eq!(SyncHealthSnapshot::read(&value), Some(snapshot));
        assert!(SyncHealthSnapshot::read(&json!({"schema_version":2})).is_none());
        assert!(SyncHealthSnapshot::read(&json!({})).is_none());
    }
}
