use super::{expect, json, Fixture, Value};

const MINE: &str = "/api/me/feedback";
const ADMIN: &str = "/api/admin/feedback";

#[tokio::test]
async fn personal_feedback_is_bounded_and_member_scoped_pg16() {
    super::with_schema(|config, db| async move {
        let f = Fixture::new(config, db).await;
        // One timestamp across the page boundary exercises the ID tie-break.
        sqlx::query(
            "INSERT INTO member_feedback_tickets
                (ticket_id,member_id,category,status,title,body,created_at,updated_at)
             SELECT 'ticket-' || n, 'Octo','general','resolved','question','text',1,1
             FROM generate_series(100,151) n",
        )
        .execute(f.pool.pool())
        .await
        .unwrap();
        expect(f.post(MINE, &f.admin, general(1)), 201).await;
        let first = expect(f.get(MINE, &f.web), 200).await;
        assert_eq!(first["tickets"].as_array().unwrap().len(), 50);
        assert_eq!(first["tickets"][0]["ticket_id"], "ticket-100");
        assert_eq!(first["tickets"][49]["ticket_id"], "ticket-149");
        assert_eq!(first["total"], 52);
        assert_eq!(first["limit"], 50);
        assert_eq!(first["offset"], 0);
        let tail = expect(f.get(&format!("{MINE}?offset=50&limit=3"), &f.web), 200).await;
        assert_eq!(tail["tickets"].as_array().unwrap().len(), 2);
        assert_eq!(tail["tickets"][0]["ticket_id"], "ticket-150");
        assert_eq!(tail["tickets"][1]["ticket_id"], "ticket-151");
        assert_eq!(tail["limit"], 3);
        assert_eq!(tail["offset"], 50);
        let past = expect(f.get(&format!("{MINE}?offset=52"), &f.web), 200).await;
        assert_eq!(past["tickets"], json!([]));
        assert_eq!(past["total"], 52);
        let other = expect(f.get(MINE, &f.admin), 200).await;
        assert_eq!(other["total"], 1);
        assert_eq!(other["tickets"][0]["member_id"], "Admin");
        for bad in [
            "limit=0",
            "limit=101",
            "offset=-1",
            "limit=x",
            "limit=2&limit=3",
            "member_id=Admin",
        ] {
            expect(f.get(&format!("{MINE}?{bad}"), &f.web), 400).await;
        }
        f.pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn static_tokens_do_not_advertise_planner_accounts_pg16() {
    use pm_router::RouteGroup::{AdminControl, ProverAgents, Runtime};
    super::with_schema(|mut config, db| async move {
        let pool = super::migrated_pool(db).await;
        assert!(!config.github_login);
        config.routes.extend([Runtime, ProverAgents, AdminControl]);
        let url = super::spawn(crate::wiring::build_host_router(&config).await.unwrap()).await;
        let client = super::Client::builder().no_proxy().build().unwrap();
        for path in ["/api/runtime", "/api/web/bootstrap"] {
            let metadata = expect(client.get(format!("{url}{path}")), 200).await;
            let caps = metadata["capabilities"].as_array().unwrap();
            assert!(!caps.contains(&json!("planner_flow")));
            assert!(!caps.contains(&json!("planner_flow_admin")));
            if path == "/api/web/bootstrap" {
                assert_eq!(metadata["planner_flow"], false);
            }
        }
        pool.close().await;
    })
    .await;
}

pub(super) async fn check(f: &Fixture) {
    for (field, text) in [("title", "multi\nline"), ("body", "body\u{202e}text")] {
        let mut invalid = general(0);
        invalid[field] = json!(text);
        expect(f.post(MINE, &f.web, invalid), 400).await;
    }
    // Feedback is available to ordinary members, even before a Planner application.
    let request = json!({
        "category": "quota_increase",
        "title": "More tasks",
        "body": "Request a larger hourly budget",
        "requested_hourly_limit": 10
    });
    let submitted = expect(f.post(MINE, &f.web, request), 201).await;
    let ticket = &submitted["ticket"];
    let id = ticket["ticket_id"].as_str().unwrap();
    assert_eq!(ticket["status"], "pending");
    assert_eq!(ticket["requested_hourly_limit"], 10);
    assert_eq!(ticket.get("handled_at"), Some(&Value::Null));
    check_limits(f).await;

    let mine = expect(f.get(MINE, &f.web), 200).await;
    assert_eq!(mine["tickets"].as_array().unwrap().len(), 10);
    let other = expect(f.get(MINE, &f.admin), 200).await;
    assert_eq!(other["tickets"], json!([]));
    expect(f.get(ADMIN, &f.web), 403).await;
    let page = expect(
        f.get(
            &format!("{ADMIN}?member_id=octo&category=quota_increase&status=pending&limit=1"),
            &f.admin,
        ),
        200,
    )
    .await;
    assert_eq!(page["total"], 1);
    assert_eq!(page["tickets"][0]["ticket_id"], id);
    let resolve = format!("{ADMIN}/{id}/resolve");
    expect(f.post(&resolve, &f.web, grant(7)), 403).await;
    let mut rejected = grant(7);
    rejected["status"] = json!("rejected");
    expect(f.post(&resolve, &f.admin, rejected), 400).await;
    check_rollback(f, &resolve).await;

    let approved = expect(f.post(&resolve, &f.admin, grant(7)), 200).await;
    assert_eq!(approved["ticket"]["granted_hourly_limit"], 7);
    expect(f.post(&resolve, &f.admin, grant(6)), 409).await;
    let status = expect(f.get("/api/me/planner/status", &f.web), 200).await;
    assert_eq!(status["hourly_task_limit"], 7);
    assert_eq!(status["is_planner"], false);
    let after = expect(f.get(MINE, &f.web), 200).await;
    let row = after["tickets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["ticket_id"] == id)
        .unwrap();
    assert_eq!(row["status"], "approved");
    assert_eq!(row["admin_reply"], "Granted");
    assert_eq!(row["granted_hourly_limit"], 7);
    assert!(row["handled_at"].as_i64().is_some());
    // Resolving one pending ticket frees exactly one slot.
    expect(f.post(MINE, &f.web, general(11)), 201).await;
    let full = expect(f.post(MINE, &f.web, general(12)), 429).await;
    assert_eq!(full["error"], "FEEDBACK_RATE_LIMITED");
}

fn general(n: u8) -> Value {
    json!({"category":"general", "title":format!("Question {n}"), "body":"Please advise."})
}

fn grant(limit: u32) -> Value {
    json!({"status":"approved", "admin_reply":"Granted", "grant_hourly_limit":limit})
}

async fn check_limits(f: &Fixture) {
    // One request already exists. Race for slot 5 this hour and slot 10 pending.
    for n in 2..=4 {
        expect(f.post(MINE, &f.web, general(n)), 201).await;
    }
    race_last_slot(f, 5).await;
    age_all(f).await;
    for n in 7..=10 {
        expect(f.post(MINE, &f.web, general(n)), 201).await;
    }
    // Neither contender can hit the hourly limit now.
    age_all(f).await;
    race_last_slot(f, 13).await;
}

async fn age_all(f: &Fixture) {
    sqlx::query("UPDATE member_feedback_tickets SET created_at = created_at - 7200")
        .execute(f.pool.pool())
        .await
        .unwrap();
}

async fn race_last_slot(f: &Fixture, n: u8) {
    let (a, b) = tokio::join!(
        f.post(MINE, &f.web, general(n)).send(),
        f.post(MINE, &f.web, general(n + 1)).send()
    );
    let mut statuses = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 429]);
}

async fn check_rollback(f: &Fixture, resolve: &str) {
    // Fail each write in turn. Whichever write runs second must roll back the first.
    for ddl in [
        "ALTER TABLE member_planner_profiles ADD CHECK (hourly_task_limit <> 8)",
        "ALTER TABLE member_feedback_tickets ADD CHECK (granted_hourly_limit <> 9)",
    ] {
        sqlx::query(ddl).execute(f.pool.pool()).await.unwrap();
    }
    for limit in [8, 9] {
        expect(f.post(resolve, &f.admin, grant(limit)), 500).await;
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM member_feedback_tickets
             WHERE status = 'pending' AND granted_hourly_limit IS NULL AND handled_at IS NULL",
        )
        .fetch_one(f.pool.pool())
        .await
        .unwrap();
        assert_eq!(pending, 10);
        let status = expect(f.get("/api/me/planner/status", &f.web), 200).await;
        assert_eq!(status["hourly_task_limit"], 2);
    }
}
