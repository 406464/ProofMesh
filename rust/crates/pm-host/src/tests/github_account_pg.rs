use super::{
    build_host_router, spawn,
    worker_http::{migrated_pool, with_schema},
    HostConfig,
};
use pm_data::PgPoolConfig;
use pm_service::auth::sha256_bearer;
use reqwest::{Client, RequestBuilder, Url};
use serde_json::{json, Value};

async fn expect(r: RequestBuilder, status: u16) -> Value {
    let r = r.send().await.unwrap();
    let actual = r.status();
    let text = r.text().await.unwrap();
    assert_eq!(actual, status, "{text}");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn github_account_pg16() {
    with_schema(check).await;
}

async fn check(mut config: HostConfig, fixture: PgPoolConfig) {
    use pm_router::RouteGroup::*;
    let pool = migrated_pool(fixture).await;
    config.github_login = true;
    config.routes.extend([ProverAgents, AdminControl]);
    let origin = "https://host.test";
    config.github_origin = Some(origin.into());
    config.github_client_id = Some("fixture".into());
    config.github_client_secret = Some("fixture".into());
    let url = spawn(build_host_router(&config).await.unwrap()).await;
    let web = format!("pm_web_{}", "w".repeat(43));
    let admin = format!("pm_web_{}", "a".repeat(43));
    let cookie = format!("__Host-proofmesh_session={web}");
    for (uid, t) in [(1_i64, web.as_str()), (2, admin.as_str())] {
        sqlx::query("INSERT INTO github_sessions VALUES($1,$2,'octo',$3)")
            .bind(sha256_bearer(t))
            .bind(uid)
            .bind(pm_router::now_seconds() + 600.)
            .execute(pool.pool())
            .await
            .unwrap();
    }
    sqlx::query(
        r#"INSERT INTO github_members(github_id,login,member_id,roles,joined_at)
        VALUES(1,'octo','Ada','["member"]',1),(2,'admin','Admin','["admin"]',1)"#,
    )
    .execute(pool.pool())
    .await
    .unwrap();

    let base = Url::parse(&url).unwrap();
    assert_eq!(base.host_str(), Some("127.0.0.1"));
    let endpoint = |path: &str| {
        let mut target = base.clone();
        target.set_path(path);
        target
    };
    let c = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let post = |path: &str, v: Value| {
        c.post(endpoint(path))
            .header("content-type", "application/json")
            .body(v.to_string())
    };
    let profile = |token: &str| post("/auth/github/account", json!({})).bearer_auth(token);

    let read = expect(profile(&web), 200).await;
    assert_eq!(read["login"], "octo");
    assert_eq!(read["member_id"], "Ada");
    assert_eq!(read["roles"], json!(["member"]));
    assert_eq!(read["github_id"], 1);

    // Cookie-backed PAT issuance requires same-origin, while pure Bearer does not.
    let create_pat = |token: &str| post("/api/me/tokens", json!({})).bearer_auth(token);
    let created = expect(create_pat(&web), 201).await;
    assert_eq!(created["member_id"], "Ada");
    assert_eq!(created["role"], "member");
    let pat = created["token"].as_str().unwrap().to_string();
    assert!(pat.starts_with("pmt_"));

    let agents = |token: &str| c.get(endpoint("/api/me/agents")).bearer_auth(token);
    expect(agents(&pat), 200).await;
    let attach = |token: &str| post("/api/me/agents/attach", json!({"slot":1})).bearer_auth(token);
    expect(attach(&pat), 201).await;

    // A member cannot manage accounts; an admin can change the three-role model.
    expect(
        post(
            "/api/admin/github",
            json!({"action":"roles","github_id":1,"role":"maintainer"}),
        )
        .bearer_auth(&web),
        403,
    )
    .await;
    let manage = |v: Value| post("/api/admin/github", v).bearer_auth(&admin);
    let view = expect(manage(json!({})), 200).await;
    assert_eq!(view["members"].as_array().unwrap().len(), 3);
    assert!(view["audit"].is_array());
    expect(
        manage(json!({"action":"roles","github_id":1,"role":"maintainer"})),
        200,
    )
    .await;
    // The pre-change PAT carries a stale role and fails closed; the session can
    // mint a fresh maintainer PAT.
    expect(agents(&pat), 401).await;
    let fresh = expect(create_pat(&web), 201).await;
    assert_eq!(fresh["role"], "maintainer");
    let fresh_pat = fresh["token"].as_str().unwrap().to_string();
    expect(agents(&fresh_pat), 200).await;

    // Removing the member tombstones it, deletes sessions/PATs and returns 401.
    expect(manage(json!({"action":"remove","github_id":1})), 200).await;
    expect(agents(&fresh_pat), 401).await;
    expect(
        c.get(endpoint("/auth/github/session"))
            .header("cookie", &cookie),
        200,
    )
    .await;
    expect(
        post("/api/me/tokens", json!({}))
            .header("cookie", &cookie)
            .header("origin", origin),
        401,
    )
    .await;

    // A PAT can revoke itself; it then stops authenticating.
    let admin_pat = expect(create_pat(&admin), 201).await;
    let admin_pat_token = admin_pat["token"].as_str().unwrap().to_string();
    let admin_pat_id = admin_pat["token_id"].as_str().unwrap();
    expect(
        c.get(endpoint("/api/me/tokens"))
            .bearer_auth(&admin_pat_token),
        200,
    )
    .await;
    expect(
        post(&format!("/api/me/tokens/{admin_pat_id}/revoke"), json!({}))
            .bearer_auth(&admin_pat_token),
        200,
    )
    .await;
    expect(agents(&admin_pat_token), 401).await;
}
