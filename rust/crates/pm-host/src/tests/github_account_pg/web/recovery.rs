use super::super::{
    build_host_router_with_github, migrated_pool, spawn, with_schema, HostConfig, PgPoolConfig,
};
use super::{expect, extract_cookie, TestGitHubApi};
use pm_service::account::{GitHubAccountService, StartedGitHubFlow};
use reqwest::{Client, Response, Url};
use serde_json::json;
use std::sync::Arc;

const START: &str = "/auth/github/start";
const STATE: &str = "__Host-proofmesh_state";
const CANCELLED: &str = "未完成 GitHub 授权";
const EXPIRED_OR_USED: &str = "这次登录已过期或已使用";

async fn start(client: &Client, url: String) -> StartedGitHubFlow {
    let response = client
        .get(url)
        .header("accept", "text/html")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 302);
    let location = Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
    let param = |name: &str| {
        location
            .query_pairs()
            .find(|(k, _)| k == name)
            .unwrap()
            .1
            .into_owned()
    };
    let state = extract_cookie(response.headers(), STATE);
    assert!(state == param("state"));
    assert_eq!(param("code_challenge_method"), "S256");
    StartedGitHubFlow {
        state,
        code_challenge: param("code_challenge"),
    }
}

async fn rejected(response: Response, flow: &StartedGitHubFlow, expected_title: &str) -> String {
    assert_eq!(response.status(), 403);
    let headers = response.headers();
    assert!(headers["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/html"));
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert!(!headers.contains_key("set-cookie"));
    let page = response.text().await.unwrap();
    assert!(page.contains(&format!("<h1>{expected_title}</h1>")));
    if expected_title == CANCELLED {
        assert!(page.contains("确认授权") && !page.contains("10 分钟"));
    } else {
        assert!(page.contains("10 分钟") && page.contains("无需再次注册"));
    }
    assert!(!page.contains(&flow.state) && !page.contains(&flow.code_challenge));
    let (before, _) = page.split_once(">重新登录</a>").unwrap();
    let (_, anchor) = before.rsplit_once("<a ").unwrap();
    let (_, target) = anchor.split_once("href=\"").unwrap();
    let (retry, _) = target.split_once('"').unwrap();
    assert_eq!(retry, START);
    retry.to_owned()
}

#[tokio::test]
async fn github_login_recovery_pg16() {
    with_schema(check_recovery).await;
}

async fn check_recovery(mut config: HostConfig, fixture: PgPoolConfig) {
    let pool = migrated_pool(fixture).await;
    config.github_login = true;
    config.open_registration = true;
    config.github_origin = Some("https://host.test".into());
    config.github_client_id = Some("fixture".into());
    config.github_client_secret = Some("fixture".into());
    let api = Arc::new(TestGitHubApi {
        id: 17,
        login: "newcomer".into(),
    });
    let base = spawn(build_host_router_with_github(&config, api).await.unwrap()).await;
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let callback = |flow: &StartedGitHubFlow| {
        client
            .get(format!("{base}/auth/github/callback"))
            .query(&[("state", &flow.state), ("code", &flow.code_challenge)])
            .header("accept", "text/html")
    };
    let with_cookie = |flow: &StartedGitHubFlow| {
        callback(flow).header("cookie", format!("{STATE}={}", flow.state))
    };
    let counts = || {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT (SELECT count(*) FROM github_members), (SELECT count(*) FROM github_sessions)",
        )
        .fetch_one(pool.pool())
    };

    let cancelled = start(&client, format!("{base}{START}")).await;
    let denial = client
        .get(format!("{base}/auth/github/callback"))
        .query(&[
            ("state", cancelled.state.as_str()),
            ("error", "access_denied"),
        ])
        .header("cookie", format!("{STATE}={}", cancelled.state))
        .header("accept", "text/html")
        .send()
        .await
        .unwrap();
    rejected(denial, &cancelled, CANCELLED).await;

    // Missing browser cookie and expired server record are independent failure paths.
    let first = start(&client, format!("{base}{START}?next=/projects")).await;
    let retry = rejected(
        callback(&first).send().await.unwrap(),
        &first,
        "无法确认这次登录",
    )
    .await;
    let expired = GitHubAccountService::new(pm_data::PgRepositories::new(pool.clone()))
        .begin_oauth_flow("/", pm_router::now_seconds() - 601.)
        .await
        .unwrap();
    rejected(
        with_cookie(&expired).send().await.unwrap(),
        &expired,
        EXPIRED_OR_USED,
    )
    .await;
    assert_eq!(counts().await.unwrap(), (0, 0));

    let fresh = start(&client, format!("{base}{retry}")).await;
    assert!(fresh.state != first.state && fresh.code_challenge != first.code_challenge);
    let success = with_cookie(&fresh).send().await.unwrap();
    assert_eq!(success.status(), 302);
    assert_eq!(
        success.headers()["location"],
        "/auth/github/account#welcome"
    );
    let session = extract_cookie(success.headers(), "__Host-proofmesh_session");
    rejected(
        with_cookie(&fresh).send().await.unwrap(),
        &fresh,
        EXPIRED_OR_USED,
    )
    .await;
    assert_eq!(counts().await.unwrap(), (1, 1));
    let account = expect(
        client
            .post(format!("{base}/auth/github/account"))
            .header("content-type", "application/json")
            .header("origin", "https://host.test")
            .header("cookie", format!("__Host-proofmesh_session={session}"))
            .body("{}"),
        200,
    )
    .await;
    assert_eq!(account["member_id"], "newcomer");
    assert_eq!(account["tier"], "member");
    assert_eq!(account["roles"], json!(["draft_verifier", "prover"]));
    assert_eq!(account["devices"], json!([]));
}

#[tokio::test]
async fn github_upstream_outage_recovers_without_restarting_or_reusing_codes() {
    with_schema(check_outage).await;
}

async fn check_outage(mut config: HostConfig, fixture: PgPoolConfig) {
    use super::{DeviceGrant, GitHubApiError, GitHubProfile, GitHubWebApi};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Upstream {
        unavailable: AtomicBool,
        healthy: TestGitHubApi,
    }

    #[async_trait::async_trait]
    impl GitHubWebApi for Upstream {
        async fn device_code(&self) -> Result<DeviceGrant, GitHubApiError> {
            if self.unavailable.load(Ordering::SeqCst) {
                return Err(GitHubApiError::Unavailable);
            }
            self.healthy.device_code().await
        }

        async fn identify(
            &self,
            secret: &str,
            callback: &str,
            code: &str,
            verifier: &str,
        ) -> Result<GitHubProfile, GitHubApiError> {
            if self.unavailable.load(Ordering::SeqCst) {
                return Err(GitHubApiError::Unavailable);
            }
            self.healthy
                .identify(secret, callback, code, verifier)
                .await
        }
    }

    let pool = migrated_pool(fixture).await;
    config.github_login = true;
    config.open_registration = true;
    config.github_origin = Some("https://host.test".into());
    config.github_client_id = Some("fixture".into());
    config.github_client_secret = Some("fixture".into());
    config.routes.insert(pm_router::RouteGroup::Runtime);
    let upstream = Arc::new(Upstream {
        unavailable: AtomicBool::new(true),
        healthy: TestGitHubApi {
            id: 1472,
            login: "newcomer".into(),
        },
    });
    let base = spawn(
        build_host_router_with_github(&config, upstream.clone())
            .await
            .unwrap(),
    )
    .await;
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let device = || {
        client
            .post(format!("{base}/auth/github/device/start"))
            .json(&json!({"roles":["prover"]}))
    };
    let callback = |flow: &StartedGitHubFlow| {
        client
            .get(format!("{base}/auth/github/callback"))
            .query(&[("state", &flow.state), ("code", &flow.code_challenge)])
            .header("cookie", format!("{STATE}={}", flow.state))
            .header("accept", "application/json")
    };
    let counts = || {
        sqlx::query_as::<_, (i64, i64, i64)>(
            "SELECT (SELECT count(*) FROM github_members), (SELECT count(*) FROM github_sessions),
                (SELECT count(*) FROM github_device_flows)",
        )
        .fetch_one(pool.pool())
    };

    // A local bootstrap flag and a 302 do not exercise the upstream exchange.
    assert_eq!(
        expect(client.get(format!("{base}/api/web/bootstrap")), 200).await["github_enabled"],
        true
    );
    let failed = start(&client, format!("{base}{START}")).await;
    for request in [device(), callback(&failed)] {
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), 503);
        assert!(!response.headers().contains_key("set-cookie"));
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap(),
            json!({"error":"GitHub login unavailable"})
        );
    }
    assert_eq!(counts().await.unwrap(), (0, 0, 0));

    upstream.unavailable.store(false, Ordering::SeqCst);
    expect(callback(&failed), 403).await;
    let grant = expect(device(), 200).await;
    assert_eq!(grant["user_code"], "ABCD-1234");
    assert_ne!(grant["device_code"], "private-upstream");
    let fresh = start(&client, format!("{base}{START}")).await;
    let accepted = callback(&fresh).send().await.unwrap();
    assert_eq!(accepted.status(), 302);
    assert!(accepted.headers().contains_key("set-cookie"));
    assert_eq!(counts().await.unwrap(), (1, 1, 1));
}
