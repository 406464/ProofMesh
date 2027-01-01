pub(super) use super::sessions::*;
use super::*;

pub(crate) async fn member_removed(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    member_id: &str,
) -> Result<bool, DataError> {
    let roles_json: Option<String> = sqlx::query_scalar(
        "SELECT roles FROM github_members WHERE LOWER(member_id) = LOWER($1) FOR SHARE",
    )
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
) -> Result<(serde_json::Value, Vec<serde_json::Value>), DataError> {
    let mut tx = repo.pool.begin_read_only().await?;
    let mut work = json!({});
    let predicates = [
        (
            "solved",
            "status='VERIFIED' AND left(split_part(contributor, ':', 1), 64) = left(split_part($1, ':', 1), 64) AND (contributor=$1 OR starts_with(contributor,$1 || ':'))",
        ),
        (
            "active",
            "status='LEASED' AND left(split_part(claimed_by, ':', 1), 64) = left(split_part($1, ':', 1), 64) AND lease_expires_at>$2 AND (claimed_by=$1 OR starts_with(claimed_by,$1 || ':'))",
        ),
    ];
    for (key, predicate) in predicates {
        // The Web owner view derives its proof trend from solved_at when
        // Points details are unavailable. Limit first, keeping the indexed
        // owner scan and a single statement for the whole sample.
        let time = if key == "solved" {
            "(SELECT max(s.ended_at)
              FROM nodes n JOIN contribution_sessions s USING (node_id,task_id,lease_epoch)
              WHERE n.node_id=sample.node_id AND s.node_version=n.version
                AND s.member_key=$1 AND s.outcome='VERIFIED'
                AND s.ended_at>0 AND s.ended_at<253402300800)"
        } else {
            "NULL::double precision"
        };
        let sql = format!(
            "SELECT task_id,node_id,total,{time} FROM (
                SELECT task_id,node_id,count(*) OVER() AS total FROM nodes
                WHERE {predicate} ORDER BY task_id,node_id LIMIT 20
             ) sample ORDER BY task_id,node_id"
        );
        let mut query = sqlx::query_as::<_, (String, String, i64, Option<f64>)>(&sql).bind(member);
        if key == "active" {
            query = query.bind(now);
        }
        let rows = query.fetch_all(&mut *tx).await?;
        let nodes = rows
            .iter()
            .map(|(task, node, _, at)| {
                let mut entry = json!({"task_id":task,"node_id":node});
                if let Some(at) = at {
                    entry["solved_at"] = json!(at);
                }
                entry
            })
            .collect::<Vec<_>>();
        work[key] = json!({"total":rows.first().map_or(0,|r|r.2),"nodes":nodes});
    }
    // Built-in verifier worker tables were retired in migration 0026 (#985 / #1018).
    let workers = vec![];
    tx.commit().await?;
    Ok((work, workers))
}

pub(super) async fn member_internal_credits(
    repo: &PgRepositories,
    member: &str,
) -> Result<Option<serde_json::Value>, DataError> {
    let mut tx = repo.pool.begin_read_only().await?;
    let row: Option<(f64, f64, i64)> = sqlx::query_as(
        "WITH totals AS (
             SELECT LOWER(member_id) AS member_key,
                    SUM(points) AS score
             FROM internal_score_events
             GROUP BY LOWER(member_id)
         ),
         ranked AS (
             SELECT member_key,
                    score,
                    SUM(GREATEST(score, 0.0)) OVER () AS positive_total,
                    DENSE_RANK() OVER (ORDER BY score DESC) AS rank
             FROM totals
         )
         SELECT score,
                CASE WHEN positive_total > 0.0 AND score > 0.0
                     THEN (score * 100.0) / positive_total
                     ELSE 0.0
                END AS share_pct,
                rank
         FROM ranked
         WHERE member_key = LOWER($1)",
    )
    .bind(member)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row.map(|(score, share_pct, rank)| {
        json!({
            "internal": {
                "score": score,
                "share_pct": share_pct,
                "rank": rank,
            }
        })
    }))
}

pub(super) async fn manage_github(
    repo: &PgRepositories,
    actor: &str,
    action: GitHubManagement,
    now: f64,
) -> Result<serde_json::Value, DataError> {
    let mut tx = repo.pool.begin_read_write().await?;
    match action {
        GitHubManagement::List => {}
        GitHubManagement::Search { query, offset, uid } => {
            // Literal substrings, including the displayed @login and #id forms.
            // Count admins across the entire team, independent of this page.
            let page = sqlx::query_scalar(
                "WITH matches AS (
                     SELECT github_id, login, member_id, roles, joined_at, hourly_task_limit,
                        coalesce(profile_version,0) AS profile_version
                     FROM github_members LEFT JOIN member_planner_profiles USING(member_id)
                     WHERE ($3::bigint IS NULL OR github_id = $3)
                       AND ($1 = '' OR strpos(lower(member_id), lower($1)) > 0
                           OR strpos('@' || lower(login), lower($1)) > 0
                           OR strpos('#' || github_id::text, $1) > 0)
                 )
                 SELECT jsonb_build_object(
                     'members', ARRAY(SELECT to_jsonb(m) FROM (
                         SELECT members.*, COALESCE(risk.low_quality_split_count, 0) AS low_quality_split_count
                         FROM (SELECT * FROM matches ORDER BY github_id LIMIT 20 OFFSET $2) members
                         LEFT JOIN planner_split_risk risk ON risk.member_id=LOWER(members.member_id)
                         ORDER BY github_id
                     ) m),
                     'total', (SELECT count(*) FROM matches),
                     'admin_count', (SELECT count(*) FROM github_members WHERE roles::jsonb ? 'admin')
                 )",
            )
            .bind(query)
            .bind(offset)
            .bind(uid)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(page);
        }
        GitHubManagement::Membership {
            uid,
            roles,
            expected_roles,
        } => {
            let removed = roles.as_deref().is_none_or(<[_]>::is_empty);
            // Canonical lock order (`SEAM-02`, `BLIND-J5-07`):
            // pm_github_members_admin -> github_members -> pm_member_pat ->
            // member_tokens (ORDER BY token_id ASC) -> prover_instances -> nodes -> contribution_sessions.
            sqlx::query(
                "SELECT pg_advisory_xact_lock(
                     hashtext('pm_github_members_admin'),
                     hashtext(current_schema())
                 )",
            )
            .execute(&mut *tx)
            .await?;
            let (member, current_roles_json): (String, String) = sqlx::query_as(
                "SELECT member_id, roles FROM github_members WHERE github_id = $1 FOR UPDATE",
            )
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| DataError::NotFound("not found".into()))?;
            let mut current_roles: Vec<String> = decode_roles_json(&current_roles_json)?
                .into_iter()
                .map(|r| pm_domain::normalize_role_token(&r).to_string())
                .collect();
            current_roles.sort();
            current_roles.dedup();
            if let Some(mut expected) = expected_roles {
                for r in &mut expected {
                    *r = pm_domain::normalize_role_token(r).to_string();
                }
                expected.sort();
                expected.dedup();
                if current_roles != expected {
                    return Err(DataError::Conflict(
                        "github member roles changed concurrently; reload and retry".into(),
                    ));
                }
            }
            // Protect the last active GitHub admin from removal or demotion so OAuth web
            // operators cannot lock themselves out of /admin (static Host env tokens stay
            // independent break-glass credentials outside github_members).
            let was_admin = current_roles.iter().any(|r| r == "admin");
            let will_be_admin = roles
                .as_deref()
                .is_some_and(|rs| rs.iter().any(|r| r == "admin"));
            if was_admin && !will_be_admin {
                let other_admins: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM github_members
                     WHERE github_id <> $1
                       AND EXISTS (
                           SELECT 1 FROM jsonb_array_elements_text(
                               CASE WHEN jsonb_typeof(pm_json_extract_jsonb(roles, '$')) = 'array'
                                    THEN pm_json_extract_jsonb(roles, '$')
                                    ELSE '[]'::jsonb
                               END
                           ) AS r WHERE r = 'admin'
                       )",
                )
                .bind(uid)
                .fetch_one(&mut *tx)
                .await?;
                if other_admins == 0 {
                    return Err(DataError::Conflict(
                        "cannot remove or demote the last active admin".into(),
                    ));
                }
            }
            sqlx::query("UPDATE github_members SET roles=$1 WHERE github_id=$2")
                .bind(json!(roles.as_deref().unwrap_or_default()).to_string())
                .bind(uid)
                .execute(&mut *tx)
                .await?;
            crate::repo::planner_flow::sync_github_roles(
                &mut tx,
                &member,
                actor,
                &current_roles,
                roles.as_deref().unwrap_or_default(),
                now,
            )
            .await?;
            // Invalidate sessions strictly AFTER CAS and last-admin validation so
            // a 409 Conflict never revokes an active session (`SEAM-02`).
            if removed {
                sqlx::query("DELETE FROM github_sessions WHERE github_id=$1")
                    .bind(uid)
                    .execute(&mut *tx)
                    .await?;
            }
            lock_member_pat(&mut tx, &member).await?;
            let mut planner_demotion = None;
            if removed {
                sqlx::query(
                    "WITH locked AS MATERIALIZED (
                         SELECT token_id FROM member_tokens
                         WHERE LOWER(member_id) = LOWER($2) AND revoked_at IS NULL
                         ORDER BY token_id ASC FOR UPDATE
                     )
                     UPDATE member_tokens SET revoked_at = COALESCE(revoked_at, $1)
                     WHERE token_id IN (SELECT token_id FROM locked)",
                )
                .bind(now)
                .bind(&member)
                .execute(&mut *tx)
                .await?;
            } else {
                // Revoke any active PAT carrying roles no longer authorized after a role downgrade (#1050).
                let allowed_set =
                    pm_domain::normalize_role_set(roles.as_deref().unwrap_or_default());
                let active_pats: Vec<(String, String)> = sqlx::query_as(
                    "SELECT token_id, roles FROM member_tokens
                     WHERE LOWER(member_id) = LOWER($1) AND revoked_at IS NULL
                     ORDER BY token_id ASC FOR UPDATE",
                )
                .bind(&member)
                .fetch_all(&mut *tx)
                .await?;
                let mut to_revoke = Vec::new();
                for (token_id, roles_json) in active_pats {
                    let pat_roles = decode_roles_json(&roles_json)?;
                    if pat_roles.is_empty()
                        || !pat_roles
                            .iter()
                            .all(|r| pm_domain::member_allows_role(&allowed_set, r))
                    {
                        to_revoke.push(token_id);
                    }
                }
                let revoked: Vec<String> = sqlx::query_scalar(
                    "UPDATE member_tokens SET revoked_at = COALESCE(revoked_at, $1)
                     WHERE token_id = ANY($2) AND revoked_at IS NULL RETURNING token_hash",
                )
                .bind(now)
                .bind(&to_revoke)
                .fetch_all(&mut *tx)
                .await?;
                if member_allows_role(&normalize_role_set(&current_roles), "planner")
                    && !member_allows_role(&allowed_set, "planner")
                {
                    // Admin overrides do not use the named Planner slot fence.
                    // Preserve full instance cleanup on admin demotion.
                    let keep_prover = !was_admin && member_allows_role(&allowed_set, "prover");
                    planner_demotion = Some((keep_prover, revoked));
                }
            }
            if let Some((keep_prover, revoked)) = planner_demotion {
                crate::repo::planner_flow::release_planner_leases(
                    &mut tx,
                    &member,
                    keep_prover,
                    &revoked,
                    now,
                )
                .await?;
            } else {
                clear_membership_leases(&mut tx, &member, removed, now).await?;
            }
        }
    }
    let view: serde_json::Value = sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'member_search', true,
             'deadline', NULL,
             'members', ARRAY(SELECT to_jsonb(m) FROM (
                 SELECT github_id, login, member_id,
                        COALESCE((SELECT risk.low_quality_split_count FROM planner_split_risk risk
                                  WHERE risk.member_id = LOWER(github_members.member_id)), 0) AS low_quality_split_count,
                        CASE WHEN jsonb_typeof(pm_json_extract_jsonb(roles, '$')) = 'array'
                             THEN pm_json_extract_jsonb(roles, '$')
                             ELSE '[]'::jsonb
                        END AS roles,
                        joined_at, hourly_task_limit,
                        coalesce(profile_version,0) AS profile_version
                 FROM github_members LEFT JOIN member_planner_profiles USING(member_id) ORDER BY github_id LIMIT 1000
             ) m),
             'requests', '[]'::jsonb,
             'audit', '[]'::jsonb,
             'legacy', '[]'::jsonb
         )",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(view)
}

async fn clear_membership_leases(
    db: &mut PgConnection,
    member: &str,
    removed: bool,
    now: f64,
) -> Result<(), DataError> {
    // Canonical lock order: prover_instances (member_id ASC, slot ASC) ->
    // nodes (node_id ASC) -> contribution_sessions (session_id ASC).
    let agents: Vec<String> = sqlx::query_scalar(
        "SELECT agent_id FROM prover_instances
         WHERE LOWER(member_id) = LOWER($1)
         ORDER BY member_id ASC, slot ASC FOR UPDATE",
    )
    .bind(member)
    .fetch_all(&mut *db)
    .await?;
    if !agents.is_empty() {
        sqlx::query(
            "UPDATE prover_instances
             SET session_hash = NULL, issuer_hash = NULL
             WHERE agent_id = ANY($1)",
        )
        .bind(&agents)
        .execute(&mut *db)
        .await?;
    }
    if removed {
        let (_, checked_at) =
            prover_sessions::release_leased_nodes(db, Some(member), &agents, Some(now)).await?;
        sqlx::query(
            "WITH locked AS MATERIALIZED (
                 SELECT session_id FROM contribution_sessions s
                 WHERE NOT EXISTS (SELECT 1 FROM nodes n WHERE n.node_id = s.node_id
                     AND n.lease_epoch = s.lease_epoch AND n.status = 'VERIFYING')
                 AND outcome = 'ACTIVE' AND (
                     member_key = $1 OR agent_id = ANY($2)
                 )
                 ORDER BY session_id ASC FOR UPDATE
             )
             UPDATE contribution_sessions
             SET outcome = 'RELEASED', ended_at = $3,
                 active_seconds = GREATEST(0.0, last_activity_at - started_at)
             WHERE session_id IN (SELECT session_id FROM locked)",
        )
        .bind(member)
        .bind(&agents)
        .bind(checked_at)
        .execute(&mut *db)
        .await?;
    } else {
        release_agents_nodes_then_sessions(db, &agents, Some(now)).await?;
    }
    Ok(())
}
