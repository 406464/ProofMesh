"""A check whose imports no online verifier provides queues a module build and resumes afterwards."""

import time
from contextlib import closing
from dataclasses import asdict
from threading import Thread

import pytest

from proofmesh.db import ProofMeshDB
from proofmesh.verifier import VerifyResult
from proofmesh.verifier_pool import RemoteVerifier, module_build_key

SOURCE = "import Lib.Example\ntheorem proofMeshCheck : True := by trivial\n"
SIG = "theorem proofMeshCheck : True"
TARGET = "Conjectures.Demo.Build"


def lean_result(ok=True):
    fact = "Lean compiled the frozen theorem" if ok else "Lean rejected the generated source"
    return asdict(VerifyResult(ok, True, [] if ok else ["compile failed"], "", fact, 3, None, "lean", True))


def test_missing_module_queues_one_build_and_reuses_the_queued_check(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "lean", l1_timeout=1)
        pool.record_heartbeat("w1", trusted=True, backend="lean", worker_version="2.12.0",
                              capabilities={"modules": []})
        pool.record_heartbeat("builder", trusted=True, backend="lean", worker_version="2.12.0",
                              max_concurrency=2, capabilities={"modules": [], "build": True})
        first = pool.verify(SOURCE, SIG, target_module=TARGET, allowed_imports={"Lib.Example"})
        assert not first.ok and "queued for module build" in first.errors[0]
        # An identical retry shares the queued check instead of stacking a second one.
        again = pool.verify(SOURCE, SIG, target_module=TARGET, allowed_imports={"Lib.Example"})
        assert not again.ok
        with db.transaction(write=False) as conn:
            builds = [dict(row) for row in conn.execute("SELECT * FROM module_build_jobs")]
            jobs = [dict(row) for row in conn.execute("SELECT job_id FROM verification_jobs")]
        assert [(row["module"], row["status"]) for row in builds] == [("Lib.Example", "QUEUED")]
        assert len(jobs) == 1


def test_build_claim_complete_then_the_queued_check_runs(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "lean", l1_timeout=6)
        pool.record_heartbeat("w1", trusted=True, backend="lean", worker_version="2.12.0",
                              capabilities={"modules": []})
        pool.record_heartbeat("builder", trusted=True, backend="lean", worker_version="2.12.0",
                              max_concurrency=2, capabilities={"modules": [], "build": True})
        blocked = pool.verify(SOURCE, SIG, target_module=TARGET, allowed_imports={"Lib.Example"})
        assert not blocked.ok
        pool.record_heartbeat("builder", trusted=True, backend="lean", worker_version="2.12.0",
                              max_concurrency=2, capabilities={"modules": [], "build": True})
        build = pool.claim_module_build("builder", backend="lean", trusted=True)["build"]
        assert build["module"] == "Lib.Example" and build["lease_ttl"] > 0
        pool.complete_module_build(build["build_key"], worker_id="builder",
                                   lease_epoch=build["lease_epoch"], ok=True, trusted=True)
        with db.transaction(write=False) as conn:
            assert conn.execute("SELECT status FROM module_build_jobs").fetchone()[0] == "DONE"
        pool.record_heartbeat("runner", trusted=True, backend="lean", worker_version="2.12.0",
                              max_concurrency=2, capabilities={"modules": ["Lib.Example"]})
        outcome = {}

        def check():
            outcome["result"] = pool.verify(SOURCE, SIG, target_module=TARGET, allowed_imports={"Lib.Example"})

        thread = Thread(target=check)
        thread.start()
        job = None
        for _ in range(200):
            job = pool.claim_job("runner", trusted=True, backend="lean", kinds=("L1",))["job"]
            if job is not None:
                break
            time.sleep(0.02)
        assert job is not None
        pool.complete_job(job["job_id"], "runner", job["lease_epoch"], lean_result(), trusted=True)
        thread.join(timeout=10)
        assert not thread.is_alive()
        assert outcome["result"].ok


def test_failed_build_does_not_block_unrelated_checks(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "lean", l1_timeout=1)
        pool.record_heartbeat("w1", trusted=True, backend="lean", worker_version="2.12.0",
                              capabilities={"modules": []})
        pool.record_heartbeat("builder", trusted=True, backend="lean", worker_version="2.12.0",
                              max_concurrency=2, capabilities={"modules": [], "build": True})
        assert not pool.verify(SOURCE, SIG, target_module=TARGET, allowed_imports={"Lib.Example"}).ok
        pool.record_heartbeat("builder", trusted=True, backend="lean", worker_version="2.12.0",
                              capabilities={"modules": [], "build": True})
        build = pool.claim_module_build("builder", backend="lean", trusted=True)["build"]
        pool.complete_module_build(build["build_key"], worker_id="builder",
                                   lease_epoch=build["lease_epoch"], ok=False, diagnostic="no such module", trusted=True)
        with db.transaction(write=False) as conn:
            assert conn.execute("SELECT status FROM module_build_jobs").fetchone()[0] == "FAILED"
            conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,created_at)
                            VALUES('plain','L1','lean',?,?)""", ("theorem plain : True := by trivial\n", time.time()))
        job = pool.claim_job("builder", trusted=True, backend="lean", kinds=("L1",))["job"]
        assert job["job_id"] == "plain"


def test_build_key_is_stable_per_backend_and_module():
    assert module_build_key("lean", "Lib.Example") == module_build_key("lean", "Lib.Example")
    assert module_build_key("lean", "Lib.Example") != module_build_key("lean", "Lib.Other")
    assert module_build_key("lean", "Lib.Example") != module_build_key("mock", "Lib.Example")


def test_build_capability_is_required(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "lean")
        pool.record_heartbeat("plain", trusted=True, backend="lean", worker_version="2.12.0",
                              capabilities={"modules": []})
        with pytest.raises(ValueError):
            pool.claim_module_build("plain", backend="lean", trusted=True)


def test_worker_claims_and_completes_a_module_build(monkeypatch):
    from proofmesh.worker import VerifierWorker

    worker = VerifierWorker("http://127.0.0.1:1", backend="mock")
    worker.build_enabled = True
    calls = []

    def fake_post(path, payload=None, timeout=10):
        calls.append((path, payload))
        if path == "builds/claim":
            return {"build": {"build_key": "ab" * 16, "module": "Lib.Example", "lease_epoch": 1, "lease_ttl": 60}}
        if path.endswith("/complete"):
            return {"ok": True}
        return {"job": None}

    heartbeats = []
    monkeypatch.setattr(worker, "_post", fake_post)
    monkeypatch.setattr(worker, "_heartbeat", lambda: heartbeats.append(True))
    monkeypatch.setattr(worker.verifier, "build_module", lambda module: (True, ""))
    assert worker._claim_and_execute(0) is True
    assert calls[0][0] == "builds/claim"
    assert calls[-1][0] == "builds/" + "ab" * 16 + "/complete"
    assert calls[-1][1]["ok"] is True
    assert heartbeats == [True]
