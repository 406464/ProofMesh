#[tokio::test]
async fn canonical_origins() {
    let Some((_pool, repo, cleanup)) = fixture().await else {
        return;
    };
    let valid = |origin: &str| {
        GitHubWebService::new(
            repo.clone(),
            Arc::new(MockGitHubWebApi),
            "app",
            "fixture",
            origin,
        )
        .is_ok()
    };
    for origin in [
        "https://host.test/",
        "http://localhost:8080",
        "http://127.0.0.1",
        "http://[::1]",
    ] {
        assert!(valid(origin));
    }
    for origin in [
        "",
        "http://host.test",
        "https://user@host.test",
        "https://host.test/path",
        "https://host.test?query",
        "https://host.test#fragment",
        "http://localhost.evil",
    ] {
        assert!(!valid(origin));
    }
    cleanup.finish().await;
}

#[tokio::test]
async fn pkce_expiry_and_current_membership() {
    let Some((pool, repo, cleanup)) = fixture().await else {
        return;
    };
    let flow = GitHubWebService::new(
        repo,
        Arc::new(MockGitHubWebApi),
        "app",
        "fixture",
        "https://host.test",
    )
    .unwrap()
    .with_open_registration(true);
    let (expired, _) = flow.start("/", 0.).await.unwrap();
    assert!(matches!(
        flow.finish(&expired, &expired, "code", 600.).await,
        Err(DomainError::Forbidden(_))
    ));
    let (failed, _) = flow.start("/", 600.).await.unwrap();
    assert!(matches!(
        flow.finish(&failed, &failed, "fail", 601.).await,
        Err(DomainError::ServiceUnavailable(_))
    ));
    assert!(matches!(
        flow.finish(&failed, &failed, "fail", 602.).await,
        Err(DomainError::Forbidden(_))
    ));
    let next = "/oauth/authorize?state=a%26b&redirect_uri=https%3A%2F%2Fexample.org";
    let (nonce, url) = flow.start(next, 700.).await.unwrap();
    let params = Url::parse(&url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect::<HashMap<_, _>>();
    assert_eq!(params["state"], nonce);
    assert!(!params.contains_key("next") && !params.contains_key("client_secret"));
    let (token, path) = flow
        .finish(&nonce, &nonce, &params["code_challenge"], 701.)
        .await
        .unwrap();
    assert_eq!(path, next);
    assert_eq!(
        flow.session(&token, 702.).await.unwrap(),
        Some(("octo".into(), true))
    );
    assert_eq!(flow.session(&token, 701. + 28800.).await.unwrap(), None);
    sqlx::query("UPDATE github_members SET roles = '[]' WHERE github_id = 42")
        .execute(pool.pool())
        .await
        .unwrap();
    assert_eq!(flow.session(&token, 703.).await.unwrap(), None);
    cleanup.finish().await;
}

#[tokio::test]
async fn stale_callback_leaves_latest_login_valid_and_relogin_keeps_one_member() {
    let Some((pool, repo, cleanup)) = fixture().await else {
        return;
    };
    let flow = flow_for(repo, 42, "octo", vec![]);
    let challenge = |url: &str| {
        Url::parse(url)
            .unwrap()
            .query_pairs()
            .find_map(|(k, v)| (k == "code_challenge").then(|| v.into_owned()))
            .unwrap()
    };
    let next = "/projects";
    let (first, first_url) = flow.start("/", 1000.).await.unwrap();
    let (latest, latest_url) = flow.start(next, 1001.).await.unwrap();
    let first_code = challenge(&first_url);
    let latest_code = challenge(&latest_url);
    assert!(first != latest);
    assert!(first_code != latest_code);

    // An older tab returns after the newer login has replaced the browser cookie.
    assert!(matches!(
        flow.finish(&first, &latest, &first_code, 1002.).await,
        Err(DomainError::Forbidden(_))
    ));
    assert_eq!(member_count(&pool).await, 0);

    // The latest attempt is still valid at age 599 seconds.
    let (token, path) = flow
        .finish(&latest, &latest, &latest_code, 1600.)
        .await
        .unwrap();
    assert_eq!(path, next);
    assert_eq!(
        flow.session(&token, 1601.).await.unwrap(),
        Some(("octo".into(), true))
    );
    let member = fetch_member(&pool, 42).await.unwrap();
    let fresh_token = complete_login(&flow, 1601.).await;
    assert!(token != fresh_token);
    assert_eq!(
        flow.session(&fresh_token, 1603.).await.unwrap(),
        Some(("octo".into(), true))
    );
    assert_eq!(member_count(&pool).await, 1);
    assert_eq!(fetch_member(&pool, 42).await.unwrap(), member);
    cleanup.finish().await;
}
