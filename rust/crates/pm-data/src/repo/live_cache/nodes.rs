use super::*;
use sqlx::Row;

// Production proof trees exceed 32k settled nodes; keep the line-count/digest
// cache well above active corpus scale (~64 MiB at 512k settled entries) so
// warm dashboard and leaderboard polls never re-read TOAST proof bodies.
const MAX_CACHED_NODES: usize = 524_288;
const BATCH: usize = 64;
const CHECK_INTERVAL: Duration = Duration::from_secs(600);

// Only the two source fields selected by the contribution scorer can affect the
// count. An in-place correction may have the same byte length and node version.
// In compact reads only non-pruned siblings feed proof_impact's template
// comparison. Keep the full statement on the raw repository API.
const METADATA: &str = "
SELECT node_id, parent_node_id, version, status, difficulty, contributor,
       model_id, harness,
       CASE WHEN $1 OR (parent_node_id IS NOT NULL AND status <> 'PRUNED')
            THEN statement ELSE '' END AS statement,
       xmin::text::bigint AS source_writer,
       CASE WHEN contributor IS NOT NULL AND status IN ('VERIFIED','DECOMPOSED')
            THEN concat_ws('/', tableoid, ctid, xmin, version, status)
       END AS source_version
FROM nodes ORDER BY seq, node_id";

// Match pm_domain::count_proof_lines. Collapse a run of line breaks
// separated only by horizontal whitespace, or any single non-LF break,
// into one LF. In normal Lean sources most lines need no regex match.
// Explicit code points and C collation keep the result independent of locale.
const LINE_BREAK_RUN: &str = concat!(
    "[\u{a}-\u{d}\u{1c}-\u{1e}\u{85}\u{2028}\u{2029}]",
    "(?:[\u{9}\u{1f}\u{20}\u{a0}\u{1680}\u{2000}-\u{200a}\u{202f}\u{205f}\u{3000}]*",
    "[\u{a}-\u{d}\u{1c}-\u{1e}\u{85}\u{2028}\u{2029}])+",
    "|[\u{b}-\u{d}\u{1c}-\u{1e}\u{85}\u{2028}\u{2029}]",
);

// Pad both ends and separate the fields with LF. After collapsing blank
// lines, N nonblank lines have N+1 delimiters, even for two empty fields.
// OFFSET 0 prevents PG16 from inlining the normalization twice. No proof
// text crosses the connection, including on a cold or interrupted load.
const LINE_COUNTS: &str = r#"
SELECT node_id,
       octet_length(normalized) - octet_length(replace(normalized, E'\n', '')) - 1 AS lines,
       fingerprint
FROM (
    SELECT node_id, position,
           regexp_replace((E'\n' || proof || E'\n' || helpers || E'\n') COLLATE "C",
                          $2, E'\n', 'g') AS normalized,
           sha256(convert_to(proof, 'UTF8')) || sha256(convert_to(helpers, 'UTF8')) AS fingerprint
    FROM (
        SELECT n.node_id, wanted.position,
            coalesce(CASE WHEN n.status='VERIFIED' THEN n.verified_body ELSE n.glue_proof END, '') AS proof,
            CASE WHEN n.status='VERIFIED' THEN n.verified_helpers ELSE n.glue_helpers END AS helpers
        FROM unnest($1::text[]) WITH ORDINALITY AS wanted(id, position)
        JOIN nodes n ON n.node_id=wanted.id
        WHERE n.contributor IS NOT NULL AND n.status IN ('VERIFIED','DECOMPOSED')
    ) sources
    OFFSET 0
) counts
ORDER BY position"#;

// Do not hash the corpus on every metadata read. A periodic check only returns
// the two independent UTF-8 digests, so moving bytes across fields is detected.
const FINGERPRINTS: &str = "
SELECT node_id,
    sha256(convert_to(coalesce(CASE WHEN status='VERIFIED' THEN verified_body ELSE glue_proof END, ''), 'UTF8'))
    || sha256(convert_to(CASE WHEN status='VERIFIED' THEN verified_helpers ELSE glue_helpers END, 'UTF8'))
FROM nodes WHERE node_id = ANY($1::text[])";

impl LiveCache {
    pub(in crate::repo) async fn nodes(
        &self,
        db: &mut PgConnection,
        full_statements: bool,
    ) -> Result<Vec<ContributionNode>, DataError> {
        let rows = sqlx::query(METADATA)
            .bind(full_statements)
            .fetch_all(&mut *db)
            .await?;
        let scope = Scope::read(db).await?;
        // Recheck the cache after a concurrent cold load. No pool checkout
        // inside this critical section, only the caller's existing transaction.
        let mut cache = self.lines.lock().await;
        let now = Instant::now();
        let check = cache
            .last_check
            .is_none_or(|t| now.duration_since(t) >= CHECK_INTERVAL);
        let mut next = Snapshot {
            scope,
            last_check: if check { Some(now) } else { cache.last_check },
            ..Default::default()
        };
        let mut nodes = Vec::with_capacity(rows.len());
        let mut misses = Vec::new();
        let mut checks = Vec::new();
        for row in rows {
            let mut node = ContributionNode::decode(&row)?;
            if let Some(version) = row.try_get::<Option<String>, _>("source_version")? {
                let writer = row.try_get("source_writer")?;
                if let Some(hit) = cache
                    .entries
                    .get(&node.node_id)
                    .filter(|e| e.version == version && cache.scope.allows(&next.scope, writer))
                {
                    if check {
                        checks.push((hit.checked, nodes.len()));
                    }
                    node.proof_lines = Some(hit.lines);
                    next.entries.insert(node.node_id.clone(), hit.clone());
                } else {
                    misses.push((nodes.len(), version));
                }
            }
            nodes.push(node);
        }
        if !checks.is_empty() {
            next.check_oldest(db, &nodes, checks, &mut misses, now)
                .await?;
        }
        // Keep completed batches if the client disconnects mid-scan. This is
        // only a cache of independently validated tuples, never a partial
        // response. Every retry rechecks the tuple version and snapshot scope.
        *cache = next;
        for batch in misses.chunks(BATCH) {
            let ids: Vec<_> = batch
                .iter()
                .map(|(i, _)| nodes[*i].node_id.as_str())
                .collect();
            let rows = sqlx::query(LINE_COUNTS)
                .bind(ids)
                .bind(LINE_BREAK_RUN)
                .fetch_all(&mut *db)
                .await?;
            if rows.len() != batch.len() {
                return Err(DataError::Decode(
                    "missing contribution sources in live snapshot".into(),
                ));
            }
            for (row, (i, version)) in rows.into_iter().zip(batch) {
                let node = &mut nodes[*i];
                if row.try_get::<&str, _>("node_id")? != node.node_id {
                    return Err(DataError::Decode(
                        "unexpected contribution source order".into(),
                    ));
                }
                let lines = usize::try_from(row.try_get::<i32, _>("lines")?)
                    .map_err(|_| DataError::Decode("invalid proof line count".into()))?;
                node.proof_lines = Some(lines);
                if cache.entries.len() < MAX_CACHED_NODES {
                    let entry = Entry {
                        version: version.clone(),
                        checked: now,
                        fingerprint: row
                            .try_get::<&[u8], _>("fingerprint")?
                            .try_into()
                            .map_err(|_| DataError::Decode("invalid proof digest".into()))?,
                        lines,
                    };
                    cache.entries.insert(node.node_id.clone(), Arc::new(entry));
                }
            }
        }
        Ok(nodes)
    }
}

impl Snapshot {
    async fn check_oldest(
        &mut self,
        db: &mut PgConnection,
        nodes: &[ContributionNode],
        mut checks: Vec<(Instant, usize)>,
        misses: &mut Vec<(usize, String)>,
        now: Instant,
    ) -> Result<(), DataError> {
        // Only one batch per interval, even after a long idle period. Ordinary
        // hits never advance the individual check times, so the batch rotates.
        if checks.len() > BATCH {
            checks.select_nth_unstable(BATCH);
            checks.truncate(BATCH);
        }
        let ids: Vec<_> = checks
            .iter()
            .map(|(_, i)| nodes[*i].node_id.as_str())
            .collect();
        let rows: HashMap<_, _> = sqlx::query_as::<_, (String, Vec<u8>)>(FINGERPRINTS)
            .bind(ids)
            .fetch_all(db)
            .await?
            .into_iter()
            .collect();
        for (_, i) in checks {
            let id = &nodes[i].node_id;
            let hit = self.entries.get_mut(id).ok_or_else(|| {
                DataError::Decode("missing contribution entry during cache check".into())
            })?;
            if rows
                .get(id)
                .is_some_and(|v| v.as_slice() == hit.fingerprint)
            {
                Arc::make_mut(hit).checked = now;
            } else {
                misses.push((i, hit.version.clone()));
                self.entries.remove(id);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
