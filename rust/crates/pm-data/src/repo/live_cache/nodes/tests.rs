use super::*;
use sha2::{Digest, Sha256};
use sqlx::Connection;

#[test]
fn physical_version_is_scoped_to_database_and_snapshot() {
    fn scope(source: &str, xmin: i64, xmax: i64) -> Scope {
        Scope {
            source: source.into(),
            xmin,
            xmax,
        }
    }

    let epoch = 1_i64 << 32;
    // An unrelated long-running transaction may hold xmin back while another
    // writer has already committed. Before wrap there is no ambiguous ID.
    assert!(scope("a", 10, 20).allows(&scope("a", 10, 21), 15));
    let old = scope("a", epoch - 5, epoch - 1);
    let next = scope("a", epoch + 3, epoch + 8);
    assert!(old.allows(&next, epoch - 6));
    assert!(!old.allows(&next, epoch - 5)); // in progress at the first read
    assert!(!old.allows(&next, 7)); // reused across the wrap
    assert!(old.allows(&next, 8)); // xmax is exclusive
    assert!(!next.allows(&old, 8));
    assert!(!old.allows(&scope("b", epoch + 3, epoch + 8), 8));
    assert!(!old.allows(&scope("a", epoch + 3, 2 * epoch), 8));
}

fn fingerprint(proof: &str, helpers: &str) -> [u8; 64] {
    let mut bytes = [0; 64];
    bytes[..32].copy_from_slice(&Sha256::digest(proof.as_bytes()));
    bytes[32..].copy_from_slice(&Sha256::digest(helpers.as_bytes()));
    bytes
}

#[test]
fn field_boundaries_are_part_of_the_fingerprint() {
    assert_ne!(fingerprint("ab", "c"), fingerprint("a", "bc"));
    assert_ne!(fingerprint("ab", "c"), fingerprint("a\n", "c"));
}

async fn executions(db: &mut PgConnection, statement: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT coalesce(sum(generic_plans + custom_plans), 0)::bigint
         FROM pg_prepared_statements WHERE statement=$1",
    )
    .bind(statement)
    .fetch_one(db)
    .await
    .unwrap()
}

async fn read_snapshot(cache: &LiveCache, db: &mut PgConnection) -> Vec<ContributionNode> {
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .unwrap();
    let nodes = cache.nodes(&mut tx, false).await.unwrap();
    tx.commit().await.unwrap();
    nodes
}

fn expire(cache: &mut LiveCache) {
    let snapshot = cache.lines.get_mut();
    snapshot.last_check = Some(Instant::now() - CHECK_INTERVAL);
}

#[tokio::test]
async fn pg_idle_hits_rotate_bounded_checks_without_reloading_unchanged_bodies() {
    let Ok(dsn) = std::env::var("PROOFMESH_DATABASE_URL") else {
        assert_ne!(
            std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref(),
            Ok("1")
        );
        return;
    };
    let mut db = PgConnection::connect(&dsn).await.unwrap();
    // Isolated to this connection, with the same source types as nodes.
    sqlx::query(
        "CREATE TEMP TABLE nodes AS
         SELECT i AS seq, 'n'||i AS node_id, NULL::text AS parent_node_id, 1 AS version,
                CASE WHEN i%2=0 THEN 'VERIFIED' ELSE 'DECOMPOSED' END AS status,
                'normal'::text AS difficulty, 'demo'::text AS contributor, 'm'::text AS model_id,
                NULL::text AS harness, 'True'::text AS statement, $1::text AS verified_body,
                'xyz'::text AS verified_helpers, NULL::text AS glue_proof, 'glue'::text AS glue_helpers
         FROM generate_series(0,128) i",
    )
    .bind("α\r\nβ\u{85}γ\u{2028}\u{1f}\u{2029}")
    .execute(&mut db)
    .await
    .unwrap();
    let mut cache = LiveCache::new(8);
    let cold = read_snapshot(&cache, &mut db).await;
    assert_eq!(cold.len(), 129);
    assert_eq!(cold[0].proof_lines, Some(4));
    assert_eq!(cold[1].proof_lines, Some(1));
    assert_eq!(read_snapshot(&cache, &mut db).await, cold);
    assert_eq!(executions(&mut db, LINE_COUNTS).await, 3);
    assert_eq!(executions(&mut db, FINGERPRINTS).await, 0);

    let first = cache.lines.get_mut().entries["n0"].checked;
    for remaining in [65, 1, 0] {
        expire(&mut cache);
        assert_eq!(read_snapshot(&cache, &mut db).await, cold);
        assert_eq!(read_snapshot(&cache, &mut db).await, cold);
        let unchanged = cache
            .lines
            .get_mut()
            .entries
            .values()
            .filter(|e| e.checked == first)
            .count();
        assert_eq!(unchanged, remaining);
    }
    assert_eq!(executions(&mut db, FINGERPRINTS).await, 3);
    assert_eq!(executions(&mut db, LINE_COUNTS).await, 3);

    // Simulate an apparent version match with a stale digest and count.
    expire(&mut cache);
    {
        let snapshot = cache.lines.get_mut();
        let stale = Arc::make_mut(snapshot.entries.get_mut("n0").unwrap());
        stale.checked = first;
        stale.fingerprint = fingerprint("wrong", "");
        stale.lines = 99;
    }
    assert_eq!(read_snapshot(&cache, &mut db).await, cold);
    assert_eq!(executions(&mut db, LINE_COUNTS).await, 4);

    sqlx::query("UPDATE pg_temp.nodes SET verified_helpers=E'x\\nz' WHERE node_id='n0'")
        .execute(&mut db)
        .await
        .unwrap();
    let corrected = read_snapshot(&cache, &mut db).await;
    assert_eq!(corrected[0].proof_lines, Some(5));
    assert_eq!(corrected[1..], cold[1..]);
    assert_eq!(executions(&mut db, LINE_COUNTS).await, 5);

    sqlx::query("UPDATE pg_temp.nodes SET status='DECOMPOSED', version=2 WHERE node_id='n0'")
        .execute(&mut db)
        .await
        .unwrap();
    sqlx::query("UPDATE pg_temp.nodes SET contributor=NULL WHERE node_id='n1'")
        .execute(&mut db)
        .await
        .unwrap();
    let changed = read_snapshot(&cache, &mut db).await;
    assert_eq!(changed[0].proof_lines, Some(1));
    assert_eq!(changed[1].proof_lines, None);
    assert_eq!(executions(&mut db, LINE_COUNTS).await, 6);
    assert_eq!(cache.lines.get_mut().entries.len(), 128);
    db.close().await.unwrap();
}

#[tokio::test]
async fn pg_count_projection_keeps_proof_text_off_the_wire_and_matches_rust() {
    use sqlx::Column;
    let Ok(dsn) = std::env::var("PROOFMESH_DATABASE_URL") else {
        assert_ne!(
            std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref(),
            Ok("1")
        );
        return;
    };
    let mut db = PgConnection::connect(&dsn).await.unwrap();
    let large = "x".repeat(1024 * 1024);
    let unicode = "雪\r\n\t  \u{2028}λ\u{85}β\u{2029}\u{1f}";
    sqlx::query(
        "CREATE TEMP TABLE nodes AS
         SELECT i::text AS node_id, 'demo'::text AS contributor,
                CASE WHEN i%2=0 THEN 'VERIFIED' ELSE 'DECOMPOSED' END AS status,
                p AS verified_body, h AS verified_helpers, h AS glue_proof, p AS glue_helpers
         FROM unnest($1::text[], $2::text[]) WITH ORDINALITY AS fixture(p, h, i)",
    )
    .bind([large.as_str(), unicode])
    .bind(["by trivial", "by exact α"])
    .execute(&mut db)
    .await
    .unwrap();
    let mut cases = Vec::new();
    // Include every whitespace character as well as neighboring, invisible
    // non-whitespace and ASCII control characters. PostgreSQL text rejects NUL.
    for ch in (1..=0x3001).filter_map(char::from_u32).filter(|c| {
        c.is_whitespace() || c.is_control() || matches!(c, '\u{200b}' | '\u{2060}' | '\u{3001}')
    }) {
        cases.push(format!("{ch}\nα{ch}β\r\n {ch}\t\n{ch}"));
    }
    // Every three-way combination catches runs crossing a field boundary,
    // adjacent CRLF, empty lines, and leading/trailing whitespace-only lines.
    let pieces = [
        "", "a", "α", "\t", "\u{a0}", "\u{1f}", "\r", "\n", "\r\n", "\u{85}", "\u{2028}",
    ];
    for a in pieces {
        for b in pieces {
            for c in pieces {
                cases.push(format!("{a}{b}{c}"));
            }
        }
    }
    sqlx::query(
        "INSERT INTO nodes SELECT 'case-'||i, 'demo', 'VERIFIED', p, '', '', ''
         FROM unnest($1::text[]) WITH ORDINALITY AS inputs(p,i)",
    )
    .bind(&cases)
    .execute(&mut db)
    .await
    .unwrap();
    let mut ids = vec!["1".to_owned(), "2".to_owned()];
    ids.extend((1..=cases.len()).map(|i| format!("case-{i}")));
    let rows = sqlx::query(LINE_COUNTS)
        .bind(&ids)
        .bind(LINE_BREAK_RUN)
        .fetch_all(&mut db)
        .await
        .unwrap();
    assert_eq!(rows.len(), ids.len());
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(
            row.columns().iter().map(Column::name).collect::<Vec<_>>(),
            ["node_id", "lines", "fingerprint"]
        );
        assert_eq!(row.get::<&str, _>("node_id"), ids[i]);
        let (proof, helpers) = match i {
            0 => ("by trivial", large.as_str()),
            1 => (unicode, "by exact α"),
            _ => (cases[i - 2].as_str(), ""),
        };
        assert_eq!(
            row.get::<i32, _>("lines") as usize,
            count_proof_lines(proof) + count_proof_lines(helpers),
            "case {i}"
        );
        assert_eq!(
            row.get::<&[u8], _>("fingerprint"),
            fingerprint(proof, helpers)
        );
    }
}

#[tokio::test]
async fn failed_batch_keeps_only_completed_counts_and_retry_revalidates_them() {
    let Ok(dsn) = std::env::var("PROOFMESH_DATABASE_URL") else {
        assert_ne!(
            std::env::var("PROOFMESH_REQUIRE_PG_TEST").as_deref(),
            Ok("1")
        );
        return;
    };
    let mut db = PgConnection::connect(&dsn).await.unwrap();
    // Introduce a decode failure in a later batch, after 64 valid rows.
    sqlx::query(
        "CREATE TEMP TABLE nodes AS
         SELECT i AS seq, 'n'||i AS node_id, NULL::text AS parent_node_id, 1 AS version,
                'VERIFIED'::text AS status, 'normal'::text AS difficulty, 'demo'::text AS contributor,
                'm'::text AS model_id, NULL::text AS harness, 'True'::text AS statement,
                NULL::text AS verified_body, CASE WHEN i <= $1 THEN 'a b' END AS verified_helpers,
                NULL::text AS glue_proof, ''::text AS glue_helpers FROM generate_series(1,$1 + 1) i",
    ).bind(BATCH as i32).execute(&mut db).await.unwrap();
    let mut cache = LiveCache::new(2);
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(cache.nodes(&mut tx, false).await.is_err());
    tx.rollback().await.unwrap();
    assert_eq!(cache.lines.get_mut().entries.len(), BATCH);
    let second = cache.lines.get_mut().entries["n2"].clone();
    sqlx::query(
        "UPDATE nodes SET verified_helpers=E'a\\nb' WHERE seq=1 OR verified_helpers IS NULL",
    )
    .execute(&mut db)
    .await
    .unwrap();
    let retry = read_snapshot(&cache, &mut db).await;
    assert_eq!(retry.len(), BATCH + 1);
    assert_eq!(retry[0].proof_lines, Some(2));
    assert_eq!(retry[BATCH].proof_lines, Some(2));
    assert!(Arc::ptr_eq(&cache.lines.get_mut().entries["n2"], &second));
}
