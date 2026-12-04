"""Authoritative checks can require two independent worker verdicts (quorum)."""

import json
import time
from contextlib import closing
from dataclasses import asdict
from threading import Thread

from proofmesh.db import ProofMeshDB
from proofmesh.verifier import VerifyResult
from proofmesh.verifier_pool import RemoteVerifier

SOURCE = "theorem proofMeshCheck : True := by trivial\n"
SIG = "theorem proofMeshCheck : True"


def verdict(ok=True):
    fact = "Lean compiled the frozen theorem" if ok else "Lean rejected the generated source"
    return asdict(VerifyResult(ok, True, [] if ok else ["rejected"], "", fact, 5, None, "mock", True))


def start_check(pool):
    outcome = {}

    def check():
        outcome["result"] = pool.verify(SOURCE, SIG)

    thread = Thread(target=check)
    thread.start()
    return thread, outcome


def take(pool, worker, member):
    for _ in range(300):
        job = pool.claim_job(worker, member_id=member, trusted=True, backend="mock", kinds=("L1",))["job"]
        if job is not None:
            return job
        time.sleep(0.01)
    return None


def test_two_replicas_must_agree(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "mock", authoritative_replicas=2, l1_timeout=5)
        pool.record_heartbeat("w1", member_id="m1", trusted=True, backend="mock", max_concurrency=2)
        pool.record_heartbeat("w2", member_id="m2", trusted=True, backend="mock", max_concurrency=2)
        thread, outcome = start_check(pool)
        first = take(pool, "w1", "m1")
        assert first is not None
        ack = pool.complete_job(first["job_id"], "w1", first["lease_epoch"], verdict(), member_id="m1", trusted=True)
        assert ack["replica"] == 1 and ack["required"] == 2
        # The same member cannot supply both replicas.
        retry = pool.claim_job("w1", member_id="m1", trusted=True, backend="mock", kinds=("L1",))
        assert retry["job"] is None
        second = take(pool, "w2", "m2")
        assert second is not None
        pool.complete_job(second["job_id"], "w2", second["lease_epoch"], verdict(), member_id="m2", trusted=True)
        thread.join(timeout=10)
        assert not thread.is_alive()
        assert outcome["result"].ok
        with db.transaction(write=False) as conn:
            row = conn.execute("SELECT status,replica_members FROM verification_jobs").fetchone()
        assert row["status"] == "DONE" and json.loads(row["replica_members"]) == ["m1", "m2"]


def test_conflicting_replicas_fail_the_job(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "mock", authoritative_replicas=2, l1_timeout=5)
        pool.record_heartbeat("w1", member_id="m1", trusted=True, backend="mock", max_concurrency=2)
        pool.record_heartbeat("w2", member_id="m2", trusted=True, backend="mock", max_concurrency=2)
        thread, outcome = start_check(pool)
        first = take(pool, "w1", "m1")
        pool.complete_job(first["job_id"], "w1", first["lease_epoch"], verdict(True), member_id="m1", trusted=True)
        second = take(pool, "w2", "m2")
        pool.complete_job(second["job_id"], "w2", second["lease_epoch"], verdict(False), member_id="m2", trusted=True)
        thread.join(timeout=10)
        assert not thread.is_alive()
        assert not outcome["result"].ok and "quorum mismatch" in outcome["result"].errors[0]
        with db.transaction(write=False) as conn:
            assert conn.execute("SELECT status FROM verification_jobs").fetchone()[0] == "FAILED"


def test_single_replica_keeps_the_existing_behaviour(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "mock", l1_timeout=5)
        pool.record_heartbeat("w1", member_id="m1", trusted=True, backend="mock", max_concurrency=2)
        thread, outcome = start_check(pool)
        job = take(pool, "w1", "m1")
        ack = pool.complete_job(job["job_id"], "w1", job["lease_epoch"], verdict(), member_id="m1", trusted=True)
        assert ack == {"ok": True}
        thread.join(timeout=10)
        assert outcome["result"].ok
        with db.transaction(write=False) as conn:
            assert conn.execute("SELECT status FROM verification_jobs").fetchone()[0] == "DONE"


def test_two_replica_budget_and_artifact_conflict_alert(tmp_path):
    from proofmesh.service import ProofMeshService

    with closing(ProofMeshDB(tmp_path / 'board.db')) as db:
        pool = RemoteVerifier(db, 'mock', authoritative_replicas=2, l1_timeout=1)
        thread, outcome = start_check(pool)
        first = take(pool, 'w1', 'm1')
        assert first['remaining_seconds'] > 1
        time.sleep(.6)
        pool.complete_job(first['job_id'], 'w1', first['lease_epoch'], verdict(), member_id='m1', trusted=True,
                          artifact_sha256='a'*64)
        second = take(pool, 'w2', 'm2')
        assert 'replicas' not in second
        time.sleep(.55)
        pool.complete_job(second['job_id'], 'w2', second['lease_epoch'], verdict(), member_id='m2', trusted=True,
                          artifact_sha256='b'*64)
        thread.join(timeout=3)
        assert 'quorum mismatch' in outcome['result'].errors[0]
        live = ProofMeshService(db, pool).get_cluster_live()
        assert 'VERIFIER_QUORUM_CONFLICT' in [a['code'] for a in live['alerts']]
