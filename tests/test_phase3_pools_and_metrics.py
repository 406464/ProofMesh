"""Memory-tier queue claims, bounded OOM escalation, backend seams and metrics."""

import json
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from dataclasses import asdict
from urllib.error import HTTPError
from urllib.request import Request, urlopen

import pytest

from proofmesh import metrics
from proofmesh.db import ProofMeshDB
from proofmesh.queue_backend import ConditionQueueNotifier, SqliteQueueStore
from proofmesh.server import ProofMeshHTTPServer
from proofmesh.service import ProofMeshService
from proofmesh.verifier import Verifier, VerifyResult
from proofmesh.verifier_pool import (RemoteVerifier, confirmed_oom, default_memory_tier,
                                     verification_memory_tier)

SOURCE = "theorem proofMeshCheck : True := by trivial\n"
SIGNATURE = "theorem proofMeshCheck : True"
SUCCESS = VerifyResult(True, True, [], "", "", 4, None, "mock", True)
OOM = VerifyResult(False, True, ["compiler cgroup reported an OOM kill"],
                   "compiler cgroup reported an OOM kill", "", 4, None, "mock", False,
                   resource_limits={"compile_cgroup_oom_kill": 1})


@pytest.fixture
def db(tmp_path):
    with closing(ProofMeshDB(tmp_path / "phase3.db")) as board:
        yield board


def ready(pool, worker="worker", tier="8g", *, paused=False):
    pool.record_heartbeat(worker, trusted=True, backend="mock", memory_tier=tier, max_concurrency=4,
                          available_memory_bytes=int(tier[:-1]) * 1024**3,
                          capabilities={"kinds": ["L1", "AXIOMS"],
                                        "memory_pressure": {"paused": paused}})


def queued(db, job_id="job", *, tier="8g", attempts=5):
    with db.transaction() as conn:
        conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,expected_signature,
            required_profile,created_at,max_attempts,memory_tier,cache_options,source_sha256)
            VALUES(?,'L1','mock',?,?,'basic',?,?,?,?,?)""",
                     (job_id, SOURCE, SIGNATURE, time.time(), attempts, tier, "{}", "a" * 64))


def claim(pool, worker="worker"):
    result = pool.claim_job(worker, trusted=True, backend="mock")
    assert result["job"], result
    return result["job"]


def complete_oom(pool, db, job):
    pool.complete_job(job["job_id"], job["worker_id"], job["lease_epoch"], asdict(OOM), trusted=True)
    with db.transaction(write=False) as conn:
        return dict(conn.execute("SELECT status,memory_tier,attempts,max_attempts FROM verification_jobs WHERE job_id=?",
                                 (job["job_id"],)).fetchone())


def test_memory_tier_defaults_and_oom_evidence():
    assert default_memory_tier("basic") == "8g"
    assert default_memory_tier("heavy") == "16g"
    assert confirmed_oom(OOM)
    assert not confirmed_oom(VerifyResult.failure("mock", "exceeded its sandbox time budget"))
    assert metrics.escape_label('a"b\\c\nd') == 'a\\"b\\\\c\\nd'


def test_memory_tiers_claim_downward_only(db):
    pool = RemoteVerifier(db, "mock")
    for index, tier in enumerate(("8g", "16g", "32g")):
        ready(pool, "w-" + tier, tier)
        queued(db, "job-" + tier, tier=tier)
    assert claim(pool, "w-8g")["memory_tier"] == "8g"
    assert pool.claim_job("w-8g", trusted=True, backend="mock")["job"] is None
    assert claim(pool, "w-16g")["memory_tier"] == "16g"
    assert claim(pool, "w-32g")["memory_tier"] == "32g"
    queued(db, "low", tier="8g")
    assert claim(pool, "w-32g")["memory_tier"] == "8g"
    with db.transaction(write=False) as conn:
        assert pool.has_online_coverage(conn, kind="L1", baseline_id=None, profile="basic", modules=[],
                                        memory_tier="32g")
        assert pool.has_online_coverage(conn, kind="L1", baseline_id=None, profile="basic", modules=[])
    with pytest.raises(ValueError):
        pool.record_heartbeat("bad", trusted=True, backend="mock", memory_tier="64g")


def test_default_tiers_follow_profile(db):
    pool = RemoteVerifier(db, "mock")
    ready(pool)
    with ThreadPoolExecutor(2) as clients:
        with verification_memory_tier(None):
            pending = [clients.submit(pool.verify, SOURCE, SIGNATURE) for _ in range(2)]
            with db.verification_changed:
                assert db.verification_changed.wait_for(lambda: db.conn.execute(
                    "SELECT count(*) FROM verification_jobs").fetchone()[0] == 2, 2)
                for _ in range(2):
                    job = claim(pool)
                    pool.complete_job(job["job_id"], "worker", job["lease_epoch"], asdict(SUCCESS), trusted=True)
        assert all(future.result(2).ok for future in pending)
    ready(pool, tier="32g")
    def explicit_tier():
        with verification_memory_tier("32g"):
            return pool.verify(SOURCE.replace("proofMeshCheck", "proofMeshOther"),
                               SIGNATURE.replace("proofMeshCheck", "proofMeshOther"))
    with ThreadPoolExecutor(1) as clients:
        pending = clients.submit(explicit_tier)
        with db.verification_changed:
            assert db.verification_changed.wait_for(lambda: db.conn.execute(
                "SELECT count(*) FROM verification_jobs").fetchone()[0] == 3, 2)
            job = claim(pool)
            assert job["memory_tier"] == "32g"
            pool.complete_job(job["job_id"], "worker", job["lease_epoch"], asdict(SUCCESS), trusted=True)
        assert pending.result(2).ok
    with db.transaction(write=False) as conn:
        assert {row[0] for row in conn.execute("SELECT memory_tier FROM verification_jobs")} == {"8g", "32g"}


def test_oom_escalates_one_step_then_stops_at_max_tier(db):
    pool = RemoteVerifier(db, "mock")
    ready(pool, tier="32g")
    queued(db)
    first = claim(pool)
    assert complete_oom(pool, db, first) == dict(status="QUEUED", memory_tier="16g", attempts=1, max_attempts=5)
    second = claim(pool)
    assert second["memory_tier"] == "16g"
    assert complete_oom(pool, db, second) == dict(status="QUEUED", memory_tier="32g", attempts=2, max_attempts=5)
    for attempt in (3, 4, 5):
        current = claim(pool)
        assert current["memory_tier"] == "32g"
        row = complete_oom(pool, db, current)
        assert row["memory_tier"] == "32g" and row["attempts"] == attempt
        if attempt < 5:
            assert row["status"] == "QUEUED"
    assert row["status"] == "FAILED"


def test_oom_escalation_obeys_retry_budget_and_coverage(db):
    pool = RemoteVerifier(db, "mock")
    ready(pool, tier="32g")
    queued(db, "budget", attempts=1)
    assert complete_oom(pool, db, claim(pool))["status"] == "FAILED"
    with db.transaction() as conn:
        conn.execute("DELETE FROM verifier_workers WHERE worker_id='worker'")
    ready(pool, "small", "8g")
    queued(db, "coverage")
    row = complete_oom(pool, db, claim(pool, "small"))
    assert row["status"] == "FAILED" and row["memory_tier"] == "8g"
    with db.transaction(write=False) as conn:
        diagnostic = conn.execute("SELECT result_json FROM verification_jobs WHERE job_id='coverage'").fetchone()[0]
    assert "RESOURCE_LIMIT" in diagnostic and "no online trusted coverage" in diagnostic


def test_sqlite_store_concurrent_claims_and_restart_recovery(tmp_path):
    path = tmp_path / "queue.db"
    store = SqliteQueueStore()
    with closing(ProofMeshDB(path)) as db:
        with db.transaction() as conn:
            for index in range(12):
                store.enqueue(conn, dict(job_id=f"job-{index}", kind="L1", backend="mock", source="",
                                         created_at=time.time(), memory_tier="8g"))
        barrier = threading.Barrier(6)
        claimed = []
        def consume():
            barrier.wait()
            while True:
                with db.transaction() as conn:
                    row = store.claim_next(conn, "SELECT job_id FROM verification_jobs WHERE status='QUEUED' ORDER BY rowid", (),
                        "UPDATE verification_jobs SET status='CLAIMED',worker_id=?,attempts=attempts+1,lease_expires_at=? WHERE job_id=? AND status='QUEUED' RETURNING job_id", ("tester", time.time() - 1))
                if row is None:
                    return None
                claimed.append(row[0])
        with ThreadPoolExecutor(6) as clients:
            list(clients.map(lambda _: consume(), range(6)))
        assert len(claimed) == len(set(claimed)) == 12
        notifier = ConditionQueueNotifier(db.verification_changed)
        with db.transaction() as conn:
            job = store.claim_next(conn, "SELECT job_id FROM verification_jobs WHERE status='QUEUED'", (),
                "UPDATE verification_jobs SET status='CLAIMED' WHERE job_id=? AND status='QUEUED' RETURNING job_id", ())
            assert job is None
            conn.execute("UPDATE verification_jobs SET lease_expires_at=? WHERE job_id=?", (time.time() + 60, claimed[0]))
            assert store.renew_lease(conn, claimed[0], 0, "tester", time.time() + 120) is True
            assert store.renew_lease(conn, claimed[0], 0, "other", time.time() + 120) is False
            assert store.renew_lease(conn, claimed[0], 1, "tester", time.time() + 120) is False
            assert len(store.reap_expired(conn, time.time() + 1)) == 11
        started = threading.Event()
        original_wait = notifier.wait
        def waiting(timeout):
            started.set()
            return original_wait(timeout)
        notifier.wait = waiting
        with ThreadPoolExecutor(1) as clients:
            future = clients.submit(notifier.wait, 2)
            assert started.wait(1)
            notifier.notify("verification")
            assert future.result(1)
    # Reopening preserves queued work and expires stale claims without losing the queue.
    with closing(ProofMeshDB(path)) as reopened:
        reopened.reclaim_expired_verification_jobs()
        with reopened.transaction(write=False) as conn:
            assert conn.execute("SELECT count(*) FROM verification_jobs WHERE status='QUEUED'").fetchone()[0] == 11


def test_injected_backend_and_notifier_are_used(db):
    class SpyStore(SqliteQueueStore):
        def __init__(self):
            self.claims = 0
        def claim_next(self, *args):
            self.claims += 1
            return super().claim_next(*args)
    store = SpyStore()
    notifier = ConditionQueueNotifier(threading.Condition())
    pool = RemoteVerifier(db, "mock", queue_store=store, queue_notifier=notifier)
    ready(pool)
    with ThreadPoolExecutor(1) as clients:
        pending = clients.submit(pool.verify, SOURCE, SIGNATURE)
        deadline = time.monotonic() + 2
        while True:
            with db.transaction(write=False) as conn:
                if conn.execute("SELECT count(*) FROM verification_jobs").fetchone()[0] == 1:
                    break
            assert time.monotonic() < deadline
            time.sleep(0.01)
        job = claim(pool)
        pool.complete_job(job["job_id"], "worker", job["lease_epoch"], asdict(SUCCESS), trusted=True)
        assert pending.result(2).ok
    assert store.claims == 1
    pool.record_heartbeat("worker", trusted=True, backend="mock", max_concurrency=4,
                          capabilities={"kinds": ["L1", "AXIOMS"], "build": True})
    started = time.monotonic()
    assert pool.claim_module_build("worker", backend="mock", trusted=True, wait_seconds=0.05) == {"build": None}
    assert time.monotonic() - started < 1


def test_metrics_endpoint_real_counts_and_access(db, tmp_path):
    pool = RemoteVerifier(db, "mock")
    ready(pool, paused=True)
    with db.transaction() as conn:
        conn.execute("UPDATE verifier_workers SET memory_tier='32g' WHERE worker_id='worker'")
    ready(pool, paused=False)
    with ThreadPoolExecutor(1) as clients:
        pending = clients.submit(pool.verify, SOURCE, SIGNATURE)
        with db.verification_changed:
            assert db.verification_changed.wait_for(lambda: db.conn.execute(
                "SELECT count(*) FROM verification_jobs").fetchone()[0] == 1, 2)
            job = claim(pool)
            pool.complete_job(job["job_id"], "worker", job["lease_epoch"], asdict(SUCCESS), trusted=True)
        assert pending.result(2).ok
    assert pool.verify(SOURCE, SIGNATURE).cache_hit
    with db.transaction() as conn:
        metrics.increment(conn, "proofmesh_shared_sampling_total", 2)
        metrics.increment(conn, "proofmesh_circuit_breaker_trips_total")
        metrics.increment(conn, "proofmesh_verification_errors_total", error_code="RESOURCE_LIMIT")
    service = ProofMeshService(db, pool)
    with ProofMeshHTTPServer(("127.0.0.1", 0), service,
                             tokens={"owner": {"role": "prover", "member_id": "alice"},
                                     "admin": {"role": "admin", "member_id": "ops"},
                                     "verifier": {"role": "verifier", "member_id": "bot", "roles": ["verifier"]}}) as server:
        thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02})
        thread.start()
        base = f"http://127.0.0.1:{server.server_port}"
        def get(token=None):
            headers = {"Authorization": "Bearer " + token} if token else {}
            try:
                return urlopen(Request(base + "/metrics", headers=headers), timeout=3)
            except HTTPError as exc:
                return exc
        try:
            with get("admin") as reply:
                body = reply.read().decode()
                assert reply.status == 200
                assert reply.headers["Content-Type"].startswith("text/plain; version=0.0.4")
            assert "# HELP proofmesh_verification_jobs" in body and "# TYPE proofmesh_verification_jobs gauge" in body
            assert 'proofmesh_verification_jobs{memory_tier="8g",status="DONE"} 1' in body
            assert 'proofmesh_verification_cache_total{outcome="hit"} 1' in body
            assert 'proofmesh_verification_cache_total{outcome="miss"} 1' in body
            assert 'proofmesh_verification_errors_total{error_code="RESOURCE_LIMIT"} 1' in body
            assert "proofmesh_worker_memory_backoff_total 1" in body
            assert "proofmesh_shared_sampling_total 2" in body
            assert "proofmesh_circuit_breaker_trips_total 1" in body
            assert "proofmesh_verification_wait_seconds_sum" in body
            assert "proofmesh_verification_wait_seconds_count 1" in body
            with get() as denied:
                assert denied.code == 401
            with get("owner") as denied:
                assert denied.code == 403
            with get("verifier") as denied:
                assert denied.code == 403  # Verifier tokens remain limited to worker endpoints.
            with get("admin") as reply:
                assert reply.status == 200
        finally:
            server.shutdown()
            thread.join()
