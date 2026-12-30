async fn split_report(
    repo: &PgRepositories,
    node: &str,
    member: &str,
    now: f64,
) -> ReportFailureRequest {
    let lease = claim(repo, node, member, "gpt", now).await;
    failure_req(
        &lease,
        member,
        "gpt",
        "TAUTOLOGICAL_SPLIT",
        true,
        Some(node),
        now + 1.,
    )
}

async fn split_risk(pool: &PgPoolHandle) -> i64 {
    sqlx::query_scalar(
        "SELECT low_quality_split_count FROM planner_split_risk WHERE member_id='splitter'",
    )
    .fetch_optional(pool.pool())
    .await
    .unwrap()
    .unwrap_or(0)
}

#[tokio::test]
async fn split_reports_count_members_per_parent_version_and_pause_only_unfinished_subtree() {
    let Ok(dsn) = std::env::var("PROOFMESH_DATABASE_URL") else {
        assert_ne!(
            std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref(),
            Ok("1"),
            "PROOFMESH_REQUIRE_PG_TEST=1 requires PROOFMESH_DATABASE_URL"
        );
        return;
    };
    let schema = test_schema::create_and_migrate(&dsn, "pm_split_risk").await;
    let pool = PgPoolHandle::connect(&PgPoolConfig::new(&dsn).with_schema(&schema))
        .await
        .unwrap();
    let repo = PgRepositories::new(pool.clone());
    sqlx::raw_sql(
        r#"INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend,owner_planner)
           VALUES ('t','Demo','True','[]','lean','owner');
           INSERT INTO nodes(task_id,node_id,parent_node_id,status,statement,imports,contributor)
           VALUES ('t','root',NULL,'DECOMPOSED','True','[]','owner'),
                  ('t','parent','root','DECOMPOSED','True','[]','Splitter:slot3'),
                  ('t','a','parent','OPEN','True','[]',NULL),
                  ('t','b','parent','OPEN','True','[]',NULL),
                  ('t','c','parent','OPEN','True','[]',NULL),
                  ('t','nested','parent','DECOMPOSED','True','[]','other'),
                  ('t','open','nested','OPEN','True','[]',NULL),
                  ('t','done','nested','VERIFIED','True','[]','other'),
                  ('t','gone','parent','PRUNED','True','[]',NULL),
                  ('t','sibling','root','DECOMPOSED','True','[]','Service:slot4'),
                  ('t','d','sibling','OPEN','True','[]',NULL),
                  ('t','e','sibling','OPEN','True','[]',NULL);
           UPDATE nodes SET lease_epoch=1,glue_proof='by trivial',split_author_member='Splitter'
             WHERE node_id='sibling';
           INSERT INTO contribution_sessions(task_id,node_id,node_version,lease_epoch,
               agent_id,member_key,started_at,last_activity_at,ended_at,outcome)
           VALUES ('t','sibling',1,1,'Service:slot4','Splitter',900,910,910,'DECOMPOSED');"#,
    )
    .execute(pool.pool())
    .await
    .unwrap();

    // A vote from the previous split must not corroborate the current one.
    let old = split_report(&repo, "a", "Old", 1000.).await;
    repo.report_failure(&old).await.unwrap();
    sqlx::query("UPDATE nodes SET version=2 WHERE node_id='parent'")
        .execute(pool.pool())
        .await
        .unwrap();
    let first = split_report(&repo, "a", "Ada", 1010.).await;
    repo.report_failure(&first).await.unwrap();
    assert!(repo.report_failure(&first).await.unwrap().replayed);
    let same = split_report(&repo, "b", "ADA", 1020.).await;
    repo.report_failure(&same).await.unwrap();
    // The vote on a grandchild belongs to the nested split only.
    let grandchild = split_report(&repo, "open", "Cam", 1025.).await;
    repo.report_failure(&grandchild).await.unwrap();
    // Two identities using the same model family count separately. An invalid
    // lease cannot cast the second vote or mutate the subtree.
    let second = split_report(&repo, "c", "Bea", 1030.).await;
    let mut stale = second.clone();
    stale.lease_epoch = second.lease_epoch.map(|e| e + 1);
    assert!(matches!(
        repo.report_failure(&stale).await,
        Err(DataError::Conflict(_))
    ));
    assert_eq!(node_state(&pool, "parent").await.0, "DECOMPOSED");
    assert_eq!(split_risk(&pool).await, 0);
    // An optional points outbox failure must roll back the vote, the lease
    // release, the pause and the incident. Never override an installed writer.
    let has_points: bool = sqlx::query_scalar(
        "SELECT to_regprocedure('points_invalidate_split(text,text,integer,text,text)') IS NOT NULL",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    if !has_points {
        sqlx::query(
            "CREATE FUNCTION points_invalidate_split(text,text,integer,text,text)
             RETURNS void LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'outbox unavailable'; END; $$",
        )
        .execute(pool.pool())
        .await
        .unwrap();
        let err = repo.report_failure(&second).await.unwrap_err();
        // Storage details are intentionally stripped before returning errors.
        assert!(matches!(err, DataError::Query(_)), "{err}");
        assert_eq!(node_state(&pool, "c").await.0, "LEASED");
        assert_eq!(node_state(&pool, "parent").await.0, "DECOMPOSED");
        assert_eq!(split_risk(&pool).await, 0);
        sqlx::query("DROP FUNCTION points_invalidate_split(text,text,integer,text,text)")
            .execute(pool.pool())
            .await
            .unwrap();
    }
    let result = repo.report_failure(&second).await.unwrap();
    assert!(result.released);
    assert!(repo.report_failure(&second).await.unwrap().replayed);
    assert_eq!(node_state(&pool, "parent").await.0, "NEEDS_REPLAN");
    assert_eq!(node_state(&pool, "root").await.0, "DECOMPOSED");
    assert_eq!(node_state(&pool, "done").await.0, "VERIFIED");
    let paused: Vec<String> =
        sqlx::query_scalar("SELECT node_id FROM nodes WHERE dispatch_paused=1 ORDER BY node_id")
            .fetch_all(pool.pool())
            .await
            .unwrap();
    assert_eq!(paused, ["a", "b", "c", "nested", "open", "parent"]);
    let incident: (String, i32) = sqlx::query_as(
        "SELECT parent_node_id, parent_version FROM split_risk_incidents WHERE task_id='t'",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert_eq!(incident, ("parent".to_string(), 2));
    assert_eq!(split_risk(&pool).await, 1);

    // Two concurrent votes on different row locks must neither deadlock nor
    // miss each other. The authenticated session, not the agent prefix, owns
    // this newer split, so the same splitter's second incident counts once.
    let left = split_report(&repo, "d", "Ada", 1040.).await;
    let right = split_report(&repo, "e", "Bea", 1040.).await;
    let (a, b) = tokio::join!(repo.report_failure(&left), repo.report_failure(&right));
    a.unwrap();
    b.unwrap();
    assert_eq!(node_state(&pool, "sibling").await.0, "NEEDS_REPLAN");
    assert_eq!(split_risk(&pool).await, 2);
    assert!(repo.report_failure(&right).await.unwrap().replayed);
    assert_eq!(split_risk(&pool).await, 2);

    // Admin review gets a count, never the reporters' identities.
    use pm_data::AccountAdminRepository;
    use pm_domain::GitHubManagement;
    sqlx::query(
        "INSERT INTO github_members(github_id,login,member_id,roles,joined_at)
         VALUES (1,'splitter','Splitter','[]',1)",
    )
    .execute(pool.pool())
    .await
    .unwrap();
    for mode in [
        GitHubManagement::List,
        GitHubManagement::Search {
            query: "splitter".into(),
            offset: 0,
            uid: None,
        },
    ] {
        let page = repo.manage_github(mode, 1050.).await.unwrap();
        assert_eq!(page["members"][0]["low_quality_split_count"], 2);
        assert!(page["members"][0].get("reporters").is_none());
    }

    // Reset and dispatch are independent. Opening a new version must not
    // restore an old split's attribution or silently undo a manual pause.
    use pm_data::PlannerWriteRepository;
    use pm_domain::{PlannerActor, ResetNodeReplanRequest, SetNodeDispatchDbParams};
    let actor = PlannerActor {
        role: "planner".into(),
        member_id: Some("owner".into()),
    };
    let reset = repo
        .replan_node(
            &actor,
            &ResetNodeReplanRequest {
                node_id: "sibling".into(),
                now: 1060.,
            },
        )
        .await
        .unwrap();
    assert_eq!(reset.status, "OPEN");
    assert_eq!(reset.version, 2);
    assert_eq!(node_state(&pool, "d").await.0, "PRUNED");
    let state: (bool, bool) = sqlx::query_as(
        "SELECT dispatch_paused=1, contributor IS NULL AND split_author_member IS NULL
         FROM nodes WHERE node_id='sibling'",
    )
    .fetch_one(pool.pool())
    .await
    .unwrap();
    assert_eq!(state, (true, true));
    repo.set_node_dispatch(&SetNodeDispatchDbParams {
        actor,
        actor_label: "owner".into(),
        node_ids: vec!["sibling".into()],
        paused: false,
        reason: "reviewed reset".into(),
        category: "MANUAL".into(),
        force_release: false,
        expected_lease_epoch: None,
        now: 1061.,
    })
    .await
    .unwrap();
    let lease = claim(&repo, "sibling", "Dana", "gpt", 1070.).await;
    assert_eq!(lease.version, 2);
    assert_eq!(split_risk(&pool).await, 2);
    if has_points {
        // The replan invalidation targets the same generation as the two
        // reports. The outbox must keep one event and its original owner.
        let events: Vec<(String, String)> = sqlx::query_as(
            "SELECT member_id,extra_evidence->>'reason' FROM points_claim_outbox
             WHERE node_id='sibling' AND node_version=1 AND claim_type='SPLIT_INVALIDATED'",
        )
        .fetch_all(pool.pool())
        .await
        .unwrap();
        assert_eq!(events, [("Splitter".into(), "TAUTOLOGICAL_SPLIT".into())]);
    }

    pool.close().await;
    test_schema::drop(&dsn, &schema).await;
}
