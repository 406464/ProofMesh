use super::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};

const SECRET: &str = "test_only_credential";
fn release() -> Registration {
    serde_json::from_value(json!({
        "snapshot_id":"s","scope_kind":"task","task_id":"demo","project_id":null,"merge_version":1,
        "toolchain":"leanprover/lean4:v4.36.0","lake_manifest_sha256":"a".repeat(64),
        "env_fingerprint_sha256":"b".repeat(64),"slice":"allowlist","module_count":1,
        "total_bytes":34,"visibility":"private","github_repo":"ProofMesh-org/proofmesh-olean-cache",
        "release_tag":"v1","access_policy":"active_claimers","assets":[{"asset_id":42,
        "asset_name":"part-0001.olean.tar.gz","size_bytes":32,"sha256":"c".repeat(64)},
        {"asset_id":43,"asset_name":"olean-manifest.v1.json","size_bytes":2,"sha256":"d".repeat(64)}]
    }))
    .unwrap()
}

struct Repo {
    reads: AtomicUsize,
    expire: bool,
    tickets: AtomicUsize,
    entry: Registration,
}

#[async_trait]
impl OleanRepository for Repo {
    async fn register(&self, _: &str, _: &Registration) -> Result<(), DataError> {
        unreachable!()
    }
    async fn revoke_snapshot(&self, _: &str) -> Result<(), DataError> {
        unreachable!()
    }
    async fn set_task_access(&self, _: &str, _: &str) -> Result<(), DataError> {
        unreachable!()
    }
    async fn snapshots(
        &self,
        _: &str,
        _: &Filter,
        _: Option<&str>,
    ) -> Result<Vec<OleanRecord>, DataError> {
        Ok(vec![OleanRecord {
            release: self.entry.clone(),
            task_planner: true,
            project_member: false,
            active_claim: self.reads.fetch_add(1, Ordering::Relaxed) == 0 || !self.expire,
            policy_current: true,
        }])
    }
    async fn reserve_ticket(&self, _: &str, _: u32) -> Result<bool, DataError> {
        self.tickets.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }
}

fn caller(role: &str) -> AuthContext {
    AuthContext {
        member_id: Some("Ada".into()),
        roles: [role.into()].into(),
        primary_role: Some(role.into()),
        trusted_verifier: role == "trusted_verifier",
        ..Default::default()
    }
}

fn service(expire: bool) -> OleanService {
    counted_service(release(), expire).0
}

fn counted_service(entry: Registration, expire: bool) -> (OleanService, Arc<Repo>) {
    let repo = Arc::new(Repo {
        reads: AtomicUsize::new(0),
        tickets: AtomicUsize::new(0),
        expire,
        entry,
    });
    let svc = OleanService::github(repo.clone(), Some(SECRET.into()), 30).unwrap();
    (svc, repo)
}

#[tokio::test]
async fn olean_refuses_anonymous_draft_unnamed_and_instance() {
    let svc = service(false);
    for auth in [
        AuthContext::default(),
        caller("draft_verifier"),
        AuthContext {
            member_id: None,
            ..caller("admin")
        },
        AuthContext {
            instance_enabled: Some(true),
            ..caller("prover")
        },
        AuthContext {
            instance_enabled: Some(false),
            ..caller("prover")
        },
    ] {
        assert!(matches!(
            svc.list(&auth, &Filter::default()).await,
            Err(Error::Forbidden)
        ));
        assert!(matches!(svc.grant(&auth, "s").await, Err(Error::Forbidden)));
    }
}

#[test]
fn olean_planner_retains_scoped_prover_grants() {
    let planner = caller("planner");
    let mut row = OleanRecord {
        release: release(),
        task_planner: false,
        active_claim: true,
        project_member: false,
        policy_current: true,
    };
    assert!(visible(&planner, &row));
    row.policy_current = false;
    assert!(!visible(&planner, &row));
    row.policy_current = true;
    row.active_claim = false;
    assert!(!visible(&planner, &row));
    row.project_member = true;
    row.release.snapshot.project_id = Some("proj".into());
    row.release.snapshot.access_policy = "project_members".into();
    assert!(row.release.valid());
    assert!(visible(&planner, &row));
    row.release.snapshot.access_policy = "planners_only".into();
    assert!(!visible(&planner, &row));
}

#[test]
fn olean_rejects_untrusted_metadata() {
    let entry = release();
    assert!(entry.valid());
    for (name, bad) in [
        ("github_repo", json!("untrusted/repository")),
        ("release_tag", json!("../bad")),
        ("total_bytes", json!(35)),
        ("access_policy", json!("project_members")),
        ("visibility", json!("public")),
        ("task_id", Value::Null),
        ("toolchain", json!("tool\nchain")),
        ("lake_manifest_sha256", json!("short")),
    ] {
        let mut row = serde_json::to_value(&entry).unwrap();
        row[name] = bad;
        assert!(
            !serde_json::from_value::<Registration>(row).unwrap().valid(),
            "{name}"
        );
    }
    for (name, bad) in [
        ("asset_name", json!("../bad.olean.tar.gz")),
        ("asset_name", json!("part.zip")),
        ("asset_name", json!("part-0002.olean.tar.gz")),
        ("asset_name", json!("part.olean.tar.gz")),
        ("asset_name", json!("olean-manifest.v1.json")),
        ("asset_id", json!(0)),
        ("size_bytes", json!(180 * 1024 * 1024 + 1)),
        ("sha256", json!("missing")),
    ] {
        let mut row = serde_json::to_value(&entry).unwrap();
        row["assets"][0][name] = bad;
        assert!(
            !serde_json::from_value::<Registration>(row).unwrap().valid(),
            "{name}"
        );
    }
    let mut row = entry.clone();
    row.assets[1].asset_name = "part-0002.olean.tar.gz".into();
    assert!(!row.valid());
    row.assets.pop();
    row.snapshot.total_bytes = 32;
    assert!(!row.valid());
    let mut row = entry;
    row.assets.push(row.assets[0].clone());
    row.snapshot.total_bytes *= 2;
    assert!(!row.valid());
}

// Real HTTP requests to an ephemeral loopback socket with a test credential.
// The mock intentionally advertises a nonempty body then closes immediately.
async fn fixture(status: u16, location: &str, role: &str, expire: bool) -> Result<Grant, Error> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let reply=format!("HTTP/1.1 {status} Test\r\nLocation: {location}\r\nContent-Length: 8388608\r\nConnection: close\r\n\r\n");
    let (mut svc, repo) = counted_service(release(), expire);
    svc.links.mock(api);
    let count =
        if status == 302 && location == "https://objects.githubusercontent.com/test?sig=fixture" {
            2
        } else {
            1
        };
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        let mut streams = Vec::new();
        let mut paths = std::collections::HashSet::new();
        for _ in 0..count {
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "missing asset request"
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(err) => panic!("accept failed: {err}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let headers: Vec<_> = BufReader::new(&stream)
                .lines()
                .map(Result::unwrap)
                .take_while(|s| !s.is_empty())
                .collect();
            assert!([42,43].into_iter().any(|id|headers[0]==format!("GET /repos/ProofMesh-org/proofmesh-olean-cache/releases/assets/{id} HTTP/1.1")));
            assert!(paths.insert(headers[0].clone()));
            assert!(headers
                .iter()
                .any(|h| h.eq_ignore_ascii_case("accept: application/octet-stream")));
            assert!(headers
                .iter()
                .any(|h| h.eq_ignore_ascii_case(&format!("authorization: Bearer {SECRET}"))));
            streams.push(stream);
        }
        // Only answer once both asset requests arrived.
        for mut stream in streams {
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });
    let grant = svc.grant(&caller(role), "s").await;
    server.join().unwrap();
    // Even an upstream failure is one attempt, never one ticket per asset.
    assert_eq!(repo.tickets.load(Ordering::Relaxed), 1);
    // On the first error all unfinished siblings must release their slots.
    drop(svc.links.occupy_all_slots());
    grant
}

#[tokio::test]
async fn olean_saturated_host_does_not_debit_before_admission() {
    let (mut svc, repo) = counted_service(release(), false);
    svc.links.mock("http://127.0.0.1:1".into());
    let _slots = svc.links.occupy_all_slots();
    let auth = caller("prover");
    let result = tokio::time::timeout(Duration::from_secs(5), svc.grant(&auth, "s")).await;
    assert_eq!(repo.tickets.load(Ordering::Relaxed), 0);
    assert!(matches!(result, Ok(Err(Error::Upstream))));
}

#[tokio::test]
async fn olean_large_grant_replenishes_slots_and_keeps_registration_order() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut entry = release();
    for i in 2..=63 {
        let mut part = entry.assets[0].clone();
        part.asset_id = i + 42;
        part.asset_name = format!("part-{i:04}.olean.tar.gz");
        entry.snapshot.total_bytes += part.size_bytes;
        entry.assets.push(part);
    }
    assert!(entry.valid());
    let (mut svc, repo) = counted_service(entry, false);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    svc.links
        .mock(format!("http://{}", listener.local_addr().unwrap()));
    let serve = async {
        let mut delayed = Vec::new();
        for n in 1..=64 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut lines = BufReader::new(&mut stream).lines();
            let line = lines.next_line().await.unwrap().unwrap();
            let id = line
                .split_whitespace()
                .nth(1)
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap();
            while !lines.next_line().await.unwrap().unwrap().is_empty() {}
            let reply = format!("HTTP/1.1 302 Found\r\nLocation: https://objects.githubusercontent.com/{id}?sig=test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            // Seven slow responses must not prevent the eighth slot serving
            // the ninth request. No wall-clock latency assumptions.
            if n < 8 {
                delayed.push((stream, reply));
                continue;
            }
            stream.write_all(reply.as_bytes()).await.unwrap();
            if n == 9 {
                for (mut stream, reply) in delayed.drain(..) {
                    stream.write_all(reply.as_bytes()).await.unwrap();
                }
            }
        }
    };
    let auth = caller("prover");
    let (result, ()) = tokio::time::timeout(Duration::from_secs(7), async {
        tokio::join!(svc.grant(&auth, "s"), serve)
    })
    .await
    .expect("the ninth request did not start while seven links were delayed");
    let grant = result.unwrap();
    assert_eq!(grant.assets.len(), 64);
    for (link, expected) in grant.assets.iter().zip(&repo.entry.assets) {
        assert_eq!(&link.asset, expected);
        assert_eq!(
            link.url,
            format!(
                "https://objects.githubusercontent.com/{}?sig=test",
                expected.asset_id
            )
        );
    }
    assert_eq!(repo.tickets.load(Ordering::Relaxed), 1);
    assert_eq!(repo.reads.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn olean_302_grant_rechecks_and_never_downloads() {
    let url = "https://objects.githubusercontent.com/test?sig=fixture";
    for role in ["admin", "trusted_verifier", "planner", "prover"] {
        let grant = fixture(302, url, role, false).await.unwrap();
        let value = serde_json::to_value(grant).unwrap();
        assert_eq!(value["assets"][0]["url"], url);
        assert_eq!(value["assets"][1]["url"], url);
        assert_eq!(value["snapshot_id"], "s");
        assert!(!value.to_string().contains(SECRET));
    }
    assert!(matches!(
        fixture(302, url, "prover", true).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        fixture(200, url, "admin", false).await,
        Err(Error::Upstream)
    ));
    assert!(matches!(
        fixture(
            302,
            "https://objects.githubusercontent.com/test?sig=1\r\nLocation: https://example.invalid",
            "admin",
            false
        )
        .await,
        Err(Error::Upstream)
    ));
}

#[tokio::test]
async fn olean_rejects_unsafe_and_reflected_locations() {
    for bad in [
        "http://objects.githubusercontent.com/test?sig=1",
        "https://objects.githubusercontent.com:444/test?sig=1",
        "https://objects.githubusercontent.com.evil.invalid/test?sig=1",
        "https://objects.githubusercontent.com@other.invalid/test?sig=1",
        "https://github.com/other/repo/releases/download/tag/asset",
        "https://objects.githubusercontent.com/test",
        "https://objects.githubusercontent.com/test?sig=test_only_credential",
        "https://objects.githubusercontent.com/test?sig=test%5Fonly%5Fcredential",
        "https://objects.githubusercontent.com/test%5Fonly%5Fcredential?sig=1",
        "https://objects.githubusercontent.com/test?sig=1#fragment",
    ] {
        assert!(matches!(
            fixture(302, bad, "admin", false).await,
            Err(Error::Upstream)
        ));
    }
}
