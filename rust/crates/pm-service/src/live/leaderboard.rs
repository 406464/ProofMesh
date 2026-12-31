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
use sha2::{Digest, Sha256};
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
    nodes_digest: [u8; 32],
    tokens: Value,
    outcomes: Value,
    public_boards: Value,
    full_boards: Option<Value>,
}

fn hash_str(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

fn hash_opt_str(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        Some(text) => {
            hasher.update([1]);
            hash_str(hasher, text);
        }
        None => hasher.update([0]),
    }
}

fn nodes_digest(nodes: &[ContributionNode]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update((nodes.len() as u64).to_le_bytes());
    for node in nodes {
        hash_str(&mut hasher, &node.node_id);
        hash_opt_str(&mut hasher, node.parent_node_id.as_deref());
        hasher.update(node.version.to_le_bytes());
        hash_str(&mut hasher, &node.status);
        hash_str(&mut hasher, &node.difficulty);
        hash_opt_str(&mut hasher, node.contributor.as_deref());
        hash_str(&mut hasher, &node.model_id);
        hash_opt_str(&mut hasher, node.harness.as_deref());
        hash_str(&mut hasher, &node.statement);
        hash_opt_str(&mut hasher, node.verified_body.as_deref());
        hash_str(&mut hasher, &node.verified_helpers);
        hash_opt_str(&mut hasher, node.glue_proof.as_deref());
        hash_str(&mut hasher, &node.glue_helpers);
        match node.proof_lines {
            Some(lines) => {
                hasher.update([1]);
                hasher.update((lines as u64).to_le_bytes());
            }
            None => hasher.update([0]),
        }
    }
    hasher.finalize().into()
}

fn public_boards_from(boards: &Value) -> Value {
    serde_json::json!({
        "members": [],
        "models": boards["models"],
        "harnesses": boards["harnesses"],
        "scoring_formula": boards["scoring_formula"],
    })
}

fn project_cached_report(
    cached: &Scores,
    online: &BTreeSet<String>,
    boards: Boards,
) -> super::contribution::Report {
    let leaderboards = match boards {
        Boards::Omit => Value::Null,
        Boards::Public => cached.public_boards.clone(),
        Boards::Full => {
            let boards = cached.full_boards.as_ref().expect("full boards");
            let mut full = boards.clone();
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
        need_full: bool,
    ) -> Result<Arc<Scores>, DomainError> {
        let rollup = input.session_rollup.as_ref().expect("can_cache");
        let sessions = Arc::downgrade(rollup);
        let digest = nodes_digest(&input.nodes);
        // Different presence revisions and MCP can miss together. Serialize
        // the compact fold with its lookup and publication on the blocking pool.
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = slot.as_ref().filter(|entry| {
            Weak::ptr_eq(&entry.sessions, &sessions)
                && Arc::ptr_eq(&entry.tiers, &tiers)
                && entry.nodes_digest == digest
                && (!need_full || entry.full_boards.is_some())
        }) {
            drop(input);
            return Ok(Arc::clone(hit));
        }
        let target = if need_full {
            Boards::Full
        } else {
            Boards::Public
        };
        let report = aggregate(&input, &Default::default(), &tiers.config, target)?;
        drop(input);
        let (public_boards, full_boards) = if need_full {
            let public = public_boards_from(&report.leaderboards);
            (public, Some(report.leaderboards))
        } else {
            (report.leaderboards, None)
        };
        let next = Arc::new(Scores {
            sessions,
            tiers,
            nodes_digest: digest,
            tokens: report.tokens,
            outcomes: report.outcomes,
            public_boards,
            full_boards,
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
        let scores = self.lookup_or_compute(input, tiers, true)?;
        let boards = scores.full_boards.as_ref().expect("full boards");
        Ok(boards.clone())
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
        let need_full = boards == Boards::Full;
        let scores = self.lookup_or_compute(input, tiers, need_full)?;
        Ok(project_cached_report(&scores, online, boards))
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
