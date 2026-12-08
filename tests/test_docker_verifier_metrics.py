import json
import subprocess
import sys
from contextlib import closing
from dataclasses import asdict
from unittest.mock import Mock

import pytest

from proofmesh.db import ProofMeshDB
from proofmesh.verifier import RESULT_TIMING_FIELDS, Verifier, VerifyResult, apply_execution_class, build_l2_command
from proofmesh.verifier_pool import RemoteVerifier, validated_result
from proofmesh.worker import VerifierWorker


@pytest.mark.parametrize("level", ["L1", "L2"])
@pytest.mark.parametrize(("sample", "peak", "inner", "overhead"), [
    ("100.00 100.35 134742016", 128.5, 350, 150),
    ("100.00 100.00 0", 0, 0, 500),
    ("100.00 100.35 -", None, 350, 150),
    ("- - 1048576", 1, None, None),
    (None, None, None, None),
])
def test_docker_verification_metrics(monkeypatch, level, sample, peak, inner, overhead):
    monkeypatch.setattr(Verifier, "resolve_l1_sandbox", lambda self: "docker")
    clock = 10.0
    monkeypatch.setattr("proofmesh.verifier.time.monotonic", lambda: clock)
    verifier = Verifier("lean", l1_image="fixture", l2_image="fixture")

    def run(cmd, *, output, local, **kwargs):
        nonlocal clock
        assert cmd[:2] == ["docker", "run"] and not local
        assert cmd[cmd.index("lake") + 1:cmd.index("lean")][:3] == ["env", "sh", "-c"]
        output.write(b"'goal' does not depend on any axioms")
        if sample is not None:
            marker = next(arg for arg in cmd if arg.startswith("ProofMeshUsage-"))
            output.write(f"\n{marker} {sample}\n".encode())
        clock += 0.5
        return 0, None

    monkeypatch.setattr("proofmesh.verifier.run_compiler", run)
    check = verifier.verify if level == "L1" else verifier.preflight
    result = check("theorem goal : True := by trivial", "theorem goal : True")
    assert result.ok and result.compiler_checked and result.diagnostic == ""
    assert result.peak_rss_mb == peak and result.queue_wait_ms is None
    assert (result.duration_ms, result.lean_compile_ms, result.container_startup_ms) == (500, inner, overhead)


@pytest.mark.skipif(sys.platform != "linux", reason="the Docker image runs a Linux shell")
@pytest.mark.parametrize(("membership", "counter"), [
    ("0::/", "memory.peak"),
    ("3:memory:/docker/job", "memory/docker/job/memory.max_usage_in_bytes"),
    ("0::/no-counter", None),
])
def test_container_wrapper_reads_its_cgroup_and_preserves_exit(tmp_path, membership, counter):
    command = build_l2_command(tmp_path / "proof.lean", "fixture", metrics_marker="sample")
    wrapper = command[command.index("-c") + 1]
    # Model the filesystem the unprivileged shell sees in the container.
    (tmp_path / "membership").write_text(membership + "\n")
    if counter:
        path = tmp_path / counter
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("2097152\n")
    wrapper = wrapper.replace("/proc/self/cgroup", "membership").replace("/sys/fs/cgroup", ".")
    proc = subprocess.run(["sh", "-c", wrapper, "sample", "sh", "-c", "printf 'compile error'; exit 1"],
                          cwd=tmp_path, capture_output=True, text=True, check=False)
    assert proc.returncode == 1 and proc.stderr == ""
    diagnostic, marker, start, end, peak = proc.stdout.rsplit(maxsplit=4)
    assert diagnostic == "compile error" and marker == "sample"
    assert float(end) >= float(start) and peak == ("2097152" if counter else "-")


def test_worker_and_host_timing_compatibility(tmp_path, monkeypatch):
    result = VerifyResult.failure("lean", "compile error")
    result.compiler_checked = True
    result.duration_ms = 600
    result.lean_compile_ms = 400
    result.container_startup_ms = 80
    result.peak_rss_mb = 12.5
    worker = Mock()
    worker._execute.return_value = result
    legacy = VerifierWorker._verification_result(worker, {"kind": "L1"})["result"]
    assert not set(legacy).intersection(RESULT_TIMING_FIELDS)
    assert validated_result(legacy) == VerifyResult(**legacy)
    assert all(getattr(VerifyResult(**legacy), key) is None for key in RESULT_TIMING_FIELDS)

    with closing(ProofMeshDB(tmp_path / "pool.db")) as db:
        pool = RemoteVerifier(db, "lean")
        with db.transaction() as conn:
            conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,created_at)
                            VALUES('timed','L1','lean','',10)""")
        monkeypatch.setattr("proofmesh.verifier_pool.time.time", lambda: 15)
        pool.record_heartbeat("worker", backend="lean", trusted=True, worker_version="2.12.0",
                              capabilities={"toolchain": "leanprover/lean4:v4.36.0", "modules": ["Std"]})
        job = pool.claim_job("worker", trusted=True, backend="lean")["job"]
        new = VerifierWorker._verification_result(worker, job)["result"]
        assert new == asdict(result)
        new["queue_wait_ms"] = 999
        monkeypatch.setattr("proofmesh.verifier_pool.time.time", lambda: 16)
        pool.complete_job("timed", "worker", job["lease_epoch"], new, trusted=True)
        with db.transaction(write=False) as conn:
            stored = json.loads(conn.execute("SELECT result_json FROM verification_jobs").fetchone()[0])
        assert stored == dict(apply_execution_class(result).receipt(), queue_wait_ms=5000)


@pytest.mark.parametrize("field", RESULT_TIMING_FIELDS)
def test_optional_timings_reject_invalid_worker_values(field):
    payload = asdict(Verifier("mock").verify("theorem goal : True := by trivial", "theorem goal : True"))
    assert payload["peak_rss_mb"] is None and all(payload[key] is None for key in RESULT_TIMING_FIELDS)
    for value in (True, -1, "5"):
        with pytest.raises(ValueError, match=field):
            validated_result(dict(payload, **{field: value}))
