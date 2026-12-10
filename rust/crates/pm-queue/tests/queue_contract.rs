//! PG16 integration contract for the write-path queue slice (#285 Rust continuation).
//!
//! Mirrors the Python contract tests that pinned the same semantics on the
//! psycopg side: SKIP LOCKED cross-session skip, race uniqueness, lease
//! fences, and the reclaim single-active election. Each test runs against a
//! throwaway schema with a minimal replica of `verification_jobs` (the real
//! table's claim columns), so no shared state is touched.

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use tokio_postgres::{connect, Client, NoTls};

use pm_queue::{claim_next, complete, enqueue, renew_lease, try_reclaim_election, VerificationJob};

const SELECT_SQL: &str = "SELECT job_id FROM verification_jobs WHERE status='QUEUED' ORDER BY seq";
const UPDATE_SQL: &str = "UPDATE verification_jobs SET status='CLAIMED',worker_id=$1,attempts=attempts+1,lease_expires_at=$2 WHERE job_id=$3 AND status='QUEUED' RETURNING job_id";

fn base_dsn() -> Option<String> {
    std::env::var("PROOFMESH_DATABASE_URL").ok().filter(|v| !v.trim().is_empty())
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs_f64()
}

struct Harness {
    schema: String,
}

impl Harness {
    async fn connect() -> Option<(Harness, Client)> {
        let dsn = base_dsn()?;
        let schema = format!("pm_rq_{:016x}", rand_bits());
        let (client, connection) = connect(&dsn, NoTls).await.ok()?;
        tokio::spawn(connection);
        client
            .batch_execute(&format!(
                "CREATE SCHEMA {schema}; \
                 SET search_path TO {schema}; \
                 CREATE TABLE verification_jobs ( \
                     job_id text PRIMARY KEY, \
                     seq bigint GENERATED ALWAYS AS IDENTITY, \
                     kind text NOT NULL, \
                     backend text NOT NULL, \
                     source text NOT NULL DEFAULT '', \
                     created_at double precision NOT NULL, \
                     memory_tier text NOT NULL, \
                     status text NOT NULL DEFAULT 'QUEUED', \
                     worker_id text, \
                     worker_member_id text, \
                     worker_admission text, \
                     claim_id text, \
                     lease_expires_at double precision, \
                     started_at double precision, \
                     lease_epoch bigint NOT NULL DEFAULT 0, \
                     attempts integer NOT NULL DEFAULT 0, \
                     first_claimed_at double precision, \
                     result_json text, \
                     completed_at double precision \
                 )"))
            .await
            .ok()?;
        Some((Harness { schema }, client))
    }

    async fn seed(&self, client: &Client, count: usize) -> Vec<String> {
        let t = now();
        let mut ids = Vec::with_capacity(count);
        for index in 0..count {
            let job_id = format!("job-{index:03}");
            ids.push(job_id.clone());
            enqueue(client, &VerificationJob {
                job_id: &job_id,
                kind: "L1",
                backend: "mock",
                source: "",
                created_at: t,
                memory_tier: "8g",
            })
            .await
            .expect("enqueue");
        }
        ids
    }

    async fn cleanup(&self) {
        if let Some(dsn) = base_dsn() {
            if let Ok((client, connection)) = connect(&dsn, NoTls).await {
                tokio::spawn(connection);
                let _ = client
                    .batch_execute(&format!("DROP SCHEMA IF EXISTS {} CASCADE", self.schema))
                    .await;
            }
        }
    }
}

fn rand_bits() -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    std::process::id().hash(&mut hasher);
    now().to_bits().hash(&mut hasher);
    hasher.finish()
}

async fn fresh_client(schema: &str) -> Client {
    let dsn = base_dsn().expect("PROOFMESH_DATABASE_URL");
    let (client, connection) = connect(&dsn, NoTls).await.expect("connect");
    tokio::spawn(connection);
    client
        .batch_execute(&format!("SET search_path TO {schema}"))
        .await
        .expect("search_path");
    client
}

#[tokio::test]
async fn claim_takes_the_top_ranked_queued_job_and_fences() {
    let Some((harness, client)) = Harness::connect().await else { return };
    let ids = harness.seed(&client, 3).await;
    let worker = "w1";
    let expiry = now() + 60.0;
    let claimed = claim_next(&client, SELECT_SQL, &[], UPDATE_SQL, &[&worker, &expiry])
        .await
        .expect("claim");
    assert_eq!(claimed.as_deref(), Some(ids[0].as_str()), "top-ranked job first");
    let again = claim_next(&client, SELECT_SQL, &[], UPDATE_SQL, &[&worker, &expiry])
        .await
        .expect("claim 2");
    assert_eq!(again.as_deref(), Some(ids[1].as_str()));
    let row = client
        .query_one("SELECT status, attempts FROM verification_jobs WHERE job_id=$1", &[&ids[0]])
        .await
        .expect("row");
    let status: String = row.get("status");
    let attempts: i32 = row.get("attempts");
    assert_eq!(status, "CLAIMED");
    assert_eq!(attempts, 1);
    harness.cleanup().await;
}

#[tokio::test]
async fn a_locked_candidate_is_skipped_not_raced_or_blocked() {
    let Some((harness, client_a)) = Harness::connect().await else { return };
    harness.seed(&client_a, 2).await;
    let client_b = fresh_client(&harness.schema).await;
    let worker = "holder";
    let expiry = now() + 60.0;
    client_a.execute("BEGIN", &[]).await.expect("begin A");
    let held = claim_next(&client_a, SELECT_SQL, &[], UPDATE_SQL, &[&worker, &expiry])
        .await
        .expect("holder claim");
    assert!(held.is_some());
    // B skips the row A holds: takes the other job immediately, no block.
    let skipped = claim_next(&client_b, SELECT_SQL, &[], UPDATE_SQL, &[&"other", &expiry])
        .await
        .expect("B claim");
    assert!(skipped.is_some(), "B must get a job while A holds one");
    assert_ne!(skipped, held);
    client_a.execute("ROLLBACK", &[]).await.expect("rollback A");
    let after = claim_next(&client_b, SELECT_SQL, &[], UPDATE_SQL, &[&"other", &expiry])
        .await
        .expect("B claim after release");
    assert_eq!(after, held, "released row becomes claimable again");
    harness.cleanup().await;
}

#[tokio::test]
async fn eight_claimers_on_twenty_jobs_claim_each_job_once() {
    let Some((harness, client)) = Harness::connect().await else { return };
    harness.seed(&client, 20).await;
    let schema = harness.schema.clone();
    let claimed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let errors: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mut handles = Vec::new();
    for worker_index in 0..8u32 {
        let claimed = Arc::clone(&claimed);
        let errors = Arc::clone(&errors);
        let schema = schema.clone();
        handles.push(tokio::spawn(async move {
            let client = fresh_client(&schema).await;
            let worker = format!("racer-{worker_index}");
            let expiry = now() + 60.0;
            loop {
                client.execute("BEGIN", &[]).await.expect("begin");
                let job = claim_next(&client, SELECT_SQL, &[], UPDATE_SQL, &[&worker, &expiry]).await;
                client.execute("COMMIT", &[]).await.expect("commit");
                match job {
                    Ok(Some(job_id)) => claimed.lock().unwrap().push(job_id),
                    Ok(None) => break,
                    Err(err) => {
                        errors.lock().unwrap().push(err.to_string());
                        break;
                    }
                }
            }
        }));
    }
    for handle in handles {
        handle.await.expect("task");
    }
    {
        let errors = errors.lock().unwrap();
        assert!(errors.is_empty(), "race errors: {errors:?}");
    }
    let (count, unique_count) = {
        let claimed = claimed.lock().unwrap();
        let mut unique = claimed.clone();
        unique.sort();
        unique.dedup();
        (claimed.len(), unique.len())
    };
    assert_eq!(count, 20, "every job claimed exactly once");
    assert_eq!(unique_count, 20, "double claim detected");
    harness.cleanup().await;
}

#[tokio::test]
async fn lease_fences_reject_wrong_worker_and_stale_epoch() {
    let Some((harness, client)) = Harness::connect().await else { return };
    let ids = harness.seed(&client, 1).await;
    let job_id = ids[0].clone();
    let worker = "owner";
    let expiry = now() + 60.0;
    let claimed = claim_next(&client, SELECT_SQL, &[], UPDATE_SQL, &[&worker, &expiry])
        .await
        .expect("claim");
    assert_eq!(claimed.as_deref(), Some(job_id.as_str()));
    assert!(!renew_lease(&client, &job_id, 0, Some("other"), now() + 120.0, now()).await.expect("renew"));
    assert!(renew_lease(&client, &job_id, 0, Some(worker), now() + 120.0, now()).await.expect("renew"));
    assert!(!renew_lease(&client, &job_id, 1, Some(worker), now() + 120.0, now()).await.expect("renew stale epoch"));
    assert!(!complete(&client, &job_id, 0, Some("other"), "DONE", "{}", now(), now()).await.expect("complete"));
    assert!(complete(&client, &job_id, 0, Some(worker), "DONE", "{}", now(), now()).await.expect("complete"));
    assert!(!complete(&client, &job_id, 0, Some(worker), "DONE", "{}", now(), now()).await.expect("complete twice"));
    harness.cleanup().await;
}

#[tokio::test]
async fn reclaim_election_is_single_active_and_released_with_transaction() {
    let Some((harness, client_a)) = Harness::connect().await else { return };
    let client_b = fresh_client(&harness.schema).await;
    client_a.execute("BEGIN", &[]).await.expect("begin A");
    assert!(try_reclaim_election(&client_a).await.expect("election A"));
    assert!(!try_reclaim_election(&client_b).await.expect("election B while A holds"));
    client_a.execute("COMMIT", &[]).await.expect("commit A");
    assert!(try_reclaim_election(&client_b).await.expect("election B after release"));
    harness.cleanup().await;
}
