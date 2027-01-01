//! Real HTTP routing, authentication, schema, ownership and leaderboard validators.
mod coverage;

use super::{build_host_router, lookup, run_with_pg_pool, spawn, HostConfig};
use pm_data::PgPoolConfig;
use reqwest::{Client, RequestBuilder};
use serde_json::{json, Value};

const ME: &str = "/api/me/profile";
const ADA: &str = "/api/profiles/Ada";

struct Profiles {
    url: String,
    client: Client,
    secret: String,
}

impl Profiles {
    async fn start(db: &PgPoolConfig, routes: &str) -> Self {
        let secret = pm_service::planner::generate_entity_id("test").unwrap();
        let members = format!("Ada:Ada-{secret}:prover;Bob:Bob-{secret}:prover;Root:Root-{secret}:admin;Worker:Worker-{secret}:draft_verifier");
        let config = HostConfig::from_lookup(lookup(&[
            ("PROOFMESH_DATABASE_URL", &db.dsn),
            ("PROOFMESH_RUST_PG_SCHEMA", db.schema.as_deref().unwrap()),
            ("PROOFMESH_CAPABILITIES", routes),
            ("PROOFMESH_RUST_PUBLIC_DASHBOARD", "1"),
            ("PROOFMESH_RUST_PUBLIC_LIVE_CACHE_SECS", "60"),
            ("PROOFMESH_RUST_HOST_TOKEN", &format!("Host-{secret}")),
            ("PROOFMESH_RUST_MEMBER_TOKENS", &members),
        ]))
        .unwrap();
        let url = spawn(build_host_router(&config).await.unwrap()).await;
        Self {
            url,
            client: Client::builder().no_proxy().build().unwrap(),
            secret,
        }
    }

    fn get(&self, actor: &str, path: &str) -> RequestBuilder {
        let req = self.client.get(format!("{}{path}", self.url));
        if actor.is_empty() {
            req
        } else {
            req.bearer_auth(format!("{actor}-{}", self.secret))
        }
    }

    fn put(&self, actor: &str, body: Value) -> RequestBuilder {
        self.client
            .put(format!("{}{ME}", self.url))
            .bearer_auth(format!("{actor}-{}", self.secret))
            .json(&body)
    }
}

async fn expect(req: RequestBuilder, code: u16) -> Value {
    let res = req.send().await.unwrap();
    let status = res.status();
    let cache = res
        .headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let text = res.text().await.unwrap();
    assert_eq!(status, code, "{text:.240}");
    assert!(
        cache.as_deref().is_some_and(|s| s.contains("no-store")),
        "{cache:?}"
    );
    serde_json::from_str(&text).unwrap()
}

const WORK: &str = r#"
    INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend,status)
        VALUES ('toy','Toy.Number','Example','[]','lean','ACTIVE'),
               ('hidden','Hidden.Title','Example','[]','lean','ARCHIVED');
    INSERT INTO nodes(task_id,node_id,statement,imports,status,contributor,verified_body,draft_checkpoint)
        VALUES ('toy','verified','private statement','[]','VERIFIED','Ada:1','private body','private draft'),
               ('toy','split','parent','[]','DECOMPOSED','Ada',NULL,NULL),
               ('toy','other','example','[]','VERIFIED','Bob:2',NULL,NULL),
               ('toy','prefix','example','[]','VERIFIED','Ada2:1',NULL,NULL),
               ('toy','pruned','example','[]','PRUNED','Ada:2',NULL,NULL),
               ('toy','pending','example','[]','OPEN','Ada:1',NULL,NULL),
               ('hidden','secret-node','example','[]','VERIFIED','Ada:1',NULL,NULL);
    INSERT INTO contribution_sessions(task_id,node_id,agent_id,member_key,started_at,last_activity_at,ended_at,outcome)
        VALUES ('toy','verified','Ada:1','Ada',1,2,EXTRACT(EPOCH FROM now())-40,'VERIFIED'),
               ('toy','split','Ada','Ada',1,2,EXTRACT(EPOCH FROM now())-86400,'DECOMPOSED');
    INSERT INTO points_claim_outbox(claim_type,task_id,node_id,node_version,member_id,difficulty,settled_at,delivered_at,decision)
        VALUES ('PROOF_SOLVED','toy','verified',1,'Ada','normal',EXTRACT(EPOCH FROM now())-40,now(),
            '{"granted":true,"awarded_score":42.5,"unsafe":"private decision"}');
"#;

#[tokio::test]
async fn default_private_auth_and_no_existence_oracle() {
    run_with_pg_pool("pm_profiles_auth", |pool, db| async move {
        let h = Profiles::start(&db, "core").await;
        let runtime = h.get("", "/api/runtime").send().await.unwrap();
        assert_eq!(runtime.status(), 200);
        for caps in [
            expect(h.get("", "/api/web/bootstrap"), 200).await,
            runtime.json().await.unwrap(),
        ] {
            assert!(caps["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!("profiles")));
        }
        for path in [ME, ADA] {
            expect(h.get("", path), 401).await;
            expect(h.get("Invalid", path), 401).await;
        }
        expect(h.get("Host", ME), 403).await;
        expect(h.put("Host", json!({"public":true})), 403).await;
        let before = expect(h.get("Ada", ME), 200).await;
        assert_eq!(
            before,
            json!({"member_id":"Ada","display_name":null,"bio":null,"public":false,
            "show_rank":true,"show_trend":true,"featured_nodes":[],"updated_at":null})
        );
        let no_records = expect(h.get("Ada", ADA), 200).await;
        assert_eq!(no_records["public"], false);
        assert!(no_records["metrics"]["total_score"].is_null());
        assert!(no_records["metrics"]["completed_proofs"].is_null());
        assert_eq!(no_records["recent_achievements"], json!([]));
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM contributor_profiles")
            .fetch_one(pool.pool())
            .await
            .unwrap();
        assert_eq!(count, 0);
        let private = expect(
            h.put("Ada", json!({"public":false,"bio":"only the owner"})),
            200,
        )
        .await;
        assert_eq!(private["member_id"], "Ada");
        assert_eq!(
            expect(h.get("Ada", ADA), 200).await["bio"],
            "only the owner"
        );
        for path in [
            ADA,
            "/api/profiles/ada",
            "/api/profiles/Missing",
            "/api/profiles/invalid%20id",
        ] {
            for viewer in ["Bob", "Root", "Worker"] {
                assert_eq!(
                    expect(h.get(viewer, path), 404).await,
                    json!({"error":"profile not public"})
                );
            }
        }
        let runtime = Profiles::start(&db, "runtime").await;
        let caps = expect(runtime.get("", "/api/web/bootstrap"), 200).await;
        assert!(!caps["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("profiles")));
        expect(runtime.get("Ada", ME), 404).await;
    })
    .await;
}

#[tokio::test]
async fn profile_work_is_current_bounded_and_respects_both_visibility_switches() {
    run_with_pg_pool("pm_profiles_work", |pool, db| async move {
        sqlx::raw_sql(WORK).execute(pool.pool()).await.unwrap();
        let h = Profiles::start(&db, "core").await;
        let selection =
            json!([{"task_id":"toy","node_id":"split"},{"task_id":"toy","node_id":"verified"}]);
        let body = json!({"public":true,"display_name":"  Ada 数学  ","bio":"Lean 4",
            "show_rank":true,"show_trend":true,"featured_nodes":selection});
        let saved = expect(h.put("Ada", body.clone()), 200).await;
        assert_eq!(saved["display_name"], "Ada 数学");
        assert_eq!(saved["featured_nodes"], selection);
        assert!(saved["updated_at"].as_f64().unwrap() > 0.);
        assert_eq!(expect(h.put("Ada", body), 200).await, saved);
        assert_eq!(
            expect(Profiles::start(&db, "core").await.get("Ada", ME), 200).await,
            saved
        );
        let view = expect(h.get("Bob", "/api/profiles/ada"), 200).await;
        assert_eq!(view["member_id"], "Ada");
        assert_eq!(view["featured"][0]["source"], "decomposition");
        assert_eq!(view["featured"][1]["node_id"], "verified");
        assert_eq!(view["featured"][1]["task_title"], "Toy.Number");
        assert_eq!(view["featured"][1]["score"], 42.5);
        assert_eq!(view["recent_achievements"].as_array().unwrap().len(), 2);
        assert_eq!(view["daily"][0]["score"], 42.5);
        assert_eq!(view["metrics"]["completed_proofs"], 1);
        assert!(view["metrics"]["active_days"].as_i64().unwrap() >= 1);
        assert!(view["metrics"]["rank"].is_u64());
        for word in [
            "private",
            "secret-node",
            "Hidden.Title",
            "pruned",
            "pending",
            "featured_nodes",
            "show_rank",
            "show_trend",
            "github_id",
            "email",
            "device",
            "agent_id",
            "token",
        ] {
            assert!(!view.to_string().contains(word), "{word}");
        }
        let limited = expect(h.get("Worker", ADA), 200).await;
        assert!(limited.get("recent_achievements").is_none() && limited.get("featured").is_none());
        assert!(limited.get("daily").is_none());
        let changed = expect(
            h.put(
                "Ada",
                json!({"public":true,"show_rank":false,"show_trend":false}),
            ),
            200,
        )
        .await;
        assert_eq!(changed["featured_nodes"], selection);
        assert!(changed["updated_at"].as_f64().unwrap() > saved["updated_at"].as_f64().unwrap());
        let hidden = expect(h.get("Bob", ADA), 200).await;
        for field in ["rank", "share_pct", "board_label", "active_days"] {
            assert!(hidden["metrics"].get(field).is_none());
        }
        assert!(hidden.get("daily").is_none());
        assert!(!hidden.to_string().contains("completed_at"));
        sqlx::query("UPDATE nodes SET contributor='Bob:1' WHERE node_id='verified'")
            .execute(pool.pool())
            .await
            .unwrap();
        let amended = expect(h.get("Bob", ADA), 200).await;
        assert_eq!(amended["featured"].as_array().unwrap().len(), 1);
        assert_eq!(amended["metrics"]["completed_proofs"], 0);
        assert_eq!(
            expect(h.get("Ada", ME), 200).await["featured_nodes"],
            json!([selection[0]])
        );
    })
    .await;
}

#[tokio::test]
async fn invalid_writes_are_atomic_and_featured_nodes_cannot_be_forged() {
    run_with_pg_pool("pm_profiles_invalid", |pool,db| async move {
        sqlx::raw_sql(WORK).execute(pool.pool()).await.unwrap();
        let h=Profiles::start(&db,"core").await;
        let valid=json!({"task_id":"toy","node_id":"verified"});
        let saved=expect(h.put("Ada",json!({"public":false,"display_name":"🧮".repeat(20),
            "bio":"数".repeat(160),"featured_nodes":[valid]})),200).await;
        for input in [
            json!({}),json!({"public":"true"}),json!({"public":null}),
            json!({"public":true,"member_id":"Bob"}),
            json!({"public":true,"updated_at":42}),
            json!({"public":true,"display_name":"🧮".repeat(21)}),
            json!({"public":true,"bio":"a".repeat(161)}),
            json!({"public":true,"display_name":"a\u{202e}b"}),
            json!({"public":true,"bio":"<script>alert(1)</script>"}),
            json!({"public":true,"bio":"a\nprivate"}),
            json!({"public":true,"bio":"private@example.invalid"}),
            json!({"public":true,"bio":format!("pmt_{}","x".repeat(43))}),
            json!({"public":true,"show_rank":null}),
            json!({"public":true,"show_trend":0}),
            json!({"public":true,"featured_nodes":null}),
            json!({"public":true,"featured_nodes":[valid,valid]}),
            json!({"public":true,"featured_nodes":[{"node_id":"verified","task_id":"toy","source":"proof"}]}),
            json!({"public":true,"featured_nodes":[{"node_id":"other","task_id":"toy"}]}),
            json!({"public":true,"featured_nodes":[{"node_id":"verified","task_id":"wrong"}]}),
            json!({"public":true,"featured_nodes":[{"node_id":"secret-node","task_id":"hidden"}]}),
            json!({"public":true,"featured_nodes":[{"node_id":"../leaf","task_id":"toy"}]}),
        ] {
            expect(h.put("Ada",input),400).await;
        }
        for node in ["pending","pruned","missing","prefix"] {
            expect(h.put("Ada",json!({"public":true,"bio":"malicious update","featured_nodes":[
                valid,{"task_id":"toy","node_id":node}]})),400).await;
        }
        expect(h.put("Ada",json!({"public":true})).header("origin","https://cross-origin.invalid"),403).await;
        assert_eq!(expect(h.get("Ada",ME),200).await,saved);
        expect(h.get("Bob",ADA),404).await;
        let cleared=expect(h.put("Ada",json!({"public":false,"bio":null,"display_name":"   ","featured_nodes":[]})),200).await;
        assert!(cleared["bio"].is_null() && cleared["display_name"].is_null());
        assert_eq!(cleared["featured_nodes"],json!([]));
    }).await;
}

#[tokio::test]
async fn publication_updates_cached_boards_and_old_links_immediately() {
    run_with_pg_pool("pm_profiles_board", |pool, db| async move {
        sqlx::raw_sql(WORK).execute(pool.pool()).await.unwrap();
        let h = Profiles::start(&db, "core").await;
        let other = Profiles::start(&db, "core").await;
        let board = "/api/leaderboard";
        let mut tag = String::new();
        for (step, public) in [false, true, false].into_iter().enumerate() {
            if step != 0 {
                expect(
                    h.put("Ada", json!({"public":public,"bio":"withdrawable"})),
                    200,
                )
                .await;
            }
            let response = other
                .get("Bob", board)
                .header("if-none-match", &tag)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            let next = response.headers()["etag"].to_str().unwrap().to_string();
            assert_ne!(next, tag);
            tag = next;
            let season: Value = response.json().await.unwrap();
            let history = other
                .get("Bob", "/api/leaderboard?scope=historical")
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            for b in [season, history] {
                let rows = b["members"].as_array().unwrap();
                assert!(rows.iter().any(|r| r["member"] == "Ada"));
                for row in rows {
                    assert_eq!(row["profile_public"], public && row["member"] == "Ada");
                    assert!(row.get("bio").is_none());
                }
            }
            let summary = other
                .get("Bob", "/api/leaderboard?scope=historical&member=Ada")
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            assert_eq!(summary["member_summary"]["profile_public"], public);
            assert_eq!(
                other
                    .get("Bob", board)
                    .header("if-none-match", &tag)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                304
            );
            let view = expect(other.get("Bob", ADA), if public { 200 } else { 404 }).await;
            assert_eq!(view.to_string().contains("withdrawable"), public);
        }
    })
    .await;
}

#[tokio::test]
async fn concurrent_first_writes_serialize_and_partial_fields_survive_replay() {
    run_with_pg_pool("pm_profiles_race", |pool, db| async move {
        let a = Profiles::start(&db, "core").await;
        let b = Profiles::start(&db, "core").await;
        let x = json!({"public":false,"display_name":"Ada","show_trend":false});
        let y = json!({"public":false,"bio":"A mathematician","show_rank":false});
        let (left, right) = tokio::join!(
            expect(a.put("Ada", x.clone()), 200),
            expect(b.put("Ada", y.clone()), 200)
        );
        let after = expect(a.get("Ada", ME), 200).await;
        assert!(after == left || after == right);
        assert_eq!(after["display_name"], "Ada");
        assert_eq!(after["bio"], "A mathematician");
        assert_eq!(after["show_trend"], false);
        assert_eq!(after["show_rank"], false);
        assert_eq!(expect(a.put("Ada", x), 200).await, after);
        assert_eq!(expect(b.put("Ada", y), 200).await, after);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM contributor_profiles")
            .fetch_one(pool.pool())
            .await
            .unwrap();
        assert_eq!(count, 1);
        let other = expect(b.get("Bob", ME), 200).await;
        assert!(other["bio"].is_null());
    })
    .await;
}

// Run in the existing GitHub login/PAT fixture, before the account is removed.
pub(super) async fn browser(
    c: &Client,
    endpoint: &impl Fn(&str) -> reqwest::Url,
    origin: &str,
    cookie: &str,
    pat: &str,
    admin: &str,
) -> String {
    let save = || {
        c.put(endpoint(ME))
            .header("cookie", cookie)
            .json(&json!({"public":true,"display_name":"Octo","bio":"Browser","featured_nodes":[]}))
    };
    expect(save(), 403).await;
    expect(save().header("origin", "https://unrelated.invalid"), 403).await;
    expect(
        save().header("origin", origin).header("origin", origin),
        403,
    )
    .await;
    let first = expect(save().header("origin", origin), 200).await;
    let same = expect(c.get(endpoint(ME)).bearer_auth(pat), 200).await;
    assert_eq!(same, first);
    let id = first["member_id"].as_str().unwrap();
    let path = format!("/api/profiles/{id}");
    let updated = expect(
        c.put(endpoint(ME))
            .bearer_auth(pat)
            .json(&json!({"public":true,"bio":"From PAT"})),
        200,
    )
    .await;
    assert_eq!(updated["member_id"], id);
    assert_eq!(
        expect(c.get(endpoint(ME)).header("cookie", cookie), 200).await,
        updated
    );
    let visible = expect(c.get(endpoint(&path)).bearer_auth(admin), 200).await;
    assert_eq!(visible["github_login"], "octo");
    assert_eq!(visible["bio"], "From PAT");
    for private in [
        pat,
        cookie,
        "github_id",
        "device",
        "token",
        "email",
        "featured_nodes",
        "show_rank",
    ] {
        assert!(!visible.to_string().contains(private));
    }
    path
}
