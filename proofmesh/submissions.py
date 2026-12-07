"""Durable identities for client retries of committed lease operations."""

import hashlib
import json
import re
import time
from dataclasses import dataclass


@dataclass(frozen=True)
class Submission:
    operation: str
    member_id: str
    agent_id: str
    node_id: str
    lease_epoch: int
    submission_id: str
    request_digest: str

    @classmethod
    def from_request(cls, operation, member_id, agent_id, node_id, lease_epoch, submission_id, payload):
        if type(lease_epoch) is not int or not 1 <= lease_epoch < 2**63:
            raise ValueError("lease_epoch must be the positive integer returned by claim")
        if not isinstance(submission_id, str) or not re.fullmatch(r"[A-Za-z0-9_.-]{1,96}", submission_id):
            raise ValueError("submission_id must be 1–96 ASCII letters, digits, dots, underscores or hyphens")
        # Compare retries without retaining a second copy of untrusted proof text.
        encoded = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode()
        return cls(operation, member_id, agent_id, node_id, lease_epoch, submission_id, hashlib.sha256(encoded).hexdigest())

    def find(self, conn):
        row = conn.execute("""SELECT request_digest, result_json, kept_node_id, kept_epoch
            FROM submission_receipts WHERE operation=:operation AND member_id=:member_id AND agent_id=:agent_id
              AND node_id=:node_id AND lease_epoch=:lease_epoch AND submission_id=:submission_id""", vars(self)).fetchone()
        if row and row["request_digest"] != self.request_digest:
            raise ValueError("SUBMISSION_CONFLICT: submission_id already committed with different arguments")
        return row

    def identity(self):
        """Fields used to correlate this attempt with durable remote verification jobs."""
        return dict(operation=self.operation, member_id=self.member_id, agent_id=self.agent_id,
                    node_id=self.node_id, lease_epoch=self.lease_epoch,
                    submission_id=self.submission_id, request_digest=self.request_digest)

    def start(self, conn):
        """Record this logical submission before verification starts."""
        receipt = conn.execute("""SELECT request_digest FROM submission_receipts
            WHERE operation=:operation AND member_id=:member_id AND agent_id=:agent_id
              AND node_id=:node_id AND lease_epoch=:lease_epoch AND submission_id=:submission_id""",
            vars(self)).fetchone()
        if receipt and receipt["request_digest"] != self.request_digest:
            raise ValueError("SUBMISSION_CONFLICT: submission_id already committed with different arguments")
        row = conn.execute("""SELECT request_digest,state FROM submission_attempts
            WHERE operation=:operation AND member_id=:member_id AND agent_id=:agent_id
              AND node_id=:node_id AND lease_epoch=:lease_epoch AND submission_id=:submission_id""",
            vars(self)).fetchone()
        if row and row["request_digest"] != self.request_digest:
            if row["state"] != "FAILED":
                raise ValueError("SUBMISSION_CONFLICT: submission_id is still in flight with different arguments")
            now = time.time()
            conn.execute("""UPDATE submission_attempts SET request_digest=?,state='QUEUED',error='',
                created_at=?,updated_at=? WHERE operation=? AND member_id=? AND agent_id=? AND node_id=?
                AND lease_epoch=? AND submission_id=?""",
                         (self.request_digest, now, now, self.operation, self.member_id, self.agent_id,
                          self.node_id, self.lease_epoch, self.submission_id))
            return True
        now = time.time()
        if row is None:
            conn.execute("""INSERT INTO submission_attempts(operation,member_id,agent_id,node_id,lease_epoch,
                submission_id,request_digest,state,error,created_at,updated_at)
                VALUES(:operation,:member_id,:agent_id,:node_id,:lease_epoch,:submission_id,:request_digest,
                       'QUEUED','',:now,:now)""", {**vars(self), "now": now})
            return True
        elif row["state"] != "DONE":
            # A retry after transport failure starts the same logical request again.
            conn.execute("""UPDATE submission_attempts SET state='QUEUED',error='',updated_at=?
                WHERE operation=? AND member_id=? AND agent_id=? AND node_id=? AND lease_epoch=? AND submission_id=?""",
                (now, self.operation, self.member_id, self.agent_id, self.node_id,
                 self.lease_epoch, self.submission_id))
        return False

    def mark(self, conn, state, error=""):
        if state not in ("QUEUED", "RUNNING", "DONE", "FAILED"):
            raise ValueError("invalid submission state")
        error = "" if state != "FAILED" else error[:512]
        # A late failure from a duplicate retry must not erase a committed result.
        conn.execute("""UPDATE submission_attempts SET
            state=CASE WHEN state='DONE' AND :state!='DONE' THEN 'DONE' ELSE :state END,
            error=CASE WHEN state='DONE' AND :state!='DONE' THEN error ELSE :error END,
            updated_at=:now
            WHERE operation=:operation AND member_id=:member_id AND agent_id=:agent_id
              AND node_id=:node_id AND lease_epoch=:lease_epoch AND submission_id=:submission_id""",
            {**vars(self), "state": state, "error": error, "now": time.time()})

    def save(self, conn, result, kept_node_id=None, *, state="DONE", error=""):
        stored = dict(result)
        claim = stored.pop("kept_claim", None)
        conn.execute("""INSERT INTO submission_receipts(operation, member_id, agent_id, node_id, lease_epoch,
            submission_id, request_digest, result_json, kept_node_id, kept_epoch) VALUES
            (:operation,:member_id,:agent_id,:node_id,:lease_epoch,:submission_id,:request_digest,
             :result,:kept,:epoch)""",
            {**vars(self), "result": json.dumps(stored), "kept": kept_node_id,
             "epoch": claim["lease_epoch"] if claim else None})
        self.mark(conn, state, error)
