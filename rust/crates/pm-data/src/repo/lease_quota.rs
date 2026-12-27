//! Optional #1352 policy. The Host supplies the service's leaderboard scorer
//! once for both claim transactions and account snapshots.
use super::{DataError, DecodeRow, PgConnection, PgRepositories};
use pm_domain::{ActiveLeaseQuota, ContributionNode, DomainError, ACTIVE_LEASE_QUOTA};

type ScoreCents = fn(&[ContributionNode], &str) -> Result<u64, DomainError>;

#[derive(Debug, Clone, Copy)]
pub(super) struct MemberQuota {
    pub(super) startup: ActiveLeaseQuota,
    score: ScoreCents,
}

impl PgRepositories {
    pub fn with_active_lease_quota(mut self, startup: ActiveLeaseQuota, score: ScoreCents) -> Self {
        self.member_quota = Some(MemberQuota { startup, score });
        self
    }
}

// Protect the first CAS insert as well as updates. Ordinary claims share the
// lock; only an edit of this setting takes it exclusively. The writer never
// acquires member, instance or node locks. Read-only snapshots don't need it.
pub(super) async fn lock_quota_setting(
    db: &mut PgConnection,
    write: bool,
) -> Result<(), DataError> {
    let sql = if write {
        "SELECT pg_advisory_xact_lock(hashtext('pm_active_lease_quota'), hashtext(current_schema()))"
    } else {
        "SELECT pg_advisory_xact_lock_shared(hashtext('pm_active_lease_quota'), hashtext(current_schema()))"
    };
    sqlx::query(sql).execute(db).await?;
    Ok(())
}

impl MemberQuota {
    pub(super) async fn limit(self, db: &mut PgConnection, member: &str) -> Result<i64, DataError> {
        let raw: Option<String> =
            sqlx::query_scalar("SELECT value FROM runtime_settings WHERE name = $1")
                .bind(ACTIVE_LEASE_QUOTA)
                .fetch_optional(&mut *db)
                .await?;
        let quota =
            serde_json::from_str::<Option<ActiveLeaseQuota>>(raw.as_deref().unwrap_or("null"))
                .map_err(|_| DataError::Decode("invalid stored active_lease_quota".into()))?
                .unwrap_or(self.startup);
        if !quota.requires_score() {
            return Ok(quota.lease_limit(0));
        }

        let nodes = sqlx::query(MEMBER_CONTRIBUTIONS)
            .bind(member)
            .bind(MEMBER_WHITESPACE)
            .fetch_all(db)
            .await?
            .iter()
            .map(ContributionNode::decode)
            .collect::<Result<Vec<_>, _>>()?;
        let member = member.to_owned();
        let cents = tokio::task::spawn_blocking(move || (self.score)(&nodes, &member))
            .await
            .map_err(|_| DataError::Unavailable("member scoring interrupted".into()))?
            .map_err(|_| DataError::Decode("invalid member score inputs".into()))?;
        Ok(quota.lease_limit(cents))
    }
}

// PostgreSQL btrim defaults to ASCII space. Match canonical_member's Rust
// trim even for older names with surrounding Unicode whitespace.
const MEMBER_WHITESPACE: &str = concat!(
    "\t\n\u{b}\u{c}\r \u{85}\u{a0}\u{1680}",
    "\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}",
    "\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}"
);

// Select the member's verified leaves and the complete live subtrees rooted
// at their decompositions (including open siblings for template detection).
// strpos cheaply rules out unrelated names. Require an exact canonical match
// before recursion so short member names cannot pull in unrelated subtrees.
// UNION breaks cycles.
// Preserve the board's addition order and never fetch proof bodies or helpers.
const MEMBER_CONTRIBUTIONS: &str = "
WITH RECURSIVE relevant(node_id) AS (
    SELECT node_id FROM nodes
    WHERE status IN ('VERIFIED', 'DECOMPOSED')
      AND strpos(split_part(contributor, ':', 1), $1) > 0
      AND btrim(split_part(contributor, ':', 1), $2) = $1
    UNION
    SELECT child.node_id FROM nodes child
    JOIN relevant parent ON child.parent_node_id = parent.node_id
    WHERE child.status <> 'PRUNED'
)
SELECT n.node_id, n.parent_node_id, n.version, n.status, n.difficulty, n.contributor,
       n.model_id, n.harness, CASE WHEN n.parent_node_id IS NULL THEN '' ELSE n.statement END AS statement
FROM relevant JOIN nodes n USING (node_id) ORDER BY n.seq, n.node_id";

#[cfg(test)]
mod tests {
    #[test]
    fn lease_quota_pg_trim_matches_rust_whitespace() {
        let whitespace: String = (char::MIN..=char::MAX)
            .filter(|c| c.is_whitespace())
            .collect();
        assert_eq!(super::MEMBER_WHITESPACE, whitespace);
    }
}
