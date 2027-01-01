use super::*;

fn decode_node_attribution(row: &sqlx::postgres::PgRow) -> Result<NodeAttribution, DataError> {
    let contributor: Option<String> = row.try_get("contributor")?;
    Ok(NodeAttribution {
        node_id: row.try_get("node_id")?,
        task_id: row.try_get("task_id")?,
        status: row.try_get("status")?,
        difficulty: row.try_get("difficulty")?,
        canonical_member: contributor
            .as_deref()
            .map(|c| canonical_member(c).to_owned()),
        contributor,
    })
}

async fn lock_node(db: &mut PgConnection, node_id: &str) -> Result<NodeAttribution, DataError> {
    let row = sqlx::query(
        "SELECT node_id, task_id, status, difficulty, contributor
         FROM nodes WHERE node_id = $1 FOR UPDATE",
    )
    .bind(node_id)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| DataError::NotFound("node_not_found".into()))?;
    decode_node_attribution(&row)
}

pub(super) async fn detail(
    repo: &PgRepositories,
    node_id: &str,
) -> Result<AdminNodeDetail, DataError> {
    // Read both the node and its top-10 contributor changes in one atomic
    // MVCC statement snapshot on the read pool, avoiding multi-round-trip
    // transaction start/commit overhead.
    let pool = repo.pool.read_pool().unwrap_or(repo.pool.pool());
    let rows = sqlx::query(
        "WITH target_node AS (
             SELECT node_id, task_id, status, difficulty, contributor
             FROM nodes
             WHERE node_id = $1
         ), recent_changes AS (
             SELECT id, actor, old_contributor, new_contributor, reason, at
             FROM node_contributor_changes
             WHERE node_id = $1
             ORDER BY id DESC
             LIMIT 10
         )
         SELECT n.node_id, n.task_id, n.status, n.difficulty, n.contributor,
                c.id AS change_id, c.actor, c.old_contributor, c.new_contributor,
                c.reason, c.at
         FROM target_node n
         LEFT JOIN recent_changes c ON TRUE
         ORDER BY c.id DESC",
    )
    .bind(node_id)
    .fetch_all(pool)
    .await?;
    let Some(first) = rows.first() else {
        return Err(DataError::NotFound("node_not_found".into()));
    };
    let node = decode_node_attribution(first)?;
    let mut history = Vec::with_capacity(rows.len());
    for row in &rows {
        if let Some(id) = row.try_get::<Option<i64>, _>("change_id")? {
            history.push(ContributorChange {
                id,
                actor: row.try_get("actor")?,
                old_contributor: row.try_get("old_contributor")?,
                new_contributor: row.try_get("new_contributor")?,
                reason: row.try_get("reason")?,
                at: row.try_get("at")?,
            });
        }
    }
    Ok(AdminNodeDetail { node, history })
}

pub(super) async fn correct(
    repo: &PgRepositories,
    node_id: &str,
    actor: &str,
    input: ContributorCorrection,
) -> Result<ContributorCorrectionResult, DataError> {
    let mut tx = repo.pool.begin_read_write().await?;
    let mut node = lock_node(&mut tx, node_id).await?;
    // Decomposed ancestors earn a share of productive verified descendants.
    if !matches!(node.status.as_str(), "VERIFIED" | "DECOMPOSED") {
        return Err(DataError::Conflict("node_not_attributable".into()));
    }
    if input
        .expected_contributor
        .as_ref()
        .is_some_and(|v| v != &node.contributor)
    {
        return Err(DataError::Conflict("contributor_changed".into()));
    }
    let old_contributor = node.contributor.clone();
    let new_contributor = input.contributor;
    let mut audit_id = None;
    if old_contributor.as_deref() != Some(&new_contributor) {
        sqlx::query("UPDATE nodes SET contributor = $2 WHERE node_id = $1")
            .bind(node_id)
            .bind(&new_contributor)
            .execute(&mut *tx)
            .await?;
        audit_id = Some(
            sqlx::query_scalar(
                "INSERT INTO node_contributor_changes
                 (node_id, task_id, actor, old_contributor, new_contributor, reason)
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
            )
            .bind(node_id)
            .bind(&node.task_id)
            .bind(actor)
            .bind(&old_contributor)
            .bind(&new_contributor)
            .bind(&input.reason)
            .fetch_one(&mut *tx)
            .await?,
        );
        node.canonical_member = Some(canonical_member(&new_contributor).to_owned());
        node.contributor = Some(new_contributor.clone());
    }
    tx.commit().await?;
    Ok(ContributorCorrectionResult {
        node,
        changed: audit_id.is_some(),
        old_contributor,
        new_contributor,
        audit_id,
    })
}
