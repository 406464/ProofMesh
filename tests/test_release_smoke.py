"""Unit tests for the participant-image release smoke script (#481 proposal 3)."""

from __future__ import annotations

import importlib.util
import json
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent


def load_release_smoke():
    spec = importlib.util.spec_from_file_location(
        "release_smoke_under_test", ROOT / "scripts" / "release_smoke.py"
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


release_smoke = load_release_smoke()


def test_validate_digest_accepts_only_lowercase_sha256():
    release_smoke.validate_digest("sha256:" + "a" * 64)
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.validate_digest("sha256:" + "A" * 64)
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.validate_digest("sha256:abc")
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.validate_digest("")


def test_validate_image_rejects_uppercase_and_empty():
    release_smoke.validate_image("ghcr.io/proofmesh-org/proofmesh-verifier")
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.validate_image("GHCR.io/Foo")
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.validate_image("")


def test_validate_host_url_rejects_userinfo_and_fragment():
    release_smoke.validate_host_url("https://proofmesh.example.com")
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.validate_host_url("https://user@proofmesh.example.com")
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.validate_host_url("ftp://proofmesh.example.com")
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.validate_host_url("https://proofmesh.example.com/#frag")
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.validate_host_url("not a url")


def _report(**steps):
    return json.dumps(
        {
            "probe": "host_compatibility",
            "ok": all(step.get("ok") is True for step in steps.values()),
            "steps": steps,
            "worker_id": "release-smoke-1",
            "worker_version": "0.1.0",
            "protocol_version": 1,
            "tier": "basic",
        }
    )


def test_parse_probe_report_accepts_all_green():
    report = release_smoke.parse_probe_report(
        _report(
            heartbeat={"ok": True, "answered": True},
            admission={"ok": True, "baseline_id": "base1"},
            claim={"ok": True, "claimed_job": False},
        )
    )
    assert report["ok"] is True


def test_parse_probe_report_fails_on_one_bad_step():
    # The #481 shape: the old production Host rejects the claim with 400.
    with pytest.raises(release_smoke.SmokeError, match="claim"):
        release_smoke.parse_probe_report(
            _report(
                heartbeat={"ok": True, "answered": True},
                admission={"ok": True},
                claim={
                    "ok": False,
                    "http_status": 400,
                    "body": '{"error": "Lean L1 requires a heartbeat from a v2.10.0 or newer worker"}',
                },
            )
        )


def test_parse_probe_report_rejects_missing_steps_and_garbage():
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.parse_probe_report("not json")
    with pytest.raises(release_smoke.SmokeError, match="missing steps"):
        release_smoke.parse_probe_report(_report(heartbeat={"ok": True}))
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.parse_probe_report(json.dumps({"probe": "other", "steps": {}, "ok": True}))


def test_read_token_from_env(monkeypatch):
    monkeypatch.setenv("SMOKE_TOKEN_UNDER_TEST", "tok")
    assert release_smoke.read_token(None, "SMOKE_TOKEN_UNDER_TEST") == "tok"
    monkeypatch.setenv("SMOKE_TOKEN_UNDER_TEST", "   ")
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.read_token(None, "SMOKE_TOKEN_UNDER_TEST")
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.read_token(None, "SMOKE_TOKEN_ABSENT")


def test_read_token_from_file(tmp_path):
    token_path = tmp_path / "token"
    token_path.write_text("file-token\n", encoding="utf-8")
    assert release_smoke.read_token(str(token_path), "PROOFMESH_TOKEN") == "file-token"
    missing = tmp_path / "absent"
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.read_token(str(missing), "PROOFMESH_TOKEN")

def test_rejects_insecure_remote_and_multiline_credential(monkeypatch):
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.validate_host_url("http://example.com")
    monkeypatch.setenv("SMOKE_TOKEN_UNDER_TEST", "first\nSECOND=value")
    with pytest.raises(release_smoke.SmokeError):
        release_smoke.read_token(None, "SMOKE_TOKEN_UNDER_TEST")


def test_probe_failure_does_not_print_remote_body_or_stderr(monkeypatch, capsys):
    from types import SimpleNamespace
    monkeypatch.setenv("PROOFMESH_TOKEN", "fixture")
    args = ["--image", "example.org/verifier", "--digest", "sha256:" + "a" * 64,
            "--url", "https://example.org"]
    monkeypatch.setattr(release_smoke, "read_host_health", lambda *_: None)
    monkeypatch.setattr(release_smoke, "run_probe", lambda **_: pytest.fail("unexpected probe"))
    with pytest.raises(release_smoke.SmokeError, match="health"):
        release_smoke.main(args)
    monkeypatch.setattr(release_smoke, "read_host_health", lambda *_: {
        "status": 200, "component": "pm-host", "version": "test"})
    report = _report(heartbeat={"ok": True}, admission={"ok": True},
                     claim={"ok": False, "body": "private-body", "http_status": 400})
    monkeypatch.setattr(release_smoke, "run_probe", lambda **_: SimpleNamespace(
        returncode=1, stdout=report, stderr="private-error"))
    with pytest.raises(release_smoke.SmokeError, match="claim: HTTP 400") as err:
        release_smoke.main(args)
    captured = capsys.readouterr()
    assert "private-" not in str(err.value) + captured.out + captured.err
