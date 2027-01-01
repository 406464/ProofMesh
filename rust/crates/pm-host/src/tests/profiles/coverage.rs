use super::*;
use pm_data::{AccountAdminRepository, PgRepositories};
use pm_service::profiles::ProfileService;
use std::sync::Arc;

#[tokio::test]
async fn visibility_is_checked_again_after_an_inflight_score_read() {
    run_with_pg_pool("pm_profile_visibility", |pool, db| async move {
        let h = Profiles::start(&db, "core").await;
        let s = ProfileService::new(Arc::new(PgRepositories::new(pool)));
        let mut bob = super::super::prover_auth();
        bob.member_id = Some("Bob".into());
        expect(h.put("Ada", json!({"public":true,"bio":"initial"})), 200).await;
        let board = async {
            expect(h.put("Ada", json!({"public":false})), 200).await;
            Ok(json!({"members":[{"member":"Ada","total_score":1}]}))
        };
        let err = s
            .visitor(&bob, "Ada", true, pm_router::now_seconds(), board)
            .await
            .unwrap_err();
        assert!(matches!(err, pm_domain::DomainError::NotFound(_)));
        let should_not_run = async { panic!("no score request for hidden profiles") };
        assert!(matches!(
            s.visitor(&bob, "Ada", true, pm_router::now_seconds(), should_not_run)
                .await,
            Err(pm_domain::DomainError::NotFound(_))
        ));
    })
    .await;
}

#[tokio::test]
async fn account_times_and_featured_nodes_are_scoped_to_current_work() {
    run_with_pg_pool("pm_profile_timeline", |pool,db| async move {
        sqlx::raw_sql(WORK).execute(pool.pool()).await.unwrap();
        let repo=PgRepositories::new(pool.clone());
        let (work, _)=repo.github_activity("Ada",pm_router::now_seconds()).await.unwrap();
        let sample=work["solved"]["nodes"].as_array().unwrap().iter().find(|v|v["node_id"]=="verified").unwrap();
        assert!(sample["solved_at"].as_f64().unwrap()>0.);
        sqlx::query("UPDATE contribution_sessions SET node_version=99 WHERE node_id='verified'").execute(pool.pool()).await.unwrap();
        let (work, _)=repo.github_activity("Ada",pm_router::now_seconds()).await.unwrap();
        assert!(work["solved"]["nodes"].as_array().unwrap().iter().all(|v|v.get("solved_at").is_none()));

        sqlx::raw_sql("INSERT INTO nodes(task_id,node_id,statement,imports,status,contributor)
                  SELECT 'toy','extra-'||i,'True','[]','VERIFIED','Ada:2' FROM generate_series(1,42) i")
            .execute(pool.pool()).await.unwrap();
        let h=Profiles::start(&db,"core").await;
        let selected:Vec<_>=(37..=42).rev().map(|i|json!({"task_id":"toy","node_id":format!("extra-{i}")})).collect();
        let save=json!({"public":true,"featured_nodes":selected});
        expect(h.put("Ada",save.clone()),200).await;
        sqlx::query("UPDATE contributor_profiles SET updated_at=1 WHERE member_id='Ada'").execute(pool.pool()).await.unwrap();
        let view=expect(h.get("Bob",ADA),200).await;
        assert!(view["updated_at"].as_f64().unwrap() > 1.);
        assert_eq!(expect(h.get("Ada",ME),200).await["updated_at"],1.0);
        assert_eq!(view["metrics"]["completed_proofs"],43);
        assert_eq!(view["recent_achievements"].as_array().unwrap().len(),30);
        let featured=view["featured"].as_array().unwrap();
        assert_eq!(featured.len(),6);
        assert_eq!(featured[0]["node_id"],"extra-42");
        let limited=Profiles::start(&db,"runtime,live").await;
        let page=expect(limited.get("Bob",ADA),200).await;
        assert!(page.get("featured").is_none());
        assert_eq!(expect(limited.get("Ada",ME),200).await["featured_nodes"],json!([]));
        expect(limited.put("Ada",save),403).await;
        assert_eq!(expect(h.get("Ada",ME),200).await["featured_nodes"],json!(selected));
    }).await;
}

#[tokio::test]
async fn github_signup_cannot_inherit_an_existing_roster_profile() {
    run_with_pg_pool("pm_profile_binding", |pool, db| async move {
        let h = Profiles::start(&db, "core").await;
        expect(
            h.put("Ada", json!({"public":false,"bio":"personal notes"})),
            200,
        )
        .await;
        // Simulate a later deployment without the old static roster.
        let repo = PgRepositories::new(pool.clone());
        let now = pm_router::now_seconds();
        repo.create_github_session(
            &pm_service::auth::sha256_bearer("test session"),
            753,
            "ada",
            &[],
            true,
            now,
            now + 600.,
        )
        .await
        .unwrap();
        let member: String =
            sqlx::query_scalar("SELECT member_id FROM github_members WHERE github_id=753")
                .fetch_one(pool.pool())
                .await
                .unwrap();
        assert_eq!(member, "gh-753");
        expect(h.get("Bob", ADA), 404).await;
        assert_eq!(expect(h.get("Ada", ME), 200).await["bio"], "personal notes");
    })
    .await;
}
