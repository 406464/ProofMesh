use super::*;

#[tokio::test]
async fn hourly_default_supports_zero_cas_reset_and_independent_permission() {
    let repo = InMemoryPlannerRepo::default();
    let service = AdminSettingsService::new(repo.clone(), false);
    let key = PLANNER_HOURLY_TASK_LIMIT_DEFAULT;
    let initial = service.list_settings().await.unwrap();
    assert_eq!(
        json!(initial[key]),
        json!({"value":2,"startup":2,"overridden":false,"version":0})
    );
    assert_eq!(initial[PLANNER_CAN_CREATE_TASKS].value, json!(false));
    assert_eq!(
        service.set(key, 0, &Value::Null).await.unwrap(),
        initial[key]
    );
    let zero = service.set(key, 0, &json!(0)).await.unwrap();
    assert_eq!(
        json!(zero),
        json!({"value":0,"startup":2,"overridden":true,"version":1})
    );
    assert_eq!(service.list_settings().await.unwrap()[key], zero);
    assert!(matches!(
        service.set(key, 0, &json!(3)).await,
        Err(DomainError::Conflict(_))
    ));
    let enabled = service
        .set(PLANNER_CAN_CREATE_TASKS, 0, &json!(true))
        .await
        .unwrap();
    assert_eq!(enabled.value, json!(true));
    assert_eq!(service.planner_controls().await.unwrap().1.value, 0);
    let limit = service
        .set(key, 1, &json!(MAX_PLANNER_HOURLY_LIMIT))
        .await
        .unwrap();
    assert_eq!(limit.value, MAX_PLANNER_HOURLY_LIMIT);
    assert_eq!(
        repo.read_runtime_setting(key)
            .await
            .unwrap()
            .unwrap()
            .value_json,
        "1000000"
    );
    let reset = service.set(key, 2, &Value::Null).await.unwrap();
    assert_eq!(
        json!(reset),
        json!({"value":2,"startup":2,"overridden":false,"version":3})
    );
    assert_eq!(service.set(key, 3, &Value::Null).await.unwrap(), reset);
    assert!(matches!(
        service.set(key, 2, &Value::Null).await,
        Err(DomainError::Conflict(_))
    ));
    assert!(service.planner_permission().await.unwrap().value);
}

#[tokio::test]
async fn hourly_default_rejects_coercion_and_invalid_stored_values() {
    let repo = InMemoryPlannerRepo::default();
    let service = AdminSettingsService::new(repo.clone(), true);
    let key = PLANNER_HOURLY_TASK_LIMIT_DEFAULT;
    for invalid in [
        json!(-1),
        json!(1000001),
        json!(1.25),
        json!("4"),
        json!(false),
    ] {
        assert!(matches!(
            service.set(key, 0, &invalid).await,
            Err(DomainError::BadRequest(_))
        ));
    }
    assert!(matches!(
        service.set(PLANNER_CAN_CREATE_TASKS, 0, &json!(1)).await,
        Err(DomainError::BadRequest(_))
    ));
    assert!(matches!(
        service.set(key, -1, &json!(2)).await,
        Err(DomainError::BadRequest(_))
    ));
    assert!(matches!(
        service.set("unexpected", 0, &Value::Null).await,
        Err(DomainError::BadRequest(_))
    ));
    assert!(repo.read_runtime_setting(key).await.unwrap().is_none());
    for invalid in ["-1", "1000001", "false", "{}", "invalid json"] {
        repo.set_setting(key, invalid, 1);
        assert!(matches!(
            service.list_settings().await,
            Err(DomainError::Internal(_))
        ));
    }
    assert!(service.planner_permission().await.unwrap().value);
}
