use super::*;

fn decode_token_row(
    r: &sqlx::postgres::PgRow,
    _now: f64,
) -> Result<PersonalAccessTokenRecord, DataError> {
    let revoked_at: Option<f64> = r.try_get("revoked_at")?;
    Ok(PersonalAccessTokenRecord {
        token_id: r.try_get("token_id")?,
        token_hint: r.try_get("token_hint")?,
        member_id: r.try_get("member_id")?,
        role: r.try_get("role")?,
        created_at: r.try_get("created_at")?,
        revoked_at,
        last_used_at: r.try_get("last_used_at")?,
        active: revoked_at.is_none(),
    })
}

pub(super) async fn ensure_github_member(
    repo: &PgRepositories,
    github_id: i64,
    login: &str,
    preferred_member_id: &str,
    fallback_member_id: &str,
    now: f64,
) -> Result<GitHubMemberRecord, DataError> {
    let mut tx = repo.pool.begin_read_write().await?;
    super::lock_github_uid(&mut tx, github_id).await?;
    let existing = sqlx::query(
        "SELECT github_id, login, member_id, roles, joined_at
             FROM github_members WHERE github_id = $1 FOR UPDATE",
    )
    .bind(github_id)
    .fetch_optional(&mut *tx)
    .await?;
    let record = |row: &sqlx::postgres::PgRow| -> Result<GitHubMemberRecord, DataError> {
        let raw: String = row.try_get("roles")?;
        Ok(GitHubMemberRecord {
            github_id: row.try_get("github_id")?,
            login: row.try_get("login")?,
            member_id: row.try_get("member_id")?,
            roles: decode_roles_json(&raw)?,
            joined_at: row.try_get("joined_at")?,
        })
    };
    if let Some(row) = existing {
        // Removed members are kept as an empty-role tombstone and must not be
        // silently re-initialized by a subsequent GitHub login.
        let record = record(&row)?;
        sqlx::query("UPDATE github_members SET login = $1 WHERE github_id = $2")
            .bind(login)
            .bind(github_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(record);
    }

    let candidates = if preferred_member_id == fallback_member_id {
        vec![preferred_member_id]
    } else {
        vec![preferred_member_id, fallback_member_id]
    };
    let mut last_error = None;
    for candidate in candidates {
        match super::check_new_member(&mut tx, candidate).await {
            Ok(()) => {}
            Err(error @ DataError::Conflict(_)) => {
                last_error = Some(error);
                continue;
            }
            Err(error) => return Err(error),
        }
        let roles = json!(["member"]).to_string();
        let inserted = sqlx::query(
            "INSERT INTO github_members(github_id, login, member_id, roles, joined_at)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT DO NOTHING
                 RETURNING github_id, login, member_id, roles, joined_at",
        )
        .bind(github_id)
        .bind(login)
        .bind(candidate)
        .bind(&roles)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = inserted else {
            last_error = Some(DataError::Conflict(
                "member_id is already registered".into(),
            ));
            continue;
        };
        sqlx::query(
            "INSERT INTO github_audit(actor, action, github_id, member_id, at)
                 VALUES ($1, 'auto_init', $2, $3, $4)",
        )
        .bind(github_id.to_string())
        .bind(github_id)
        .bind(candidate)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        let record = record(&row)?;
        tx.commit().await?;
        return Ok(record);
    }
    Err(last_error.unwrap_or_else(|| DataError::Conflict("member_id is already registered".into())))
}

pub(super) async fn create_personal_access_token(
    repo: &PgRepositories,
    token_id: &str,
    token_hash: &str,
    token_hint: &str,
    member_id: &str,
    role: &str,
    now: f64,
) -> Result<PersonalAccessTokenRecord, DataError> {
    let mut tx = repo.pool.begin_read_write().await?;
    let raw: Option<String> =
        sqlx::query_scalar("SELECT roles FROM github_members WHERE member_id = $1 FOR SHARE")
            .bind(member_id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(raw) = raw else {
        return Err(DataError::NotFound(member_id.to_string()));
    };
    let roles = decode_roles_json(&raw)?;
    let current = github_role_from_roles(&roles)
        .ok_or_else(|| DataError::NotFound("team membership was removed".into()))?;
    if current != role {
        return Err(DataError::Conflict(
            "personal access token role is stale; reload the session".into(),
        ));
    }
    let row = sqlx::query(
        "INSERT INTO personal_access_tokens
             (token_id, token_hash, token_hint, member_id, role, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING token_id, token_hint, member_id, role, created_at, revoked_at, last_used_at",
    )
    .bind(token_id)
    .bind(token_hash)
    .bind(token_hint)
    .bind(member_id)
    .bind(role)
    .bind(now)
    .fetch_one(&mut *tx)
    .await?;
    let record = decode_token_row(&row, now)?;
    tx.commit().await?;
    Ok(record)
}

pub(super) async fn list_personal_access_tokens(
    repo: &PgRepositories,
    member_id: Option<&str>,
    now: f64,
) -> Result<Vec<PersonalAccessTokenRecord>, DataError> {
    let mut tx = repo.pool.begin_read_only().await?;
    let rows = sqlx::query(
        "SELECT token_id, token_hint, member_id, role, created_at, revoked_at, last_used_at
             FROM personal_access_tokens
             WHERE $1::text IS NULL OR member_id = $1
             ORDER BY created_at DESC, token_id",
    )
    .bind(member_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    rows.iter().map(|r| decode_token_row(r, now)).collect()
}

pub(super) async fn revoke_personal_access_token(
    repo: &PgRepositories,
    token_id: &str,
    owner: Option<&str>,
    now: f64,
) -> Result<PersonalAccessTokenRecord, DataError> {
    let started = Instant::now();
    let mut tx = repo.pool.begin_read_write().await?;
    let row = sqlx::query(
        "UPDATE personal_access_tokens SET revoked_at = COALESCE(revoked_at, $1)
             WHERE token_id = $2 AND ($3::text IS NULL OR member_id = $3)
             RETURNING token_id, token_hint, member_id, role, created_at, revoked_at, last_used_at",
    )
    .bind(now)
    .bind(token_id)
    .bind(owner)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Err(DataError::NotFound(token_id.to_string()));
    };
    let record = decode_token_row(&row, now)?;
    let token_hash: Option<String> =
        sqlx::query_scalar("SELECT token_hash FROM personal_access_tokens WHERE token_id = $1")
            .bind(token_id)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(hash) = token_hash.as_deref() {
        sqlx::query(
            "UPDATE exploration_grants SET handoff_until = LEAST(handoff_until, $1)
                 WHERE parent_credential = $2",
        )
        .bind(now)
        .bind(hash)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "WITH released AS (
            UPDATE explorations w
            SET status = CASE WHEN EXISTS (
                SELECT 1 FROM exploration_events e
                WHERE e.work_id = w.work_id AND e.kind = 'candidate'
                  AND e.event_id = (SELECT MAX(v.event_id) FROM exploration_events v
                                    WHERE v.work_id = w.work_id AND v.kind = 'candidate')
                  AND NOT EXISTS (
                      SELECT 1 FROM exploration_events r
                      WHERE r.work_id = w.work_id AND r.source_event = e.event_id
                        AND r.kind IN ('candidate_returned','candidate_rejected','adopted'))
                  AND NOT EXISTS (
                      SELECT 1 FROM pm_json_each(e.candidate,'$.ancestor_versions') frozen
                      LEFT JOIN nodes actual ON actual.node_id = frozen.key
                      WHERE actual.version::text IS DISTINCT FROM frozen.value
                         OR actual.status IN ('VERIFIED','PRUNED'))
                  AND NOT EXISTS (
                      SELECT 1 FROM nodes child
                      WHERE child.parent_node_id = pm_json_text(e.candidate,'$.target_node_id')
                        AND child.status != 'PRUNED'
                        AND child.node_id NOT IN (
                            SELECT value FROM pm_json_each(e.candidate,'$.keep_children')
                            WHERE value IS NOT NULL))
            ) THEN 'CANDIDATE' ELSE 'OPEN' END
            FROM exploration_grants g JOIN personal_access_tokens p ON p.token_hash = g.parent_credential
            WHERE p.token_id = $2 AND w.work_id = g.work_id AND w.epoch = g.epoch
              AND w.status = 'LEASED'
            RETURNING w.work_id, w.epoch
        )
        INSERT INTO exploration_events(work_id, operator, agent, epoch, kind, content, created_at)
        SELECT work_id, 'host', 'host', epoch, 'revoked', 'Parent membership credential revoked', $1
        FROM released",
    )
    .bind(now)
    .bind(token_id)
    .execute(&mut *tx)
    .await?;
    let cleared = sqlx::query(
        "WITH locked AS MATERIALIZED (
             SELECT member_id, slot FROM prover_instances
             WHERE member_id = $1
             ORDER BY slot ASC FOR UPDATE
         )
         UPDATE prover_instances p SET session_hash = NULL, issuer_hash = NULL
         FROM locked
         WHERE p.member_id = locked.member_id AND p.slot = locked.slot",
    )
    .bind(&record.member_id)
    .execute(&mut *tx)
    .await?;
    let released_node_ids: Vec<String> = sqlx::query_scalar(
        "WITH locked AS MATERIALIZED (
             SELECT node_id FROM nodes
             WHERE status = 'LEASED'
               AND (claimed_by = $1 OR strpos(claimed_by, $1 || ':') = 1)
             ORDER BY node_id ASC FOR UPDATE
         )
         UPDATE nodes SET status = 'OPEN', claimed_by = NULL, lease_expires_at = NULL,
                          initial_activity_deadline_at = NULL, session_deadline_at = NULL,
                          max_verify_attempts = NULL, token_budget = NULL, verify_attempts_used = 0
         WHERE node_id IN (SELECT node_id FROM locked)
         RETURNING node_id",
    )
    .bind(&record.member_id)
    .fetch_all(&mut *tx)
    .await?;
    crate::summary_changes::touch_node_summary_changes(&mut tx, &released_node_ids).await?;
    let sessions = sqlx::query(
        "WITH locked AS MATERIALIZED (
             SELECT session_id FROM contribution_sessions
             WHERE outcome = 'ACTIVE' AND member_key = $2
             ORDER BY session_id ASC FOR UPDATE
         )
         UPDATE contribution_sessions
             SET outcome = 'REVOKED', ended_at = $1,
                 active_seconds = GREATEST(0.0, last_activity_at - started_at)
         WHERE session_id IN (SELECT session_id FROM locked)",
    )
    .bind(now)
    .bind(&record.member_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if tracing::enabled!(target: CHECKPOINT_TARGET, tracing::Level::INFO) {
        let ev = CheckpointEvent::new("data", "account_auth", "account.prover_or_revoke.done")
            .outcome(CheckpointOutcome::Ok)
            .elapsed_ms(started.elapsed().as_secs_f64() * 1000.0)
            .member_id(Some(record.member_id.as_str()))
            .detail_kv("sessions_revoked", json!(sessions.rows_affected()))
            .detail_kv("nodes_released", json!(released_node_ids.len() as u64))
            .detail_kv("action", json!("revoke_personal_access_token"))
            .detail_kv("token_id", json!(token_id))
            .detail_kv("prover_instances_cleared", json!(cleared.rows_affected()));
        tracing::info!(
            target: CHECKPOINT_TARGET,
            checkpoint_json = %ev.to_json_line()
        );
    }
    Ok(record)
}
