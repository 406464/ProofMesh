//! Shared HTTP `GET /api/leaderboard` and MCP `get_leaderboard` projection (`C-018`).

mod markdown;
mod projection;

pub(super) use markdown::leaderboard_markdown;
pub(crate) use projection::leaderboard_with_context;

use super::contribution::{aggregate, Boards};
use super::tier_resolver::ModelTierResolver;
use super::tiers::TierConfig;
use super::LiveService;
use pm_domain::{ContributionInputs, ContributionNode, DomainError, SessionRollup};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, Weak};

/// Shared leaderboard configuration, hot-reloaded tier resolver, redaction
/// secrets, and live presence tracker so HTTP `GET /api/leaderboard` and MCP
/// `get_leaderboard` produce identical, redacted projections without coupling
/// MCP to `SystemRepository`.
#[derive(Clone)]
pub struct LeaderboardContext {
    scores: Arc<ScoreCache>,
    tier_resolver: Arc<ModelTierResolver>,
    secrets: Arc<[String]>,
    presence: Arc<crate::presence::PresenceTracker>,
    online_window_seconds: f64,
}

impl Default for LeaderboardContext {
    fn default() -> Self {
        Self {
            scores: Default::default(),
            tier_resolver: Arc::new(ModelTierResolver::new(TierConfig::default())),
            secrets: Arc::from([]),
            presence: Arc::new(crate::presence::PresenceTracker::default()),
            online_window_seconds: 300.0,
        }
    }
}

impl std::fmt::Debug for LeaderboardContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tier_overrides_len = self.tier_resolver.snapshot().config.tier_overrides.len();
        f.debug_struct("LeaderboardContext")
            .field("tier_overrides_len", &tier_overrides_len)
            .field("secrets_len", &self.secrets.len())
            .field("online_window_seconds", &self.online_window_seconds)
            .finish()
    }
}

impl<R, S> LiveService<R, S> {
    pub fn leaderboard_context(&self, online_window_seconds: f64) -> LeaderboardContext {
        LeaderboardContext {
            scores: Arc::clone(&self.scores),
            tier_resolver: self.tier_resolver.clone(),
            secrets: self.secrets.clone(),
            presence: self.presence.clone(),
            online_window_seconds,
        }
    }
}

impl LeaderboardContext {
    pub(crate) fn redact_value(&self, value: &mut Value) {
        super::redact::redact(value, &self.secrets);
    }
}

const MAX_SCORE_CACHE_NODES: usize = 524_288;
const MAX_SCORE_CACHE_STATEMENT_BYTES: usize = 256 * 1024 * 1024;

// HTTP misses (including unrelated database writes), live snapshots, and MCP
// reads share the expensive proof-tree fold. The repository retains the same
// rollup Arc only while session inputs are unchanged. Never retain an old history.
#[derive(Default)]
pub(super) struct ScoreCache(Mutex<Option<Arc<Scores>>>);

struct Scores {
    sessions: Weak<SessionRollup>,
    tiers: Arc<super::TierSnapshot>,
    nodes: Vec<ContributionNode>,
    tokens: Value,
    outcomes: Value,
    boards: Value,
}

fn project_cached_report(
    cached: &Scores,
    online: &BTreeSet<String>,
    boards: Boards,
) -> super::contribution::Report {
    let leaderboards = match boards {
        Boards::Omit => Value::Null,
        Boards::Public => serde_json::json!({
            "members": [],
            "models": cached.boards["models"],
            "harnesses": cached.boards["harnesses"],
            "scoring_formula": cached.boards["scoring_formula"],
        }),
        Boards::Full => {
            let mut full = cached.boards.clone();
            if let Some(rows) = full["members"].as_array_mut() {
                for row in rows {
                    let is_online = row["member"]
                        .as_str()
                        .is_some_and(|member| online.contains(member));
                    row["online"] = serde_json::json!(is_online);
                }
            }
            full
        }
    };
    super::contribution::Report {
        tokens: cached.tokens.clone(),
        outcomes: cached.outcomes.clone(),
        leaderboards,
    }
}

impl ScoreCache {
    fn can_cache(input: &ContributionInputs) -> bool {
        input.session_rollup.is_some()
            && input.events.is_empty()
            && input.sessions.is_empty()
            && input.nodes.len() <= MAX_SCORE_CACHE_NODES
            && !input.nodes.iter().any(|n| {
                n.verified_body.is_some()
                    || n.glue_proof.is_some()
                    || !n.verified_helpers.is_empty()
                    || !n.glue_helpers.is_empty()
            })
            && input.nodes.iter().map(|n| n.statement.len()).sum::<usize>()
                <= MAX_SCORE_CACHE_STATEMENT_BYTES
    }

    fn lookup_or_compute(
        &self,
        input: ContributionInputs,
        tiers: Arc<super::TierSnapshot>,
    ) -> Result<Arc<Scores>, (ContributionInputs, DomainError)> {
        let rollup = input.session_rollup.as_ref().expect("can_cache");
        let sessions = Arc::downgrade(rollup);
        // Different presence revisions and MCP can miss together. Serialize
        // the compact fold with its lookup and publication on the blocking pool.
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = slot.as_ref().filter(|entry| {
            Weak::ptr_eq(&entry.sessions, &sessions)
                && Arc::ptr_eq(&entry.tiers, &tiers)
                && entry.nodes == input.nodes
        }) {
            return Ok(Arc::clone(hit));
        }
        let report = match aggregate(&input, &Default::default(), &tiers.config, Boards::Full) {
            Ok(report) => report,
            Err(err) => return Err((input, err)),
        };
        let next = Arc::new(Scores {
            sessions,
            tiers,
            nodes: input.nodes,
            tokens: report.tokens,
            outcomes: report.outcomes,
            boards: report.leaderboards,
        });
        let old = slot.replace(Arc::clone(&next));
        drop(slot);
        drop(old);
        Ok(next)
    }

    pub(super) fn boards(
        &self,
        input: ContributionInputs,
        tiers: Arc<super::TierSnapshot>,
    ) -> Result<Value, DomainError> {
        if !Self::can_cache(&input) {
            return aggregate(&input, &Default::default(), &tiers.config, Boards::Full)
                .map(|report| report.leaderboards);
        }
        self.lookup_or_compute(input, tiers)
            .map(|scores| scores.boards.clone())
            .map_err(|(_, err)| err)
    }

    pub(super) fn report(
        &self,
        input: ContributionInputs,
        online: &BTreeSet<String>,
        tiers: Arc<super::TierSnapshot>,
        boards: Boards,
    ) -> Result<super::contribution::Report, DomainError> {
        if !Self::can_cache(&input) {
            return aggregate(&input, online, &tiers.config, boards);
        }
        match self.lookup_or_compute(input, Arc::clone(&tiers)) {
            Ok(scores) => Ok(project_cached_report(&scores, online, boards)),
            Err((input, err)) => {
                if boards == Boards::Full {
                    Err(err)
                } else {
                    aggregate(&input, online, &tiers.config, boards)
                }
            }
        }
    }
}

/// Private identity of one reusable HTTP board. The online set can change
/// without a database write (tracker updates, expiring leases and time windows).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct LeaderboardRevision {
    database: String,
    tiers: String,
    online: Arc<BTreeSet<String>>,
    window_bits: u64,
}

#[cfg(test)]
mod tests;
