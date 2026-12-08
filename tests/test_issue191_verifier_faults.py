"""Execution fault classification and shared-worker capability admission for issue #191."""

import json
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from dataclasses import asdict

import pytest

from proofmesh.db import ProofMeshDB
from proofmesh.service import ProofMeshService
from proofmesh.verifier import Verifier, VerifyResult, apply_execution_class
from proofmesh.verifier_pool import RemoteVerifier


SOURCE = "theorem proofMeshCheck : True := by trivial\n"
SIGNATURE = "theorem proofMeshCheck : True"


@pytest.fixture
def db(tmp_path):
    with closing(ProofMeshDB(tmp_path / "board.db")) as board:
        yield board


@pytest.mark.parametrize(
    ("message", "expected"),
    [
        ("/proof.lean:1:0: error: type mismatch", "LEAN_DIAG"),
        ("/proof.lean:1:0: error: unknown identifier 'room'", "LEAN_DIAG"),
        ("compiler process killed by sandbox OOM or SIGKILL (exit 137)", "RESOURCE_LIMIT"),
        ("docker: Error response from daemon: No such image: proofmesh-verifier:4.36.0-full", "ENV_FAULT"),
        ("verifier dependency missing: error: unknown module prefix 'Mathlib'", "ENV_FAULT"),
        ("docker: Cannot connect to the Docker daemon", "ENV_FAULT"),
        ("[Errno 28] No space left on device: '/tmp/tmpey4fi0bu'", "ENV_FAULT"),
        (
            "verifier dependency missing: /proof.lean:1:0: error: unknown module prefix 'Batteries'\n"
            "No directory 'Batteries' or file 'Batteries.olean' in the search path entries:\n"
            "/project/.lake/packages/batteries/.lake/build/lib/lean",
            "ENV_FAULT",
        ),
        ("remote verification timed out (no verifier completed job in time)", "TRANSPORT"),
    ],
)
def test_execution_classifier_distinguishes_fault_axes(message, expected):
    result = VerifyResult.failure("lean", message)
    result.compiler_checked = expected == "LEAN_DIAG"
    apply_execution_class(result)

    assert result.execution_class == expected
    assert result.retryable is (expected != "LEAN_DIAG")
    assert result.counts_toward_job_outcome is (expected == "LEAN_DIAG")
    assert result.suggested_action


def test_environment_failure_is_partitioned_from_jobs_failed(db):
    pool = RemoteVerifier(db, "mock")
    pool.record_heartbeat("worker", trusted=True, backend="mock")
    with db.transaction() as conn:
        conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,expected_signature,created_at,max_attempts)
            VALUES('env-fault','L1','mock',?,?,?,1)""", (SOURCE, SIGNATURE, time.time()))
    job = pool.claim_job("worker", trusted=True, backend="mock")["job"]
    result = VerifyResult.failure("mock", "[Errno 28] No space left on device: '/tmp/proofmesh'")

    pool.complete_job(job["job_id"], "worker", job["lease_epoch"], asdict(result), trusted=True)
    assert pool.complete_job(job["job_id"], "worker", job["lease_epoch"], asdict(result), trusted=True) == {"ok": True}

    with db.transaction(write=False) as conn:
        stored = conn.execute("""SELECT status,execution_class,result_json,attempt_class_history
            FROM verification_jobs WHERE job_id='env-fault'""").fetchone()
        worker = conn.execute("""SELECT jobs_failed,jobs_failed_env,jobs_failed_resource,jobs_failed_transport
            FROM verifier_workers WHERE worker_id='worker'""").fetchone()
        attempt = conn.execute("""SELECT execution_class,retryable,counts_toward_job_outcome
            FROM verification_attempts WHERE job_id='env-fault'""").fetchone()
    payload = json.loads(stored["result_json"])
    history = json.loads(stored["attempt_class_history"])
    status = pool.pool_status()

    assert stored["status"] == "QUEUED"
    assert stored["execution_class"] == payload["execution_class"] == "ENV_FAULT"
    assert payload["retryable"] is True and payload["counts_toward_job_outcome"] is False
    assert history[-1]["worker_id"] == "worker" and history[-1]["execution_class"] == "ENV_FAULT"
    assert tuple(attempt) == ("ENV_FAULT", 1, 0)
    assert tuple(worker) == (0, 1, 0, 0)
    assert status["jobs"]["FAILED"] == status["jobs"]["FAILED_ENV"] == 0
    assert status["jobs"]["QUEUED"] == 1
    assert status["attempt_classes"] == {"ENV_FAULT": 1}


def test_contributor_receipt_includes_retry_guidance(db):
    pool = RemoteVerifier(db, "mock", l1_timeout=1)
    pool.record_heartbeat("worker", trusted=True, backend="mock")
    service = ProofMeshService(db, Verifier("mock"))
    service.create_task("Conjectures.Demo.Issue191", "True", task_id="issue191", root_node_id="root")
    service.claim_node("root", "alice", model_id="gpt-5.4")
    service.verifier = pool

    with ThreadPoolExecutor(1) as clients:
        pending = clients.submit(service.verify_draft, "root", "alice", "by trivial")
        with db.verification_changed:
            assert db.verification_changed.wait_for(lambda: pool.pool_status()["jobs"]["QUEUED"] == 1, 2)
        job = pool.claim_job("worker", trusted=True, backend="mock")["job"]
        pool.complete_job(
            job["job_id"], "worker", job["lease_epoch"],
            asdict(VerifyResult.failure("mock", "docker: Error response from daemon: No such image: proofmesh-verifier:tag")),
            trusted=True,
        )
        receipt = pending.result(timeout=2)

    assert receipt["execution_class"] == "ENV_FAULT"
    assert receipt["retryable"] is True
    assert receipt["counts_toward_job_outcome"] is False
    assert "No verifier capacity" in receipt["suggested_action"]
    assert receipt["verification_pending"]
    assert receipt["budget"]["verify_attempts_used"] == 0


def test_lean_worker_without_inventory_only_claims_its_own_drafts(db):
    pool = RemoteVerifier(db, "lean", worker_stale_seconds=90)
    capability_base = {"kinds": ["L1", "AXIOMS"]}
    pool.record_heartbeat("worker", member_id="alice", trusted=True, backend="lean",
                          worker_version="2.11.0", capabilities=capability_base)
    with db.transaction() as conn:
        conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,expected_signature,created_at)
            VALUES('shared','L1','lean',?,?,?)""", (SOURCE, SIGNATURE, time.time()))
    assert pool.claim_job("worker", member_id="alice", trusted=True, backend="lean")["job"] is None

    with db.transaction() as conn:
        conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,expected_signature,created_at,
            trust_tier,preferred_member_id) VALUES('own','L1','lean',?,?,?,'DRAFT','alice')""",
                     (SOURCE, SIGNATURE, time.time()))
    own = pool.claim_job("worker", member_id="alice", trusted=True, backend="lean")["job"]
    assert own["job_id"] == "own"
    pool.complete_job(own["job_id"], "worker", own["lease_epoch"],
                      asdict(VerifyResult(True, True, [], "", "", 0, None, "lean", True)),
                      member_id="alice", trusted=True)

    pool.record_heartbeat("worker", member_id="alice", trusted=True, backend="lean", worker_version="2.11.0",
                          capabilities={**capability_base, "toolchain": "leanprover/lean4:v4.36.0",
                                        "modules": ["Std", "Mathlib"]})
    assert pool.claim_job("worker", member_id="alice", trusted=True, backend="lean")["job"]["job_id"] == "shared"
