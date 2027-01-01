use super::claim_query;
use serde_json::json;

#[test]
fn claim_query_intersects_tasks_and_preserves_empty_filter() {
    let query = claim_query(&json!({"task_id":"t2", "task_ids":["t1","t2"]})).unwrap();
    assert_eq!(query.task_ids, Some(vec!["t2".into()]));
    let empty = claim_query(&json!({"task_id":"t2", "task_ids":["t1"]})).unwrap();
    assert_eq!(empty.task_ids, Some(Vec::new()));
    let null = claim_query(&json!({"task_ids":null})).unwrap();
    assert_eq!(null.task_ids, None);
}

#[test]
fn claim_query_keeps_tags_exclusions_preferences_and_readiness() {
    let query = claim_query(&json!({
        "required_tags":[" a ","b"], "exclude_task_ids":["t3"],
        "preferred_task_id":"t2", "ready_only":true
    }))
    .unwrap();
    assert_eq!(query.required_tags, vec!["a", "b"]);
    assert_eq!(query.exclude_task_ids, vec!["t3"]);
    assert_eq!(query.preferred_task_id.as_deref(), Some("t2"));
    assert!(query.ready_only);
}

#[test]
fn auto_claim_filters_are_typed_and_inclusive() {
    let q =
        claim_query(&json!({"difficulty":"normal","max_failures":0,"max_lease_epoch":38})).unwrap();
    assert_eq!(q.difficulty.as_deref(), Some("normal"));
    assert_eq!(q.max_failures, Some(0));
    assert_eq!(q.max_lease_epoch, Some(38));
    for arg in [
        json!({"difficulty":"simple"}),
        json!({"difficulty": ["hard"]}),
        json!({"max_failures":-1}),
        json!({"max_failures":"2"}),
        json!({"max_lease_epoch":-1}),
        json!({"max_lease_epoch":2147483648_i64}),
    ] {
        assert!(claim_query(&arg).is_err(), "{arg}");
    }
}
