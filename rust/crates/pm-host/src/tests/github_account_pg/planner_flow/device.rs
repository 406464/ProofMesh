use super::{expect, json, Fixture, Value, STATUS};

/// Device login cannot silently re-apply after revocation. A CLI asking for
/// Prover in the same request must still receive that separate credential.
pub(super) async fn check(f: &Fixture) {
    let start = |roles: Value| {
        f.client
            .post(format!("{}/auth/github/device/start", f.url))
            .json(&json!({"roles": roles}))
    };
    let poll = |flow: &Value| {
        f.client
            .post(format!("{}/auth/github/device/poll", f.url))
            .json(&json!({"device_code": flow["device_code"]}))
    };
    let single = expect(start(json!(["planner"])), 200).await;
    let mixed = expect(start(json!(["planner", "prover"])), 200).await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let denied = expect(poll(&single), 403).await;
    assert_eq!(denied["error"], "PLANNER_APPLY_COOLDOWN");
    assert!(denied["cooldown_until"].is_i64());
    expect(poll(&single), 400).await;
    let approved = expect(poll(&mixed), 200).await;
    assert_eq!(approved["status"], "approved");
    let hint = &approved["planner_apply_error"];
    assert_eq!(hint["error"], denied["error"]);
    assert_eq!(hint["cooldown_until"], denied["cooldown_until"]);
    assert!(approved["issued"].get("planner").is_none());
    let token = approved["issued"]["prover"]["token"].as_str().unwrap();
    let state = expect(f.get(STATUS, token), 200).await;
    assert_eq!(state["is_planner"], false);
    assert_eq!(state["audit_status"], "revoked");
    assert_eq!(state["cooldown_until"], denied["cooldown_until"]);
}
