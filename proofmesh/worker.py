"""Run local Lean checks for a ProofMesh Host over outbound HTTP(S)."""

import argparse
import json
import logging
import math
import os
import secrets
import subprocess
import sys
import threading
import time
from dataclasses import asdict
from http.client import HTTPException
from urllib.error import HTTPError
from urllib.parse import quote, urlsplit
from urllib.request import Request, build_opener

from . import __version__
from .local_config import add_l1_options, add_local_options, load_verifier_config, resolve_local_paths
from .import_gap import NoRedirect
from .updater import build_upgrade_spec, is_newer_version, normalize_version, perform_upgrade
from .verifier import Verifier, VerifyResult
from .verifier_modules import image_inventory, project_inventory
from .verifier_pool import worker_identity


LOG = logging.getLogger(__name__)
TRANSPORT_ERRORS = (OSError, HTTPException, ValueError)


class VerifierWorker:
    def __init__(self, url, *, token=None, worker_id=None, backend=None, project_dir=None, l2_image=None,
                 max_concurrency=1, l1_timeout=None, l2_timeout=None, poll_wait=15, heartbeat_interval=15,
                 lean_bin=None, only_own=False, goldbach_repo=None, toolkit_dir=None, auto_update=False,
                 update_source=None, update_cooldown=300, argv=None, upgrader=None, reexec=None,
                 l1_sandbox=None, l1_image=None, l1_memory_limit=None, unsafe_host_l1=False):
        if update_source is not None:
            build_upgrade_spec("1.0.0", update_source)
        if not math.isfinite(update_cooldown) or update_cooldown < 0:
            raise ValueError("update cooldown must be finite and nonnegative")
        self.auto_update = auto_update
        self.update_source = update_source
        self.update_cooldown = update_cooldown
        self._argv = list(argv or ())
        self._upgrader = upgrader or perform_upgrade
        self._reexec = reexec or self._restart
        self._pending_update = None
        self._update_cooldown_until = 0
        if type(only_own) is not bool:
            raise ValueError("only_own must be boolean")
        self.only_own = only_own
        parsed = urlsplit(url)
        if parsed.scheme not in ("http", "https") or not parsed.hostname or parsed.username is not None:
            raise ValueError("expected an HTTP(S) Host URL")
        if not 0 <= poll_wait <= 30 or not math.isfinite(heartbeat_interval) or heartbeat_interval <= 0:
            raise ValueError("invalid poll wait or heartbeat interval")
        self.verifier = Verifier(backend=backend, project_dir=project_dir, l2_image=l2_image, lean_bin=lean_bin,
                                 l1_sandbox=l1_sandbox, l1_image=l1_image, l1_memory_limit=l1_memory_limit,
                                 require_l1_sandbox=True, unsafe_host_l1=unsafe_host_l1, toolkit_dir=toolkit_dir, goldbach_repo=goldbach_repo,
                                 max_concurrency=max_concurrency, l1_timeout=l1_timeout, l2_timeout=l2_timeout)
        self.url = url.rstrip("/")
        self.token = token
        self.worker_id = worker_id or "w-" + secrets.token_hex(4)
        worker_identity(self.worker_id, self.verifier.backend)
        self.max_concurrency = max_concurrency
        self.poll_wait = poll_wait
        self.heartbeat_interval = heartbeat_interval
        self.kinds = ["L1", "AXIOMS"] + (["L2"] if self.verifier.l2_image else [])
        self.stop_event = threading.Event()
        self._threads = []
        self._active = 0
        self._in_flight = 0  # Includes long polls that may still return a leased job.
        self._lock = threading.Condition()
        self._opener = build_opener(NoRedirect)

    def _post(self, path, payload, timeout=10):
        headers = {"Content-Type": "application/json"}
        if self.token:
            headers["Authorization"] = "Bearer " + self.token
        req = Request(self.url + "/api/verifiers/" + path, data=json.dumps(payload).encode(), headers=headers)
        try:
            with self._opener.open(req, timeout=timeout) as response:
                return json.load(response)
        except HTTPError as exc:
            exc.close()
            raise

    def _heartbeat(self):
        with self._lock:
            active = self._active
        capabilities = {"kinds": self.kinds, "only_own": self.only_own}
        if self.verifier.backend == "lean":
            images = {}
            for image in (self.verifier.l1_image if self.verifier.active_sandbox == "docker" else None,
                          self.verifier.l2_image):
                if image and image not in images:
                    try:
                        images[image] = image_inventory(image)
                    except (OSError, subprocess.SubprocessError, ValueError):
                        LOG.warning("Could not scan verifier image %s for extension modules", image)
                        images[image] = {"modules": []}
            capabilities.update(images[self.verifier.l1_image] if self.verifier.active_sandbox == "docker"
                                else project_inventory(self.verifier.project_dir))
            if self.verifier.l2_image:
                capabilities["l2_modules"] = images[self.verifier.l2_image]["modules"]
        response = self._post("heartbeat", dict(worker_id=self.worker_id, backend=self.verifier.backend,
                              max_concurrency=self.max_concurrency, active_jobs=active, worker_version=__version__,
                              capabilities=capabilities))
        if (self.auto_update and isinstance(response, dict) and response.get("update_available") is True
                and is_newer_version(__version__, response.get("host_version"))):
            with self._lock:
                if time.monotonic() >= self._update_cooldown_until:
                    self._pending_update = normalize_version(response["host_version"])

    def _restart(self):
        command = [sys.executable, "-m", "proofmesh.cli", "verifier-worker", *self._argv]
        # Keep the original cwd for relative CLI paths, but import the verified
        # installation even if the worker was started from an older checkout.
        if os.name == "nt":
            env = dict(os.environ, PYTHONSAFEPATH="1")
            env.pop("PYTHONPATH", None)
            subprocess.Popen(command, env=env)
        else:
            os.environ["PYTHONSAFEPATH"] = "1"
            os.environ.pop("PYTHONPATH", None)
            os.execv(sys.executable, command)

    def _drain_and_upgrade(self):
        with self._lock:
            target = self._pending_update
            if not target:
                return
            # Continue regular heartbeats during long compiles.
            self._lock.wait_for(lambda: not self._in_flight or self.stop_event.is_set(),
                                timeout=self.heartbeat_interval)
            if self._in_flight or self.stop_event.is_set():
                return
        try:
            result = self._upgrader(target, source=self.update_source)
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            result = {"ok": False, "error": str(exc)}
        if not result["ok"]:
            LOG.warning("Upgrade to %s failed: %s", target, result.get("error"))
            with self._lock:
                self._update_cooldown_until = time.monotonic() + self.update_cooldown
                self._pending_update = None
                self._lock.notify_all()
            return
        with self._lock:
            if self.stop_event.is_set():
                return
            self.stop_event.set()
            self._lock.notify_all()
        for thread in self._threads:
            if thread is not threading.current_thread():
                thread.join()
        self._reexec()

    def _keep_lease(self, done, path, ownership, ttl):
        while not done.wait(max(1, ttl / 3)):
            try:
                self._post(path + "/heartbeat", ownership)
            except TRANSPORT_ERRORS as exc:
                if isinstance(exc, HTTPError) and exc.code in (404, 409):
                    return
                LOG.warning("Job heartbeat failed (%s)", type(exc).__name__)

    def _execute(self, job):
        imports = job["allowed_imports"]
        if job["kind"] == "AXIOMS":
            return self.verifier.check_axioms(job["source"], job["audit_target"], allowed_imports=imports)
        kwargs = dict(target_module=job["target_module"], allowed_imports=imports)
        if job["kind"] == "L2":
            return self.verifier.preflight(job["source"], job["expected_signature"], **kwargs)
        return self.verifier.verify(job["source"], job["expected_signature"], allow_sorry=job["allow_sorry"],
                                    audit_target=job.get("audit_target"), **kwargs)

    def run_once(self, wait_seconds=0):
        with self._lock:
            if self._pending_update or self.stop_event.is_set():
                return False
            self._in_flight += 1
        try:
            return self._claim_and_execute(wait_seconds)
        finally:
            with self._lock:
                self._in_flight -= 1
                self._lock.notify_all()

    def _claim_and_execute(self, wait_seconds):
        job = self._post("jobs/claim", dict(worker_id=self.worker_id, backend=self.verifier.backend,
                         kinds=self.kinds, wait_seconds=wait_seconds, only_own=self.only_own), timeout=wait_seconds + 10)["job"]
        if job is None:
            return False
        path = "jobs/" + quote(job["job_id"], safe="")
        ownership = dict(worker_id=self.worker_id, lease_epoch=job["lease_epoch"])
        done = threading.Event()
        keeper = threading.Thread(target=self._keep_lease, args=(done, path, ownership, job["lease_ttl"]),
                                  name="proofmesh-job-lease")
        with self._lock:
            self._active += 1
        keeper.start()
        try:
            try:
                result = self._execute(job)
            except (OSError, ValueError) as exc:
                backend = "docker" if job["kind"] == "L2" else self.verifier.backend
                result = VerifyResult.failure(backend, str(exc))
            for delay in (1, 2, 4):
                try:
                    self._post(path + "/complete", dict(**ownership, result=asdict(result)))
                    return True
                except TRANSPORT_ERRORS as exc:
                    if isinstance(exc, HTTPError) and 400 <= exc.code < 500:
                        raise
                    if delay == 4 or self.stop_event.wait(delay):
                        raise
        finally:
            done.set()
            keeper.join()
            with self._lock:
                self._active -= 1

    def _loop(self, *, heartbeat=False):
        delay = 1
        while not self.stop_event.is_set():
            try:
                if heartbeat:
                    self._heartbeat()
                    if self._pending_update:
                        self._drain_and_upgrade()
                    else:
                        self.stop_event.wait(self.heartbeat_interval)
                elif not self.run_once(self.poll_wait):
                    with self._lock:
                        self._lock.wait_for(lambda: not self._pending_update or self.stop_event.is_set())
                    if not self.poll_wait:
                        self.stop_event.wait(0.1)
                delay = 1
            except TRANSPORT_ERRORS as exc:
                LOG.warning("%s failed (%s), retrying in %ss", "Heartbeat" if heartbeat else "Claim or completion",
                            type(exc).__name__, delay)
                self.stop_event.wait(delay)
                delay = min(delay * 2, 15)

    def start(self):
        if self._threads:
            return self
        self.stop_event.clear()
        self._threads = [threading.Thread(target=self._loop, name=f"proofmesh-slot-{i}")
                         for i in range(self.max_concurrency)]
        self._threads.append(threading.Thread(target=self._loop, kwargs={"heartbeat": True}, name="proofmesh-heartbeat"))
        for thread in self._threads:
            thread.start()
        return self

    def stop(self):
        with self._lock:
            self.stop_event.set()
            self._lock.notify_all()
        for thread in self._threads:
            thread.join()
        self._threads.clear()

    def __enter__(self):
        return self.start()

    def __exit__(self, *exc):
        self.stop()


def main(argv=None):
    parser = argparse.ArgumentParser(prog="proofmesh verifier-worker", description=__doc__)
    add_local_options(parser)
    add_l1_options(parser)
    parser.add_argument("--url")
    parser.add_argument("--worker-id")
    parser.add_argument("--token")
    parser.add_argument("--backend", choices=("lean", "mock"))
    parser.add_argument("--only-own", action=argparse.BooleanOptionalAction, default=None)
    parser.add_argument("--max-concurrency", type=int)
    parser.add_argument("--l1-timeout", type=int)
    parser.add_argument("--l2-timeout", type=int)
    parser.add_argument("--poll-wait", type=float)
    parser.add_argument("--heartbeat-interval", type=float)
    parser.add_argument("--once", action="store_true")
    parser.add_argument("--auto-update", action="store_true")
    parser.add_argument("--update-source", help="trusted local directory or HTTPS git repository")
    parser.add_argument("--update-cooldown", type=float, default=300)
    argv = list(sys.argv[1:] if argv is None else argv)
    args = parser.parse_args(argv)
    try:
        config = load_verifier_config(args.config, auto_discover=not args.no_auto_discover)
        paths = resolve_local_paths(args, config)
        keys = ("backend", "worker_id", "max_concurrency", "l1_timeout", "l2_timeout", "poll_wait",
                "heartbeat_interval", "only_own", "l1_sandbox", "l1_image", "l1_memory_limit",
                "unsafe_host_l1", "l2_image")
        options = {key: config[key] for key in keys if key in config}
        for key in keys:
            value = getattr(args, key)
            if key == "unsafe_host_l1":
                if value:
                    options[key] = True
            elif value is not None:
                options[key] = value
        url = args.url or config.get("url") or os.getenv("PROOFMESH_URL")
        if not url:
            raise ValueError("set --url, verifier config url, or PROOFMESH_URL")
        token = args.token if args.token is not None else config.get("token")
        if token is None:
            token = os.getenv(config.get("token_env", "PROOFMESH_TOKEN"))
        worker = VerifierWorker(url, token=token, project_dir=paths["lean_project"],
                                lean_bin=paths["lean_bin"], toolkit_dir=paths["toolkit_dir"],
                                goldbach_repo=paths["goldbach_repo"], auto_update=args.auto_update,
                                update_source=args.update_source, update_cooldown=args.update_cooldown,
                                argv=argv, **options)
    except ValueError as exc:
        parser.error(str(exc))
    if args.once:
        worker._heartbeat()
        worker._drain_and_upgrade()
        worker.run_once()
    else:
        try:
            with worker:
                worker.stop_event.wait()
        except KeyboardInterrupt:
            pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
