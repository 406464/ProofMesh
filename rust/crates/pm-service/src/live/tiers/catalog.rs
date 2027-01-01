use super::{rank, TierConfig, TierMatch, TierRules};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const SOURCES: &[&str] = &[
    "FrontierMath v2 Tiers 1-3 (Epoch AI, 2026-11-27)",
    "MathArena expected performance (ETH Zurich, 2026-12-01)",
    "Artificial Analysis HLE-Diamond (2026-12-02)",
];
const DESCRIPTIONS: &[(&str,&str)] = &[
 ("S", "FrontierMath v2 T1-3 ≥ 91% / MathArena ≥ 85% / AA HLE-Diamond ≥ 70% — apex research & olympiad math leaders"),
 ("A", "FrontierMath v2 T1-3 85–91% / MathArena 70–85% / AA HLE-Diamond 60–70% — high-tier theorem provers"),
 ("B", "FrontierMath v2 T1-3 70–85% / MathArena 50–70% / AA HLE-Diamond 45–60% — mid-tier provers"),
 ("C", "Baseline floor (DeepSeek V4.1 Flash class: FrontierMath v2 T1-3 ~60–70% / MathArena ~40–50%) for filling skeleton holes from S/A models and existing B-tier skeletons"),
 ("U", "Unknown or below the DeepSeek V4.1 Flash math floor; routed like tier C"),
];
const LABELS: &[(&str, &str)] = &[
    ("S", "frontier"),
    ("A", "strong"),
    ("B", "standard"),
    ("C", "workhorse"),
    ("U", "unknown"),
];

impl TierConfig {
    pub(in crate::live) fn query(&self, member: Option<&str>, model: Option<&str>) -> Value {
        let rules = self.rules(member);
        let mut payload = self.catalog(&rules);
        if let Some(model) = model {
            let name = self.canonical(model, &rules);
            let decision = self.classification(&name, &rules);
            let tier = decision.tier;
            let mut detail = self.explain(&name, member, &decision);
            // Routing decisions and operator overrides are not benchmark grades.
            let sources = if matches!(decision.matched_by, "catalog" | "pattern") {
                SOURCES
            } else {
                &[][..]
            };
            detail["model_id"] = json!(model);
            detail["canonical_model"] = json!(name);
            detail["tier"] = json!(tier);
            detail["rank"] = json!(rank(tier));
            detail["label"] = json!(lookup(LABELS, tier));
            detail["benchmark_sources"] = json!(sources);
            payload["classification"] = detail;
        }
        payload
    }

    /// Resolve once against the same generation used to filter candidates.
    /// The preview needs the reason, never the submitted model name or rule text.
    pub(crate) fn caller_tier(&self, member: Option<&str>, model: &str) -> (String, Value) {
        let rules = self.rules(member);
        let name = self.canonical(model, &rules);
        let decision = self.classification(&name, &rules);
        (
            decision.tier.to_owned(),
            self.explain(&name, member, &decision),
        )
    }

    fn explain(&self, name: &str, member: Option<&str>, decision: &TierMatch<'_>) -> Value {
        let row = self
            .directory
            .names
            .get(name)
            .map(|i| &self.directory.models[*i])
            .filter(|row| row.source != "reserved");
        let registration = match row {
            Some(row) if row.source == "unknown" => "pending",
            Some(_) => "registered",
            None if decision.matched_by == "override" => "override_only",
            None if matches!(name, "unknown" | "other" | "") => "unspecified",
            None => "unregistered",
        };
        let mut detail = json!({
            "matched_by": decision.matched_by,
            "registration_status": registration,
        });
        if decision.matched_by == "override" {
            let personal = member
                .and_then(|id| self.member_tier_overrides.get(id))
                .is_some_and(|rules| rules.iter().any(|(k, _)| Some(k.as_str()) == decision.rule));
            detail["override_scope"] = json!(if personal { "member" } else { "global" });
        }
        if let Some(row) = row {
            // This is the version of the global entry, not of personal rules.
            detail["catalog_entry_version"] = json!(row.version);
        }
        if registration == "unregistered" {
            detail["reason"] = json!("model_not_registered");
            detail["registration_url"] =
                json!("https://github.com/ProofMesh-org/ProofMesh/issues/new");
        }
        detail
    }

    fn catalog(&self, rules: &TierRules) -> Value {
        let mut tiers = json!({});
        for (tier, description) in DESCRIPTIONS {
            tiers[tier] = json!({"rank":rank(tier),"label":lookup(LABELS,tier),"description":description,"models":[]});
        }
        let mut seen = std::collections::HashSet::new();
        for name in self
            .directory
            .models
            .iter()
            .filter(|r| !matches!(r.source.as_str(), "pattern" | "reserved"))
            .map(|r| &r.model_id)
            .chain(
                rules
                    .iter()
                    .filter(|(k, _)| !k.contains(['?', '*']))
                    .map(|(k, _)| k),
            )
        {
            let canonical = self.canonical(name, rules);
            if seen.insert(canonical.clone()) {
                let tier = self.classification(&canonical, rules).tier;
                if let Some(models) = tiers.get_mut(tier).and_then(|t| t["models"].as_array_mut()) {
                    models.push(json!(canonical))
                }
            }
        }
        json!({"sources":SOURCES,"tiers":tiers,"difficulty_target_rank":{"hard":4,"normal":2,"chore":1}})
    }
}

fn lookup<'a>(items: &[(&str, &'a str)], key: &str) -> Option<&'a str> {
    items.iter().find(|(k, _)| *k == key).map(|p| p.1)
}

pub(in crate::live) fn summary(resolver: &TierConfig) -> Value {
    let catalog = resolver.catalog(&resolver.tier_overrides);
    let mut examples = BTreeMap::new();
    for (tier, _) in LABELS {
        let models = &catalog["tiers"][tier]["models"];
        examples.insert(
            tier,
            models
                .as_array()
                .into_iter()
                .flatten()
                .take(3)
                .collect::<Vec<_>>(),
        );
    }
    json!({
        "sources": SOURCES,
        "labels": LABELS.iter().copied().collect::<BTreeMap<_,_>>(),
        "descriptions": DESCRIPTIONS.iter().copied().collect::<BTreeMap<_,_>>(),
        "examples":examples,
    })
}
