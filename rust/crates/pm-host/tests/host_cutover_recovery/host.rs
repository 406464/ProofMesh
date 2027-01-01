use super::MEMBER;
use pm_service::planner::generate_entity_id;
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde_json::{json, Value};
use std::{
    env,
    io::{Read, Seek},
    net::{SocketAddr, TcpListener},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::time::sleep;

pub(super) struct Host {
    child: Child,
    stderr: std::fs::File,
    pub(super) addr: SocketAddr,
    client: Client,
    pub(super) secret: String,
}

impl Drop for Host {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

pub(super) fn host_command(dsn: &str, schema: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pm-host"));
    command
        .env_clear()
        .env("PROOFMESH_DATABASE_URL", dsn)
        .env("PROOFMESH_RUST_PG_SCHEMA", schema);
    if let Some(system_root) = env::var_os("SYSTEMROOT") {
        command.env("SYSTEMROOT", system_root);
    }
    command
}

impl Host {
    pub(super) async fn start(dsn: &str, schema: &str, verifier_url: &str) -> Self {
        Self::start_on(dsn, schema, verifier_url, None, None).await
    }

    async fn start_on(
        dsn: &str,
        schema: &str,
        verifier_url: &str,
        mut first_addr: Option<SocketAddr>,
        background_lock: Option<&std::path::Path>,
    ) -> Self {
        let secret = generate_entity_id("host").expect("generate Host token suffix");
        let member_tokens = format!("Plan:Plan-{secret}:planner;{MEMBER}:Ada-{secret}:prover");
        let mut command = host_command(dsn, schema);
        command
            .env("PROOFMESH_RUST_PG_MAX_CONNECTIONS", "4")
            .env("PROOFMESH_RUST_ROUTES", "health,mcp,live")
            .env("PROOFMESH_RUST_PLANNER_CAN_CREATE_TASKS", "true")
            .env("PROOFMESH_RUST_BACKGROUND_TASKS", "0")
            .env("PROOFMESH_RUST_BACKEND", "mock")
            .env("PROOFMESH_RUST_PUBLIC_LIVE_CACHE_SECS", "0")
            .env("PM_VERIFY_URL", verifier_url)
            .env(
                "PM_VERIFY_SUBMIT_TOKEN",
                "test-submit-token-890-0123456789abcdef",
            )
            .env(
                "PM_VERIFY_RECEIPT_KEY",
                "test-receipt-key-890-0123456789abcdef",
            )
            .env("PM_VERIFY_WORKER_ID", "recovery-stub")
            .env("PROOFMESH_RUST_MEMBER_TOKENS", &member_tokens)
            .env("RUST_LOG", "warn")
            .stdout(Stdio::null());

        if let Some(lock) = background_lock {
            command
                .env("PROOFMESH_RUST_BACKGROUND_TASKS", "1")
                .env("PROOFMESH_RUST_BACKGROUND_LOCK_FILE", lock)
                .env("PROOFMESH_RUST_ROUTES", "health,mcp,live,metrics")
                .env(
                    "PROOFMESH_RUST_MEMBER_TOKENS",
                    format!("{member_tokens};Ops:Ops-{secret}:admin"),
                );
        }

        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .expect("build HTTP client");
        for attempt in 1..=5 {
            let addr = first_addr.take().unwrap_or_else(|| {
                TcpListener::bind("127.0.0.1:0")
                    .expect("allocate Host port")
                    .local_addr()
                    .expect("read Host port")
            });
            // A file keeps the child from blocking on a full stderr pipe.
            let stderr = tempfile::tempfile().expect("create Host stderr log");
            let child = command
                .env("PROOFMESH_RUST_BIND", addr.to_string())
                .stderr(stderr.try_clone().expect("clone Host stderr log"))
                .spawn()
                .expect("start pm-host");
            let mut host = Self {
                child,
                stderr,
                addr,
                client: client.clone(),
                secret: secret.clone(),
            };
            match host.wait_until_healthy().await {
                Ok(()) => return host,
                Err(error)
                    if attempt < 5
                        && (error.contains("Address already in use")
                            || error.contains("AddrInUse")) =>
                {
                    continue
                }
                Err(error) => panic!("Host startup attempt {attempt}: {error}"),
            }
        }
        unreachable!()
    }

    pub(super) fn token(&self, member: &str) -> String {
        match member {
            "Plan" => format!("Plan-{}", self.secret),
            MEMBER => format!("Ada-{}", self.secret),
            other => panic!("unknown test member {other}"),
        }
    }

    fn request(&self, member: &str, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("http://{}{}", self.addr, path))
            .bearer_auth(self.token(member))
    }

    pub(super) async fn call(
        &self,
        member: &str,
        method: Method,
        path: &str,
        body: Option<&Value>,
        expected: StatusCode,
    ) -> Value {
        let mut request = self.request(member, method.clone(), path);
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body.to_string());
        }
        let response = request.send().await.expect("send Host request");
        let status = response.status();
        let text = response.text().await.expect("read Host response");
        assert_eq!(status, expected, "{member} {method} {path}: {text}");
        if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or_else(|error| {
                panic!("invalid JSON from {member} {method} {path}: {error}: {text}")
            })
        }
    }

    pub(super) async fn wait_until_healthy(&mut self) -> Result<(), String> {
        // `origin/dev` exposes the readiness-backed health contract at
        // `/api/health`. This is the native Host equivalent of the requested
        // health/readiness probe for this branch.
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let status = self.child.try_wait().expect("poll Host startup");
            if status.is_some() || Instant::now() >= deadline {
                let status =
                    status.map_or_else(|| "still running at timeout".into(), |s| s.to_string());
                self.stderr.rewind().expect("rewind Host stderr");
                let mut log = Vec::new();
                self.stderr.read_to_end(&mut log).expect("read Host stderr");
                return Err(format!(
                    "pm-host on {} failed readiness ({status}), stderr: {}",
                    self.addr,
                    String::from_utf8_lossy(&log)
                ));
            }
            if let Ok(response) = self
                .request(MEMBER, Method::GET, "/api/health")
                .send()
                .await
            {
                if response.status() == StatusCode::OK {
                    return Ok(());
                }
            }
            sleep(Duration::from_millis(25)).await;
        }
    }

    pub(super) async fn mcp(&self, member: &str, name: &str, arguments: Value) -> Value {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        });
        let reply = self
            .call(member, Method::POST, "/mcp", Some(&request), StatusCode::OK)
            .await;
        assert!(reply.get("error").is_none(), "MCP RPC error: {reply}");
        let result = &reply["result"];
        assert_eq!(result["isError"], false, "MCP tool error: {reply}");
        serde_json::from_str(
            result["content"][0]["text"]
                .as_str()
                .expect("MCP tool JSON text"),
        )
        .expect("decode MCP tool result")
    }

    pub(super) async fn mcp_error(&self, member: &str, name: &str, arguments: Value) -> Value {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        });
        let reply = self
            .call(member, Method::POST, "/mcp", Some(&request), StatusCode::OK)
            .await;
        assert!(
            reply.get("error").is_none(),
            "unexpected MCP RPC error: {reply}"
        );
        assert_eq!(reply["result"]["isError"], true, "expected MCP tool error");
        reply
    }

    pub(super) async fn live(&self) -> Value {
        self.call(
            MEMBER,
            Method::GET,
            "/api/cluster/live?public=0",
            None,
            StatusCode::OK,
        )
        .await
    }

    pub(super) fn stop_gracefully(&mut self) {
        #[cfg(unix)]
        unsafe {
            assert_eq!(libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM), 0);
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
        }
        self.child.wait().expect("wait for graceful Host shutdown");
    }

    pub(super) fn kill_abruptly(&mut self) {
        self.child.kill().expect("SIGKILL Host");
        self.child.wait().expect("wait for killed Host");
    }
}

#[tokio::test]
async fn startup_retries_an_occupied_port() {
    super::run_fixture(|dsn, _pool, schema, verifier_url| async move {
        let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = occupied.local_addr().unwrap();
        let host = Host::start_on(&dsn, &schema, &verifier_url, Some(addr), None).await;
        assert_ne!(host.addr, addr);
    })
    .await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn standby_writers_take_over_while_an_accepted_request_drains() {
    use std::io::{BufRead, BufReader, Write};

    async fn leader_runs(host: &Host) -> u64 {
        let metrics = host
            .client
            .get(format!("http://{}/metrics", host.addr))
            .bearer_auth(format!("Ops-{}", host.secret))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        metrics
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(' ')?;
                name.ends_with("_rust_reclaim_runs_total{outcome=\"leader\"}")
                    .then(|| value.parse().unwrap())
            })
            .expect("reclaimer leadership metric")
    }

    async fn wait_for_writer(host: &Host) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while leader_runs(host).await == 0 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("background writer did not take over within 5 seconds");
    }

    super::run_fixture(|dsn, _pool, schema, verifier_url| async move {
        let lock = tempfile::NamedTempFile::new().unwrap();
        let path = lock.path().canonicalize().unwrap();
        let mut active = Host::start_on(&dsn, &schema, &verifier_url, None, Some(&path)).await;
        wait_for_writer(&active).await;
        let standby = Host::start_on(&dsn, &schema, &verifier_url, None, Some(&path)).await;
        assert_eq!(leader_runs(&standby).await, 0);

        // The 100 Continue confirms Axum has accepted this request. Withhold its
        // body until a real sweep has completed on the other process.
        let socket = std::net::TcpStream::connect(active.addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut stream = BufReader::new(socket);
        let body = r#"{"jsonrpc":"2.0","method":"tools/list","id":890}"#;
        write!(
            stream.get_mut(),
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\n\
             Content-Type: application/json\r\nExpect: 100-continue\r\n\
             Connection: close\r\nContent-Length: {}\r\n\r\n",
            active.token(MEMBER),
            body.len()
        )
        .unwrap();
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(stream.read_line(&mut head).unwrap() > 0);
        }
        assert!(head.starts_with("HTTP/1.1 100 "));

        let started = Instant::now();
        // SAFETY: the child is still owned by this fixture and has not been reaped.
        assert_eq!(
            unsafe { libc::kill(active.child.id() as libc::pid_t, libc::SIGTERM) },
            0
        );
        wait_for_writer(&standby).await;
        assert!(active.child.try_wait().unwrap().is_none());
        eprintln!(
            "standby_writer_handoff_ms={}",
            started.elapsed().as_millis()
        );

        stream.get_mut().write_all(body.as_bytes()).unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200 "));
        let (_, payload) = reply.split_once("\r\n\r\n").unwrap();
        let result: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(result["id"], 890);
        assert!(!result["result"]["tools"].as_array().unwrap().is_empty());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(status) = active.child.try_wait().unwrap() {
                    assert!(status.success());
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("drained Host did not exit");
    })
    .await;
}
