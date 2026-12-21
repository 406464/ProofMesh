use super::{truncate, Failure, Result, EXIT_API};
use reqwest::{redirect::Policy, Client, Method};
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};

pub(super) async fn request(
    client: &Client,
    method: &Method,
    url: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> Result<(u16, String)> {
    let mut req = client.request(method.clone(), url);
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    if let Some(body) = body {
        req = req.json(body);
    }
    let response = req
        .send()
        .await
        .map_err(|error| Failure::new(EXIT_API, format!("{method} {url} 请求失败：{error}")))?;
    let status = response.status().as_u16();
    let text = response
        .text()
        .await
        .map_err(|error| Failure::new(EXIT_API, format!("{method} {url} 读取响应失败：{error}")))?;
    Ok((status, text))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn call(
    client: &Client,
    base: &str,
    tokens: &BTreeMap<String, String>,
    actor: &str,
    method: Method,
    path: &str,
    body: Option<&Value>,
    expect: u16,
) -> Result<Value> {
    let token = tokens
        .get(actor)
        .ok_or_else(|| Failure::new(EXIT_API, format!("未知 actor：{actor}")))?;
    let url = format!("{base}{path}");
    let (status, text) = request(client, &method, &url, Some(token), body).await?;
    if status != expect {
        return Err(Failure::new(
            EXIT_API,
            format!(
                "{actor} {method} {url} 返回 HTTP {status}（期望 {expect}）：{}",
                truncate(&text, 600)
            ),
        ));
    }
    serde_json::from_str(&text).map_err(|error| {
        Failure::new(
            EXIT_API,
            format!(
                "{actor} {method} {url} 响应不是 JSON：{error}：{}",
                truncate(&text, 200)
            ),
        )
    })
}

fn short_client(timeout_secs: f64) -> Option<Client> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs_f64(timeout_secs.max(0.2)))
        .build()
        .ok()
}

/// Anonymous `/api/health` probe. A ProofMesh Host answers 401 with the
/// `bearer token required` error and nothing is leaked to unrelated services.
async fn is_proofmesh_health(client: &Client, port: u16) -> bool {
    let url = format!("http://127.0.0.1:{port}/api/health");
    match client.get(&url).send().await {
        Ok(response) if response.status().as_u16() == 401 => response
            .text()
            .await
            .map(|body| body.contains("bearer token required"))
            .unwrap_or(false),
        _ => false,
    }
}

/// Readiness probe used before declaring a freshly spawned Host ready: first
/// confirm the anonymous `/api/health` 401 contract, then confirm the per-run
/// random Plan token is accepted (200). A token is never sent to a service
/// that did not answer like a ProofMesh Host first.
pub(super) async fn probe_host_ready(port: u16, plan_token: &str) -> bool {
    let Some(client) = short_client(2.0) else {
        return false;
    };
    if !is_proofmesh_health(&client, port).await {
        return false;
    }
    match client
        .get(format!("http://127.0.0.1:{port}/api/health"))
        .bearer_auth(plan_token)
        .send()
        .await
    {
        Ok(response) => response.status().as_u16() == 200,
        Err(_) => false,
    }
}

pub(super) async fn probe_owned_host(port: u16, token: &str, timeout_secs: f64) -> bool {
    let Some(client) = short_client(timeout_secs) else {
        return false;
    };
    if !is_proofmesh_health(&client, port).await {
        return false;
    }
    match client
        .get(format!("http://127.0.0.1:{port}/api/v4/projects?limit=1"))
        .bearer_auth(token)
        .send()
        .await
    {
        Ok(response) => response.status().as_u16() == 200,
        Err(_) => false,
    }
}
