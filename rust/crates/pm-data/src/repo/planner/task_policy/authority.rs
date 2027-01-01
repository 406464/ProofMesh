//! Revalidate after asynchronous admission. The original identity, not an
//! arbitrary other token belonging to the same member, must still be active.
use super::super::helpers::{decode_str_list, map_sqlx};
use pm_domain::{
    effective_token_roles, member_allows_role, normalize_role_set, DomainError,
    TaskCreateAuthority, TaskCredential,
};
use sqlx::PgConnection;

fn denied() -> DomainError {
    DomainError::Forbidden("task creation authority changed; authenticate again".into())
}

async fn creation_enabled(conn: &mut PgConnection, startup: bool) -> Result<bool, DomainError> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtext('pm_task_creation_switch'), hashtext(current_schema()))")
        .execute(&mut *conn).await.map_err(map_sqlx)?;
    let raw: Option<String> = sqlx::query_scalar(
        "SELECT value FROM runtime_settings WHERE name = 'planner_can_create_tasks' FOR SHARE",
    )
    .fetch_optional(conn)
    .await
    .map_err(map_sqlx)?;
    raw.as_deref()
        .map(serde_json::from_str::<Option<bool>>)
        .transpose()
        .map(|value| value.flatten().unwrap_or(startup))
        .map_err(|_| DomainError::Internal("invalid stored planner_can_create_tasks".into()))
}

pub(super) async fn check(
    conn: &mut PgConnection,
    auth: TaskCreateAuthority<'_>,
) -> Result<(), DomainError> {
    let actor = auth.actor;
    if !matches!(actor.role.as_str(), "planner" | "admin") {
        return Err(denied());
    }
    if actor.role == "planner"
        && actor.member_id.is_some()
        && !creation_enabled(conn, auth.planner_startup).await?
    {
        return Err(DomainError::Forbidden(
            "planner task creation disabled by host".into(),
        ));
    }
    let Some(credential) = auth.credential else {
        // Configured Host/static credentials have no dynamic row.
        return Ok(());
    };
    let member = actor
        .member_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(denied)?;
    // Account administration takes github_members before member_tokens or
    // github_sessions. Hold both row locks until the task and node commit.
    let binding: Option<(i64, String)> = sqlx::query_as(
        "SELECT github_id, roles FROM github_members WHERE lower(member_id)=lower($1) FOR SHARE",
    )
    .bind(member)
    .fetch_optional(&mut *conn)
    .await
    .map_err(map_sqlx)?;
    let roles = binding
        .as_ref()
        .map(|(_, raw)| decode_str_list(raw))
        .transpose()?;
    if roles
        .as_ref()
        .is_some_and(|r| !member_allows_role(&normalize_role_set(r), &actor.role))
    {
        return Err(denied());
    }
    let expiry = match credential {
        TaskCredential::MemberToken { token_id } => {
            let (role, raw, expires): (String, String, Option<f64>) = sqlx::query_as(
                "SELECT role, roles, expires_at FROM member_tokens
                 WHERE token_id=$1 AND lower(member_id)=lower($2) AND revoked_at IS NULL FOR SHARE",
            )
            .bind(token_id)
            .bind(member)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx)?
            .ok_or_else(denied)?;
            let mut granted = decode_str_list(&raw)?;
            if granted.is_empty() && !role.is_empty() {
                granted.push(role);
            }
            // Older database PATs may have no GitHub account binding.
            if let Some(current) = roles {
                granted = effective_token_roles(&granted, &current);
            }
            if !normalize_role_set(&granted).contains(&actor.role) {
                return Err(denied());
            }
            expires
        }
        TaskCredential::WebSession {
            github_id,
            session_hash,
        } => {
            if binding.as_ref().map(|(id, _)| id) != Some(github_id) {
                return Err(denied());
            }
            let expires: f64 = sqlx::query_scalar(
                "SELECT expires_at FROM github_sessions WHERE github_id=$1 AND session_hash=$2 FOR SHARE"
            ).bind(github_id).bind(session_hash).fetch_optional(&mut *conn).await.map_err(map_sqlx)?.ok_or_else(denied)?;
            Some(expires)
        }
    };
    if let Some(expires) = expiry {
        // Evaluate after all lock waits, not at request/transaction start.
        let now: f64 = sqlx::query_scalar("SELECT extract(epoch FROM clock_timestamp())::float8")
            .fetch_one(conn)
            .await
            .map_err(map_sqlx)?;
        if !expires.is_finite() || expires <= now {
            return Err(denied());
        }
    }
    Ok(())
}
