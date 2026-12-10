//! Single-active election for expired-lease / expired-job housekeeping.

use tokio_postgres::Client;

use crate::queue::QueueError;

/// Transaction-scoped advisory lock key for the reclaim election.
///
/// Same literal as the Python side (`proofmesh/db.py:RECLAIM_ADVISORY_KEY`)
/// so a Python Host and a Rust Host against one database share the election:
/// only one of them runs a reclaim round at a time. The value is a stable
/// literal (never derived from `hashtype`, which is version-dependent).
pub const RECLAIM_ADVISORY_KEY: i64 = 730285;

/// Probe the reclaim election inside the caller's transaction.
///
/// `pg_try_advisory_xact_lock` is transaction-scoped (the lock dies with the
/// caller's COMMIT/ROLLBACK, which matters because pooled connections outlive
/// any single reclaim) and the `try_` variant never blocks: a Host that loses
/// the election returns `false` and skips the round, paying one probe query.
pub async fn try_reclaim_election(client: &Client) -> Result<bool, QueueError> {
    let row = client
        .query_one("SELECT pg_try_advisory_xact_lock($1)", &[&RECLAIM_ADVISORY_KEY])
        .await?;
    Ok(row.get::<_, bool>(0))
}
