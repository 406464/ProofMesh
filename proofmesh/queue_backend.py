"""Durable verification queue boundary; notifications are hints, never state.

The SQLite implementation executes inside the caller's existing transaction so
claim ranking, worker authorization and lease write-back remain atomic. A future
server-side backend can implement the same operations with its own transaction
and dialect (e.g. FOR UPDATE SKIP LOCKED), without changing pool policy.
"""

import time
from typing import Protocol


class VerificationQueueStore(Protocol):
    def enqueue(self, conn, job: dict) -> None: ...
    def claim_next(self, conn, select_sql: str, select_params: tuple, update_sql: str,
                   update_params: tuple) -> dict | None: ...
    def renew_lease(self, conn, job_id: str, lease_epoch: int, worker_id: str, expires_at: float) -> bool: ...
    def complete(self, conn, job_id: str, lease_epoch: int, worker_id: str,
                 status: str, result_json: str, completed_at: float) -> bool: ...
    def reap_expired(self, conn, now: float) -> list: ...


class QueueNotifier(Protocol):
    def notify(self, topic: str = "verification") -> None: ...
    def wait(self, timeout: float) -> bool: ...


class ConditionQueueNotifier:
    """Process-local wakeups; the database remains the durable source of truth."""

    def __init__(self, condition):
        self._condition = condition

    def uses_condition(self, condition):
        return self._condition is condition

    def notify(self, topic="verification"):
        with self._condition:
            self.notify_locked(topic)

    def notify_locked(self, topic="verification"):
        """Notify while the caller holds the condition's lock."""
        self._condition.notify_all()

    def wait(self, timeout):
        with self._condition:
            return self.wait_locked(timeout)

    def wait_locked(self, timeout):
        """Wait while the caller holds the condition's lock."""
        return self._condition.wait(timeout)


class SqliteQueueStore:
    def enqueue(self, conn, job):
        columns = ",".join(job)
        slots = ",".join("?" for _ in job)
        conn.execute(f"INSERT INTO verification_jobs({columns}) VALUES({slots})", tuple(job.values()))

    def claim_next(self, conn, select_sql, select_params, update_sql, update_params):
        selected = conn.execute(select_sql + " LIMIT 1", select_params).fetchone()
        if selected is None:
            return None
        # The conditional UPDATE fences the selected row against concurrent claims.
        return conn.execute(update_sql, (*update_params, selected["job_id"])).fetchone()

    def renew_lease(self, conn, job_id, lease_epoch, worker_id, expires_at):
        return conn.execute("""UPDATE verification_jobs SET lease_expires_at=?
            WHERE job_id=? AND lease_epoch=? AND worker_id IS NOT DISTINCT FROM ? AND status='CLAIMED' AND lease_expires_at>?""",
                            (expires_at, job_id, lease_epoch, worker_id, time.time())).rowcount == 1

    def complete(self, conn, job_id, lease_epoch, worker_id, status, result_json, completed_at):
        return conn.execute("""UPDATE verification_jobs SET status=?,result_json=?,completed_at=?,
            worker_id=NULL,worker_member_id=NULL,worker_admission=NULL,claim_id=NULL,lease_expires_at=NULL,
            started_at=NULL WHERE job_id=? AND lease_epoch=? AND worker_id IS NOT DISTINCT FROM ? AND status='CLAIMED'
            AND lease_expires_at>?""",
                            (status, result_json, completed_at, job_id, lease_epoch, worker_id, time.time())).rowcount == 1

    def reap_expired(self, conn, now):
        return conn.execute("SELECT job_id FROM verification_jobs WHERE status='CLAIMED' AND lease_expires_at<=?",
                            (now,)).fetchall()
