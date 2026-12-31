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

// Match pm_domain::count_proof_lines, independently for the two fields.
// The first character is neither Unicode White_Space nor U+001C..U+001F.
// Consume through the end of that logical line (all ten split characters).
// Explicit code points and C collation keep the result independent of LC_CTYPE.
const NONBLANK_LINE: &str = concat!(
    "[^\u{9}-\u{d}\u{1c}-\u{20}\u{85}\u{a0}\u{1680}\u{2000}-\u{200a}",
    "\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}]",
    "[^\u{a}-\u{d}\u{1c}-\u{1e}\u{85}\u{2028}\u{2029}]*",
);

// A cold cache or a changed tuple must not transfer TOAST proof text either.
// Return only the ID, count and the same pair of digests used for rechecks.
const LINE_COUNTS: &str = r#"
SELECT node_id,
       regexp_count(proof COLLATE "C", $2) + regexp_count(helpers COLLATE "C", $2) AS lines,
       sha256(convert_to(proof, 'UTF8')) || sha256(convert_to(helpers, 'UTF8')) AS fingerprint
FROM (
    SELECT n.node_id, wanted.position,
        coalesce(CASE WHEN n.status='VERIFIED' THEN n.verified_body ELSE n.glue_proof END, '') AS proof,
        CASE WHEN n.status='VERIFIED' THEN n.verified_helpers ELSE n.glue_helpers END AS helpers
    FROM unnest($1::text[]) WITH ORDINALITY AS wanted(id, position)
    JOIN nodes n ON n.node_id=wanted.id
    WHERE n.contributor IS NOT NULL AND n.status IN ('VERIFIED','DECOMPOSED')
) sources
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
                .bind(NONBLANK_LINE)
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
