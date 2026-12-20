use super::*;

pub(crate) async fn member_removed(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    member_id: &str,
) -> Result<bool, DataError> {
    let roles_json: Option<String> =
        sqlx::query_scalar("SELECT roles FROM github_members WHERE member_id=$1 FOR SHARE")
            .bind(member_id)
            .fetch_optional(&mut **tx)
            .await?;
    let Some(raw) = roles_json else {
        return Ok(false);
    };
    let parsed: Vec<String> =
        serde_json::from_str(&raw).map_err(|e| DataError::Decode(e.to_string()))?;
    Ok(parsed.is_empty())
}

pub(super) async fn github_activity(
    repo: &PgRepositories,
    member: &str,
    now: f64,
    stale: f64,
) -> Result<(serde_json::Value, Vec<serde_json::Value>), DataError> {
    let mut tx = repo.pool.begin_read_only().await?;
    let mut work = json!({});
    let predicates = [
        (
            "solved",
            "status='VERIFIED' AND (contributor=$1 OR starts_with(contributor,$1 || ':'))",
        ),
        (
            "active",
            "status='LEASED' AND lease_expires_at>$2 AND (claimed_by=$1 OR starts_with(claimed_by,$1 || ':'))",
        ),
    ];
    for (key, predicate) in predicates {
        let sql = format!(
            "SELECT task_id,node_id,count(*) OVER() FROM nodes
                WHERE {predicate} ORDER BY task_id,node_id LIMIT 20"
        );
        let mut query = sqlx::query_as::<_, (String, String, i64)>(&sql).bind(member);
        if key == "active" {
            query = query.bind(now);
        }
        let rows = query.fetch_all(&mut *tx).await?;
        let nodes = rows
            .iter()
            .map(|(task, node, _)| json!({"task_id":task,"node_id":node}))
            .collect::<Vec<_>>();
        work[key] = json!({"total":rows.first().map_or(0,|r|r.2),"nodes":nodes});
    }
    let workers = sqlx::query_scalar(
        "SELECT jsonb_build_object('worker_id',o.worker_id,'jobs_completed',coalesce(w.jobs_completed,0),
             'jobs_failed',coalesce(w.jobs_failed,0),'last_heartbeat_at',w.last_heartbeat_at,'online',CASE WHEN w.last_heartbeat_at >= $2 THEN 1 ELSE 0 END)
             FROM verifier_worker_owners o LEFT JOIN verifier_workers w USING(worker_id,member_id)
             WHERE o.member_id=$1
             ORDER BY w.last_heartbeat_at DESC,o.worker_id",
    )
    .bind(member)
    .bind(now - stale)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((work, workers))
}

async fn release_member_work(
    tx: &mut sqlx::PgConnection,
    member: &str,
    now: f64,
) -> Result<(), DataError> {
    let agents: Vec<String> = sqlx::query_scalar(
        "SELECT agent_id FROM prover_instances WHERE member_id = $1
             ORDER BY slot ASC FOR UPDATE",
    )
    .bind(member)
    .fetch_all(&mut *tx)
    .await?;
    if !agents.is_empty() {
        sqlx::query(
            "UPDATE prover_instances SET session_hash = NULL, issuer_hash = NULL
                 WHERE member_id = $1",
        )
        .bind(member)
        .execute(&mut *tx)
        .await?;
    }
    let released_node_ids: Vec<String> = sqlx::query_scalar(
        "WITH locked AS MATERIALIZED (
             SELECT node_id FROM nodes
             WHERE status = 'LEASED' AND (
                 claimed_by = $1 OR strpos(claimed_by, $1 || ':') = 1
                 OR claimed_by = ANY($2)
             )
             ORDER BY node_id ASC FOR UPDATE
         )
         UPDATE nodes SET status = 'OPEN', claimed_by = NULL, lease_expires_at = NULL,
                          initial_activity_deadline_at = NULL, session_deadline_at = NULL,
                          max_verify_attempts = NULL, token_budget = NULL, verify_attempts_used = 0
         WHERE node_id IN (SELECT node_id FROM locked)
         RETURNING node_id",
    )
    .bind(member)
    .bind(&agents)
    .fetch_all(&mut *tx)
    .await?;
    crate::summary_changes::touch_node_summary_changes(tx, &released_node_ids).await?;
    sqlx::query(
        "WITH locked AS MATERIALIZED (
             SELECT session_id FROM contribution_sessions
             WHERE outcome = 'ACTIVE' AND (member_key = $1 OR agent_id = ANY($2))
             ORDER BY session_id ASC FOR UPDATE
         )
         UPDATE contribution_sessions
             SET outcome = 'RELEASED', ended_at = $3,
                 active_seconds = GREATEST(0.0, last_activity_at - started_at)
         WHERE session_id IN (SELECT session_id FROM locked)",
    )
    .bind(member)
    .bind(&agents)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

pub(super) async fn manage_github(
    repo: &PgRepositories,
    actor: &str,
    action: GitHubManagement,
    now: f64,
) -> Result<serde_json::Value, DataError> {
    let mut tx = repo.pool.begin_read_write().await?;
    let action_name = match &action {
        GitHubManagement::List => None,
        GitHubManagement::Roles { .. } => Some("roles"),
        GitHubManagement::Remove { .. } => Some("remove"),
    };
    let audit = match action {
        GitHubManagement::List => None,
        GitHubManagement::Roles { uid, role } => {
            super::lock_github_uid(&mut tx, uid).await?;
            let member: String = sqlx::query_scalar(
                "UPDATE github_members SET roles = $1 WHERE github_id = $2 RETURNING member_id",
            )
            .bind(json!([role]).to_string())
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| DataError::NotFound("GitHub membership".into()))?;
            Some((uid, member))
        }
        GitHubManagement::Remove { uid } => {
            super::lock_github_uid(&mut tx, uid).await?;
            let member: String = sqlx::query_scalar(
                "UPDATE github_members SET roles = '[]' WHERE github_id = $1 RETURNING member_id",
            )
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| DataError::NotFound("GitHub membership".into()))?;
            sqlx::query("DELETE FROM github_sessions WHERE github_id = $1")
                .bind(uid)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM personal_access_tokens WHERE member_id = $1")
                .bind(&member)
                .execute(&mut *tx)
                .await?;
            release_member_work(&mut tx, &member, now).await?;
            Some((uid, member))
        }
    };
    if let (Some((uid, member)), Some(action_name)) = (audit, action_name) {
        sqlx::query(
            "INSERT INTO github_audit(actor, action, github_id, member_id, at)
                 VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(actor)
        .bind(action_name)
        .bind(uid)
        .bind(&member)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }
    let view: serde_json::Value = sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'members', ARRAY(SELECT to_jsonb(m) FROM github_members m ORDER BY github_id),
             'audit', ARRAY(SELECT to_jsonb(a) FROM github_audit a ORDER BY id DESC LIMIT 50)
         )",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(view)
}

pub(super) async fn create_github_flow(
    repo: &PgRepositories,
    state_hash: &str,
    verifier: &str,
    now: f64,
    expires_at: f64,
) -> Result<(), DataError> {
    let mut tx = repo.pool.begin_read_write().await?;
    sqlx::query("DELETE FROM github_flows WHERE expires_at <= $1")
        .bind(now)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO github_flows(state_hash, verifier, expires_at) VALUES($1, $2, $3)")
        .bind(state_hash)
        .bind(verifier)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn consume_github_flow(
    repo: &PgRepositories,
    state_hash: &str,
    now: f64,
) -> Result<Option<String>, DataError> {
    let mut tx = repo.pool.begin_read_write().await?;
    let row = sqlx::query(
        "DELETE FROM github_flows WHERE state_hash = $1 AND expires_at > $2 RETURNING verifier",
    )
    .bind(state_hash)
    .bind(now)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    row.map(|r| r.try_get("verifier").map_err(DataError::from))
        .transpose()
}

pub(super) async fn create_github_session(
    repo: &PgRepositories,
    session_hash: &str,
    github_id: i64,
    login: &str,
    now: f64,
    expires_at: f64,
) -> Result<(), DataError> {
    let mut tx = repo.pool.begin_read_write().await?;
    sqlx::query("DELETE FROM github_sessions WHERE expires_at <= $1")
        .bind(now)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO github_sessions(session_hash, github_id, login, expires_at) \
             VALUES($1, $2, $3, $4)",
    )
    .bind(session_hash)
    .bind(github_id)
    .bind(login)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE github_members SET login = $1 WHERE github_id = $2")
        .bind(login)
        .bind(github_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn delete_github_session(
    repo: &PgRepositories,
    session_hash: &str,
) -> Result<bool, DataError> {
    let started = Instant::now();
    let mut tx = repo.pool.begin_read_write().await?;
    let res = sqlx::query("DELETE FROM github_sessions WHERE session_hash = $1")
        .bind(session_hash)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let deleted = res.rows_affected() > 0;
    if tracing::enabled!(target: CHECKPOINT_TARGET, tracing::Level::INFO) {
        let ev = CheckpointEvent::new("data", "account_auth", "account.prover_or_revoke.done")
            .outcome(CheckpointOutcome::Ok)
            .elapsed_ms(started.elapsed().as_secs_f64() * 1000.0)
            .anomaly_if(deleted, "revoke_without_lease_release")
            .detail_kv("action", json!("delete_github_session"))
            .detail_kv("deleted", json!(deleted));
        tracing::info!(
            target: CHECKPOINT_TARGET,
            checkpoint_json = %ev.to_json_line()
        );
    }
    Ok(deleted)
}

pub(super) async fn record_github_audit(
    repo: &PgRepositories,
    actor: &str,
    action: &str,
    github_id: Option<i64>,
    member_id: Option<&str>,
    now: f64,
) -> Result<(), DataError> {
    let mut tx = repo.pool.begin_read_write().await?;
    sqlx::query(
        "INSERT INTO github_audit(actor, action, github_id, member_id, at) \
             VALUES($1, $2, $3, $4, $5)",
    )
    .bind(actor)
    .bind(action)
    .bind(github_id)
    .bind(member_id)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}
