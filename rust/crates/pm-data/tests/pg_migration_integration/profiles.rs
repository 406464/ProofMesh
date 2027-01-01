use super::*;

#[tokio::test]
async fn adding_profiles_never_opts_in_an_existing_member_or_resets_a_choice() {
    let Some(dsn) = dsn_or_skip() else { return };
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    let schema = test_schema::create(&admin, "pm_profile_upgrade").await;
    admin.close().await;
    let pool = PgPoolHandle::connect(&PgPoolConfig::new(&dsn).with_schema(&schema))
        .await
        .unwrap();
    let mut bundle = load_schema_bundle().unwrap();
    bundle.migrations.retain(|m| m.version <= 27010147);
    let mut previous = bundle.clone();
    assert_eq!(previous.migrations.pop().unwrap().version, 27010147);
    apply_schema_migrations(&pool, &previous, 1.).await.unwrap();
    let db = pool.pool();
    sqlx::raw_sql(
        r#"
        INSERT INTO github_members(github_id,login,member_id,roles,joined_at)
        VALUES(17,'ada','Ada','["prover"]',1);
        INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend)
        VALUES ('toy','Demo','True','[]','lean');
        INSERT INTO nodes(task_id,node_id,statement,imports,status,contributor)
        VALUES ('toy','solved','True','[]','VERIFIED','Ada:1');
    "#,
    )
    .execute(db)
    .await
    .unwrap();
    apply_schema_migrations(&pool, &bundle, 2.).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM contributor_profiles")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let default: (bool, bool, bool, i32) = sqlx::query_as(
        "INSERT INTO contributor_profiles(member_id,github_id) VALUES ('Ada',17)
           RETURNING profile_public,show_rank,show_trend,jsonb_array_length(featured_nodes)",
    )
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(default, (false, true, true, 0));
    sqlx::query(
        "UPDATE contributor_profiles SET profile_public=true,bio='chosen' WHERE member_id='Ada'",
    )
    .execute(db)
    .await
    .unwrap();
    let ledger = recorded_versions(&pool).await;
    apply_schema_migrations(&pool, &bundle, 3.).await.unwrap();
    assert_eq!(ledger, recorded_versions(&pool).await);
    let saved: (bool, String) =
        sqlx::query_as("SELECT profile_public,bio FROM contributor_profiles WHERE member_id='Ada'")
            .fetch_one(db)
            .await
            .unwrap();
    assert_eq!(saved, (true, "chosen".into()));
    sqlx::query("DELETE FROM github_members WHERE github_id=17")
        .execute(db)
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM contributor_profiles")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    pool.close().await;
    cleanup_schema(&dsn, &schema).await;
}
