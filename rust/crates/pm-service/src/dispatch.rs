//! Dispatch queue projection helpers (#416 E, third cut).
//!
//! Pure ports of the retired `service.get_dispatch_queue` inputs and ranking
//! pieces: query validation, model-family inference, tier distance, tier
//! blocks and the candidate ranking order. The repo-backed engine that
//! assembles the full queue payload sits on top of these helpers.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use pm_domain::DomainError;

use crate::live::tiers::{canonical_model_name, normalize_model_id, tier_rank};

/// Retired `attribution.MODEL_ID` character set: a leading alphanumeric,
/// then up to 95 chars from `[A-Za-z0-9 ._:/+-]`.
fn valid_model_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ._:/+-".contains(&b))
}

/// Retired `attribution.infer_model_family`: an explicit family (anything but
/// `"unknown"`) is validated with the MODEL_ID character set and passed
/// through verbatim; otherwise the family is inferred from the canonical
/// model name — `o1/o3/o4` prefixes map to `gpt`, then the known family
/// prefixes with a `[-. 0-9]` boundary.
pub fn infer_model_family(model_id: &str, explicit_family: &str) -> Result<String, DomainError> {
    if explicit_family != "unknown" {
        if !valid_model_id(explicit_family) {
            return Err(DomainError::BadRequest("invalid model_family".into()));
        }
        return Ok(explicit_family.to_string());
    }
    let name = canonical_model_name(model_id).to_lowercase();
    let name = name.rsplit('/').next().unwrap_or(name.as_str()).to_string();
    let bytes = name.as_bytes();
    if bytes.len() >= 2
        && bytes[0] == b'o'
        && matches!(bytes[1], b'1' | b'3' | b'4')
        && (bytes.len() == 2 || matches!(bytes[2], b'-' | b'.' | b' '))
    {
        return Ok("gpt".to_string());
    }
    for family in [
        "gpt", "claude", "gemini", "deepseek", "qwen", "llama", "kimi", "minimax", "glm",
        "mistral", "grok", "gemma",
    ] {
        if name.starts_with(family) {
            let rest = &name[family.len()..];
            if rest.is_empty()
                || rest
                    .starts_with(|c: char| c == '-' || c == '.' || c == ' ' || c.is_ascii_digit())
            {
                return Ok(family.to_string());
            }
        }
    }
    Ok("unknown".to_string())
}

/// Retired `model_tiers.tier_distance`: the absolute rank distance between
/// the caller tier and the node target; a preferred tier wins over the
/// difficulty target rank (`hard` 4, `normal` 2, `chore` 1). The schema
/// constrains difficulty to those three values; the fallback keeps a stray
/// value from panicking where the retired code would have raised.
pub fn tier_distance(caller_tier: &str, difficulty: &str, preferred_tier: Option<&str>) -> i64 {
    let target = match preferred_tier {
        Some(tier) => tier_rank(tier) as i64,
        None => match difficulty {
            "hard" => 4,
            "chore" => 1,
            _ => 2,
        },
    };
    (tier_rank(caller_tier) as i64 - target).abs()
}

/// Retired `service._claim_tier_block`: which tier scope keeps this caller
/// off the node. The queue path never passes `manual_takeover`, so the
/// minimum-tier block always applies. Skeleton-only tiers (C/U) may only
/// take version-1 nodes that sit in a higher-tier author's hole set; hard
/// holes are reported separately.
pub fn claim_tier_block(
    min_tier: Option<&str>,
    version: i32,
    difficulty: &str,
    caller_tier: &str,
    node_id: &str,
    holes: &BTreeSet<String>,
) -> Option<&'static str> {
    if let Some(minimum) = min_tier.filter(|tier| !tier.is_empty()) {
        if tier_rank(caller_tier) < tier_rank(minimum) {
            return Some("minimum");
        }
    }
    if matches!(caller_tier, "C" | "U") {
        if version != 1 || !holes.contains(node_id) {
            return Some("skeleton");
        }
        if difficulty == "hard" {
            return Some("hard_skeleton");
        }
    }
    None
}

/// The ranking inputs of one candidate, mirroring the retired order tuple
/// `(gateway_created, -match, -ready, -deps_ready, fit, -priority,
/// -checkpoint, -unblocks, load, -diversity, seq)`.
#[derive(Debug, Clone, PartialEq)]
pub struct RankParts {
    pub gateway_created: bool,
    pub preferred_match: bool,
    pub solvability_ready: bool,
    pub deps_ready: bool,
    pub tier_distance: i64,
    pub priority: i32,
    pub has_checkpoint: bool,
    pub unblock_count: i64,
    pub fair_share_load: f64,
    pub diversity_rank: i32,
    pub seq: i64,
}

/// Lexicographic `heapq.nsmallest` order of the retired tuple: negated
/// components compare in reverse, plain components ascending.
pub fn rank_less(a: &RankParts, b: &RankParts) -> Ordering {
    fn key(p: &RankParts) -> (u8, u8, u8, u8, i64, i32, u8, i64, u64, i32, i64) {
        (
            p.gateway_created as u8,
            (!p.preferred_match) as u8,
            (!p.solvability_ready) as u8,
            (!p.deps_ready) as u8,
            p.tier_distance,
            -p.priority,
            (!p.has_checkpoint) as u8,
            -p.unblock_count,
            // f64 has no Ord; the load is a non-negative ratio (leased /
            // priority), for which IEEE bit ordering equals numeric order.
            p.fair_share_load.to_bits(),
            -p.diversity_rank,
            p.seq,
        )
    }
    key(a).cmp(&key(b))
}

/// Retired `get_dispatch_queue` query inputs, validated.
///
/// `required_tags` mirrors a retired quirk: the HTTP route hands
/// `unique_list` a string where it demands a list, so a present `required_tags`
/// query value is always a 400; only a programmatic caller could supply tags,
/// and the queue route has no such caller. The field stays so the shape is
/// visible to the engine.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DispatchQuery {
    pub model_family: String,
    pub model_id: String,
    pub required_tags: Vec<String>,
    pub limit: i64,
    pub ready_only: bool,
}

impl DispatchQuery {
    /// Validates the retired query surface: `ready_only` boolean text,
    /// normalized `model_id`, positive `limit`, casefolded `model_family`
    /// resolved through `infer_model_family`. Duplicate query keys are the
    /// router layer's concern (the retired route rejected them too).
    pub fn parse(
        model_family: Option<&str>,
        required_tags: Option<&str>,
        limit: Option<&str>,
        model_id: Option<&str>,
        ready_only: Option<&str>,
    ) -> Result<Self, DomainError> {
        if required_tags.is_some() {
            return Err(DomainError::BadRequest(
                "required_tags must be a list".into(),
            ));
        }
        let ready_only = match ready_only.unwrap_or("false").to_lowercase().as_str() {
            "true" => true,
            "false" => false,
            _ => {
                return Err(DomainError::BadRequest(
                    "ready_only must be true or false".into(),
                ))
            }
        };
        let model_id = normalize_model_id(model_id.unwrap_or("unknown"))?;
        let limit: i64 = limit
            .unwrap_or("50")
            .parse()
            .map_err(|_| DomainError::BadRequest("limit must be a positive integer".into()))?;
        if limit < 1 {
            return Err(DomainError::BadRequest(
                "limit must be a positive integer".into(),
            ));
        }
        let family = model_family.unwrap_or("unknown").trim().to_lowercase();
        let model_family = infer_model_family(&canonical_model_name(&model_id), &family)?;
        Ok(Self {
            model_family,
            model_id,
            required_tags: Vec::new(),
            limit,
            ready_only,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_defaults_and_valid_values() {
        let query = DispatchQuery::parse(None, None, None, None, None).expect("defaults");
        assert_eq!(query.model_family, "unknown");
        assert_eq!(query.limit, 50);
        assert!(!query.ready_only);
        assert!(query.required_tags.is_empty());

        let query = DispatchQuery::parse(
            Some("  GPT "),
            None,
            Some("10"),
            Some("gpt-4o"),
            Some("TRUE"),
        )
        .expect("valid");
        assert_eq!(query.model_family, "gpt");
        assert_eq!(query.limit, 10);
        assert!(query.ready_only);
    }

    #[test]
    fn query_rejects_bad_values_with_retired_messages() {
        for (args, message) in [
            (
                (None, None, None, None, Some("yes")),
                "ready_only must be true or false",
            ),
            (
                (None, None, Some("abc"), None, None),
                "limit must be a positive integer",
            ),
            (
                (None, None, Some("0"), None, None),
                "limit must be a positive integer",
            ),
            (
                (None, Some("a"), None, None, None),
                "required_tags must be a list",
            ),
            (
                (None, None, None, Some("bad id!"), None),
                "invalid model_id",
            ),
            (
                (Some("bad family!"), None, None, None, None),
                "invalid model_family",
            ),
        ] {
            let error = DispatchQuery::parse(args.0, args.1, args.2, args.3, args.4)
                .expect_err("must fail");
            assert!(
                format!("{error:?}").contains(message),
                "{error:?} must contain {message}"
            );
        }
    }

    #[test]
    fn family_inference_matches_the_retired_rules() {
        assert_eq!(infer_model_family("gpt-4o", "unknown").unwrap(), "gpt");
        assert_eq!(infer_model_family("o3-mini", "unknown").unwrap(), "gpt");
        assert_eq!(infer_model_family("o4", "unknown").unwrap(), "gpt");
        assert_eq!(
            infer_model_family("org/claude-3", "unknown").unwrap(),
            "claude"
        );
        assert_eq!(infer_model_family("llama-3.1", "unknown").unwrap(), "llama");
        assert_eq!(
            infer_model_family("deepseek-r1", "unknown").unwrap(),
            "deepseek"
        );
        assert_eq!(
            infer_model_family("mystery-x", "unknown").unwrap(),
            "unknown"
        );
        // An explicit family passes the charset check and returns verbatim.
        assert_eq!(infer_model_family("anything", "gpt").unwrap(), "gpt");
        assert!(infer_model_family("anything", "bad family!").is_err());
        assert!(infer_model_family("anything", "").is_err());
        // A boundary is required: "gptx" is not the gpt family.
        assert_eq!(infer_model_family("gptx", "unknown").unwrap(), "unknown");
    }

    #[test]
    fn tier_distance_uses_preferred_tier_first() {
        assert_eq!(tier_distance("C", "normal", None), 1);
        assert_eq!(tier_distance("S", "chore", None), 3);
        assert_eq!(tier_distance("B", "normal", Some("S")), 2);
        assert_eq!(tier_distance("U", "hard", None), 3);
    }

    #[test]
    fn tier_blocks_follow_the_retired_scopes() {
        let holes = BTreeSet::from(["hole-1".to_string()]);
        // Minimum tier blocks every caller below it (queue path: no takeover).
        assert_eq!(
            claim_tier_block(Some("S"), 1, "normal", "B", "n", &holes),
            Some("minimum")
        );
        assert_eq!(claim_tier_block(None, 9, "normal", "A", "n", &holes), None);
        // Skeleton-only tiers: version 1 and inside the hole set only.
        assert_eq!(
            claim_tier_block(None, 2, "normal", "C", "hole-1", &holes),
            Some("skeleton")
        );
        assert_eq!(
            claim_tier_block(None, 1, "normal", "C", "other", &holes),
            Some("skeleton")
        );
        assert_eq!(
            claim_tier_block(None, 1, "hard", "C", "hole-1", &holes),
            Some("hard_skeleton")
        );
        assert_eq!(
            claim_tier_block(None, 1, "normal", "C", "hole-1", &holes),
            None
        );
        // U behaves like C for the skeleton scope.
        assert_eq!(
            claim_tier_block(None, 2, "normal", "U", "hole-1", &holes),
            Some("skeleton")
        );
    }

    fn parts(override_with: impl FnOnce(&mut RankParts)) -> RankParts {
        let mut parts = RankParts {
            gateway_created: false,
            preferred_match: false,
            solvability_ready: false,
            deps_ready: false,
            tier_distance: 0,
            priority: 10,
            has_checkpoint: false,
            unblock_count: 0,
            fair_share_load: 0.0,
            diversity_rank: 1,
            seq: 1,
        };
        override_with(&mut parts);
        parts
    }

    #[test]
    fn ranking_order_matches_the_retired_tuple() {
        // gateway_created ascending: non-gateway tasks sort first.
        let a = parts(|p| p.gateway_created = false);
        let b = parts(|p| p.gateway_created = true);
        assert_eq!(rank_less(&a, &b), Ordering::Less);
        // preferred match sorts first.
        let a = parts(|p| p.preferred_match = true);
        let b = parts(|_| {});
        assert_eq!(rank_less(&a, &b), Ordering::Less);
        // solvability ready and deps ready sort first.
        let a = parts(|p| p.solvability_ready = true);
        let b = parts(|_| {});
        assert_eq!(rank_less(&a, &b), Ordering::Less);
        let a = parts(|p| p.deps_ready = true);
        let b = parts(|_| {});
        assert_eq!(rank_less(&a, &b), Ordering::Less);
        // smaller tier distance first.
        let a = parts(|p| p.tier_distance = 0);
        let b = parts(|p| p.tier_distance = 2);
        assert_eq!(rank_less(&a, &b), Ordering::Less);
        // higher priority first.
        let a = parts(|p| p.priority = 20);
        let b = parts(|p| p.priority = 5);
        assert_eq!(rank_less(&a, &b), Ordering::Less);
        // checkpoint sorts first.
        let a = parts(|p| p.has_checkpoint = true);
        let b = parts(|_| {});
        assert_eq!(rank_less(&a, &b), Ordering::Less);
        // more unblocks first.
        let a = parts(|p| p.unblock_count = 3);
        let b = parts(|p| p.unblock_count = 0);
        assert_eq!(rank_less(&a, &b), Ordering::Less);
        // lighter load first.
        let a = parts(|p| p.fair_share_load = 0.5);
        let b = parts(|p| p.fair_share_load = 2.0);
        assert_eq!(rank_less(&a, &b), Ordering::Less);
        // higher diversity first.
        let a = parts(|p| p.diversity_rank = 2);
        let b = parts(|p| p.diversity_rank = 0);
        assert_eq!(rank_less(&a, &b), Ordering::Less);
        // lower seq first.
        let a = parts(|p| p.seq = 1);
        let b = parts(|p| p.seq = 9);
        assert_eq!(rank_less(&a, &b), Ordering::Less);
    }
}
