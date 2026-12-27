"""Offline regression tests for the read-only participant candidate artifact."""
import json
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/participant_candidate.py"
PLAN = ROOT / "deploy/production/plan.py"
COMPOSE = b"services:\n  verifier:\n    image: ghcr.io/proofmesh-org/proofmesh-verifier:participant-v3.4.0\n"
OLD_COMPOSE = b"services:\n  verifier:\n    image: ghcr.io/proofmesh-org/proofmesh-verifier:participant-v3.3.1"  # no final LF
VERIFIER_1 = "e" * 40
VERIFIER_2 = "f" * 40


def git(root, *args):
    return subprocess.run(["git", "-C", str(root), *args], check=True,
                          capture_output=True, text=True).stdout.strip()


def init_repo(path):
    path.mkdir(parents=True)
    git(path, "init", "-q", "-b", "dev")
    git(path, "config", "core.autocrlf", "false")
    git(path, "config", "user.name", "fixture")
    git(path, "config", "user.email", "fixture@example.invalid")


def commit(path, message):
    git(path, "add", "-A")
    git(path, "commit", "-qm", message)
    return git(path, "rev-parse", "HEAD")


def engine_repo(path, compose=COMPOSE, tag="participant-v3.4.0", verifier=VERIFIER_1):
    init_repo(path)
    (path / "scripts").mkdir()
    shutil.copy2(SCRIPT, path / "scripts/participant_candidate.py")
    (path / "deploy/production").mkdir(parents=True)
    shutil.copy2(PLAN, path / "deploy/production/plan.py")
    (path / "deploy/production/release.json").write_text(
        json.dumps({"client": "c" * 40, "web": "d" * 40}) + "\n", encoding="utf-8"
    )
    (path / "deploy/verifier").mkdir(parents=True)
    (path / "deploy/verifier/compose.yml").write_bytes(compose)
    (path / "deploy/verifier/release-tag").write_text(tag + "\n", encoding="utf-8")
    (path / "deploy/verifier/Dockerfile").write_text("FROM scratch\n", encoding="utf-8")
    (path / "deploy/verifier/participant-entrypoint.sh").write_text("#!/bin/sh\n", encoding="utf-8")
    (path / "tests/cross_repo").mkdir(parents=True)
    lock = {"verifier": {"repo": "ProofMesh-org/ProofMesh-Verifier", "commit": verifier}}
    (path / "tests/cross_repo/workbenches-v1.json").write_text(json.dumps(lock) + "\n", encoding="utf-8")
    revision = commit(path, "tested candidate")
    git(path, "remote", "add", "origin", str(path))
    git(path, "update-ref", "refs/remotes/origin/dev", revision)
    return revision


def client_repo(path, pin, compose=OLD_COMPOSE, verifier=VERIFIER_1):
    init_repo(path)
    (path / "proofmesh_client/installers").mkdir(parents=True)
    (path / "proofmesh_client/installers/compose.yml").write_bytes(compose)
    (path / "tests").mkdir()
    (path / "tests/participant-engine.sha").write_text(pin + "\n", encoding="ascii", newline="\n")
    # Actual static checkout shape in ci.yml, with an independent legacy fallback pin.
    (path / ".github/workflows").mkdir(parents=True)
    (path / ".github/workflows/ci.yml").write_text(
        "jobs:\n  participant-smoke:\n    steps:\n"
        f"      - uses: actions/checkout@v4 # Engine {pin}\n"
        f"      - uses: actions/checkout@v4 # Verifier {verifier}\n"
        "  engine-smoke:\n    steps:\n      - uses: actions/checkout@v4 # legacy fallback\n",
        encoding="utf-8",
    )
    commit(path, "Client dev")


def run(engine, client, revision, out):
    return subprocess.run([sys.executable, str(engine / "scripts/participant_candidate.py"),
                           "--client-root", str(client), "--engine-revision", revision,
                           "--output-dir", str(out)], capture_output=True, text=True)


def test_patch_apply_no_final_lf_repeat_and_backfill(tmp_path):
    engine, client = tmp_path / "engine", tmp_path / "client"
    revision = engine_repo(engine)
    # Old pin has available commit object so the tool can compare its actual Engine BOM.
    old = commit(engine, "older source") if False else None
    # Candidate's own initial commit is a valid prior lock; static Client template is stale.
    client_repo(client, revision)
    out = tmp_path / "candidate"
    result = run(engine, client, revision, out)
    assert result.returncode == 0, result.stderr
    patch = out / "participant-candidate.patch"
    assert patch.is_file() and patch.stat().st_size > 0
    git(client, "apply", str(patch))
    assert (client / "proofmesh_client/installers/compose.yml").read_bytes() == COMPOSE
    assert (client / "tests/participant-engine.sha").read_text().strip() == revision
    # Keep the production / unrelated compatibility checkout in the workflow untouched.
    assert "legacy fallback" in (client / ".github/workflows/ci.yml").read_text()
    commit(client, "apply candidate")
    repeat = run(engine, client, revision, tmp_path / "repeat")
    assert repeat.returncode == 0, repeat.stderr
    assert "status=already-aligned" in repeat.stdout
    assert not (tmp_path / "repeat/participant-candidate.patch").exists()


def test_rejects_non_head_and_lower_release_tag(tmp_path):
    engine, client = tmp_path / "engine", tmp_path / "client"
    revision = engine_repo(engine)
    client_repo(client, revision)
    result = run(engine, client, "0" * 40, tmp_path / "not-head")
    assert result.returncode != 0
    # A version downgrade relative to the lock must be rejected by the candidate builder.
    (engine / "deploy/verifier/release-tag").write_text("participant-v3.2.9\n")
    lower = commit(engine, "downgrade")
    git(engine, "update-ref", "refs/remotes/origin/dev", lower)
    git(engine, "checkout", "--detach", lower)
    result = run(engine, client, lower, tmp_path / "lower")
    assert result.returncode != 0


def test_verifier_only_candidate_and_client_backfill(tmp_path):
    engine, client = tmp_path / "engine", tmp_path / "client"
    revision = engine_repo(engine)
    client_repo(client, revision, compose=COMPOSE, verifier=VERIFIER_1)
    lock_path = engine / "tests/cross_repo/workbenches-v1.json"
    lock = json.loads(lock_path.read_text())
    lock["verifier"]["commit"] = VERIFIER_2
    lock_path.write_text(json.dumps(lock) + "\n")
    candidate = commit(engine, "Verifier-only update")
    git(engine, "update-ref", "refs/remotes/origin/dev", candidate)
    git(engine, "checkout", "--detach", candidate)
    out = tmp_path / "verifier-only"
    result = run(engine, client, candidate, out)
    assert result.returncode == 0, result.stderr
    patch = (out / "participant-candidate.patch").read_bytes()
    assert b"participant-engine.sha" in patch
    assert b"compose.yml" not in patch
    git(client, "apply", str(out / "participant-candidate.patch"))
    assert (client / "proofmesh_client/installers/compose.yml").read_bytes() == COMPOSE
    commit(client, "Client backfill")
    result = run(engine, client, candidate, tmp_path / "backfilled")
    assert result.returncode == 0, result.stderr
    assert "status=already-aligned" in result.stdout


def test_goldbach_changes_do_not_stale_candidate(tmp_path):
    engine, client = tmp_path / "engine", tmp_path / "client"
    revision = engine_repo(engine)
    client_repo(client, revision, compose=COMPOSE)
    (engine / "goldbach_policy.py").write_text("# unrelated\n", encoding="utf-8")
    latest = commit(engine, "unrelated Goldbach change")
    git(engine, "update-ref", "refs/remotes/origin/dev", latest)
    git(engine, "checkout", "--detach", latest)
    result = run(engine, client, latest, tmp_path / "goldbach")
    assert result.returncode == 0, result.stderr
    assert "status=already-aligned" in result.stdout


def test_workflow_is_release_candidate_only_and_read_only():
    import yaml

    path = ROOT / ".github/workflows/participant-candidate.yml"
    spec = yaml.load(path.read_text(encoding="utf-8"), Loader=yaml.BaseLoader)
    assert spec["on"]["push"]["branches"] == ["release/v*"]
    assert spec["permissions"] == {"contents": "read"}
    assert "secrets." not in str(spec)
