#!/usr/bin/env python3
"""Release acceptance smoke for the participant verifier image (#481 proposal 3).

Runs the published image exactly once against a target Host through the
Worker's own ``--probe-host`` contract: one heartbeat, one admission read and
one claim, each green only when the Host really answered with a 2xx. Contract
drift of the #481 class (self-check schema divergence, worker version gates)
fails the smoke, and the participant-image promotion workflow blocks on it.

The image is pinned by index digest — the exact artifact the promotion will
alias (a tag would hit the local cache and could verify the previous build).
The token rides a 0600 env file so the container never needs a host-owned
token file: the image runs as UID 1000 and hard-checks the token file's
ownership, while ``PROOFMESH_TOKEN`` from the environment needs no file.

Exit code 0 = pass; anything else blocks the release. The probe covers the
heartbeat/admission/claim protocol only; the full release gate additionally
requires the real-worker first-self-check acceptance documented in
docs/IMAGE_RELEASE.md ("发布前冒烟").
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from contextlib import closing
from http.client import HTTPConnection, HTTPException, HTTPSConnection
from urllib.parse import urlsplit

PROBE_STEPS = ("heartbeat", "admission", "claim")
DIGEST_PATTERN = re.compile(r"^sha256:[a-f0-9]{64}$")
# GHCR image paths are lowercase; keep the check loose but reject anything
# that cannot be a registry/repository reference.
IMAGE_PATTERN = re.compile(r"^[a-z0-9][a-z0-9./_-]*$")


class SmokeError(Exception):
    """The smoke did not meet the release contract."""


def validate_image(image: str) -> None:
    if not IMAGE_PATTERN.match(image or ""):
        raise SmokeError(f"invalid image reference: {image!r}")


def validate_digest(digest: str) -> None:
    if not DIGEST_PATTERN.match(digest or ""):
        raise SmokeError("digest must be 'sha256:' followed by 64 lowercase hex characters")


def validate_host_url(base_url: str):
    try:
        url = urlsplit(base_url)
    except ValueError:
        raise SmokeError("invalid Host base URL") from None
    if (
        url.scheme not in ("http", "https")
        or not url.hostname
        or url.username is not None
        or url.query
        or url.fragment
    ):
        raise SmokeError("Host base URL must be HTTP(S) without user info, query, or fragment")
    return url


def read_token(token_file: str | None, token_env: str) -> str:
    if token_file is not None:
        try:
            with open(token_file, encoding="utf-8") as handle:
                token = handle.read().strip()
        except OSError:
            raise SmokeError(f"cannot read token file {token_file}") from None
    else:
        token = (os.getenv(token_env) or "").strip()
        if not token:
            raise SmokeError(f"no token: pass --token-file or set {token_env}")
    if not token:
        raise SmokeError("token is empty")
    return token


def read_host_health(url, token: str, *, timeout: float = 10.0):
    """Informational: record the target Host's identity for the smoke report.

    The Rust Host serves ``/api/health`` only with credentials, so a 401 or any
    other failure only skips the note; the probe itself is the gate.
    """
    connection_type = HTTPSConnection if url.scheme == "https" else HTTPConnection
    try:
        with closing(connection_type(url.hostname, url.port, timeout=timeout)) as connection:
            connection.request(
                "GET",
                url.path.rstrip("/") + "/api/health",
                headers={"Accept": "application/json", "Authorization": f"Bearer {token}"},
            )
            with connection.getresponse() as response:
                if response.status != 200:
                    return {"status": response.status}
                payload = json.loads(response.read())
    except (HTTPException, OSError, ValueError, UnicodeError):
        return None
    if not isinstance(payload, dict):
        return None
    return {
        "status": 200,
        "version": payload.get("version"),
        "component": payload.get("component"),
    }


def run_probe(*, image: str, digest: str, url: str, token: str, timeout: int, docker: str = "docker"):
    """``docker run`` the pinned image with ``--probe-host``; return CompletedProcess.

    ``--sandbox-external`` is mandatory inside the image (no bwrap; the
    container itself is the sandbox). The worker id is ephemeral: the probe
    claims only this member's own nodes and never runs a job.
    """
    reference = f"{image}@{digest}"
    handle = tempfile.NamedTemporaryFile(
        "w", prefix="proofmesh-smoke-", suffix=".env", delete=False, encoding="utf-8"
    )
    env_path = handle.name
    try:
        with handle:
            handle.write(f"PROOFMESH_TOKEN={token}\n")
        os.chmod(env_path, 0o600)
        command = [
            docker,
            "run",
            "--rm",
            "--env-file",
            env_path,
            reference,
            "--url",
            url,
            "--tier",
            "basic",
            "--sandbox-external",
            "--worker-id",
            f"release-smoke-{os.getpid()}",
            "--probe-host",
        ]
        try:
            completed = subprocess.run(command, capture_output=True, text=True, timeout=timeout)
        except subprocess.TimeoutExpired:
            raise SmokeError(f"probe timed out after {timeout}s") from None
        except OSError as exc:
            raise SmokeError(f"docker run failed: {exc}") from None
    finally:
        try:
            os.unlink(env_path)
        except OSError:
            pass
    return completed


def parse_probe_report(stdout: str) -> dict:
    """Require the documented pass shape: exit-0 JSON, ``ok`` true, all steps green."""
    try:
        report = json.loads(stdout)
    except ValueError:
        raise SmokeError("probe produced no JSON report on stdout") from None
    if not isinstance(report, dict) or report.get("probe") != "host_compatibility":
        raise SmokeError("probe report is not a host_compatibility document")
    steps = report.get("steps")
    if not isinstance(steps, dict):
        raise SmokeError("probe report has no steps object")
    missing = [name for name in PROBE_STEPS if name not in steps]
    if missing:
        raise SmokeError("probe report missing steps: " + ", ".join(missing))
    failures = []
    for name in PROBE_STEPS:
        step = steps[name]
        if isinstance(step, dict) and step.get("ok") is True:
            continue
        detail = ""
        if isinstance(step, dict):
            detail = step.get("error") or step.get("body") or step.get("http_status") or ""
        failures.append(f"{name}: {detail}" if detail else f"{name}: not ok")
    if report.get("ok") is not True or failures:
        raise SmokeError("probe failed — " + "; ".join(failures))
    return report


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description="Run the participant-image host-compatibility smoke against a target Host."
    )
    parser.add_argument(
        "--image",
        required=True,
        help="image reference without tag/digest, e.g. ghcr.io/proofmesh-org/proofmesh-verifier",
    )
    parser.add_argument("--digest", required=True, help="index digest to pin: sha256:<64 hex>")
    parser.add_argument(
        "--url", default=os.getenv("PROOFMESH_URL"), help="target Host base URL (default $PROOFMESH_URL)"
    )
    parser.add_argument("--token-file", help="host-side verifier token file (0600)")
    parser.add_argument(
        "--token-env", default="PROOFMESH_TOKEN", help="environment variable holding the token"
    )
    parser.add_argument(
        "--timeout", type=int, default=600, help="docker run timeout in seconds (default 600)"
    )
    args = parser.parse_args(argv)

    validate_image(args.image)
    validate_digest(args.digest)
    if not args.url:
        raise SmokeError("set --url or PROOFMESH_URL")
    host = validate_host_url(args.url)
    token = read_token(args.token_file, args.token_env)

    health = read_host_health(host, token)
    if health and health.get("status") == 200:
        print(
            f"target Host: {args.url} version={health.get('version')} component={health.get('component')}"
        )
    else:
        print(
            "warning: /api/health did not answer 200 (credentials or line mismatch); the probe remains the gate",
            file=sys.stderr,
        )

    completed = run_probe(
        image=args.image,
        digest=args.digest,
        url=args.url,
        token=token,
        timeout=args.timeout,
    )
    if completed.returncode != 0:
        try:
            parse_probe_report(completed.stdout)
            reason = "probe exited non-zero despite an ok-looking report"
        except SmokeError as exc:
            reason = str(exc)
        stderr_tail = completed.stderr.strip().splitlines()[-1] if completed.stderr.strip() else ""
        detail = f": {reason}" if reason else ""
        hint = f" (stderr: {stderr_tail})" if stderr_tail else ""
        raise SmokeError(f"probe exited with code {completed.returncode}{detail}{hint}")
    report = parse_probe_report(completed.stdout)
    steps = report["steps"]
    claim = steps["claim"]
    print("smoke PASS: heartbeat + admission + claim all answered 2xx")
    print(
        f"  worker: {report.get('worker_id')} version={report.get('worker_version')} "
        f"protocol={report.get('protocol_version')} tier={report.get('tier')}"
    )
    if claim.get("claimed_job"):
        print(
            f"  warning: the probe claimed job {claim.get('job_id')}; it is not run and "
            "the Host reclaims the lease when it expires"
        )
    print(
        "note: the full release gate additionally requires the real-worker first-self-check "
        "acceptance (docs/IMAGE_RELEASE.md, 发布前冒烟)"
    )
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except SmokeError as exc:
        print(f"release smoke FAILED: {exc}", file=sys.stderr)
        sys.exit(1)