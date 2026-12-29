//! Query-only egress policy. Charge the serialized Host body, before Caddy.
//! A single critical section commits both member and shared buckets or neither.
use std::collections::BTreeMap;
use std::fmt::Write;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, HttpBody};
use axum::http::{header, Extensions, HeaderMap, Method, StatusCode};
use axum::response::Response;
use http_body_util::BodyExt;
use pm_service::auth::AuthContext;
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrafficMode {
    Off,
    #[default]
    Observe,
    Enforce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrafficConfig {
    pub mode: TrafficMode,
    pub member_bytes_per_sec: u32,
    pub global_bytes_per_sec: u32,
    pub requests_per_sec: u32,
    pub burst_seconds: u32,
    pub daily_bytes: u64,
}

impl Default for TrafficConfig {
    fn default() -> Self {
        Self {
            mode: TrafficMode::Observe,
            member_bytes_per_sec: 256 * 1024,
            global_bytes_per_sec: 4 * 1024 * 1024,
            requests_per_sec: 4,
            burst_seconds: 8,
            daily_bytes: 0,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Query {
    name: &'static str,
    cost: u32,
}

impl Query {
    pub const PROJECTS: Self = Self::new("project_read", 2);
    pub const TASK: Self = Self::new("task_overview", 8);
    pub const TREE_PAGE: Self = Self::new("task_tree_page", 2);
    pub const TASKS: Self = Self::new("tasks", 2);
    pub const QUEUE: Self = Self::new("dispatch_queue", 2);
    pub const LIVE: Self = Self::new("cluster_live", 4);
    pub const BOARD: Self = Self::new("leaderboard", 4);
    pub const VERIFIERS: Self = Self::new("cluster_verifiers", 4);

    const fn new(name: &'static str, cost: u32) -> Self {
        Self { name, cost }
    }

    // Never derive metric labels from user-provided JSON or charge writes.
    pub fn mcp(method: &str, name: Option<&str>, view: Option<&str>) -> Option<Self> {
        if method != "tools/call" {
            return None;
        }
        Some(match (name?, view) {
            ("inspect_task", Some("overview")) => Self::new("mcp_get_task_overview", 8),
            ("list_work", Some("dispatch_queue")) => Self::new("mcp_get_dispatch_queue", 2),
            ("list_work", Some("tasks")) => Self::new("mcp_list_tasks", 2),
            ("inspect_task", Some("summary")) => Self::new("mcp_get_task_summary", 1),
            _ => return None,
        })
    }
}

struct Bucket {
    updated: Instant,
    tokens: f64,
    capacity: f64,
    rate: f64,
}

impl Bucket {
    fn new(now: Instant, rate: u32, seconds: u32) -> Self {
        let rate = f64::from(rate);
        let capacity = rate * f64::from(seconds);
        Self {
            updated: now,
            tokens: capacity,
            capacity,
            rate,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.updated).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.rate).min(self.capacity);
        self.updated = now;
    }

    fn burst_cost(&self, cost: u64) -> f64 {
        (cost as f64).min(self.capacity)
    }

    fn wait(&mut self, now: Instant, cost: u64) -> f64 {
        self.refill(now);
        // An oversized response requires a full bucket to start.
        (self.burst_cost(cost) - self.tokens).max(0.0) / self.rate
    }
}

#[derive(Default, Clone)]
struct Totals {
    queries: u64,
    bytes: u64,
    exceeded: u64,
    rejected: u64,
}

struct Member {
    bytes: Bucket,
    requests: Bucket,
}

impl Member {
    fn idle_and_replenished(&self, now: Instant) -> bool {
        [&self.bytes, &self.requests].iter().all(|bucket| {
            let elapsed = now.saturating_duration_since(bucket.updated);
            elapsed >= PUBLIC_IDLE
                && bucket.tokens + elapsed.as_secs_f64() * bucket.rate >= bucket.capacity
        })
    }
}

const MAX_PUBLIC_IPS: usize = 4096;
const MAX_MEMBERS: usize = 4096;
const PUBLIC_IDLE: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone)]
pub(crate) enum Principal {
    PublicIp(IpAddr),
    PublicOverflow,
    Loopback,
    Host,
    Member(String),
    Overflow,
}

impl From<&AuthContext> for Principal {
    fn from(auth: &AuthContext) -> Self {
        match &auth.member_id {
            Some(id) => Self::Member(id.clone()),
            None if auth.authenticated() => Self::Host,
            None => Self::PublicOverflow,
        }
    }
}

impl Principal {
    /// Routes accepting anonymous reads resolve the principal once for both
    /// preflight and charging. A forwarded loopback IP is still public.
    pub(crate) fn for_request(
        auth: &AuthContext,
        extensions: &Extensions,
        headers: &HeaderMap,
        trust_proxy_hops: usize,
    ) -> Self {
        if auth.authenticated() || auth.member_id.is_some() {
            return Self::from(auth);
        }
        if crate::extract::direct_loopback(extensions, headers) {
            return Self::Loopback;
        }
        crate::extract::client_ip(extensions, headers, trust_proxy_hops)
            .map(Self::PublicIp)
            .unwrap_or(Self::PublicOverflow)
    }

    fn labels(&self) -> (&'static str, String) {
        match self {
            Self::PublicIp(_) | Self::PublicOverflow | Self::Loopback => ("public", String::new()),
            Self::Host => ("host", String::new()),
            Self::Overflow => ("overflow", String::new()),
            Self::Member(id) => ("member", id.clone()),
        }
    }
}

type RouteTotals = BTreeMap<&'static str, Totals>;

struct Ledger {
    config: TrafficConfig,
    members: BTreeMap<Principal, Member>,
    public_count: usize,
    member_count: usize,
    last_sweep: Instant,
    // Aggregate on write so eviction never resets a Prometheus counter.
    totals: BTreeMap<(&'static str, String), RouteTotals>,
    global: Bucket,
    day: u64,
    used: u64,
}

pub(crate) struct Traffic {
    mode: TrafficMode,
    ledger: Mutex<Ledger>,
}

impl Traffic {
    pub fn new(config: TrafficConfig) -> Self {
        Self {
            mode: config.mode,
            ledger: Mutex::new(Ledger {
                config,
                public_count: 0,
                member_count: 0,
                last_sweep: Instant::now(),
                totals: BTreeMap::new(),
                members: BTreeMap::new(),
                global: Bucket::new(
                    Instant::now(),
                    config.global_bytes_per_sec,
                    config.burst_seconds,
                ),
                day: 0,
                used: 0,
            }),
        }
    }

    pub fn apply(
        self: &Arc<Self>,
        method: &Method,
        principal: impl Into<Principal>,
        query: Query,
        response: Response,
    ) -> Response {
        if self.mode == TrafficMode::Off
            || !(response.status() == StatusCode::OK
                || response.status() == StatusCode::NOT_MODIFIED)
        {
            return response;
        }
        // Axum strips HEAD bodies after the handler returns. A forwarded
        // 304 can have an unknown size hint but never carries a body.
        let size = if method == Method::HEAD || response.status() == StatusCode::NOT_MODIFIED {
            Some(0)
        } else {
            response.body().size_hint().exact()
        };
        let (principal, wait, admitted) = self.ledger.lock().unwrap().charge(
            principal.into(),
            query,
            size,
            Instant::now(),
            crate::now_seconds() as u64,
        );
        if !admitted && self.mode == TrafficMode::Enforce {
            return rate_limit_response(wait);
        }

        // Never buffer or truncate an unknown-length stream. Account data
        // frames as they pass.
        if size.is_none() {
            let traffic = Arc::clone(self);
            return response.map(|body| {
                Body::new(body.map_frame(move |frame| {
                    if let Some(data) = frame.data_ref() {
                        let mut ledger = traffic.ledger.lock().unwrap();
                        ledger.record_frame(
                            &principal,
                            query,
                            data.len() as u64,
                            admitted,
                            Instant::now(),
                            crate::now_seconds() as u64,
                        );
                    }
                    frame
                }))
            });
        }
        response
    }

    /// Reject already-depleted budgets before entering an expensive read service.
    /// Authorization remains the caller's responsibility and must run first.
    pub fn preflight(
        &self,
        method: &Method,
        principal: impl Into<Principal>,
        query: Query,
    ) -> Option<Response> {
        if self.mode != TrafficMode::Enforce || method == Method::HEAD {
            return None;
        }
        let wait = self.ledger.lock().unwrap().preflight(
            principal.into(),
            query,
            Instant::now(),
            crate::now_seconds() as u64,
        );
        (wait > 0).then(|| rate_limit_response(wait))
    }

    pub fn append_metrics(&self, output: &mut String) {
        if self.mode == TrafficMode::Off {
            return;
        }
        let rows = self.ledger.lock().unwrap().totals.clone();
        if rows.is_empty() {
            return;
        }
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        let mut counter = |metric: &str, help: &str, value: fn(&Totals) -> u64| {
            let name = format!("proofmesh_query_{metric}_total");
            writeln!(output, "# HELP {name} {help}").unwrap();
            writeln!(output, "# TYPE {name} counter").unwrap();
            for ((kind, member), totals) in &rows {
                let member = pm_domain::escape_prometheus_label(member);
                for (route, counts) in totals {
                    writeln!(
                        output,
                        "{name}{{kind=\"{kind}\",member=\"{member}\",route=\"{route}\"}} {}",
                        value(counts)
                    )
                    .unwrap();
                }
            }
        };
        counter(
            "requests",
            "Queries checked against the traffic budget.",
            |t| t.queries,
        );
        counter("body_bytes", "Response body bytes sent for queries.", |t| {
            t.bytes
        });
        counter("over_limit", "Queries exceeding the traffic budget.", |t| {
            t.exceeded
        });
        counter(
            "rejected",
            "Queries rejected by traffic enforcement.",
            |t| t.rejected,
        );
    }
}

fn rate_limit_response(wait: u64) -> Response {
    let mut denied = crate::routes::json_response(&json!({
        "error": "query rate limit exceeded", "retry_after_seconds": wait
    }));
    *denied.status_mut() = StatusCode::TOO_MANY_REQUESTS;
    denied
        .headers_mut()
        .insert(header::RETRY_AFTER, wait.into());
    denied
}

impl Ledger {
    fn bounded_principal(&mut self, id: Principal, now: Instant) -> Principal {
        match id {
            Principal::PublicIp(_)
                if self.public_count >= MAX_PUBLIC_IPS && !self.members.contains_key(&id) =>
            {
                // Throttle full-table scans under a flood of new addresses.
                if now.saturating_duration_since(self.last_sweep) >= PUBLIC_IDLE {
                    self.last_sweep = now;
                    self.members.retain(|key, member| {
                        if matches!(key, Principal::PublicIp(_)) && member.idle_and_replenished(now)
                        {
                            self.public_count -= 1;
                            return false;
                        }
                        true
                    });
                }
                if self.public_count >= MAX_PUBLIC_IPS {
                    return Principal::PublicOverflow;
                }
                id
            }
            Principal::Member(_)
                if self.member_count >= MAX_MEMBERS && !self.members.contains_key(&id) =>
            {
                Principal::Overflow
            }
            _ => id,
        }
    }

    fn budget(&mut self, id: &Principal, now: Instant) -> &mut Member {
        self.members.entry(id.clone()).or_insert_with(|| {
            match id {
                Principal::PublicIp(_) => self.public_count += 1,
                Principal::Member(_) => self.member_count += 1,
                _ => {}
            }
            Member {
                bytes: Bucket::new(
                    now,
                    self.config.member_bytes_per_sec,
                    self.config.burst_seconds,
                ),
                requests: Bucket::new(now, self.config.requests_per_sec, self.config.burst_seconds),
            }
        })
    }

    fn preflight(&mut self, id: Principal, query: Query, now: Instant, unix: u64) -> u64 {
        self.advance_day(unix);
        let id = self.bounded_principal(id, now);
        // A new principal starts full. Successful preflight never reserves a slot.
        // The response might be a 304. Only outstanding debt blocks it here.
        let mut wait = self.global.wait(now, 0);
        if let Some(member) = self.members.get_mut(&id) {
            wait = wait
                .max(member.requests.wait(now, query.cost.into()))
                .max(member.bytes.wait(now, 0));
        }
        if self.config.daily_bytes > 0 && self.used >= self.config.daily_bytes {
            wait = wait.max((86400 - unix % 86400) as f64);
        }
        if wait > 0.0 {
            // Bound named metric keys even when shared budgets reject first.
            if matches!(id, Principal::Member(_)) {
                self.budget(&id, now);
            }
            let totals = self.counts(&id, query);
            totals.queries += 1;
            totals.exceeded += 1;
            totals.rejected += 1;
        }
        wait.ceil() as u64
    }

    fn advance_day(&mut self, unix: u64) {
        if unix / 86400 > self.day {
            self.day = unix / 86400;
            self.used = 0;
        }
    }

    fn record_frame(
        &mut self,
        id: &Principal,
        query: Query,
        bytes: u64,
        admitted: bool,
        now: Instant,
        unix: u64,
    ) {
        // A stream can sit idle or span midnight after its admission.
        self.advance_day(unix);
        // An idle stream may outlive its IP slot. Resolve it against the
        // current bound again before charging the next frame.
        let id = self.bounded_principal(id.clone(), now);
        let member = self.budget(&id, now);
        member.bytes.refill(now);
        if admitted {
            member.bytes.tokens -= bytes as f64;
        }
        self.global.refill(now);
        self.counts(&id, query).bytes += bytes;
        if admitted {
            self.record_egress(bytes);
        }
    }

    fn charge(
        &mut self,
        id: Principal,
        query: Query,
        size: Option<u64>,
        now: Instant,
        unix: u64,
    ) -> (Principal, u64, bool) {
        self.advance_day(unix);
        let id = self.bounded_principal(id, now);
        // Unknown-length responses still require positive credit to start.
        let bytes = size.unwrap_or(1);
        let member = self.budget(&id, now);
        let mut wait = member.requests.wait(now, query.cost.into());
        // HEAD and 304 still spend request units, even when a previous
        // response left the byte buckets in debt or exceeded the daily cap.
        if bytes > 0 {
            wait = wait
                .max(member.bytes.wait(now, bytes))
                .max(self.global.wait(now, bytes));
            if self.config.daily_bytes > 0
                && self.used.saturating_add(bytes) > self.config.daily_bytes
            {
                wait = wait.max((86400 - unix % 86400) as f64);
            }
        }
        let enforce = self.config.mode == TrafficMode::Enforce;
        let totals = self.counts(&id, query);
        totals.queries += 1;
        let admitted = wait == 0.0;
        if !admitted {
            totals.exceeded += 1;
            if enforce {
                totals.rejected += 1;
                return (id, wait.ceil() as u64, false);
            }
        }
        let bytes = size.unwrap_or(0);
        totals.bytes += bytes;
        if admitted {
            let member = self.members.get_mut(&id).unwrap();
            member.requests.tokens -= f64::from(query.cost);
            // Match the per-principal admission cost. A known oversized body
            // drains a full burst without blocking small reads on byte debt.
            member.bytes.tokens -= member.bytes.burst_cost(bytes);
            self.record_egress(bytes);
        }
        (id, wait.ceil() as u64, admitted)
    }

    fn counts(&mut self, id: &Principal, query: Query) -> &mut Totals {
        self.totals
            .entry(id.labels())
            .or_default()
            .entry(query.name)
            .or_default()
    }

    fn record_egress(&mut self, bytes: u64) {
        // Shared bandwidth and daily budget use the full serialized size,
        // regardless of caching or downstream compression.
        self.global.tokens -= bytes as f64;
        self.used = self.used.saturating_add(bytes);
    }
}

#[cfg(test)]
mod preflight_tests;
#[cfg(test)]
mod router_tests;
#[cfg(test)]
mod tests;
