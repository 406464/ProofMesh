//! Planner membership and its moderation record change under one member lock.
use super::*;
use crate::repo::account::{lock_member_pat, release_agents_nodes_then_sessions};
use pm_domain::{member_allows_role, normalize_role_set, normalize_role_token};
use sqlx::PgConnection;

struct Member {
    id: String,
    roles: Vec<String>,
    state: String,
    cooldown: Option<f64>,
    was_prover: bool,
}

impl Member {
    fn planner(&self) -> bool {
        member_allows_role(&normalize_role_set(&self.roles), "planner")
    }

    // The primary roles are mutually exclusive. Planner already includes
    // Prover. Preserve independent verifier roles and remember the old grant.
    fn promote(&mut self) {
        self.was_prover = self
            .roles
            .iter()
            .any(|r| normalize_role_token(r) == "prover");
        self.roles.retain(|r| normalize_role_token(r) != "prover");
        self.roles.push("planner".into());
        self.state = "provisional".into();
        self.cooldown = None;
    }

    fn demote(&mut self, until: f64) {
        self.roles.retain(|r| normalize_role_token(r) != "planner");
        // Legacy planner-only members have no recorded prior role. Keep the
        // account active for appeals without upgrading a verifier-only member.
        if self.roles.is_empty()
            || (self.was_prover
                && !self
                    .roles
                    .iter()
                    .any(|r| normalize_role_token(r) == "prover"))
        {
            self.roles.push("prover".into());
        }
        self.state = "revoked".into();
        self.cooldown = Some(until);
    }

    async fn save_roles(&self, db: &mut PgConnection) -> Result<(), DataError> {
        sqlx::query("UPDATE github_members SET roles=$2 WHERE member_id=$1")
            .bind(&self.id)
            .bind(json!(self.roles).to_string())
            .execute(db)
            .await?;
        Ok(())
    }

    async fn view(&self, db: &mut PgConnection) -> Result<Value, DataError> {
        let quota = crate::planner_quota(db, &self.id)
            .await
            .map_err(|_| DataError::Query("planner quota unavailable".into()))?;
        Ok(json!({
            "member_id": self.id,
            "roles": self.roles,
            "is_planner": self.planner(),
            "audit_status": self.state,
            "cooldown_until": self.cooldown.map(|v| v.ceil() as i64),
            "hourly_task_limit": quota.hourly_task_limit,
            "hourly_task_limit_overridden": quota.hourly_task_limit_overridden,
            "is_custom_limit": quota.hourly_task_limit_overridden,
            "used_in_last_hour": quota.used_in_last_hour,
            "remaining_this_hour": quota.remaining_this_hour,
            "next_reset_in_secs": quota.next_reset_in_secs,
            "feedback_url": "/account?tab=feedback",
            "mcp_server": "proofmesh-planner",
            "ai_hint": "请单独注册 proofmesh-planner MCP 服务以使用出题工具。"
        }))
    }
}

async fn load(db: &mut PgConnection, member: &str, lock: bool) -> Result<Member, DataError> {
    let query = if lock {
        "SELECT member_id,roles FROM github_members WHERE lower(member_id)=lower($1) FOR UPDATE"
    } else {
        "SELECT member_id,roles FROM github_members WHERE lower(member_id)=lower($1)"
    };
    let (id, raw): (String, String) = sqlx::query_as(query)
        .bind(member)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(|| DataError::NotFound("member not found".into()))?;
    let roles: Vec<String> =
        serde_json::from_str(&raw).map_err(|_| DataError::Decode("invalid member roles".into()))?;
    if roles.is_empty() {
        return Err(DataError::Forbidden("member disabled".into()));
    }
    // Read the profile in a separate statement after any lock wait.
    let (state, cooldown, was_prover): (String, Option<f64>, bool) = sqlx::query_as(
        "SELECT audit_status,cooldown_until,was_prover
         FROM member_planner_profiles WHERE member_id=$1",
    )
    .bind(&id)
    .fetch_optional(db)
    .await?
    .unwrap_or_default();
    let planner = member_allows_role(&normalize_role_set(&roles), "planner");
    let state = match (planner, state.as_str()) {
        (true, "provisional") => "provisional",
        (true, _) => "approved", // pre-existing grants and administrator accounts
        (false, "revoked") => "revoked",
        (false, _) => "none",
    };
    Ok(Member {
        id,
        roles,
        state: state.into(),
        cooldown: if state == "revoked" { cooldown } else { None },
        was_prover,
    })
}

/// Following a lock wait, the separate profile / ticket queries must see the
/// preceding transaction's writes even on clusters with a stronger default.
pub(super) async fn begin_write(
    repo: &PgRepositories,
) -> Result<sqlx::Transaction<'_, sqlx::Postgres>, DataError> {
    let mut tx = repo.pool.begin_read_write().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

pub(super) async fn log_change(
    db: &mut PgConnection,
    member: &str,
    actor: &str,
    action: &str,
    detail: Value,
    now: f64,
) -> Result<(), DataError> {
    sqlx::query(
        "INSERT INTO member_planner_audit(member_id,actor,action,detail,created_at)
         VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(member)
    .bind(actor)
    .bind(action)
    .bind(detail)
    .bind(now)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn status(repo: &PgRepositories, member: &str) -> Result<Value, DataError> {
    // Read the same primary as apply/audit so an immediate refresh cannot
    // temporarily undo a change in the UI due to replica lag.
    let mut tx = repo.pool.begin_read_write().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let view = load(&mut tx, member, false).await?.view(&mut tx).await?;
    tx.commit().await?;
    Ok(view)
}

pub(super) async fn apply(
    repo: &PgRepositories,
    member: &str,
    now: f64,
) -> Result<Value, DataError> {
    let mut tx = begin_write(repo).await?;
    let mut target = load(&mut tx, member, true).await?;
    // A role edit can commit while an already authenticated application
    // waits for the member lock. Only current Provers may self-promote.
    if !member_allows_role(&normalize_role_set(&target.roles), "prover") {
        return Err(DataError::Forbidden("prover role required".into()));
    }
    if let Some(until) = target.cooldown.filter(|until| *until > now) {
        return Err(DataError::PlannerCooldown(until.ceil() as i64));
    }
    if !target.planner() {
        target.promote();
        target.save_roles(&mut tx).await?;
        sqlx::query(
            "INSERT INTO member_planner_profiles(member_id,audit_status,applied_at,was_prover,updated_at)
             VALUES ($1,'provisional',$2,$3,$2)
             ON CONFLICT(member_id) DO UPDATE SET audit_status='provisional', applied_at=$2,
             reviewed_at=NULL, reviewed_by=NULL, review_note=NULL, cooldown_until=NULL,
             was_prover=$3, updated_at=$2, profile_version=member_planner_profiles.profile_version+1",
        )
        .bind(&target.id)
        .bind(now)
        .bind(target.was_prover)
        .execute(&mut *tx)
        .await?;
        log_change(&mut tx, &target.id, &target.id, "apply", json!({}), now).await?;
    }
    let view = target.view(&mut tx).await?;
    tx.commit().await?;
    Ok(view)
}

// Device grants are PATs. Pending OAuth flows carry no member identity
// and recheck grants at issuance. Invalidate only attached prover sessions
// originating from revoked PATs, never an unrelated Prover credential.
async fn revoke_credentials(
    db: &mut PgConnection,
    member: &str,
    now: f64,
) -> Result<usize, DataError> {
    lock_member_pat(db, member).await?;
    let hashes: Vec<String> = sqlx::query_scalar(
        "WITH locked AS MATERIALIZED (
             SELECT token_id FROM member_tokens
              WHERE lower(member_id)=lower($1) AND revoked_at IS NULL
                AND (role IN ('planner','maintainer') OR roles::jsonb ?| ARRAY['planner','maintainer'])
              ORDER BY token_id FOR UPDATE
         )
         UPDATE member_tokens SET revoked_at=$2
         WHERE token_id IN (SELECT token_id FROM locked) RETURNING token_hash",
    )
    .bind(member)
    .bind(now)
    .fetch_all(&mut *db)
    .await?;
    if !hashes.is_empty() {
        let agents: Vec<String> = sqlx::query_scalar(
            "WITH locked AS MATERIALIZED (
                 SELECT member_id,slot FROM prover_instances
                  WHERE lower(member_id)=lower($1) AND issuer_hash=ANY($2)
                  ORDER BY member_id,slot FOR UPDATE
             )
             UPDATE prover_instances p SET session_hash=NULL, issuer_hash=NULL FROM locked l
             WHERE p.member_id=l.member_id AND p.slot=l.slot RETURNING p.agent_id",
        )
        .bind(member)
        .bind(&hashes)
        .fetch_all(&mut *db)
        .await?;
        release_agents_nodes_then_sessions(db, &agents, Some(now)).await?;
    }
    Ok(hashes.len())
}

pub(super) async fn audit(
    repo: &PgRepositories,
    actor: &str,
    form: &Audit,
    now: f64,
) -> Result<Value, DataError> {
    let mut tx = begin_write(repo).await?;
    let mut target = load(&mut tx, &form.member_id, true).await?;
    check_version(&mut tx, &target.id, form.expected_profile_version).await?;
    if !target.planner() || target.roles.iter().any(|r| r == "admin") {
        return Err(DataError::Conflict("no reviewable planner grant".into()));
    }
    let revoked = match form.action.as_str() {
        "approve" if target.state == "provisional" => {
            target.state = "approved".into();
            0
        }
        "approve" => return Err(DataError::Conflict("planner already reviewed".into())),
        "revoke" => {
            target.demote(now + f64::from(form.cooldown_hours) * 3600.0);
            target.save_roles(&mut tx).await?;
            revoke_credentials(&mut tx, &target.id, now).await?
        }
        _ => return Err(DataError::InvalidInput("invalid planner action".into())),
    };
    save_review(
        &mut tx,
        &target.id,
        actor,
        now,
        form.review_note.as_deref(),
        target.cooldown,
        target.was_prover,
    )
    .await?;
    let detail = json!({
        "revoked_tokens":revoked, "cooldown_until":target.cooldown, "review_note":form.review_note
    });
    log_change(&mut tx, &target.id, actor, &form.action, detail, now).await?;
    let mut view = target.view(&mut tx).await?;
    view["revoked_tokens"] = json!(revoked);
    tx.commit().await?;
    Ok(view)
}

async fn save_review(
    db: &mut PgConnection,
    member: &str,
    actor: &str,
    now: f64,
    note: Option<&str>,
    until: Option<f64>,
    was_prover: bool,
) -> Result<(), DataError> {
    sqlx::query(
        "INSERT INTO member_planner_profiles(member_id,audit_status,reviewed_at,reviewed_by,
            review_note,cooldown_until,updated_at,was_prover)
         VALUES ($1,$2,$3,$4,$5,$6,$3,$7)
         ON CONFLICT(member_id) DO UPDATE SET audit_status=$2,reviewed_at=$3,
         reviewed_by=$4,review_note=$5,cooldown_until=$6,updated_at=$3,was_prover=$7,
         profile_version=member_planner_profiles.profile_version+1",
    )
    .bind(member)
    .bind(if until.is_some() {
        "revoked"
    } else {
        "approved"
    })
    .bind(now)
    .bind(actor)
    .bind(note)
    .bind(until)
    .bind(was_prover)
    .execute(db)
    .await?;
    Ok(())
}

/// The original GitHub role editor already locks the member and handles
/// credential revocation. Keep its changes in the same moderation history.
pub(in crate::repo) async fn sync_github_roles(
    db: &mut PgConnection,
    member: &str,
    actor: &str,
    old: &[String],
    new: &[String],
    now: f64,
) -> Result<(), DataError> {
    let old = normalize_role_set(old);
    let new = normalize_role_set(new);
    let before = member_allows_role(&old, "planner");
    let after = member_allows_role(&new, "planner");
    let promoted_admin = !old.contains("admin") && new.contains("admin");
    // A verifier-only edit must neither approve a pending application nor
    // extend an existing cooldown. Admin promotion ends pending review.
    if before == after && !promoted_admin {
        return Ok(());
    }
    let until = (!after).then(|| now + f64::from(default_cooldown()) * 3600.0);
    save_review(db, member, actor, now, None, until, old.contains("prover")).await?;
    let detail = json!({"source":"admin/github", "cooldown_until":until});
    let action = if after { "approve" } else { "revoke" };
    log_change(db, member, actor, action, detail, now).await
}

// All profile writers serialize on github_members. Read after the lock wait
// in a separate statement so the comparison observes the last commit.
pub(super) async fn check_version(
    db: &mut PgConnection,
    member: &str,
    expected: Option<i64>,
) -> Result<(), DataError> {
    if let Some(expected) = expected {
        let current: Option<i64> = sqlx::query_scalar(
            "SELECT profile_version FROM member_planner_profiles WHERE member_id=$1",
        )
        .bind(member)
        .fetch_optional(db)
        .await?;
        if expected != current.unwrap_or(0) {
            return Err(DataError::Conflict(
                "planner profile changed concurrently; reload and retry".into(),
            ));
        }
    }
    Ok(())
}

pub(super) async fn quota(
    repo: &PgRepositories,
    actor: &str,
    member: &str,
    form: &QuotaOverride,
    now: f64,
) -> Result<Value, DataError> {
    let mut tx = begin_write(repo).await?;
    let target = load(&mut tx, member, true).await?;
    check_version(&mut tx, &target.id, form.expected_profile_version).await?;
    let limit = form.hourly_task_limit;
    super::feedback::set_quota(&mut tx, &target.id, limit, now).await?;
    let detail = json!({"hourly_task_limit":limit});
    log_change(&mut tx, &target.id, actor, "quota", detail, now).await?;
    let view = target.view(&mut tx).await?;
    tx.commit().await?;
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(roles: &[&str]) -> Member {
        Member {
            id: "test".into(),
            roles: roles.iter().map(|s| (*s).to_owned()).collect(),
            state: "none".into(),
            cooldown: None,
            was_prover: false,
        }
    }

    #[test]
    fn role_round_trip_preserves_baseline_without_dual_primary_roles() {
        for initial in [
            &["member", "draft_verifier"][..],
            &["trusted_verifier"],
            &["prover"],
        ] {
            let mut target = member(initial);
            let before = normalize_role_set(&target.roles);
            target.promote();
            assert!(target.planner());
            assert!(pm_domain::validate_member_roles(&target.roles, None).is_ok());
            target.demote(99.0);
            assert!(!target.planner());
            assert_eq!(normalize_role_set(&target.roles), before);
            assert_eq!(target.cooldown, Some(99.0));
        }
    }

    #[test]
    fn legacy_maintainer_can_still_appeal_after_revocation() {
        let mut target = member(&["maintainer"]);
        assert!(target.planner());
        target.demote(100.0);
        assert_eq!(target.roles, ["prover"]);
        target.promote();
        assert_eq!(target.cooldown, None);
        assert_eq!(target.state, "provisional");
    }
}
