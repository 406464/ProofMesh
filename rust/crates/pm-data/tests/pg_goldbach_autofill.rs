//! #726 slice 4: read-only full gaps snapshot -> filtered auto import.
use pm_data::{
    goldbach_sync::autofill::{
        goldbach_auto_import_enabled, parse_auto_import_switch, run_goldbach_auto_import,
        ImportPolicy, AUTO_IMPORT_SWITCH,
    },
    PgPoolConfig, PgPoolHandle,
};
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

fn row(id: &str, program: &str, track: &str, points: f64) -> serde_json::Value {
    json!({
        "id": id,
        "module": "Conjectures.Fixture.Gap" ,
        "statement": "∀ n : Nat, n % 2 = n % 2",
        "imports": ["Mathlib"],
        "program": program,
        "track": track,
        "points_base": points,
    })
}

#[tokio::test]
async fn auto_import_is_filtered_capped_and_idempotent() {
    let Ok(dsn) = std::env::var("PROOFMESH_DATABASE_URL") else {
        assert_ne!(
            std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref(),
            Ok("1")
        );
        return;
    };
    let schema = format!(
        "pm_sync_af_{}_{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    pm_data::ensure_migration_schema(&admin, &schema)
        .await
        .unwrap();
    let config = PgPoolConfig::new(&dsn).with_schema(&schema);
    let local = tokio::task::LocalSet::new();
    let task = local.spawn_local(exercise(config));
    let result = local.run_until(task).await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(admin.pool())
        .await
        .unwrap();
    result.unwrap();
}

async fn exercise(config: PgPoolConfig) {
    let pool = PgPoolHandle::connect(&config).await.unwrap();
    pm_data::apply_schema_migrations(&pool, &pm_data::load_schema_bundle().unwrap(), 1.)
        .await
        .unwrap();
    let doc = json!({"gaps": [
        row("L-aaa", "foundation", "t1", 20.),
        row("L-bbb", "foundation", "t2", 10.),
        row("L-ccc", "correlation", "t1", 30.),
        row("L-ddd", "foundation", "t1", 5.),
    ]});
    let policy = ImportPolicy {
        programs: vec!["foundation".into()],
        tracks: vec!["t1".into()],
        min_points_base: 0.,
        max_per_tick: 1,
    };
    // Runtime switch defaults off.
    assert!(!goldbach_auto_import_enabled(&pool).await.unwrap());
    sqlx::query("INSERT INTO runtime_settings(name,value,version) VALUES($1,$2,1)")
        .bind(AUTO_IMPORT_SWITCH)
        .bind(json!({"enabled": true}).to_string())
        .execute(pool.pool())
        .await
        .unwrap();
    assert!(goldbach_auto_import_enabled(&pool).await.unwrap());
    assert!(parse_auto_import_switch("{\"enabled\":true}"));

    // First pass: both foundation×t1 gaps match but the tick cap is 1; the
    // higher points_base wins and the non-matching program is never touched.
    let first = run_goldbach_auto_import(&pool, &doc, 100., &policy)
        .await
        .unwrap();
    assert_eq!(first.created, ["L-aaa"]);
    assert_eq!(first.eligible, 2);
    assert_eq!(first.capped, 1);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks WHERE task_id IN ('L-bbb','L-ccc','L-aaa')")
            .fetch_one(pool.pool())
            .await
            .unwrap();
    assert_eq!(count, 1);
    let staged: bool = sqlx::query_scalar(
        "SELECT status='GOLDBACH_STANDBY' AND dispatch_enabled=0 AND backend='lean'
            AND EXISTS(SELECT FROM nodes WHERE task_id=tasks.task_id AND parent_node_id IS NULL)
            AND EXISTS(SELECT FROM task_notes WHERE task_id=tasks.task_id AND kind='goldbach_created')
         FROM tasks WHERE task_id='L-aaa'",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert!(staged);

    // Second pass: L-aaa now exists (skipped), L-ddd is created.
    let second = run_goldbach_auto_import(&pool, &doc, 200., &policy)
        .await
        .unwrap();
    assert_eq!(second.created, ["L-ddd"]);
    assert_eq!(second.skipped_existing, 1);
    assert_eq!(second.eligible, 1);
    assert_eq!(second.capped, 0);

    // Third pass: nothing new; existing tasks untouched.
    let third = run_goldbach_auto_import(&pool, &doc, 300., &policy)
        .await
        .unwrap();
    assert!(third.created.is_empty());
    assert_eq!(third.skipped_existing, 2);
    assert_eq!(third.eligible, 0);

    // No selector fails closed (even if the runtime switch is on).
    let empty = ImportPolicy {
        programs: vec![],
        tracks: vec![],
        min_points_base: 0.,
        max_per_tick: 10,
    };
    let fourth = run_goldbach_auto_import(&pool, &doc, 400., &empty)
        .await
        .unwrap();
    assert!(fourth.created.is_empty());
    assert_eq!(fourth.eligible, 0);
}
