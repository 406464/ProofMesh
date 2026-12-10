//! Concurrent storage-load harness for the write path (#285 P0 baseline, Rust port).
//!
//! Drives `workers` tasks against a throwaway schema, cycling
//! claim -> renew -> complete on `verification_jobs` with a shared op budget,
//! and reports qps / p50 / p95 / p99 plus error counts. This is the Rust twin
//! of the Python `benchmark db-load` baseline and the storage-side driver the
//! #317 parity harness will reuse.
//!
//! Usage: `PROOFMESH_DATABASE_URL=... cargo run -p pm-queue --bin queue_load`
//! Env knobs: `QUEUE_LOAD_WORKERS` (default 4), `QUEUE_LOAD_OPS` (default 50).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use pm_queue::{claim_next, complete, enqueue, renew_lease, VerificationJob};
use tokio_postgres::NoTls;

const SELECT_SQL: &str = "SELECT job_id FROM verification_jobs WHERE status='QUEUED' ORDER BY seq";
const UPDATE_SQL: &str = "UPDATE verification_jobs SET status='CLAIMED',worker_id=$1,attempts=attempts+1,lease_expires_at=$2 WHERE job_id=$3 AND status='QUEUED' RETURNING job_id";

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs_f64()
}

fn percentile(ordered: &[f64], fraction: f64) -> Option<f64> {
    if ordered.is_empty() {
        return None;
    }
    let index = ((ordered.len() - 1) as f64 * fraction).round() as usize;
    Some(ordered[index])
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dsn = std::env::var("PROOFMESH_DATABASE_URL").expect("PROOFMESH_DATABASE_URL required");
    let workers: usize = std::env::var("QUEUE_LOAD_WORKERS").ok().and_then(|v| v.parse().ok()).unwrap_or(4).max(1);
    let ops: usize = std::env::var("QUEUE_LOAD_OPS").ok().and_then(|v| v.parse().ok()).unwrap_or(50).max(1);
    let (client, connection) = tokio_postgres::connect(&dsn, NoTls).await?;
    tokio::spawn(connection);
    let schema = format!("pm_bench_rqt_{:016x}", rand_bits());
    client
        .batch_execute(&format!(
            "CREATE SCHEMA {schema}; SET search_path TO {schema}; \
             CREATE TABLE verification_jobs ( \
                 job_id text PRIMARY KEY, seq bigint GENERATED ALWAYS AS IDENTITY, \
                 kind text NOT NULL, backend text NOT NULL, source text NOT NULL DEFAULT '', \
                 created_at double precision NOT NULL, memory_tier text NOT NULL, \
                 status text NOT NULL DEFAULT 'QUEUED', worker_id text, worker_member_id text, \
                 worker_admission text, claim_id text, lease_expires_at double precision, \
                 started_at double precision, lease_epoch bigint NOT NULL DEFAULT 0, \
                 attempts integer NOT NULL DEFAULT 0, first_claimed_at double precision, \
                 result_json text, completed_at double precision)"))
        .await?;

    let seeded = now();
    for index in 0..ops {
        let job_id = format!("load-{index:05}");
        enqueue(&client, &VerificationJob {
            job_id: &job_id, kind: "L1", backend: "mock", source: "",
            created_at: seeded, memory_tier: "8g",
        }).await?;
    }

    let remaining = Arc::new(AtomicUsize::new(ops));
    let latencies: Arc<std::sync::Mutex<Vec<f64>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let errors = Arc::new(AtomicUsize::new(0));
    let started = Instant::now();
    let mut handles = Vec::new();
    for worker_index in 0..workers {
        let client_setup = dsn.clone();
        let schema_setup = schema.clone();
        let remaining = Arc::clone(&remaining);
        let latencies = Arc::clone(&latencies);
        let errors = Arc::clone(&errors);
        handles.push(tokio::spawn(async move {
            let (client, connection) = tokio_postgres::connect(&client_setup, NoTls).await.expect("connect");
            tokio::spawn(connection);
            client.batch_execute(&format!("SET search_path TO {schema_setup}")).await.expect("search_path");
            let worker = format!("loader-{worker_index}");
            let expiry = now() + 60.0;
            loop {
                // compare_exchange, not fetch_sub: a wrapping fetch_sub would
                // hand out usize::MAX tickets and spin forever.
                let left = remaining.load(Ordering::SeqCst);
                if left == 0 {
                    break;
                }
                if remaining.compare_exchange_weak(left, left - 1, Ordering::SeqCst, Ordering::SeqCst).is_err() {
                    continue;
                }
                let op_started = Instant::now();
                let outcome: Result<(), Box<dyn std::error::Error + Send + Sync>> = async {
                    client.execute("BEGIN", &[]).await?;
                    let job = claim_next(&client, SELECT_SQL, &[], UPDATE_SQL, &[&worker, &expiry]).await?;
                    client.execute("COMMIT", &[]).await?;
                    let Some(job_id) = job else { return Ok(()) };
                    renew_lease(&client, &job_id, 0, Some(&worker), expiry, now()).await?;
                    complete(&client, &job_id, 0, Some(&worker), "DONE", "{}", now(), now()).await?;
                    Ok(())
                }
                .await;
                if outcome.is_err() {
                    errors.fetch_add(1, Ordering::SeqCst);
                } else {
                    latencies.lock().unwrap().push(op_started.elapsed().as_secs_f64() * 1000.0);
                }
            }
        }));
    }
    for handle in handles {
        handle.await?;
    }
    let elapsed = started.elapsed().as_secs_f64();
    let mut ordered = Arc::try_unwrap(latencies).unwrap().into_inner().unwrap();
    ordered.sort_by(f64::total_cmp);
    let done = ordered.len();
    println!("workers={workers} ops={ops} completed={done} errors={}", errors.load(Ordering::SeqCst));
    println!("qps={:.2}", done as f64 / elapsed.max(f64::EPSILON));
    for (label, fraction) in [("p50_ms", 0.50), ("p95_ms", 0.95), ("p99_ms", 0.99)] {
        println!("{label}={}", percentile(&ordered, fraction).map(|v| format!("{v:.3}")).unwrap_or_else(|| "n/a".into()));
    }
    client.batch_execute(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE")).await?;
    Ok(())
}

fn rand_bits() -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    std::process::id().hash(&mut hasher);
    now().to_bits().hash(&mut hasher);
    hasher.finish()
}
