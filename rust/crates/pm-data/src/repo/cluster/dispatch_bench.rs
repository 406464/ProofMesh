//! Run explicitly on a disposable PostgreSQL database, not in normal CI.
use crate::{PgPoolConfig, PgPoolHandle};
use serde_json::Value;
use sqlx::PgConnection;

const WARMUP: usize = 5;
const RUNS: usize = 40;

// Synthetic 8-way tree, 2,085 parents and 14,595 leaves. The first two
// open leaves are paused in the smaller case. Each open leaf has 24 reports.
async fn populate(db: &mut PgConnection, open: i32) {
    sqlx::raw_sql(
        "INSERT INTO tasks(task_id,module_name,frozen_statement,imports,backend)
         VALUES ('tree','Bench.Tree','True','[]','lean');
         INSERT INTO nodes(task_id,node_id,parent_node_id,statement,imports,status,verified_body)
         SELECT 'tree','n'||i, CASE WHEN i>1 THEN 'n'||((i-2)/8+1) END,'True','[]',
             CASE WHEN i<=2085 THEN 'DECOMPOSED' ELSE 'VERIFIED' END,
             CASE WHEN i>2085 THEN 'by trivial' END
         FROM generate_series(1,16680) s(i) ORDER BY i",
    )
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE nodes SET status='OPEN',verified_body=NULL,lease_epoch=38,
              dispatch_paused=CASE WHEN $1=43 AND node_id IN ('n2086','n2087') THEN 1 ELSE 0 END
         WHERE substring(node_id,2)::int BETWEEN 2086 AND 2085+$1",
    )
    .bind(open)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::raw_sql(
        "INSERT INTO negative_cache(node_id,version,failure_class,strategy_fingerprint,tried_approach,
             lean_error_digest,verifiable_fact,recommended_action,model_family,compiler_fact,compiler_digest)
         SELECT n.node_id,n.version,CASE WHEN s.i=3 THEN 'OTHER' ELSE 'LOCAL_STUCK' END,
             s.i::text,'','','','','unknown','','' FROM nodes n CROSS JOIN generate_series(1,24) s(i)
         WHERE n.status='OPEN' ORDER BY n.seq,s.i;
         ANALYZE nodes; ANALYZE negative_cache; ANALYZE node_edges",
    )
    .execute(&mut *db)
    .await
    .unwrap();
}

const BASELINE_FAMILIES: &str = "
SELECT n.task_id, n.node_id, c.model_family
FROM negative_cache c JOIN nodes n ON n.node_id = c.node_id AND n.version = c.version
WHERE n.task_id = ANY($1::text[]) AND n.status = 'OPEN' AND c.count_counterexample IS NULL";

fn explain(q: &str) -> String {
    format!("EXPLAIN (ANALYZE, TIMING OFF, SUMMARY ON, FORMAT JSON) {q}")
}

fn report(label: &str, open: i32, kind: &str, metric: &str, mut times: Vec<f64>) {
    times.sort_by(f64::total_cmp);
    println!(
        "{label} open={open} {kind} {metric} n={RUNS} median_ms={:.3} p95_ms={:.3} raw_ms={times:?}",
        (times[RUNS / 2 - 1] + times[RUNS / 2]) / 2.0,
        times[(RUNS * 95).div_ceil(100) - 1]
    );
}

async fn compare(db: &mut PgConnection, sql: &str, label: &str, open: i32) {
    let baseline = sql.replace(pressure!(), "");
    assert_ne!(baseline, sql);
    let nodes = [explain(&baseline), explain(sql)];
    let reports = [explain(BASELINE_FAMILIES), explain(super::CACHE_FAMILIES)];
    let history = explain(crate::repo::tasks::FAILURE_HISTORY);
    let mut samples = [Vec::new(), Vec::new()];
    let mut totals = [Vec::new(), Vec::new()];
    let tasks = ["tree"];
    for round in 0..WARMUP + RUNS {
        for index in [round % 2, 1 - round % 2] {
            let mut report_query = sqlx::query_scalar(&reports[index]).bind(tasks.as_slice());
            if index == 1 {
                report_query = report_query.bind(100.0_f64);
            }
            let failures: Value = report_query.fetch_one(&mut *db).await.unwrap();
            let plan: Value = sqlx::query_scalar(&nodes[index])
                .bind(100.0_f64)
                .bind(tasks.as_slice())
                .fetch_one(&mut *db)
                .await
                .unwrap();
            assert_eq!(plan[0]["Plan"]["Actual Rows"], 16680);
            assert_eq!(failures[0]["Plan"]["Actual Rows"], open * 24);
            let node_ms = plan[0]["Execution Time"].as_f64().unwrap();
            let mut total = node_ms + failures[0]["Execution Time"].as_f64().unwrap();
            if label == "preview" {
                let plan: Value = sqlx::query_scalar(&history)
                    .bind(tasks.as_slice())
                    .bind(100.0_f64)
                    .fetch_one(&mut *db)
                    .await
                    .unwrap();
                total += plan[0]["Execution Time"].as_f64().unwrap();
            }
            if round >= WARMUP {
                samples[index].push(node_ms);
                totals[index].push(total);
            }
        }
    }
    for (kind, (nodes, total)) in ["baseline", "pressure"]
        .into_iter()
        .zip(samples.into_iter().zip(totals))
    {
        report(label, open, kind, "nodes", nodes);
        report(label, open, kind, "total", total);
    }
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL benchmark"]
async fn dispatch_pressure_sql() {
    let dsn = std::env::var("PROOFMESH_DATABASE_URL").expect("set a disposable test DSN");
    let admin = PgPoolHandle::connect(&PgPoolConfig::new(&dsn))
        .await
        .unwrap();
    let schema: String =
        sqlx::query_scalar("SELECT 'bench_pressure_' || replace(gen_random_uuid()::text, '-', '')")
            .fetch_one(admin.pool())
            .await
            .unwrap();
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(admin.pool())
        .await
        .unwrap();
    let pool = PgPoolHandle::connect(&PgPoolConfig::new(&dsn).with_schema(&schema))
        .await
        .unwrap();
    crate::apply_schema_migrations(&pool, &crate::load_schema_bundle().unwrap(), 1_700_000_000.)
        .await
        .unwrap();
    for open in [43, 10000] {
        let mut tx = pool.begin_read_write().await.unwrap();
        // Identical per-session setting keeps the unchanged preview history
        // aggregate in memory on hosts with slow temporary storage.
        sqlx::query("SET LOCAL work_mem='64MB'")
            .execute(&mut *tx)
            .await
            .unwrap();
        populate(&mut tx, open).await;
        compare(&mut tx, super::CLAIM_NODES, "claim", open).await;
        compare(&mut tx, super::DISPATCH_NODES, "preview", open).await;
        tx.rollback().await.unwrap();
    }
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(admin.pool())
        .await
        .unwrap();
    admin.close().await;
}
