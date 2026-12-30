use super::*;
use sqlx::{postgres::PgRow, Row};

#[derive(Default)]
pub(super) struct History {
    pub inputs: ContributionInputs,
    pub usage: LiveUsage,
    pub active_seconds: f64,
    pub recent: Vec<RecentCompletionRecord>,
}

pub(super) async fn load(
    db: &mut PgConnection,
    cache: &live_cache::LiveCache,
    dashboard: bool,
    include_raw_sessions: bool,
) -> Result<History, DataError> {
    let mut nodes = cache.nodes(db).await?;
    if nodes.iter().any(|n| n.status == "DECOMPOSED") {
        project_split_evidence(db, &mut nodes).await?;
    }
    let loaded = cache.sessions(db, dashboard, include_raw_sessions).await?;
    Ok(History {
        inputs: ContributionInputs {
            nodes,
            sessions: loaded.sessions,
            events: Vec::new(),
            session_rollup: loaded.session_rollup,
        },
        usage: loaded.usage,
        active_seconds: loaded.active_seconds,
        recent: loaded.recent,
    })
}

// A source-cache hit proves nothing about a later merge, replan or incident.
// Always read current evidence in the same repeatable-read transaction.
async fn project_split_evidence(
    db: &mut PgConnection,
    nodes: &mut [ContributionNode],
) -> Result<(), DataError> {
    let mut evidence: std::collections::HashMap<_, _> = sqlx::query_as::<_, (String, bool, bool, i64)>(
        "WITH merged AS (
            SELECT DISTINCT t.task_id
            FROM tasks t JOIN nodes root ON root.task_id=t.task_id
            WHERE t.status IN ('PREFLIGHT_PASSED','GOLDBACH_PROVED')
            AND (t.merged_source IS NOT NULL OR t.merged_manifest_json IS NOT NULL)
            AND root.parent_node_id IS NULL AND root.status='DECOMPOSED'
            AND EXISTS (
                SELECT 1 FROM verifications v
                WHERE v.node_id = root.node_id AND v.lease_epoch = root.lease_epoch
                  AND v.tier='FULL' AND v.backend='lean'
                  AND v.ok=1 AND v.guard_ok=1 AND v.compiler_checked=1
                  AND v.counts_toward_job_outcome=1
            )
         )
         SELECT n.node_id,
            n.parent_node_id IS NULL AND m.task_id IS NOT NULL,
            EXISTS (
                SELECT 1 FROM points_claim_outbox o
                WHERE o.claim_type='SPLIT_INVALIDATED'
                  AND (o.task_id, o.node_id, o.node_version)=(n.task_id, n.node_id, n.version)
            ),
            CASE WHEN m.task_id IS NOT NULL
                THEN COALESCE(f.low_quality_split_penalty, 0)
                ELSE COALESCE(r.low_quality_split_penalty, 0) END::bigint
         FROM nodes n
         LEFT JOIN merged m ON m.task_id=n.task_id
         LEFT JOIN points_legacy_split_penalties f ON f.node_id=n.node_id AND f.node_version=n.version
         LEFT JOIN points_split_risk r ON r.member_id=lower(btrim(split_part(n.contributor, ':', 1)))
         WHERE n.status='DECOMPOSED'",
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|(id, merged, invalid, penalty)| (id, (merged, invalid, penalty)))
    .collect();
    for node in nodes.iter_mut().filter(|n| n.status == "DECOMPOSED") {
        if let Some((merged, invalid, penalty)) = evidence.remove(&node.node_id) {
            node.root_merge_verified = merged;
            node.split_invalidated = invalid;
            node.low_quality_split_penalty = u64::try_from(penalty)
                .map_err(|_| DataError::Decode("negative split penalty".into()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
fn add_usage(usage: &mut LiveUsage, session: &ContributionSession) -> Result<(), DataError> {
    for (sum, value, name) in [
        (
            &mut usage.proof_tokens,
            session.reported_total_tokens,
            "proof",
        ),
        (
            &mut usage.input_tokens,
            session.reported_input_tokens,
            "input",
        ),
        (
            &mut usage.output_tokens,
            session.reported_output_tokens,
            "output",
        ),
    ] {
        *sum = sum
            .checked_add(value)
            .ok_or_else(|| DataError::Decode(format!("invalid token count in {name}")))?;
    }
    Ok(())
}

// Match the non-NULL top ten in recent_completions.sql. PostgreSQL sorts NaN
// above numbers. Equal times favor the incoming (higher session_id) row.
pub(super) fn record_completion(recent: &mut Vec<(f64, usize)>, at: Option<f64>, index: usize) {
    let Some(at) = at else { return };
    let position = recent.partition_point(|&(old, _)| old > at || (old.is_nan() && !at.is_nan()));
    if position < 10 {
        recent.insert(position, (at, index));
        recent.truncate(10);
    }
}

impl DecodeRow for ContributionNode {
    fn decode(row: &PgRow) -> Result<Self, DataError> {
        Ok(Self {
            task_id: row.try_get("task_id")?,
            node_id: row.try_get("node_id")?,
            parent_node_id: row.try_get("parent_node_id")?,
            version: row.try_get("version")?,
            status: row.try_get("status")?,
            difficulty: row.try_get("difficulty")?,
            contributor: row.try_get("contributor")?,
            model_id: row.try_get("model_id")?,
            harness: row.try_get("harness")?,
            statement: row.try_get("statement")?,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_order_skips_nulls_and_honors_postgres_nan_and_equal_timestamps() {
        let times = [
            Some(-9.),
            None,
            Some(f64::NAN),
            Some(1.),
            Some(-0.),
            Some(0.),
            Some(f64::NEG_INFINITY),
            Some(f64::INFINITY),
            None,
            Some(f64::NAN),
            Some(1.),
            Some(-1.),
        ];
        let mut recent = Vec::new();
        for (index, time) in times.into_iter().enumerate() {
            record_completion(&mut recent, time, index);
        }
        let ids: Vec<_> = recent.into_iter().map(|(_, i)| i).collect();
        assert_eq!(ids, [9, 2, 7, 10, 3, 5, 4, 11, 0, 6]);
    }

    #[test]
    fn usage_checks_all_three_wide_totals_independently() {
        let mut usage = LiveUsage::default();
        let session = ContributionSession {
            reported_input_tokens: u128::MAX,
            reported_output_tokens: u128::MAX,
            reported_total_tokens: u128::MAX,
            ..Default::default()
        };
        add_usage(&mut usage, &session).unwrap();
        for (total, input, output) in [(1, 0, 0), (0, 1, 0), (0, 0, 1)] {
            let extra = ContributionSession {
                reported_total_tokens: total,
                reported_input_tokens: input,
                reported_output_tokens: output,
                ..Default::default()
            };
            assert!(matches!(
                add_usage(&mut usage, &extra),
                Err(DataError::Decode(_))
            ));
        }
    }
}
