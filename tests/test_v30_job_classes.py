"""Cost-class lanes let long merged-file checks run without starving short draft checks."""

import time
from contextlib import closing
from dataclasses import asdict

import pytest

from proofmesh.db import ProofMeshDB
from proofmesh.verifier import Verifier
from proofmesh.verifier_pool import JOB_CLASSES, RemoteVerifier, job_class_for

SOURCE = "theorem proofMeshCheck : True := by trivial\n"
SIG = "theorem proofMeshCheck : True"


def insert_job(db, job_id, *, job_class="SHORT", created_at=None):
    with db.transaction() as conn:
        conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,created_at,job_class)
                        VALUES(?,'L1','mock',?,?,?)""",
                     (job_id, SOURCE, time.time() if created_at is None else created_at, job_class))


def claim(pool, worker_id, classes):
    return pool.claim_job(worker_id, trusted=True, backend="mock", classes=classes)["job"]


def test_job_class_for_keeps_merged_preflight_in_long_lane():
    assert job_class_for("L1") == "SHORT"
    assert job_class_for("AXIOMS") == "SHORT"
    assert job_class_for("L2") == "LONG"
    assert set(JOB_CLASSES) == {"SHORT", "LONG"}


def test_claim_filters_by_cost_class(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "mock")
        for index in range(2):
            insert_job(db, f"long-{index}", job_class="LONG")
            insert_job(db, f"short-{index}", job_class="SHORT")
        short = [claim(pool, f"w{index}", ("SHORT",))["job_id"] for index in range(2)]
        long = [claim(pool, f"l{index}", ("LONG",))["job_id"] for index in range(2)]
        assert short == ["short-0", "short-1"]
        assert long == ["long-0", "long-1"]


def test_worker_declared_classes_limit_claims(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "mock")
        pool.record_heartbeat("short-only", trusted=True, backend="mock", max_concurrency=2,
                              capabilities={"classes": ["SHORT"]})
        insert_job(db, "long", job_class="LONG")
        insert_job(db, "short", job_class="SHORT")
        job = claim(pool, "short-only", ("SHORT", "LONG"))
        assert job["job_id"] == "short"
        assert claim(pool, "short-only", ("SHORT", "LONG")) is None


def test_reserve_short_slot_caps_long_claims(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "mock")
        pool.record_heartbeat("mixed", trusted=True, backend="mock", max_concurrency=2,
                              capabilities={"classes": ["SHORT", "LONG"], "reserve_short_slot": True})
        insert_job(db, "long-1", job_class="LONG")
        insert_job(db, "long-2", job_class="LONG")
        insert_job(db, "short-1", job_class="SHORT")
        first = claim(pool, "mixed", ("LONG",))
        assert first["job_id"] == "long-1"
        # One slot is reserved, so a second LONG job must wait while a SHORT job may still run.
        assert claim(pool, "mixed", ("LONG",)) is None
        short = claim(pool, "mixed", ("SHORT",))
        assert short["job_id"] == "short-1"
        result = asdict(Verifier("mock").verify(SOURCE, SIG))
        pool.complete_job(first["job_id"], "mixed", first["lease_epoch"], result, trusted=True)
        # The reserved slot is still held by the short check.
        assert claim(pool, "mixed", ("LONG",)) is None
        pool.complete_job(short["job_id"], "mixed", short["lease_epoch"], result, trusted=True)
        assert claim(pool, "mixed", ("LONG",))["job_id"] == "long-2"


def test_worker_without_reservation_can_fill_all_slots(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "mock")
        pool.record_heartbeat("plain", trusted=True, backend="mock", max_concurrency=2)
        insert_job(db, "long-1", job_class="LONG")
        insert_job(db, "long-2", job_class="LONG")
        assert claim(pool, "plain", ("LONG",))["job_id"] == "long-1"
        assert claim(pool, "plain", ("LONG",))["job_id"] == "long-2"


def test_invalid_classes_are_rejected(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "mock")
        for value in ((), ("FAST",), "SHORT", ["short"]):
            with pytest.raises(ValueError):
                pool.claim_job("w", trusted=True, backend="mock", classes=value)
        with pytest.raises(ValueError):
            pool.record_heartbeat("w", trusted=True, backend="mock", capabilities={"classes": ["FAST"]})
        with pytest.raises(ValueError):
            pool.record_heartbeat("w", trusted=True, backend="mock", capabilities={"reserve_short_slot": "yes"})


def test_threshold_boundaries_and_short_wait_under_long_backlog(tmp_path):
    assert job_class_for('L1', 'α', long_source_bytes=2) == 'LONG'
    assert job_class_for('L1', 'α', long_source_bytes=3) == 'SHORT'
    assert job_class_for('AXIOMS', imports=('Lib.A', 'Lib.B'), long_import_count=2) == 'LONG'
    with closing(ProofMeshDB(tmp_path / 'board.db')) as db:
        pool = RemoteVerifier(db, 'mock')
        capabilities = {'reserve_short_slot': True}
        pool.record_heartbeat('mixed', trusted=True, backend='mock', max_concurrency=2, capabilities=capabilities)
        for n in range(24):
            insert_job(db, f'long-{n}', job_class='LONG', created_at=time.time()-60)
        first = claim(pool, 'mixed', ('LONG',))
        assert first['job_id'] == 'long-0'
        pool.record_heartbeat('mixed', trusted=True, backend='mock', max_concurrency=2, capabilities=capabilities)
        result = asdict(Verifier('mock').verify(SOURCE, SIG))
        for n in range(24):
            insert_job(db, f'short-{n}')
            job = claim(pool, 'mixed', JOB_CLASSES)
            assert job['job_id'] == f'short-{n}'
            pool.complete_job(job['job_id'], 'mixed', job['lease_epoch'], result, trusted=True)
        metrics = pool.pool_status()['queue_metrics']['by_class']
        assert metrics['SHORT']['p95_wait_seconds'] < 2
        assert metrics['LONG']['samples'] == 1
