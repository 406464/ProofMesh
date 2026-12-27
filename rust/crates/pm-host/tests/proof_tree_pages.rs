//! #1351. Exercise the workbench over HTTP against a private, migrated PG schema.

use pm_data::{PgPoolConfig, PgPoolHandle};
use pm_service::planner::generate_entity_id;
use reqwest::Client;
use serde_json::{json, Value};
use std::{
    env,
    net::TcpListener,
    process::{Child, Command},
    time::Duration,
};
use tokio::time::{sleep, timeout};

struct Host {
    child: Child,
    base: String,
    client: Client,
    secret: String,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Host {
    async fn start(dsn: &str, schema: &str) -> Self {
        let addr = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let secret = generate_entity_id("tree").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_pm-host"));
        command.env_clear();
        if let Some(root) = env::var_os("SYSTEMROOT") {
            command.env("SYSTEMROOT", root);
        }
        let child = command
            .env("PROOFMESH_DATABASE_URL", dsn)
            .env("PROOFMESH_RUST_PG_SCHEMA", schema)
            .env("PROOFMESH_RUST_BIND", addr.to_string())
            .env("PROOFMESH_CAPABILITIES", "core")
            .env("PROOFMESH_RUST_BACKGROUND_TASKS", "0")
            .env("PROOFMESH_RUST_MEMBER_TOKENS", format!(
                "Plan:Plan-{secret}:planner;Ada:Ada-{secret}:prover;Worker:Worker-{secret}:draft_verifier"
            ))
            .env("RUST_LOG", "warn")
            .spawn().unwrap();
        let mut host = Self {
            child,
            base: format!("http://{addr}/api"),
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
            secret,
        };
        timeout(Duration::from_secs(15), async {
            while tokio::net::TcpStream::connect(addr).await.is_err() {
                assert_eq!(host.child.try_wait().unwrap(), None, "pm-host exited");
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("pm-host did not bind");
        host
    }

    async fn read(&self, path: &str) -> Value {
        self.get("Ada", path, 200).await
    }

    async fn get(&self, actor: &str, path: &str, expected: u16) -> Value {
        let mut req = self.client.get(format!("{}{path}", self.base));
        if !actor.is_empty() {
            req = req.bearer_auth(format!("{actor}-{}", self.secret));
        }
        let response = req.send().await.unwrap();
        let status = response.status().as_u16();
        let text = response.text().await.unwrap();
        assert_eq!(status, expected, "{actor} GET {path}: {text:.256}");
        serde_json::from_str(&text).unwrap()
    }
}

// 123 siblings, inserted backwards with ties across both default page boundaries.
// b001 has a 112-level chain and shares b123. b002 has only shared children.
const FIXTURE: &str = r#"
INSERT INTO tasks(task_id, module_name, frozen_statement, imports, backend, owner_planner,
                  merged_source, merged_manifest_json, shared_prelude)
VALUES ('T', 'Tree', 'Root statement', '["Init"]', 'lean', 'Plan',
        repeat('merged!', 8192), '{"files":[]}', repeat('prelude!', 8192)),
       ('U', 'Small', 'Other', '[]', 'lean', 'Plan', NULL, NULL, ''),
       ('E', 'Empty', 'Empty', '[]', 'lean', 'Plan', NULL, NULL, '');
INSERT INTO nodes(node_id, task_id, statement, imports, status)
VALUES ('root', 'T', 'Root statement', '[]', 'DECOMPOSED'),
       ('other', 'U', 'Other', '[]', 'OPEN');
INSERT INTO nodes(node_id, task_id, parent_node_id, statement, imports, status, seq)
SELECT 'b' || lpad(i::text,3,'0'), 'T', 'root', 'Sibling ' || i, '[]',
       CASE WHEN i IN (1,2) THEN 'DECOMPOSED' WHEN i IN (3,4) THEN 'LEASED'
            WHEN i = 5 THEN 'NEEDS_REPLAN' WHEN i = 123 THEN 'VERIFIED' ELSE 'OPEN' END,
       10 + (i-1)/3
FROM generate_series(123,1,-1) i;
UPDATE nodes SET seq=100 WHERE node_id='b120';
UPDATE nodes SET claimed_by='Ada', lease_epoch=8,
    lease_expires_at=CASE WHEN node_id='b003' THEN 1 ELSE 4102444800 END WHERE status='LEASED';
UPDATE nodes SET version=2 WHERE node_id='b121';
UPDATE nodes SET statement=repeat('题', 4096) || 'Needle%_', dispatch_paused=1,
    depends_on='["d112"]' WHERE node_id='b122';
UPDATE nodes SET statement='NeedleOther', verified_body=repeat('body!', 8192), verified_helpers='helpers'
    WHERE node_id='b123';
INSERT INTO nodes(node_id, task_id, parent_node_id, statement, imports, status, seq)
SELECT 'd' || lpad(i::text,3,'0'), 'T',
       CASE WHEN i=1 THEN 'b001' ELSE 'd' || lpad((i-1)::text,3,'0') END,
       CASE WHEN i=112 THEN 'NeedleXY' ELSE 'Chain' END, '[]',
       CASE WHEN i=112 THEN 'OPEN' ELSE 'DECOMPOSED' END, 200+i
FROM generate_series(1,112) i;
INSERT INTO nodes(node_id, task_id, parent_node_id, statement, imports, status)
VALUES ('pruned','T','root','Needle%_', '[]','PRUNED');
INSERT INTO node_edges(task_id, parent_id, child_id)
VALUES ('T','b001','b123'), ('T','b002','d112'), ('T','b003','pruned'), ('T','root','b050');
INSERT INTO node_edges(task_id, parent_id, child_id)
SELECT 'T', 'b002', node_id FROM nodes WHERE task_id='T' AND node_id BETWEEN 'b003' AND 'b122';
INSERT INTO negative_cache(node_id, version, failure_class, strategy_fingerprint, tried_approach,
    lean_error_digest, verifiable_fact, recommended_action, model_family, compiler_fact, compiler_digest)
VALUES ('b122',1,'failed','','private','','','','','',''),
       ('b122',1,'retry','','','','','','','',''), ('b121',1,'old','','','','','','','','');
"#;

async fn legacy(host: &Host) {
    let summary = host.get("Plan", "/tasks/T?include_proofs=0", 200).await;
    assert_eq!(summary["nodes"].as_array().unwrap().len(), 236);
    assert_eq!(summary["pruned_nodes_count"], 1);
    assert!(summary.get("merged_source").is_none());
    let full = host.get("Plan", "/tasks/T?include_proofs=1", 200).await;
    assert_eq!(full["nodes"].as_array().unwrap().len(), 237);
    assert_eq!(full["merged_source"], "merged!".repeat(8192));
    assert_eq!(full["merged_manifest"], json!({"files":[]}));
    let prover = host.get("Ada", "/tasks/T", 200).await;
    assert_eq!(prover["nodes"].as_array().unwrap().len(), 237);
    assert!(prover.get("merged_source").is_none());
    assert!(prover.get("merged_manifest").is_none());
    let verified = host.get("Ada", "/tasks/T/nodes/b123", 200).await;
    assert_eq!(verified["verified_body"], "body!".repeat(8192));
    assert_eq!(verified["verified_helpers"], "helpers");
}

fn items(page: &Value) -> &[Value] {
    assert_eq!(page["task_id"], "T");
    let rows = page["items"].as_array().unwrap();
    for row in rows {
        assert!(row["statement"].as_str().unwrap().chars().count() <= 240);
        for key in [
            "imports",
            "depends_on",
            "verified_body",
            "verified_helpers",
            "glue_proof",
            "draft_checkpoint",
        ] {
            assert!(row.get(key).is_none(), "{key} sent in a list");
        }
    }
    rows
}

async fn overview(host: &Host) {
    let bootstrap = host.get("", "/web/bootstrap", 200).await;
    assert_eq!(bootstrap["task_tree_pages"], true);
    let overview = host.get("Plan", "/tasks/T/tree", 200).await;
    assert_eq!(overview["task_id"], "T");
    assert_eq!(overview["root"]["node_id"], "root");
    assert_eq!(overview["root"]["has_children"], true);
    assert_eq!(overview["pruned_nodes_count"], 1);
    assert_eq!(
        overview["counts"],
        json!({
            "ALL": 236, "OPEN": 119, "DECOMPOSED": 114, "LEASED": 1,
            "NEEDS_REPLAN": 1, "VERIFIED": 1, "FAILED_HISTORY": 1, "PAUSED": 1
        })
    );
    assert_eq!(overview["total_leaves"], 122);
    assert_eq!(overview["verified_leaves"], 1);
    assert_eq!(overview["open_nodes"], 118);
    for field in [
        "nodes",
        "merged_source",
        "merged_manifest",
        "imports",
        "frozen_statement",
        "shared_prelude",
    ] {
        assert!(overview.get(field).is_none(), "overview included {field}");
    }
    let context = host
        .get("Plan", "/tasks/T/tree?include_context=1", 200)
        .await;
    assert!(context.get("merged_source").is_none());
    assert_eq!(context["shared_prelude"], "prelude!".repeat(8192));
    assert_eq!(context["frozen_statement"], "Root statement");
    assert_eq!(context["imports"], json!(["Init"]));
    let small = host.read("/tasks/U/tree").await;
    assert_eq!(small["root"]["has_children"], false);
    assert_eq!(small["counts"]["ALL"], 1);
    let empty = host.read("/tasks/E/tree").await;
    assert_eq!(empty.get("root"), Some(&Value::Null));
    assert_eq!(empty["counts"]["ALL"], 0);
}

const BRANCH: &str = "/tasks/T/nodes?parent_node_id=root";

async fn branches(host: &Host) {
    let mut path = BRANCH.to_owned();
    let mut ids = Vec::new();
    for expected in [50, 50, 23] {
        let page = host.read(&path).await;
        let rows = items(&page);
        assert_eq!(rows.len(), expected);
        for node in rows {
            assert_eq!(node["is_shared"], false);
            assert_eq!(node["parent_node_id"], "root");
            ids.push(node["node_id"].as_str().unwrap().to_owned());
        }
        if expected == 23 {
            assert_eq!(page.get("next_cursor"), Some(&Value::Null));
        } else {
            path = format!("{BRANCH}&after={}", page["next_cursor"].as_str().unwrap());
        }
    }
    // b120 is last by seq, so ordering on node_id alone would fail.
    let expected = (1..=119).chain(121..=123).chain([120]);
    assert_eq!(
        ids,
        expected.map(|i| format!("b{i:03}")).collect::<Vec<_>>()
    );
    let page = host.read(&format!("{BRANCH}&limit=100")).await;
    let rows = items(&page);
    assert_eq!(rows.len(), 100);
    assert_eq!(rows[1]["has_children"], true);
    assert_eq!(rows[2]["has_children"], false);
    assert_eq!(rows[2]["status"], "OPEN");
    assert!(rows[2]["claimed_by"].is_null());
    assert_eq!(rows[2]["draft_lease_matches"], false);
    assert_eq!(rows[3]["draft_lease_matches"], true);
    assert_eq!(rows[3]["lease_epoch"], 8);
    assert_eq!(rows[3]["claimed_by"], "Ada");
    let leaf = host.read("/tasks/T/nodes?parent_node_id=b003").await;
    assert!(items(&leaf).is_empty());
    assert_eq!(leaf.get("next_cursor"), Some(&Value::Null));
}

async fn shared_branch(host: &Host) {
    let branch = "/tasks/T/nodes?parent_node_id=b002";
    let mut path = branch.to_owned();
    let mut expected = (3..=119)
        .chain([121, 122, 120])
        .map(|i| (format!("b{i:03}"), "root"))
        .chain([("d112".to_owned(), "d111")]);
    for size in [50, 50, 21] {
        let page = host.read(&path).await;
        assert_eq!(items(&page).len(), size);
        for node in items(&page) {
            let (id, primary_parent) = expected.next().unwrap();
            assert_eq!(node["is_shared"], true);
            assert_eq!(node["node_id"], id);
            assert_eq!(node["parent_node_id"], primary_parent);
        }
        if size == 21 {
            assert_eq!(page.get("next_cursor"), Some(&Value::Null));
        } else {
            path = format!("{branch}&after={}", page["next_cursor"].as_str().unwrap());
        }
    }
    assert_eq!(expected.next(), None);
}

async fn search_and_path(host: &Host) {
    let search = "/tasks/T/nodes?q=needle&status=OPEN&limit=1";
    let first = host.read(search).await;
    assert_eq!(items(&first).len(), 1);
    let row = &first["items"][0];
    assert_eq!(row["node_id"], "b122");
    assert_eq!(row["ancestor_ids"], json!(["root"]));
    assert_eq!(row["ancestors_truncated"], false);
    assert_eq!(row["has_failure_history"], true);
    let cursor = first["next_cursor"].as_str().unwrap();
    let second = host.read(&format!("{search}&after={cursor}")).await;
    assert_eq!(items(&second).len(), 1);
    assert_eq!(second.get("next_cursor"), Some(&Value::Null));
    let tip = &second["items"][0];
    assert_eq!(tip["node_id"], "d112");
    assert_eq!(
        tip["ancestor_ids"],
        json!(["d104", "d105", "d106", "d107", "d108", "d109", "d110", "d111"])
    );
    assert_eq!(tip["ancestors_truncated"], true);
    for filter in ["q=needle%25_", "status=PAUSED", "status=FAILED_HISTORY"] {
        let found = host.read(&format!("/tasks/T/nodes?{filter}")).await;
        assert_eq!(items(&found).len(), 1);
        assert_eq!(found["items"][0]["node_id"], "b122");
    }
    let detail = host.read("/tasks/T/nodes/b122").await;
    assert_eq!(
        detail["statement"],
        format!("{}Needle%_", "题".repeat(4096))
    );
    assert_eq!(detail["depends_on"], json!(["d112"]));
    let mut target = detail["depends_on"][0].as_str().unwrap().to_owned();
    let mut chain = Vec::new();
    for size in [50, 50, 14] {
        let path = host.read(&format!("/tasks/T/nodes/{target}/path")).await;
        let segment = items(&path);
        assert_eq!(segment.len(), size);
        chain.extend(
            segment
                .iter()
                .map(|n| n["node_id"].as_str().unwrap().to_owned()),
        );
        if size == 14 {
            assert_eq!(path.get("next_parent_id"), Some(&Value::Null));
        } else {
            target = path["next_parent_id"].as_str().unwrap().to_owned();
        }
    }
    let mut expected: Vec<_> = (1..=112).rev().map(|i| format!("d{i:03}")).collect();
    expected.extend(["b001".to_owned(), "root".to_owned()]);
    assert_eq!(chain, expected);
}

async fn boundaries(host: &Host) {
    for path in [
        "/tasks/T/tree",
        "/tasks/T/nodes?status=FAILED_HISTORY",
        "/tasks/T/nodes/b122/path",
        "/tasks/T/nodes?limit=0",
    ] {
        host.get("", path, 401).await;
        host.get("Worker", path, 403).await;
    }
    for path in [
        "/tasks/missing/tree",
        "/tasks/missing/nodes",
        "/tasks/T/nodes?parent_node_id=other",
        "/tasks/T/nodes?parent_node_id=pruned",
        "/tasks/T/nodes/other/path",
        "/tasks/T/nodes/pruned/path",
    ] {
        host.get("Ada", path, 404).await;
    }
    for path in [
        "/tasks/T/tree?include_proofs=1",
        "/tasks/T/nodes?parent_node_id=root&q=bad",
        "/tasks/T/nodes?status=PRUNED",
        "/tasks/T/nodes?limit=0",
        "/tasks/T/nodes/b122/path?limit=101",
        "/tasks/T/nodes?after=garbage",
        "/tasks/T/nodes?limit=2&limit=3",
    ] {
        host.get("Ada", path, 400).await;
    }
}

async fn cursors(host: &Host, db: &PgPoolHandle) {
    // The branch combines a secondary edge and a primary child in sequence order.
    // Moving the edge invalidates the cursor although the node itself survives.
    let mixed = "/tasks/T/nodes?parent_node_id=b001&limit=1";
    let edge = host.read(mixed).await;
    assert_eq!(items(&edge).len(), 1);
    assert_eq!(edge["items"][0]["node_id"], "b123");
    assert_eq!(edge["items"][0]["is_shared"], true);
    let next = format!("{mixed}&after={}", edge["next_cursor"].as_str().unwrap());
    let child = host.read(&next).await;
    assert_eq!(child["items"][0]["node_id"], "d001");
    assert_eq!(child.get("next_cursor"), Some(&Value::Null));
    sqlx::query(
        "UPDATE node_edges SET parent_id='b002' WHERE parent_id='b001' AND child_id='b123'",
    )
    .execute(db.pool())
    .await
    .unwrap();
    host.get("Ada", &next, 409).await;

    let query = "/tasks/T/nodes?q=chain&status=DECOMPOSED&limit=1";
    let search = host.read(query).await;
    let token = search["next_cursor"].as_str().unwrap();
    for scope in [
        "/tasks/U/nodes?q=chain&status=DECOMPOSED&limit=1",
        "/tasks/T/nodes?q=other&status=DECOMPOSED&limit=1",
        "/tasks/T/nodes?q=chain&status=PAUSED&limit=1",
        BRANCH,
    ] {
        host.get("Ada", &format!("{scope}&after={token}"), 400)
            .await;
    }
    let page = host.read(BRANCH).await;
    let after = page["next_cursor"].as_str().unwrap();
    host.get(
        "Ada",
        &format!("/tasks/T/nodes?parent_node_id=b001&after={after}"),
        400,
    )
    .await;
    let next = format!("{BRANCH}&after={after}");
    // Replanning a search anchor must not invalidate an unrelated branch cursor.
    sqlx::query("UPDATE nodes SET version=version+1 WHERE node_id='d001'")
        .execute(db.pool())
        .await
        .unwrap();
    host.get("Ada", &format!("{query}&after={token}"), 409)
        .await;
    assert_eq!(host.read(&next).await["items"][0]["node_id"], "b051");
    // The parent version changes even when the last item in page 1 survives.
    sqlx::query("UPDATE nodes SET version=version+1 WHERE node_id='root'")
        .execute(db.pool())
        .await
        .unwrap();
    host.get("Ada", &next, 409).await;
    let refreshed = host.read(BRANCH).await;
    let after = refreshed["next_cursor"].as_str().unwrap();
    sqlx::query("UPDATE nodes SET status='PRUNED' WHERE node_id='b050'")
        .execute(db.pool())
        .await
        .unwrap();
    host.get("Ada", &format!("{BRANCH}&after={after}"), 409)
        .await;
    assert_eq!(host.read(BRANCH).await["items"][49]["node_id"], "b051");
}

async fn exercise(dsn: String, schema: String, check: impl AsyncFn(&Host, &PgPoolHandle)) {
    let db = PgPoolHandle::connect_isolated(&PgPoolConfig::new(&dsn).with_schema(&schema))
        .await
        .unwrap();
    pm_data::apply_schema_migrations(
        &db,
        &pm_data::load_schema_bundle().unwrap(),
        pm_router::now_seconds(),
    )
    .await
    .unwrap();
    let host = Host::start(&dsn, &schema).await;
    check(&host, &db).await;
    db.close().await;
}

#[tokio::test]
async fn proof_tree_pages_over_http() {
    run_isolated(async |host, db| {
        sqlx::raw_sql(FIXTURE).execute(db.pool()).await.unwrap();
        legacy(host).await;
        overview(host).await;
        branches(host).await;
        shared_branch(host).await;
        search_and_path(host).await;
        boundaries(host).await;
        cursors(host, db).await;
    })
    .await;
}

async fn run_isolated(check: impl AsyncFn(&Host, &PgPoolHandle) + 'static) {
    let Ok(dsn) = env::var("PROOFMESH_DATABASE_URL") else {
        assert_ne!(env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref(), Ok("1"));
        return;
    };
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    let schema = generate_entity_id("pm_tree").unwrap();
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(admin.pool())
        .await
        .unwrap();
    let local = tokio::task::LocalSet::new();
    let result = local
        .run_until(local.spawn_local(exercise(dsn, schema.clone(), check)))
        .await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(admin.pool())
        .await
        .unwrap();
    admin.close().await;
    result.unwrap();
}

// Run the same fixture as the browser benchmark against a real Host.
// Follow cursors only on explicit test reads, comparing IDs rather than counts.
#[tokio::test]
async fn large_proof_tree_over_http() {
    run_isolated(async |host, db| {
        sqlx::raw_sql(include_str!("fixtures/proof-tree-1351.sql"))
            .execute(db.pool())
            .await
            .unwrap();
        let overview = host.read("/tasks/T-1351/tree").await;
        assert_eq!(overview["counts"]["ALL"], 8723);
        assert_eq!(overview["counts"]["OPEN"], 155);
        assert_eq!(overview["total_leaves"], 8462);
        assert_eq!(overview["verified_leaves"], 8306);
        assert_eq!(overview["open_nodes"], 154);
        assert_eq!(overview["root"]["node_id"], "root");
        assert!(overview.get("nodes").is_none());
        assert!(overview.get("merged_source").is_none());

        let root = collect_pages(host, "parent_node_id=root", &[50, 50, 40]).await;
        assert_eq!(
            root,
            (1..=140).map(|i| format!("b{i:03}")).collect::<Vec<_>>()
        );
        let open = collect_pages(host, "status=OPEN", &[50, 50, 50, 5]).await;
        let expected = (8307..=8462)
            .filter(|i| *i != 8460)
            .map(|i| format!("leaf{i:04}"));
        assert_eq!(open, expected.collect::<Vec<_>>());
        let shared = collect_pages(host, "parent_node_id=b002", &[50, 50, 31]).await;
        assert_eq!(shared.last().unwrap(), "leaf8461");
        let found = collect_pages(host, "q=deepneedle1351&status=OPEN", &[1]).await;
        assert_eq!(found, ["leaf8462"]);

        let mut next = json!("leaf8462");
        let mut ids = Vec::new();
        for size in [50, 50, 23] {
            let id = next.as_str().unwrap();
            let page = host.read(&format!("/tasks/T-1351/nodes/{id}/path")).await;
            let rows = page["items"].as_array().unwrap();
            assert_eq!(rows.len(), size);
            ids.extend(
                rows.iter()
                    .map(|r| r["node_id"].as_str().unwrap().to_owned()),
            );
            next = page["next_parent_id"].clone();
        }
        assert!(next.is_null());
        let chain = (1..=120).rev().map(|i| format!("d{i}"));
        let expected = ["leaf8462".to_owned()]
            .into_iter()
            .chain(chain)
            .chain(["b140".to_owned(), "root".to_owned()]);
        assert_eq!(ids, expected.collect::<Vec<_>>());
    })
    .await;
}

async fn collect_pages(host: &Host, scope: &str, sizes: &[usize]) -> Vec<String> {
    let base = format!("/tasks/T-1351/nodes?{scope}");
    let mut url = base.clone();
    let mut ids = Vec::new();
    for (i, size) in sizes.iter().enumerate() {
        let page = host.read(&url).await;
        let rows = page["items"].as_array().unwrap();
        assert_eq!(rows.len(), *size);
        assert!(!page.to_string().contains("SYNTHETIC-DETAIL-ONLY"));
        ids.extend(
            rows.iter()
                .map(|r| r["node_id"].as_str().unwrap().to_owned()),
        );
        if i + 1 == sizes.len() {
            assert_eq!(page.get("next_cursor"), Some(&Value::Null));
        } else {
            url = format!("{base}&after={}", page["next_cursor"].as_str().unwrap());
        }
    }
    ids
}
