"""Compiler diagnostics must survive warning floods and mixed worker versions."""

import json
import time
from contextlib import closing
from pathlib import Path

import pytest

from proofmesh import verifier
from proofmesh.db import ProofMeshDB
from proofmesh.verifier import Verifier, VerifyResult, apply_execution_class
from proofmesh.verifier_pool import RemoteVerifier


SIGNATURE = "theorem warningRegression : True"
SOURCE = "import Std\n\n" + SIGNATURE + " := by\n  exact 0\n"
LIMIT = 4096


def warnings(path, line=4, severity="warning"):
    return (f"{path}:{line}:2: {severity}: synthetic linter diagnostic\n"
            "  Hint: this is a continuation line.\n") * 160


def compiler_for(project, **kwargs):
    return Verifier("lean", project_dir=project, l1_sandbox="none", unsafe_host_l1=True,
                    compile_lock_path=project / "compile.lock", **kwargs)


@pytest.mark.parametrize("oversized", [False, True])
def test_worker_keeps_late_errors_and_continuations(tmp_path, monkeypatch, oversized):
    def compile_output(cmd, *, output, **kwargs):
        source = cmd[-1]
        noise = warnings(source)
        if oversized:
            noise *= 1 + verifier.MAX_BENCHMARK_LOG_BYTES // len(noise)
        assert len(noise.encode()) > LIMIT
        output.write((noise + f"{source}:4:2: error(lean.unknownIdentifier): first failure\n"
                      "  This explains the first failure.\n"
                      + warnings(source)
                      + f"\n{source}:4:2: error: second failure\n").encode())
        return 1, None

    monkeypatch.setattr(verifier, "run_compiler", compile_output)
    result = compiler_for(tmp_path).verify(SOURCE, SIGNATURE, allowed_imports={"Std"})
    assert not result.ok and result.compiler_checked
    assert result.execution_class == "LEAN_DIAG" and not result.retryable
    assert len(result.diagnostic) <= LIMIT
    assert result.errors == [result.diagnostic]
    assert "error(lean.unknownIdentifier): first failure\n  This explains the first failure." in result.diagnostic
    assert "error: second failure" in result.diagnostic
    assert "synthetic linter diagnostic" not in result.diagnostic


@pytest.mark.parametrize(("exit_code", "last_line", "expected"), [
    (1, "{path}:1:0: error: object file '/build/lib/lean/Std.olean' of module Std does not exist", "ENV_FAULT"),
    (1, "{path}:1:0: error: unknown module prefix 'Std'", "ENV_FAULT"),
    (1, "/packages/Dependency/Proof.lean:4:2: error: dependency failure", "ENV_FAULT"),
    (1, "{path}:6:0: error: undefined declaration in the appended audit", "ENV_FAULT"),
    (1, "launcher exited without observable Lean execution", "ENV_FAULT"),
    (1, "", "ENV_FAULT"),
    (137, "", "RESOURCE_LIMIT"),
    (124, "", "RESOURCE_LIMIT"),
    (143, "", "RESOURCE_LIMIT"),
])
def test_worker_keeps_operational_failures_after_warnings(tmp_path, monkeypatch, exit_code, last_line, expected):
    def compile_output(cmd, *, output, **kwargs):
        output.write((warnings(cmd[-1]) + last_line.format(path=cmd[-1])).encode())
        return exit_code, None

    monkeypatch.setattr(verifier, "run_compiler", compile_output)
    result = compiler_for(tmp_path).verify(SOURCE, SIGNATURE, allowed_imports={"Std"})
    assert not result.compiler_checked
    assert result.execution_class == expected and result.retryable
    assert len(result.diagnostic) <= LIMIT
    if "error:" in last_line:
        assert last_line.partition("error: ")[2] in result.diagnostic
    if not last_line and exit_code == 1:
        assert result.diagnostic.startswith("compiler process exited with code 1\n")


def test_worker_reads_selfcheck_marker_after_warnings(tmp_path, monkeypatch):
    def compile_output(cmd, *, output, **kwargs):
        output.write((warnings(cmd[-1]) + "ProofMeshSelfcheckLean:4.36.0\n"
                      "'proofMeshSelfcheck' does not depend on any axioms\n").encode())
        return 0, None

    monkeypatch.setattr(verifier, "run_compiler", compile_output)
    assert compiler_for(tmp_path).check_environment() == ([], True, "4.36.0")


def test_overlay_reports_the_error_after_warnings(tmp_path, monkeypatch):
    def compile_output(cmd, *, output, **kwargs):
        output.write((warnings(cmd[-1]) + f"{cmd[-1]}:4:2: error: overlay type mismatch\n").encode())
        return 1, None

    monkeypatch.setattr(verifier, "run_compiler", compile_output)
    source, output = tmp_path / "source", tmp_path / "output"
    source.mkdir()
    output.mkdir()
    relative = Path("Overlay.olean")
    (source / relative.with_suffix(".lean")).write_text(SOURCE, encoding="utf-8")
    with pytest.raises(ValueError, match=r"overlay compilation failed \(exit 1\): .*error: overlay type mismatch"):
        compiler_for(tmp_path).compile_overlay(source, output, relative, (), l2=True, image_id="fixture:lean")


def claim(pool, source, version):
    pool.record_heartbeat("worker", trusted=True, backend="lean", worker_version=version,
                          capabilities={"modules": ["Std"], "toolchain": "leanprover/lean4:v4.36.0"})
    with pool.db.transaction() as conn:
        conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,expected_signature,created_at)
            VALUES('warning-regression','L1','lean',?,?,?)""", (source, SIGNATURE, time.time()))
    return pool.claim_job("worker", backend="lean", trusted=True)["job"]


@pytest.mark.parametrize(("version", "reported", "path", "severity"), [
    ("2.12.0", None, "/proof.lean", "warning"),
    ("2.12.1", None, "/tmp/proof.lean", "info"),
    ("2.14.0", "ENV_FAULT", "/tmp/tmp31jpwoih/Proof.lean", "warning"),
])
def test_host_counts_legacy_warning_receipt_as_proof_failure(tmp_path, monkeypatch, version, reported, path, severity):
    monkeypatch.setenv("PROOFMESH_VERIFIER_ENV_STREAK", "2")
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "lean")
        job = claim(pool, SOURCE, version)
        with db.transaction() as conn:
            # One more ENV_FAULT would immediately trip the cooldown.
            conn.execute("UPDATE verifier_workers SET env_streak=1,jobs_failed_env=1 WHERE worker_id='worker'")
        diagnostic = warnings(path, severity=severity)[:LIMIT]
        result = VerifyResult.failure("lean", diagnostic)
        result.execution_class = reported
        result.retryable = True
        result.counts_toward_job_outcome = False
        # Older receipts may omit execution-axis fields entirely.
        payload = result.receipt(provenance=reported is not None)
        if reported is None:
            for field in verifier.RESULT_EXECUTION_FIELDS:
                del payload[field]
        assert pool.complete_job(job["job_id"], "worker", job["lease_epoch"], payload, trusted=True) == {"ok": True}

        with db.transaction(write=False) as conn:
            stored = conn.execute("SELECT status,execution_class,result_json FROM verification_jobs").fetchone()
            receipt = json.loads(stored["result_json"])
            assert (stored["status"], stored["execution_class"]) == ("DONE", "LEAN_DIAG")
            assert receipt["compiler_checked"] and not receipt["retryable"] and not receipt["ok"]
            assert receipt["diagnostic"] == diagnostic
            assert tuple(conn.execute("""SELECT execution_class,counts_toward_job_outcome,env_result_json
                FROM verification_attempts""").fetchone()) == ("LEAN_DIAG", 1, None)
            assert tuple(conn.execute("""SELECT env_streak,jobs_failed_env,jobs_failed,cooldown_reason
                FROM verifier_workers""").fetchone()) == (0, 1, 1, None)
            assert conn.execute("SELECT COUNT(*) FROM verifier_health_events WHERE event='AUTO_COOLDOWN'").fetchone()[0] == 0


def test_preclassified_environment_fault_can_be_reconsidered():
    result = VerifyResult.failure("lean", warnings("/proof.lean")[:LIMIT])
    result.execution_class = "ENV_FAULT"
    result.retryable = True
    apply_execution_class(result, source=SOURCE)
    assert result.execution_class == "LEAN_DIAG" and result.compiler_checked and not result.retryable


@pytest.mark.parametrize(("last_line", "expected"), [
    ("compiler process exited with code 137", "RESOURCE_LIMIT"),
    ("sandbox exit 124", "RESOURCE_LIMIT"),
    ("container exited with status 143", "RESOURCE_LIMIT"),
    ("compiler cgroup reported an OOM kill", "RESOURCE_LIMIT"),
    ("compiler timed out after 180 seconds", "RESOURCE_LIMIT"),
    ("/proof.lean:1:0: error: object file '/build/lib/lean/Std.olean' of module Std does not exist", "ENV_FAULT"),
    ("/proof.lean:1:0: error: unknown module prefix 'Std'", "ENV_FAULT"),
    ("verifier dependency missing: Batteries", "ENV_FAULT"),
    ("error: lakefile.toml is missing", "ENV_FAULT"),
    ("docker: No such image: proofmesh-verifier", "ENV_FAULT"),
    ("[Errno 28] No space left on device", "ENV_FAULT"),
    ("launcher exited without observable Lean execution", "ENV_FAULT"),
    ("/packages/Dependency/Proof.lean:4:2: error: dependency frame", "ENV_FAULT"),
    ("remote verification timed out (no verifier completed job in time)", "TRANSPORT"),
    ("connection reset by peer", "TRANSPORT"),
])
def test_host_operational_evidence_overrides_a_capped_warning(last_line, expected):
    result = VerifyResult.failure("lean", warnings("/proof.lean")[:LIMIT])
    result.execution_class = "ENV_FAULT"
    result.errors.append(last_line)
    apply_execution_class(result, force=True, source=SOURCE)
    assert result.execution_class == expected and result.retryable and not result.compiler_checked


@pytest.mark.parametrize(("path", "line", "cap"), [
    ("/deps/Proof.lean", 4, LIMIT),
    ("/proof.lean", 0, LIMIT),
    ("/proof.lean", 1, LIMIT),
    ("/proof.lean", 2, LIMIT),
    ("/proof.lean", 5, LIMIT),
    ("/proof.lean", 4, 300),
])
def test_host_requires_truncated_diagnostics_from_the_candidate_body(path, line, cap):
    result = VerifyResult.failure("lean", warnings(path, line=line)[:cap])
    apply_execution_class(result, force=True, source=SOURCE)
    assert result.execution_class == "ENV_FAULT" and result.retryable and not result.compiler_checked


@pytest.mark.parametrize(("fields", "expected"), [
    ({"failure_stage": "launcher", "failure_source": "lake"}, "ENV_FAULT"),
    ({"failure_stage": "dependency_load", "failure_source": "lean_object"}, "ENV_FAULT"),
    ({"resource_limits": {"compile_cgroup_oom_kill": 1}}, "RESOURCE_LIMIT"),
    ({"execution_class": "TRANSPORT"}, "TRANSPORT"),
])
def test_host_keeps_structured_operational_evidence(fields, expected):
    result = VerifyResult.failure("lean", warnings("/proof.lean")[:LIMIT])
    for field, value in fields.items():
        setattr(result, field, value)
    apply_execution_class(result, force=True, source=SOURCE)
    assert result.execution_class == expected and result.retryable and not result.compiler_checked


def test_real_lean_warning_flood_reaches_host_as_a_proof_failure(lean_project, tmp_path, monkeypatch):
    project, lake = lean_project
    compiler = compiler_for(project, lean_bin=lake.parent)
    source = "import Std\n" + "".join(
        f"theorem unusedBinding{i} (unused : Nat) : True := by trivial\n" for i in range(40)
    ) + SIGNATURE + " := by exact 0\n"
    run_compiler = verifier.run_compiler

    def observe(cmd, *, output, **kwargs):
        result = run_compiler(cmd, output=output, **kwargs)
        log, truncated = compiler._read_bounded_output(output)
        assert not truncated and "warning:" in log[:LIMIT] and "error:" not in log[:LIMIT]
        assert log.index("error:") > LIMIT
        return result

    monkeypatch.setattr(verifier, "run_compiler", observe)
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        pool = RemoteVerifier(db, "lean")
        job = claim(pool, source, "2.14.0")
        result = compiler.verify(job["source"], job["expected_signature"], allowed_imports={"Std"})
        assert result.execution_class == "LEAN_DIAG" and result.compiler_checked
        assert "error: numerals are data in Lean" in result.diagnostic
        pool.complete_job(job["job_id"], "worker", job["lease_epoch"], result.receipt(), trusted=True)
        with db.transaction(write=False) as conn:
            stored = conn.execute("SELECT status,execution_class,result_json FROM verification_jobs").fetchone()
            assert (stored["status"], stored["execution_class"]) == ("DONE", "LEAN_DIAG")
            assert "error: numerals are data in Lean" in json.loads(stored["result_json"])["diagnostic"]
