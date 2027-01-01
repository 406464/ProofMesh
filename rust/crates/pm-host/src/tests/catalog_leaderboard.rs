use super::{run_with_pg_pool, task_http::Host};
use serde_json::{json, Value};

const DIRECTORY: &str = r#"
INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend,status,owner_planner,co_planners,tags)
SELECT 't'||i, 'Synthetic', 'Example', '[]', 'lean',
       CASE WHEN i=3 THEN 'ARCHIVED' ELSE 'ACTIVE' END,
       CASE WHEN i=4 THEN NULL WHEN i IN (1,6,7) THEN 'Other' ELSE 'Plan' END,
       CASE WHEN i=6 THEN '["Plan"]' ELSE '[]' END,
       CASE WHEN i%2=0 THEN '["Hit%_"]' ELSE '[]' END
FROM generate_series(9,1,-1) i;
INSERT INTO nodes(node_id,task_id,statement,imports,status)
SELECT 'n'||i, 't'||i, 'Example','[]',
    CASE WHEN i=2 THEN 'NEEDS_REPLAN' ELSE 'OPEN' END FROM generate_series(9,1,-1) i;
INSERT INTO contribution_sessions(task_id,node_id,agent_id,member_key,started_at,last_activity_at,outcome)
SELECT task_id,node_id,'Ada:1','Ada',1,42,'EXPIRED' FROM nodes;
"#;

#[tokio::test]
async fn catalog_filters_before_paging_and_partitions_validators() {
    run_with_pg_pool("pm_catalog", |db, config| async move {
        sqlx::raw_sql(DIRECTORY).execute(db.pool()).await.unwrap();
        let h = Host::start(config).await;
        assert_eq!(
            h.get("", "/web/bootstrap", 200).await["task_catalog_pages"],
            true
        );
        assert_eq!(h.get("", "/web/bootstrap", 200).await["task_catalog_scope"], true);
        h.get("", "/tasks?view=catalog&limit=0", 401).await;
        h.get("Worker", "/tasks?view=catalog", 403).await;
        for suffix in [
            "limit=0",
            "limit=101",
            "page=0",
            "view=switcher",
            "q=x&q=x",
            "status=BAD",
            "attention=2",
            "sort=unknown",
        ] {
            h.get("Ada", &format!("/tasks?view=catalog&{suffix}"), 400)
                .await;
        }
        // Keep the full fixture as a stable reference for pagination and search.
        let all = h.read("/tasks?include_archived=true").await;
        let rows = all.as_array().unwrap();
        assert_eq!(rows.len(), 9);
        assert!(rows.iter().all(|r| r["recent_activity_at"] == 42.0));
        assert_eq!(rows[2]["task_id"], "t3");
        assert_eq!(rows[2]["status"], "ARCHIVED");
        let expanded = h.read("/tasks?view=catalog&include_archived=true").await;
        assert_eq!(expanded["total"], 9);
        assert_eq!(expanded["items"], all);
        assert_eq!(
            expanded["status_counts"],
            json!({
                "ALL": 9, "ACTIVE": 8, "NEEDS_REPLAN": 1, "PENDING_PROPOSALS": 0,
                "MERGED": 0, "MERGE_FAILED": 0, "ARCHIVED": 1,
            })
        );
        assert_eq!(expanded["attention_count"], 1);
        let visible = h.read("/tasks").await;
        assert_eq!(
            visible,
            json!([1, 2, 4, 5, 6, 7, 8, 9].map(|i| rows[i - 1].clone()))
        );
        let default_page = h.read("/tasks?view=catalog").await;
        assert_eq!(default_page["total"], 8);
        assert_eq!(default_page["items"], visible);
        assert_eq!(default_page["status_counts"]["ALL"], 8);
        assert_eq!(default_page["status_counts"]["ARCHIVED"], 0);
        assert_eq!(default_page["attention_count"], 1);
        let archived = h.read("/tasks?view=catalog&status=ARCHIVED").await;
        assert_eq!(archived["total"], 1);
        assert_eq!(archived["items"], json!([rows[2]]));
        let managed = "/tasks?view=catalog&managed_only=true&status=ACTIVE&limit=2";
        h.get("Ada", managed, 403).await;
        assert_eq!(h.get("Root", managed, 200).await["total"], 8);
        let plan_page = h.get("Plan", &format!("{managed}&include_archived=true"), 200).await;
        assert_eq!(plan_page["status_counts"]["ALL"], 7);
        assert_eq!(plan_page["status_counts"]["ACTIVE"], 6);
        assert_eq!(plan_page["status_counts"]["ARCHIVED"], 1);
        assert_eq!(plan_page["attention_count"], 1);
        let legacy = h
            .get("Plan", "/tasks?managed_only=true&include_archived=true", 200)
            .await;
        assert_eq!(legacy.as_array().unwrap().len(), 7);
        let mut found = vec![];
        for page in 1..=4 {
            let p = h.get("Plan", &format!("{managed}&page={page}"), 200).await;
            assert_eq!(p["total"], 6);
            assert_eq!(p["page"], page);
            assert_eq!(p["limit"], 2);
            assert_eq!(p["has_more"], page < 3);
            let items = p["items"].as_array().unwrap();
            assert_eq!(items.len(), if page > 3 { 0 } else { 2 });
            found.extend(items.iter().cloned());
        }
        assert_eq!(found, [2, 4, 5, 6, 8, 9].map(|i| rows[i - 1].clone()));
        assert_eq!(
            h.get("Plan", "/tasks?managed_only=true", 200).await,
            json!(found)
        );
        let search = h
            .get(
                "Plan",
                &format!("{managed}&q=hIt%25_&ready_only=true&page=2"),
                200,
            )
            .await;
        assert_eq!(search["total"], 3);
        assert_eq!(search["items"], json!([rows[7]]));
        assert_eq!(search["status_counts"]["ALL"], 6);
        assert_eq!(search["status_counts"]["ARCHIVED"], 0);
        assert_eq!(search["attention_count"], 1);
        assert_eq!(
            h.read("/tasks?view=catalog&attention=1&status=NEEDS_REPLAN")
                .await["items"],
            json!([rows[1]])
        );
        sqlx::query("UPDATE nodes SET status='LEASED', claimed_by='Ada', lease_expires_at=4102444800 WHERE node_id IN ('n4','n8')")
            .execute(db.pool()).await.unwrap();
        let leased = h.read("/tasks?view=catalog&leased=1&sort=leased-desc&page=2&limit=1").await;
        assert_eq!(leased["total"], 2);
        assert_eq!(leased["items"][0]["task_id"], "t8");
        let empty = "/tasks?view=catalog&q=absent";
        let response = h.request("Ada", empty).send().await.unwrap();
        assert_eq!(response.headers()["cache-control"], "private, no-cache");
        let tag = response.headers()["etag"].clone();
        for (actor, path, expected) in [
            ("Ada", empty, 304),
            ("Bob", empty, 200),
            ("Plan", empty, 200),
            ("Ada", "/tasks?view=catalog&q=absent&page=2", 200),
            ("Ada", "/tasks?view=catalog&q=missing", 200),
            ("Ada", managed, 403),
            ("", empty, 401),
        ] {
            let r = h
                .request(actor, path)
                .header("if-none-match", &tag)
                .send()
                .await
                .unwrap();
            assert_eq!(r.status().as_u16(), expected);
            if expected == 200 {
                assert_ne!(r.headers()["etag"], tag);
            }
        }
    })
    .await;
}

#[tokio::test]
async fn catalog_scopes_precede_page_and_status_counts() {
    run_with_pg_pool("pm_catalog_scope", |db, config| async move {
        sqlx::raw_sql(DIRECTORY).execute(db.pool()).await.unwrap();
        sqlx::raw_sql(
            "UPDATE tasks SET module_name='Conjectures.Erdos' WHERE task_id <> 't1';
             UPDATE tasks SET parent_task_id='t1' WHERE task_id='t4';
             UPDATE tasks SET tags='[\" ZUOCHAI \"]' WHERE task_id='t6';
             UPDATE tasks SET catalogue_archived=true WHERE task_id='t5';",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let h = Host::start(config).await;
        for extra in ["", "&q=erdos"] {
            let path = format!("/tasks?view=catalog&topic=erdos&limit=1{extra}");
            let page = h.read(&format!("{path}&page=2")).await;
            assert_eq!(page["total"], 4);
            assert_eq!(page["status_counts"]["ALL"], 4);
            assert_eq!(page["status_counts"]["NEEDS_REPLAN"], 1);
            assert_eq!(page["attention_count"], 1);
            assert_eq!(page["items"][0]["task_id"], "t7");
            assert_eq!(page["items"][0]["recent_activity_at"], 42.0);
            let outside = h.read(&format!("{path}&page=5")).await;
            assert_eq!(outside["total"], 4);
            assert_eq!(outside["status_counts"], page["status_counts"]);
            assert_eq!(outside["items"], json!([]));
            assert_eq!(outside["has_more"], false);

            let managed = h
                .get(
                    "Plan",
                    &format!("{path}&managed_only=true&ready_only=true"),
                    200,
                )
                .await;
            assert_eq!(managed["total"], 2);
            assert_eq!(managed["status_counts"]["ALL"], 3);
            assert_eq!(managed["items"][0]["task_id"], "t8");
            let expanded = h
                .read(&format!(
                    "{path}&include_internal=true&include_archived=true"
                ))
                .await;
            assert_eq!(expanded["total"], 8);
            assert_eq!(expanded["status_counts"]["ARCHIVED"], 1);
        }
        for extra in ["", "&q=synthetic", "&q=erdos"] {
            let page = h
                .read(&format!("/tasks?view=catalog&include_internal=true{extra}"))
                .await;
            let expected = match extra {
                "" => 7,
                "&q=synthetic" => 1,
                _ => 6,
            };
            assert_eq!(page["total"], expected);
            assert_eq!(page["status_counts"]["ALL"], 7);
        }
    })
    .await;
}

#[tokio::test]
async fn leaderboard_matches_cold_after_settlement_corrections_and_presence() {
    run_with_pg_pool("pm_leaderboard", |db, config| async move {
        sqlx::raw_sql("INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend)
            VALUES ('a','A','Example','[]','lean'), ('z','Z','Example','[]','lean');
            INSERT INTO nodes(node_id,task_id,statement,imports,status,contributor,difficulty)
            VALUES ('z','z','Example','[]','VERIFIED','Bob','normal'),
                   ('a','a','Example','[]','OPEN',NULL,'normal');
            INSERT INTO contribution_sessions(task_id,node_id,agent_id,member_key,started_at,last_activity_at,outcome)
            VALUES ('z','z','Bob:1','Bob',1,2,'VERIFIED'),('a','a','Ada:1','Ada',1,2,'ACTIVE');")
            .execute(db.pool()).await.unwrap();
        let h = Host::start(config.clone()).await;
        let path = "/leaderboard";
        h.get("", path, 401).await;
        let before = h.read(path).await;
        assert_eq!(before["members"][0]["member"], "Bob");
        assert_eq!(before, h.get("Plan", path, 200).await);
        // A separate writer commits while the previous result is still inside the TTL.
        let mut tx = db.pool().begin().await.unwrap();
        sqlx::raw_sql("UPDATE nodes SET status='VERIFIED',contributor='Ada' WHERE node_id='a';
            UPDATE contribution_sessions SET outcome='VERIFIED',ended_at=2 WHERE task_id='a';
            UPDATE tasks SET merged_source='synthetic' WHERE task_id='a';")
            .execute(&mut *tx).await.unwrap();
        assert_eq!(h.read(path).await, before);
        tx.commit().await.unwrap();
        let tied = h.read(path).await;
        assert_eq!(tied["tasks_merged"], 1);
        for (i, name) in ["Ada", "Bob"].iter().enumerate() {
            let m = &tied["members"][i];
            assert_eq!(m["member"], *name);
            assert_eq!(m["total_score"], 6.0);
            assert_eq!(m["share_pct"], 50.0);
        }
        assert_eq!(h.read(path).await, tied);
        assert_eq!(Host::start(config.clone()).await.read(path).await, tied);
        for (sql, field, expected) in [
            ("UPDATE contribution_sessions SET active_seconds=60,reported_total_tokens=123 WHERE task_id='z'", "self_reported_tokens", json!(123)),
            ("UPDATE nodes SET difficulty='hard' WHERE node_id='z'", "total_score", json!(14.0)),
            ("INSERT INTO member_presence(member_key,role,last_seen_at) VALUES ('Bob','planner',4102444800)", "online", json!(true)),
            ("DELETE FROM contribution_sessions WHERE task_id='z'", "sessions", json!(0)),
        ] {
            sqlx::query(sql).execute(db.pool()).await.unwrap();
            let fresh = h.read(path).await;
            assert_eq!(fresh["members"][0]["member"], "Bob");
            assert_eq!(fresh["members"][0][field], expected);
            assert_eq!(fresh, h.read(path).await);
            assert_eq!(fresh, Host::start(config.clone()).await.read(path).await);
        }
        // Presence can expire without any database write or cache TTL expiry.
        use pm_router::ReadService;
        let service = super::pg_registry_service(db, std::time::Duration::from_secs(60),
            super::HealthExtras { l1_sandbox: "remote".into(), unsafe_host_l1: false, metacognition: false });
        let online = service.leaderboard(4102444801., 30.).await.unwrap();
        let offline = service.leaderboard(4102444831., 30.).await.unwrap();
        assert_eq!(online["members"][0]["online"], true);
        assert_eq!(offline["members"][0]["online"], false);
    }).await;
}

// Run alone on a disposable PG16 instance. No long polls, parallel clients or
// conditional requests. Timing includes transfer through the last body byte.
#[tokio::test]
#[ignore = "manual PG16 HTTP scale benchmark"]
async fn catalog_leaderboard_scale() {
    assert!(std::env::var("PROOFMESH_DATABASE_URL").is_ok());
    run_with_pg_pool("pm_catalog_scale", |db, config| async move {
        sqlx::raw_sql(include_str!("../../tests/fixtures/proof-tree-1351.sql"))
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend)
            SELECT 'S'||i, 'Synthetic.'||i,'Example','[]','lean' FROM generate_series(1,5000) i;
            INSERT INTO nodes(task_id,node_id,statement,imports,status,contributor,difficulty)
            SELECT 'S'||i,'N'||i,'Synthetic example','[]','VERIFIED','Member'||(i%50),'normal'
            FROM generate_series(1,5000) i;
            INSERT INTO contribution_sessions(task_id,node_id,agent_id,member_key,started_at,
                last_activity_at,ended_at,active_seconds,reported_total_tokens,outcome)
            SELECT task_id,node_id,contributor||':1',contributor,1,42,42,41,100,'VERIFIED'
            FROM nodes WHERE task_id LIKE 'S%';
            ANALYZE tasks, nodes, contribution_sessions;",
        )
        .execute(db.pool())
        .await
        .unwrap();

        let mut samples = std::collections::BTreeMap::<&str, Vec<(u128, usize)>>::new();
        for _ in 0..5 {
            let h = Host::start(config.clone()).await;
            // Establish the connection outside the sample without priming scoring or tasks.
            h.get("", "/web/bootstrap", 200).await;
            let mut bodies = Vec::new();
            for (label, path) in [
                ("full", "/tasks"),
                ("page", "/tasks?view=catalog&limit=50"),
                ("cold", "/leaderboard"),
                ("warm", "/leaderboard"),
                ("rollup", "/leaderboard"),
            ] {
                if label == "rollup" {
                    // Advance MVCC outside the sample, forcing a response miss
                    // without changing any node, session or score.
                    sqlx::query("UPDATE tasks SET priority=priority WHERE task_id='S1'")
                        .execute(db.pool())
                        .await
                        .unwrap();
                }
                let req = h.request("Ada", path);
                let start = std::time::Instant::now();
                let response = req.send().await.unwrap().error_for_status().unwrap();
                let bytes = response.bytes().await.unwrap();
                let us = start.elapsed().as_micros();
                samples.entry(label).or_default().push((us, bytes.len()));
                bodies.push(bytes);
            }
            assert_eq!(bodies[2], bodies[3]);
            assert_eq!(bodies[2], bodies[4]);
            let full: Value = serde_json::from_slice(&bodies[0]).unwrap();
            let page: Value = serde_json::from_slice(&bodies[1]).unwrap();
            assert_eq!(page["total"], 5001);
            assert_eq!(full.as_array().unwrap().len(), 5001);
            assert_eq!(
                page["items"].as_array().unwrap(),
                &full.as_array().unwrap()[..50]
            );
        }
        for (label, mut runs) in samples {
            runs.sort_unstable();
            println!(
                "{label}: {} requests, {} bytes/request, median {} us, samples {runs:?}",
                runs.len(),
                runs[2].1,
                runs[2].0
            );
        }
    })
    .await;
}
