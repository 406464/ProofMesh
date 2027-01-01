use pm_data::{DataError, PointsRepository};
use pm_domain::DomainError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const SCORING_MODE_KEY: &str = "scoring_mode";

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PublicPointsHighlight {
    badge: String,
    title: String,
    summary: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PublicPointsMember {
    member: String,
    total_score: f64,
    impact_score: f64,
    effort_score: f64,
    solve_score: f64,
    compute_score: f64,
    verified_leaves: u64,
    accepted_decompositions: u64,
    share_pct: f64,
    online: bool,
    models: Vec<String>,
    harnesses: Vec<String>,
    verified_lines: u64,
    verify_calls: u64,
    compile_seconds: f64,
    self_reported_input_tokens: u64,
    self_reported_output_tokens: u64,
    assisted_handoffs: u64,
    useful_replan_triggers: u64,
    sessions: u64,
    active_minutes: f64,
    active_seconds: f64,
    research_events: u64,
    research_self_reported_tokens: u64,
    self_reported_tokens: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PublicPointsLeaderboard {
    tasks_total: u64,
    tasks_merged: u64,
    members: Vec<PublicPointsMember>,
    models: Vec<String>,
    harnesses: Vec<String>,
    scoring_formula: String,
    leaderboard_markdown: String,
    scoring_source: String,
    reward_highlights: Vec<PublicPointsHighlight>,
}

fn points_member_markdown(rows: &[PublicPointsMember]) -> String {
    let mut lines = vec!["### ProofMesh leaderboard".to_string(), String::new()];
    for row in rows {
        lines.push(format!(
            "    {} | {:.2} pts ({:.1}%) | {} leaves, {} decompositions, {} handoffs, {} replan triggers | {} exploration events ({} exploration tokens) | {:.2} active min [SERVER-MEASURED] | {} tokens [SELF-REPORTED]",
            row.member.split_whitespace().collect::<Vec<_>>().join(" "),
            row.total_score,
            row.share_pct,
            row.verified_leaves,
            row.accepted_decompositions,
            row.assisted_handoffs,
            row.useful_replan_triggers,
            row.research_events,
            row.research_self_reported_tokens,
            row.active_minutes,
            row.self_reported_tokens,
        ));
    }
    if rows.is_empty() {
        lines.push("No contributions yet.".to_string());
    }
    lines.join("\n")
}

/// Decode only the public Points leaderboard contract and rebuild its
/// Markdown from the sanitized member rows.
pub fn sanitize_leaderboard(value: Value) -> Option<Value> {
    let mut board: PublicPointsLeaderboard = serde_json::from_value(value).ok()?;
    board.leaderboard_markdown = points_member_markdown(&board.members);
    serde_json::to_value(board).ok()
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScoringMode {
    #[default]
    Legacy,
    Microservice,
}

impl ScoringMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::Microservice => "microservice",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ScoringSetting {
    pub value: ScoringMode,
    pub startup: ScoringMode,
    pub overridden: bool,
    pub version: i64,
}

pub struct PointsRuntime {
    repo: Arc<dyn PointsRepository>,
    startup: ScoringMode,
    client: Option<PointsServiceClient>,
    pmev_token: Option<String>,
}

impl std::fmt::Debug for PointsRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PointsRuntime")
            .field("startup", &self.startup)
            .field("configured", &self.configured())
            .finish_non_exhaustive()
    }
}

impl PointsRuntime {
    pub fn new(
        repo: Arc<dyn PointsRepository>,
        startup: ScoringMode,
        client: Option<PointsServiceClient>,
    ) -> Self {
        Self {
            repo,
            startup,
            client,
            pmev_token: None,
        }
    }

    pub fn with_pmev_token(mut self, token: Option<String>) -> Self {
        self.pmev_token = token.filter(|token| !token.trim().is_empty());
        self
    }

    pub fn pmev_token(&self) -> Option<&str> {
        self.pmev_token.as_deref()
    }

    pub fn repository(&self) -> &dyn PointsRepository {
        self.repo.as_ref()
    }

    pub fn configured(&self) -> bool {
        self.client.is_some()
    }

    pub async fn setting(&self) -> Result<ScoringSetting, DomainError> {
        let record = self
            .repo
            .points_runtime_setting()
            .await
            .map_err(DataError::into_domain)?;
        let (value, version) = match record {
            Some(row) => (
                serde_json::from_str::<Option<ScoringMode>>(&row.value_json)
                    .map_err(|_| DomainError::Internal("invalid scoring mode setting".into()))?,
                row.version,
            ),
            None => (None, 0),
        };
        let requested = value.unwrap_or(self.startup);
        let effective = if requested == ScoringMode::Microservice && !self.configured() {
            tracing::error!(
                "microservice scoring is requested but the Points service writer is not configured"
            );
            ScoringMode::Legacy
        } else {
            requested
        };
        Ok(ScoringSetting {
            value: effective,
            startup: self.startup,
            overridden: value.is_some(),
            version,
        })
    }

    pub async fn set(
        &self,
        expected: Option<i64>,
        value: Option<ScoringMode>,
    ) -> Result<ScoringSetting, DomainError> {
        if value.unwrap_or(self.startup) == ScoringMode::Microservice && !self.configured() {
            return Err(DomainError::BadRequest(
                "points service is not configured".into(),
            ));
        }
        let expected = match expected {
            Some(version) if version >= 0 => version,
            Some(_) => return Err(DomainError::BadRequest("invalid settings version".into())),
            None => self.setting().await?.version,
        };
        let json = serde_json::to_string(&value)
            .map_err(|_| DomainError::Internal("invalid scoring mode".into()))?;
        let record = self
            .repo
            .save_runtime_setting_cas(SCORING_MODE_KEY, expected, &json)
            .await
            .map_err(DataError::into_domain)?;
        Ok(ScoringSetting {
            value: value.unwrap_or(self.startup),
            startup: self.startup,
            overridden: value.is_some(),
            version: record.version,
        })
    }

    pub async fn mode(&self) -> ScoringMode {
        self.setting()
            .await
            .map_or(ScoringMode::Legacy, |record| record.value)
    }

    pub fn client(&self) -> Option<&PointsServiceClient> {
        self.client.as_ref()
    }

    pub async fn active_client(&self) -> Option<&PointsServiceClient> {
        let client = self.client()?;
        (self.mode().await == ScoringMode::Microservice).then_some(client)
    }

    pub async fn incentive_policy(&self) -> Option<Value> {
        self.active_client().await?.incentive_policy().await
    }

    pub async fn lease_bonus(&self, member: &str) -> i64 {
        let Some(client) = self.active_client().await else {
            return 0;
        };
        let Some(snapshot) = client.quota(member).await else {
            return 0;
        };
        if snapshot["user_id"].as_str() != Some(member) {
            return 0;
        }
        snapshot["extra_leases"].as_i64().unwrap_or(0).clamp(0, 4)
    }

    pub async fn leaderboard(&self) -> Option<Value> {
        let board = self.active_client().await?.leaderboard().await?;
        (board["scoring_source"] == "proofmesh-points")
            .then(|| sanitize_leaderboard(board))
            .flatten()
    }

    pub async fn proof_reward(
        &self,
        node_id: &str,
        node_version: i32,
        member_id: &str,
    ) -> Option<Value> {
        let result = self
            .repo
            .points_proof_reward(node_id, node_version, member_id)
            .await
            .ok()
            .flatten()?;
        Some(serde_json::json!({
            "granted": result["granted"],
            "awarded_score": result["awarded_score"],
            "decision_code": result["decision_code"],
            "encouragement": result["encouragement"],
        }))
    }

    pub async fn flush_claims(&self) -> Result<(), DataError> {
        let Some(client) = self.client().filter(|client| client.available()) else {
            return Ok(());
        };
        for _ in 0..16 {
            let Some(event) = self.repo.next_points_claim().await? else {
                break;
            };
            let result = match client.try_claim(&event.payload).await {
                Ok(value) => value,
                Err(SendFailure::Unprocessable) => {
                    self.repo
                        .park_rejected_points_claim(event.event_id, event.attempts)
                        .await?;
                    continue;
                }
                Err(SendFailure::Retry) => break,
            };
            if result.get("idempotency_key") == event.payload.get("idempotency_key")
                && result.get("granted").is_some_and(Value::is_boolean)
            {
                self.repo
                    .complete_points_claim(event.event_id, &result)
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn quotes(&self, payload: &Value) -> Option<Value> {
        self.active_client().await?.quotes(payload).await
    }

    pub async fn settlement_cursor(
        &self,
        window_start: &str,
        workers: &[Value],
    ) -> Result<usize, DataError> {
        let roster = serde_json::to_vec(workers)
            .map_err(|error| DataError::InvalidInput(error.to_string()))?;
        let digest = hex::encode(Sha256::digest(roster));
        self.repo
            .points_settlement_cursor(window_start, &digest)
            .await
    }

    pub async fn advance_settlement_cursor(
        &self,
        window_start: &str,
        workers: &[Value],
        next_worker: usize,
    ) -> Result<(), DataError> {
        let roster = serde_json::to_vec(workers)
            .map_err(|error| DataError::InvalidInput(error.to_string()))?;
        let digest = hex::encode(Sha256::digest(roster));
        self.repo
            .advance_points_settlement_cursor(window_start, &digest, next_worker)
            .await
    }
}

const INCENTIVE_POLICY_CACHE_TTL: Duration = Duration::from_secs(15);

pub struct PointsServiceClient {
    http: reqwest::Client,
    base_url: reqwest::Url,
    token: String,
    retry_after: Mutex<Option<Instant>>,
    policy_cache: Mutex<Option<(Instant, Value)>>,
}

enum SendFailure {
    Unprocessable,
    Retry,
}

impl PointsServiceClient {
    pub fn new(url: &str, token: String) -> Result<Self, String> {
        let mut base_url = reqwest::Url::parse(url).map_err(|_| "invalid points service URL")?;
        if !matches!(base_url.scheme(), "http" | "https")
            || base_url.host().is_none()
            || !base_url.username().is_empty()
            || base_url.password().is_some()
            || base_url.query().is_some()
            || base_url.fragment().is_some()
            || token.trim().is_empty()
        {
            return Err("invalid points service URL or token".into());
        }
        let path = format!("{}/", base_url.path().trim_end_matches('/'));
        base_url.set_path(&path);
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(200))
            .timeout(Duration::from_millis(500))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "could not create points service client")?;
        Ok(Self {
            http,
            base_url,
            token,
            retry_after: Mutex::new(None),
            policy_cache: Mutex::new(None),
        })
    }

    fn available(&self) -> bool {
        self.retry_after
            .lock()
            .is_ok_and(|next| next.is_none_or(|next| Instant::now() >= next))
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Option<Value> {
        self.try_send(request).await.ok()
    }

    async fn try_send(&self, request: reqwest::RequestBuilder) -> Result<Value, SendFailure> {
        {
            let mut breaker = self.retry_after.lock().map_err(|_| SendFailure::Retry)?;
            if let Some(next) = *breaker {
                if Instant::now() < next {
                    return Err(SendFailure::Retry);
                }
                *breaker = Some(Instant::now() + Duration::from_secs(2));
            }
        }
        let result = async {
            request
                .bearer_auth(&self.token)
                .send()
                .await?
                .error_for_status()?
                .json::<Value>()
                .await
        }
        .await;
        match result {
            Ok(value) => {
                *self.retry_after.lock().map_err(|_| SendFailure::Retry)? = None;
                Ok(value)
            }
            Err(error) => {
                // Points rejects invalid claim payloads with 422. Conflicts,
                // transport failures and service outages do not prove a bad claim.
                if error.status() == Some(reqwest::StatusCode::UNPROCESSABLE_ENTITY) {
                    return Err(SendFailure::Unprocessable);
                }
                if error.is_timeout()
                    || error.is_connect()
                    || error.status().is_some_and(|s| s.is_server_error())
                {
                    *self.retry_after.lock().map_err(|_| SendFailure::Retry)? =
                        Some(Instant::now() + Duration::from_secs(2));
                }
                Err(SendFailure::Retry)
            }
        }
    }

    pub async fn quotes(&self, payload: &Value) -> Option<Value> {
        self.send(
            self.http
                .post(self.base_url.join("v1/quotes").ok()?)
                .json(payload),
        )
        .await
    }

    pub async fn claim(&self, payload: &Value) -> Option<Value> {
        self.try_claim(payload).await.ok()
    }

    async fn try_claim(&self, payload: &Value) -> Result<Value, SendFailure> {
        self.try_send(
            self.http
                .post(
                    self.base_url
                        .join("v1/claims")
                        .map_err(|_| SendFailure::Retry)?,
                )
                .json(payload),
        )
        .await
    }

    pub async fn leaderboard(&self) -> Option<Value> {
        self.send(self.http.get(self.base_url.join("v1/leaderboard").ok()?))
            .await
    }

    pub async fn incentive_policy(&self) -> Option<Value> {
        if !self.available() {
            return None;
        }
        if let Ok(guard) = self.policy_cache.lock() {
            if let Some((cached_at, ref policy)) = *guard {
                if cached_at.elapsed() < INCENTIVE_POLICY_CACHE_TTL {
                    return Some(policy.clone());
                }
            }
        }
        let policy = self
            .send(
                self.http
                    .get(self.base_url.join("v1/incentive-policy-public").ok()?),
            )
            .await?;
        let highlights = policy["highlights"]
            .as_array()?
            .iter()
            .filter_map(|entry| {
                Some(serde_json::json!({
                    "badge": entry["badge"].as_str()?,
                    "title": entry["title"].as_str()?,
                    "summary": entry["summary"].as_str()?,
                }))
            })
            .collect::<Vec<_>>();
        let sanitized = serde_json::json!({
            "headline": policy["headline"].as_str()?,
            "lock_window_hours": policy["lock_window_hours"].as_u64()?,
            "highlights": highlights,
        });
        if let Ok(mut guard) = self.policy_cache.lock() {
            *guard = Some((Instant::now(), sanitized.clone()));
        }
        Some(sanitized)
    }

    pub async fn quota(&self, member: &str) -> Option<Value> {
        let mut url = self.base_url.join("v1/members/").ok()?;
        url.path_segments_mut()
            .ok()?
            .pop_if_empty()
            .extend([member, "quota-snapshot"]);
        self.send(self.http.get(url)).await
    }
}

/// Enrich Season (`proofmesh-points`) rows with live `online` presence and
/// cluster-level totals while advertising on-demand `scope=historical`
/// availability (`historical_available` + `historical_members_total`) without
/// bloating regular S1 polls or overwriting S1 activity fields with all-time
/// totals.
pub fn combine_leaderboards(mut points: Value, native: &Value) -> Value {
    for key in [
        "tasks_total",
        "tasks_merged",
        "models",
        "harnesses",
        "totals",
    ] {
        if let Some(value) = native.get(key) {
            points[key] = value.clone();
        }
    }
    let historical_count = native["members"].as_array().map_or(0, Vec::len);
    if let (Some(members), Some(native_members)) = (
        points["members"].as_array_mut(),
        native["members"].as_array(),
    ) {
        for member in members {
            let matching = native_members.iter().find(|row| {
                let left = member["member"].as_str().map(str::trim);
                let right = row["member"].as_str().map(str::trim);
                matches!((left, right), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b))
            });
            if let (Some(scored), Some(metadata)) =
                (member.as_object_mut(), matching.and_then(Value::as_object))
            {
                if let Some(online) = metadata.get("online") {
                    scored.insert("online".to_string(), online.clone());
                }
            }
        }
    }
    points["historical_available"] = serde_json::json!(true);
    points["historical_members_total"] = serde_json::json!(historical_count);
    points
}

/// Build a compact single-member historical rank & score summary from `native`
/// for `GET /api/leaderboard?scope=historical&member=<login>` so personal
/// account pages never need to download the full all-time member list.
pub fn extract_historical_member(native: &Value, target_member: &str) -> Value {
    let needle = target_member.trim();
    let members = native["members"].as_array();
    let total = members.map_or(0, Vec::len);
    let summary = members.and_then(|rows| {
        rows.iter().enumerate().find_map(|(idx, row)| {
            let name = row["member"].as_str()?.trim();
            if !name.eq_ignore_ascii_case(needle) {
                return None;
            }
            Some(serde_json::json!({
                "rank": idx + 1,
                "member": row["member"],
                "total_score": row["total_score"],
                "share_pct": row["share_pct"],
                "verified_leaves": row["verified_leaves"],
                "accepted_decompositions": row["accepted_decompositions"],
                "assisted_handoffs": row["assisted_handoffs"],
            }))
        })
    });
    serde_json::json!({
        "scoring_source": "legacy",
        "tasks_total": native.get("tasks_total").cloned().unwrap_or_else(|| serde_json::json!(0)),
        "tasks_merged": native.get("tasks_merged").cloned().unwrap_or_else(|| serde_json::json!(0)),
        "historical_members_total": total,
        "member_summary": summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn combine_leaderboards_keeps_payload_compact_and_preserves_season_activity_boundary() {
        let points = serde_json::json!({
            "tasks_total": 0,
            "tasks_merged": 0,
            "members": [{
                "member": "Ada",
                "total_score": 15.36,
                "impact_score": 15.36,
                "effort_score": 0.0,
                "solve_score": 15.36,
                "compute_score": 0.0,
                "verified_leaves": 2,
                "accepted_decompositions": 1,
                "share_pct": 100.0,
                "online": false,
                "models": [],
                "harnesses": [],
                "verified_lines": 0,
                "verify_calls": 0,
                "compile_seconds": 0.0,
                "self_reported_input_tokens": 0,
                "self_reported_output_tokens": 0,
                "assisted_handoffs": 0,
                "useful_replan_triggers": 0,
                "sessions": 0,
                "active_minutes": 0.0,
                "active_seconds": 0.0,
                "research_events": 0,
                "research_self_reported_tokens": 0,
                "self_reported_tokens": 0
            }],
            "models": [],
            "harnesses": [],
            "scoring_formula": "Dynamic Pool & Incentive Engine",
            "leaderboard_markdown": "### ProofMesh leaderboard\n\n    Ada | 15.36 pts",
            "scoring_source": "proofmesh-points",
            "reward_highlights": []
        });
        let native = serde_json::json!({
            "tasks_total": 120,
            "tasks_merged": 45,
            "members": [
                {
                    "member": "Grace",
                    "total_score": 420.0,
                    "share_pct": 80.0,
                    "verified_leaves": 60,
                    "accepted_decompositions": 12,
                    "assisted_handoffs": 8,
                    "online": true,
                    "active_minutes": 512.5,
                    "self_reported_tokens": 60000
                },
                {
                    "member": "ada",
                    "total_score": 105.0,
                    "share_pct": 20.0,
                    "verified_leaves": 18,
                    "accepted_decompositions": 4,
                    "assisted_handoffs": 5,
                    "online": true,
                    "active_minutes": 145.25,
                    "self_reported_tokens": 15000
                }
            ],
            "models": [{"model_id": "gpt-6.3-astra", "verified_leaves": 60}],
            "harnesses": [{"harness": "codex", "verified_leaves": 60}],
            "scoring_formula": "legacy formula",
            "leaderboard_markdown": "### ProofMesh leaderboard\n\n    Grace | 420.00 pts"
        });

        let combined = combine_leaderboards(points, &native);
        assert_eq!(combined["tasks_total"], 120);
        assert_eq!(combined["tasks_merged"], 45);
        assert_eq!(combined["historical_available"], true);
        assert_eq!(combined["historical_members_total"], 2);
        assert!(combined.get("historical_leaderboard").is_none());

        let ada = &combined["members"][0];
        assert_eq!(ada["total_score"], 15.36);
        assert_eq!(ada["online"], true);
        // All-time activity totals must NOT overwrite S1 season zeroes:
        assert_eq!(ada["active_minutes"], 0.0);
        assert_eq!(ada["assisted_handoffs"], 0);
        assert_eq!(ada["self_reported_tokens"], 0);

        let single = extract_historical_member(&native, " ADA ");
        assert_eq!(single["historical_members_total"], 2);
        assert_eq!(single["member_summary"]["rank"], 2);
        assert_eq!(single["member_summary"]["total_score"], 105.0);
        assert_eq!(single["member_summary"]["verified_leaves"], 18);

        let missing = extract_historical_member(&native, "nobody");
        assert!(missing["member_summary"].is_null());
    }

    #[tokio::test]
    async fn points_client_authenticates_and_opens_circuit_after_failure() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client =
            PointsServiceClient::new(&format!("http://{addr}"), "test-token".into()).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            let headers = String::from_utf8(request).unwrap();
            assert!(headers.starts_with("GET /v1/leaderboard "));
            assert!(headers.contains("authorization: Bearer test-token"));
            stream
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(100), listener.accept())
                    .await
                    .is_err()
            );
        });
        assert!(client.leaderboard().await.is_none());
        assert!(!client.available());
        assert!(client.leaderboard().await.is_none());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn points_client_caches_incentive_policy_within_ttl() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client =
            PointsServiceClient::new(&format!("http://{addr}"), "test-token".into()).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            let body = br#"{"headline":"S1","lock_window_hours":3,"highlights":[{"badge":"B","title":"T","summary":"S","internal":1}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(80), listener.accept())
                    .await
                    .is_err()
            );
        });
        let first = client.incentive_policy().await.expect("first policy");
        let second = client
            .incentive_policy()
            .await
            .expect("cached second policy");
        assert_eq!(first, second);
        assert_eq!(first["headline"], "S1");
        assert!(first["highlights"][0].get("internal").is_none());
        server.await.unwrap();
    }
}
