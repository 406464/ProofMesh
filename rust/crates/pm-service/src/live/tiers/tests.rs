use serde_json::json;

#[cfg(test)]
pub(crate) fn test_snapshot() -> TierSnapshot {
    let models = [
        ("claude-sonnet-5", "C", "catalog", None),
        ("gpt-6.2-astra", "S", "catalog", None),
        ("gemini-4-hydrogen", "A", "catalog", None),
        ("kimi-k3.1-pro", "B", "catalog", Some("k3.1-pro")),
        ("minimax-m4", "A", "routing_default", None),
        ("gpt-5.4", "B", "catalog", None),
        (
            "deepseek-v4.1-flash",
            "C",
            "catalog",
            Some("deepseek-flash"),
        ),
    ]
    .into_iter()
    .map(|(model_id, tier, source, alias)| pm_data::ModelTierRow {
        model_id: model_id.into(),
        version: "1".into(),
        tier: tier.into(),
        source: source.into(),
        aliases: alias.into_iter().map(String::from).collect(),
    })
    .collect();
    TierSnapshot {
        models,
        ..Default::default()
    }
}

#[test]
fn model_spelling_preserves_versions_and_classification_sources() {
    // The fixture override does not assign a built-in tier to a new version.
    let resolver = TierConfig::new(TierSnapshot {
        tier_overrides: vec![("gpt-6.3-astra".into(), "B".into())],
        ..test_snapshot()
    });
    for (raw, canonical, tier, rank, source) in [
        ("GPT_6.3_Astra-xhigh", "gpt-6.3-astra", "B", 2, "override"),
        ("Gemini_4_Hydrogen", "gemini-4-hydrogen", "A", 3, "catalog"),
        ("Moonshot/K3.1_Pro", "kimi-k3.1-pro", "B", 2, "catalog"),
        ("MiniMax_M4", "minimax-m4", "A", 3, "routing_default"),
        ("Codex/OpenAI/gpt-5.4-high", "gpt-5.4", "B", 2, "catalog"),
        ("DeepSeek_Flash", "deepseek-v4.1-flash", "C", 1, "catalog"),
        (
            "DeepSeek_Flash_9999",
            "deepseek-flash-9999",
            "U",
            1,
            "unknown",
        ),
    ] {
        let result = &resolver.query(None, Some(raw))["classification"];
        assert_eq!(result["canonical_model"], canonical, "{raw}");
        assert_eq!(result["tier"], tier, "{raw}");
        assert_eq!(result["rank"], rank, "{raw}");
        assert_eq!(result["matched_by"], source, "{raw}");
    }
}

#[test]
fn exact_rules_and_glob_order_survive_import() {
    let mut snapshot = test_snapshot();
    snapshot.models[4].source = "routing_override".into();
    snapshot.tier_overrides = vec![("*".into(), "C".into()), ("gpt*".into(), "S".into())];
    snapshot.member_tier_overrides.insert(
        "Ada".into(),
        vec![("*".into(), "B".into()), ("minimax-m4".into(), "S".into())],
    );
    let resolver = TierConfig::new(snapshot);
    assert_eq!(resolver.tier_for("gpt-5.4", None), "C");
    assert_eq!(resolver.tier_for("gpt-5.4", Some("Ada")), "B");
    assert_eq!(resolver.tier_for("minimax-m4", Some("Ada")), "S");
    let result = &resolver.query(None, Some("minimax-m4"))["classification"];
    assert_eq!(result["tier"], "A");
    assert_eq!(result["matched_by"], "override");
    assert_eq!(result["benchmark_sources"], json!([]));
}

#[test]
fn catalog_names_must_be_canonical_and_queryable() {
    for name in [
        "",
        "Foo",
        "foo_bar",
        "bad*id",
        "codex",
        "openai/demo",
        "demo\n",
        "demo ",
    ] {
        assert!(validate_catalog_name(name).is_err(), "{name}");
    }
    assert!(validate_catalog_name("demo-4.1-max").is_ok());
}

#[test]
fn retained_member_keys_survive_suffix_normalization() {
    let mut config = TierConfig::default();
    config
        .member_tier_overrides
        .insert("Ada".into(), vec![("qwen4-max".into(), "S".into())]);
    for raw in ["qwen4-max", "qwen4-max-high"] {
        assert_eq!(config.tier_for(raw, Some("Ada")), "S");
        assert_eq!(config.tier_for(raw, Some("Bob")), "U");
    }
    assert_eq!(
        config.query(Some("Ada"), None)["tiers"]["S"]["models"],
        json!(["qwen4-max"])
    );
}

#[test]
fn registration_and_rule_provenance_do_not_change_admission_or_expose_patterns() {
    let mut seed = test_snapshot();
    seed.tier_overrides = vec![("lab-*".into(), "A".into())];
    seed.member_tier_overrides.insert("Ada".into(), vec![("lab-x".into(), "B".into())]);
    let config = TierConfig::new(seed);
    for (member, model, tier, status, scope) in [
        (None, "lab-x", "A", "override_only", Some("global")),
        (Some("Ada"), "lab-x", "B", "override_only", Some("member")),
        (Some("Bob"), "lab-x", "A", "override_only", Some("global")),
        (None, "deepseek-flash", "C", "registered", None),
        (None, "deepseek-flash-9999", "U", "unregistered", None),
        (None, "unknown", "U", "unspecified", None),
        (None, "other", "U", "unspecified", None),
    ] {
        let query = config.query(member, Some(model));
        let c = &query["classification"];
        let (caller, detail) = config.caller_tier(member, model);
        assert_eq!(config.tier_for(model, member), tier);
        assert_eq!(caller, tier);
        assert_eq!(c["tier"], tier);
        assert_eq!(c["registration_status"], status);
        assert_eq!(c["override_scope"].as_str(), scope);
        if scope.is_some() {
            assert_eq!(c["benchmark_sources"], json!([]));
        }
        assert_eq!(c["reason"] == "model_not_registered", status == "unregistered");
        assert_eq!(c.get("catalog_entry_version").is_some(), status == "registered");
        for (key, value) in detail.as_object().unwrap() {
            assert_eq!(&c[key], value);
        }
        assert!(detail.get("model_id").is_none());
        assert!(!query.to_string().contains("lab-*"));
        assert!(!detail.to_string().contains("Ada"));
    }
}
