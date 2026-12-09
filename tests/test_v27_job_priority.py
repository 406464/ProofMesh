"""Queued verifier jobs inherit the owning task's priority and are claimed highest-priority first."""

import time
from contextlib import closing
from dataclasses import asdict
from threading import Thread

import pytest

from proofmesh.db import ProofMeshDB
from proofmesh.verifier import Verifier
from proofmesh.verifier_pool import RemoteVerifier, verification_priority

SIG = "theorem proofMeshCheck : True"
SOURCE = SIG + " := by trivial\n"


def insert_job(db, job_id, *, created_at, priority=0):
    with db.transaction() as conn:
        conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,created_at,priority)
                        VALUES(?,'L1','mock',?,?,?)""", (job_id, SOURCE, created_at, priority))


def claim(db, worker_id):
    return RemoteVerifier(db, "mock").claim_job(worker_id, trusted=True, backend="mock")["job"]


def test_claim_prefers_priority_then_created_at(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        now = time.time()
        insert_job(db, "low-old", created_at=now - 30, priority=10)
        insert_job(db, "high-new", created_at=now - 5, priority=80)
        insert_job(db, "mid", created_at=now - 20, priority=40)
        insert_job(db, "high-older", created_at=now - 25, priority=80)
        assert claim(db, "w1")["job_id"] == "high-older"
        assert claim(db, "w2")["job_id"] == "high-new"
        assert claim(db, "w3")["job_id"] == "mid"
        assert claim(db, "w4")["job_id"] == "low-old"


def test_unclassified_jobs_stay_fifo_and_last(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        now = time.time()
        insert_job(db, "unclassified-old", created_at=now - 40)
        insert_job(db, "unclassified-new", created_at=now - 5)
        insert_job(db, "classified", created_at=now - 1, priority=10)
        assert claim(db, "w1")["job_id"] == "classified"
        assert claim(db, "w2")["job_id"] == "unclassified-old"
        assert claim(db, "w3")["job_id"] == "unclassified-new"


def test_dispatch_records_task_priority(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "mock")
        seen = {}

        def serve():
            job = pool.claim_job("w1", trusted=True, backend="mock", wait_seconds=5)["job"]
            assert job is not None
            seen["job"] = job
            pool.complete_job(job["job_id"], "w1", job["lease_epoch"],
                              asdict(Verifier("mock").verify(SOURCE, SIG)), trusted=True)

        thread = Thread(target=serve)
        thread.start()
        with verification_priority(55):
            assert pool.verify(SOURCE, SIG).ok
        thread.join(timeout=10)
        assert not thread.is_alive()
        assert seen["job"]["priority"] == 55
        with db.transaction(write=False) as conn:
            assert conn.execute("SELECT priority FROM verification_jobs").fetchone()[0] == 55


def test_priority_scope_rejects_invalid_values():
    for value in (101, -1, True, 1.5, "5"):
        with pytest.raises(ValueError):
            with verification_priority(value):
                pass


def test_create_task_records_priority(tmp_path):
    from proofmesh.service import ProofMeshService

    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        service = ProofMeshService(db, RemoteVerifier(db, "mock", l1_timeout=8))
        # Task creation checks for an online worker before queuing its template.
        # Register first so a slow CI thread cannot turn that preflight into a
        # dispatch blocker and skip the priority-bearing verification entirely.
        service.verifier.record_heartbeat("w1", trusted=True, backend="mock")
        seen = []

        def serve():
            job = service.verifier.claim_job("w1", trusted=True, backend="mock", wait_seconds=5)["job"]
            if job is None:
                return
            seen.append(job["priority"])
            service.verifier.complete_job(
                job["job_id"], "w1", job["lease_epoch"],
                asdict(Verifier("mock").verify(job["source"], job["expected_signature"],
                                            allow_sorry=bool(job["allow_sorry"]))), trusted=True)

        thread = Thread(target=serve)
        thread.start()
        service.create_task(module_name="Conjectures.Demo.Priority", frozen_statement="True",
                            priority=77, task_id="prio")
        thread.join(timeout=15)
        assert not thread.is_alive()
        assert seen == [77]


def test_preferred_draft_outranks_task_priority(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        now = time.time()
        insert_job(db, "urgent-other", created_at=now - 5, priority=90)
        with db.transaction() as conn:
            conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,created_at,priority,
                            preferred_member_id,affinity_until,trust_tier,allow_sorry)
                            VALUES('own-draft','L1','mock',?,?,?,?,?,'DRAFT',1)""",
                         (SOURCE, now - 10, 10, "m", now + 3))
        job = RemoteVerifier(db, "mock").claim_job("w1", member_id="m", trusted=True, backend="mock")["job"]
        assert job["job_id"] == "own-draft"
        # The same queue still ranks by priority once the member preference is gone.
        job = RemoteVerifier(db, "mock").claim_job("w2", member_id="m", trusted=True, backend="mock")["job"]
        assert job["job_id"] == "urgent-other"


def insert_draft(db, job_id, member, affinity_until):
    with db.transaction() as conn:
        conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,created_at,preferred_member_id,
                        affinity_until,trust_tier) VALUES(?,'L1','mock',?,?,?,?,'DRAFT')""",
                     (job_id, SOURCE, time.time(), member, affinity_until))


def test_affinity_window_is_visible_only_to_its_member(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        now = time.time()
        insert_draft(db, "a", "m1", now + 30)
        insert_draft(db, "b", "m1", now + 30)
        pool = RemoteVerifier(db, "mock")
        assert pool.claim_job("m2-box", member_id="m2", trusted=True, backend="mock")["job"] is None
        own = pool.claim_job("m1-box", member_id="m1", trusted=True, backend="mock")["job"]
        assert own["job_id"] in ("a", "b") and own["worker_member_id"] == "m1"
        remaining = "b" if own["job_id"] == "a" else "a"
        with db.transaction() as conn:
            conn.execute("UPDATE verification_jobs SET affinity_until=? WHERE job_id=?", (now - 1, remaining))
        other = pool.claim_job("m2-box", member_id="m2", trusted=True, backend="mock")["job"]
        assert other["job_id"] == remaining and other["worker_member_id"] == "m2"


def test_pre_upgrade_queued_job_survives_column_migration(tmp_path):
    import sqlite3

    path = tmp_path / "board.db"
    board = ProofMeshDB(path)
    board.close()
    with closing(sqlite3.connect(path)) as conn:
        for index in ("vjobs_claim", "vjobs_class"):
            conn.execute(f"DROP INDEX IF EXISTS {index}")
        for column in ("priority", "job_class", "blocked_on", "required_replicas", "replicas",
                       "replica_members", "first_claimed_at"):
            conn.execute(f"ALTER TABLE verification_jobs DROP COLUMN {column}")
        conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,created_at)
                        VALUES('legacy','L1','mock',?,?)""", (SOURCE, time.time()))
        conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,created_at)
                        VALUES('legacy-l2','L2','mock',?,?)""", (SOURCE, time.time()))
        conn.commit()
    with closing(ProofMeshDB(path)) as db:
        with db.transaction(write=False) as conn:
            assert conn.execute("SELECT job_class FROM verification_jobs WHERE job_id='legacy-l2'").fetchone()[0] == 'LONG'
        job = RemoteVerifier(db, "mock").claim_job("w1", trusted=True, backend="mock")["job"]
        assert job["job_id"] == "legacy"
        assert job["priority"] == 0 and job["job_class"] == "SHORT" and job["required_replicas"] == 1
