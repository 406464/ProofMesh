"""Queue wait metrics and lease-expiry cooldown for verifier workers."""

import time
from contextlib import closing
from dataclasses import asdict

from proofmesh.db import ProofMeshDB
from proofmesh.verifier import VerifyResult
from proofmesh.verifier_pool import RemoteVerifier

SOURCE = "theorem proofMeshCheck : True := by trivial\n"
SIG = "theorem proofMeshCheck : True"


def insert_job(db, job_id, created_at):
    with db.transaction() as conn:
        conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,created_at)
                        VALUES(?,'L1','mock',?,?)""", (job_id, SOURCE, created_at))


def test_first_claim_records_queue_wait(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "mock")
        now = time.time()
        insert_job(db, "old", now - 30)
        job = pool.claim_job("w1", trusted=True, backend="mock")["job"]
        assert job["job_id"] == "old"
        insert_job(db, "waiting", now - 45)
        with db.transaction(write=False) as conn:
            first = conn.execute("SELECT first_claimed_at FROM verification_jobs WHERE job_id='old'").fetchone()[0]
        assert first is not None and first - (now - 30) >= 29
        status = pool.pool_status()
        assert status["queue_wait_ms"]["p50"] >= 29000
        assert status["queue_wait_ms"]["max"] >= 29000
        assert status["queued"]["count"] == 1
        assert status["queued"]["max_wait_ms"] >= 44000


def test_worker_is_cooled_after_repeated_lease_losses(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "mock", job_lease_ttl=1)
        pool.record_heartbeat("flaky", trusted=True, backend="mock", max_concurrency=2)
        insert_job(db, "lossy", time.time())
        first = pool.claim_job("flaky", trusted=True, backend="mock")["job"]
        assert first["job_id"] == "lossy"
        db.reclaim_expired_verification_jobs(time.time() + 5, cooldown_seconds=60)  # first lease loss: retried, no cooldown yet
        second = pool.claim_job("flaky", trusted=True, backend="mock")["job"]
        assert second is not None
        db.reclaim_expired_verification_jobs(time.time() + 10, cooldown_seconds=60)  # second loss: cooldown
        with db.transaction(write=False) as conn:
            row = conn.execute("SELECT expired_leases,cooldown_until FROM verifier_workers WHERE worker_id='flaky'").fetchone()
        assert row["expired_leases"] >= 2 and row["cooldown_until"] > time.time()
        assert pool.claim_job("flaky", trusted=True, backend="mock")["job"] is None


def test_false_verdict_does_not_cool_a_healthy_worker(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "mock")
        pool.record_heartbeat("honest", trusted=True, backend="mock", max_concurrency=2)
        insert_job(db, "bad-proof", time.time())
        job = pool.claim_job("honest", trusted=True, backend="mock")["job"]
        rejected = asdict(VerifyResult(False, True, ["does not typecheck"], "nope", "Lean rejected", 4, None, "mock", True))
        pool.complete_job(job["job_id"], "honest", job["lease_epoch"], rejected, trusted=True)
        with db.transaction(write=False) as conn:
            row = conn.execute("SELECT jobs_failed,expired_leases,cooldown_until FROM verifier_workers WHERE worker_id='honest'").fetchone()
        assert row["jobs_failed"] == 1 and row["expired_leases"] == 0 and row["cooldown_until"] is None
        insert_job(db, "next", time.time())
        assert pool.claim_job("honest", trusted=True, backend="mock")["job"]["job_id"] == "next"


def test_same_sweep_attributes_each_loss_and_retry_to_its_worker(tmp_path):
    from proofmesh.service import ProofMeshService

    with closing(ProofMeshDB(tmp_path / 'board.db')) as db:
        pool = RemoteVerifier(db, 'mock', job_lease_ttl=1, lease_cooldown_seconds=60)
        pool.record_heartbeat('a', member_id='alice', trusted=True, backend='mock', max_concurrency=2)
        for name in ('one', 'two'):
            insert_job(db, name, time.time() - 4)
            assert pool.claim_job('a', member_id='alice', trusted=True, backend='mock')['job']['job_id'] == name
        db.reclaim_expired_verification_jobs(time.time() + 2)
        assert pool.claim_job('a', member_id='alice', trusted=True, backend='mock')['job'] is None
        assert pool.claim_job('b', member_id='bob', trusted=True, backend='mock')['job']
        live = ProofMeshService(db, pool).get_cluster_live(public=True)['online']['verifiers']
        metrics = live['queue_metrics']
        assert metrics['by_class']['SHORT']['samples'] == 3
        assert metrics['by_member']['alice']['expired_rate'] == 1
        assert metrics['by_worker']['a']['p50_wait_seconds'] >= 4
        assert metrics['by_member']['bob']['retry_rate'] == 1
        assert 'build_details' not in live

def test_worker_attempt_duration_excludes_time_before_final_claim(tmp_path):
    with closing(ProofMeshDB(tmp_path / "timing.db")) as db:
        pool = RemoteVerifier(db, "mock")
        insert_job(db, "timed", 10)
        with db.transaction() as conn:
            conn.execute("UPDATE verification_jobs SET status='DONE',first_claimed_at=40,started_at=50,completed_at=52")
        metrics = pool.pool_status()
        assert metrics["queue_wait_ms"]["p50"] == 30000
        assert metrics["worker_attempt_ms"] == {"samples": 1, "p50": 2000, "p95": 2000}


def test_clock_rollback_excluded_from_live_metrics(tmp_path):
    from proofmesh.service import ProofMeshService

    with closing(ProofMeshDB(tmp_path / "metrics.db")) as db:
        pool = RemoteVerifier(db, "mock")
        insert_job(db, "rollback", 100)
        with db.transaction() as conn:
            conn.execute("UPDATE verification_jobs SET status='DONE',first_claimed_at=90,started_at=91,completed_at=87")
        live = ProofMeshService(db, pool).get_cluster_live()["online"]["verifiers"]
        assert live["worker_attempt_ms"] == {"samples": 0, "p50": None, "p95": None}
        assert live["queue_wait_ms"]["p50"] is None
