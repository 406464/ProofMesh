//! The caller already owns the GitHub member row. A direct planner does
//! not need a Prover slot, so invalidating PAT-backed slots alone leaves
//! long leases active after revocation.
use super::Member;
use crate::repo::account::{
    lock_member_pat, lock_prover_slots, release_agents_nodes_then_sessions,
};
use crate::DataError;
use pm_domain::{member_allows_role, normalize_role_set, PROVER_HEARTBEAT_TTL_SECS};
use sqlx::PgConnection;

pub(super) async fn revoke_credentials(
    db: &mut PgConnection,
    target: &Member,
    now: f64,
) -> Result<usize, DataError> {
    let member = &target.id;
    let keep_prover = member_allows_role(&normalize_role_set(&target.roles), "prover");
    lock_member_pat(db, member).await?;
    let mut lost_roles = vec!["planner", "maintainer"];
    if !keep_prover {
        lost_roles.extend(["prover", "member"]);
    }
    let hashes: Vec<String> = sqlx::query_scalar(
        "WITH locked AS MATERIALIZED (
             SELECT token_id FROM member_tokens
              WHERE lower(member_id)=lower($1) AND revoked_at IS NULL
                AND (role=ANY($3::text[]) OR roles::jsonb ?| $3::text[])
              ORDER BY token_id FOR UPDATE
         )
         UPDATE member_tokens SET revoked_at=$2
         WHERE token_id IN (SELECT token_id FROM locked) RETURNING token_hash",
    )
    .bind(member)
    .bind(now)
    .bind(&lost_roles)
    .fetch_all(&mut *db)
    .await?;

    release_planner_leases(db, member, keep_prover, &hashes, now).await?;
    Ok(hashes.len())
}

/// Both role editors call this after locking the member and revoking the
/// affected PATs. A separate live Prover grant survives a Planner demotion.
pub(in crate::repo) async fn release_planner_leases(
    db: &mut PgConnection,
    member: &str,
    keep_prover: bool,
    hashes: &[String],
    now: f64,
) -> Result<(), DataError> {
    lock_prover_slots(db, member).await?;
    sqlx::query(
        "SELECT slot FROM prover_instances WHERE lower(member_id)=lower($1)
         ORDER BY member_id,slot FOR UPDATE",
    )
    .bind(member)
    .execute(&mut *db)
    .await?;
    let checked_at = crate::lease_clock::lease_now(db, now).await?;
    let cleared: Vec<String> = sqlx::query_scalar(
        "UPDATE prover_instances SET session_hash=NULL, issuer_hash=NULL
         WHERE lower(member_id)=lower($1)
           AND (NOT $2 OR issuer_hash=ANY($3) OR enabled=0 OR session_hash IS NULL
                OR last_seen_at IS NULL OR last_seen_at <= $4)
         RETURNING agent_id",
    )
    .bind(member)
    .bind(keep_prover)
    .bind(hashes)
    .bind(checked_at - PROVER_HEARTBEAT_TTL_SECS)
    .fetch_all(&mut *db)
    .await?;

    // Same literal member prefix as COUNT_MEMBER_ACTIVE_LEASES. Keep only
    // connected Prover slots still authorized after the role change.
    let agents: Vec<String> = sqlx::query_scalar(
        "SELECT unnest($2::text[])
         UNION SELECT claimed_by FROM nodes
             WHERE status='LEASED' AND (claimed_by=$1 OR starts_with(claimed_by,$1 || ':'))
         UNION SELECT agent_id FROM contribution_sessions
             WHERE member_key=$1 AND outcome='ACTIVE'
         EXCEPT SELECT agent_id FROM prover_instances
             WHERE lower(member_id)=lower($1) AND session_hash IS NOT NULL",
    )
    .bind(member)
    .bind(&cleared)
    .fetch_all(&mut *db)
    .await?;
    // Canonical ordering: node_id before session_id. VERIFYING jobs keep
    // their contribution sessions until the original receipt is settled.
    release_agents_nodes_then_sessions(db, &agents, Some(now)).await?;
    Ok(())
}
