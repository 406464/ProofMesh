"""Install and switch a systemd-managed ProofMesh Host from the deployment account."""

import argparse
from contextlib import contextmanager
from http.client import HTTPException
import json
import math
import os
from pathlib import Path
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import time
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener
import venv

from .updater import normalize_version, perform_upgrade


class ApprovalPersistenceError(Exception):
    """The approval may have been renamed into place before directory sync failed."""


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


@contextmanager
def control(path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(5)
        client.connect(str(path))
        with client.makefile("rb") as stream:
            def command(name):
                client.sendall(name.encode("ascii") + b"\n")
                reply = json.loads(stream.readline(4096))
                fields = {"phase": str, "ready": bool, "pid": int, "port": int, "venv": str,
                          "version": str, "mode": str}
                if (not isinstance(reply, dict)
                        or any(type(reply.get(key)) is not kind for key, kind in fields.items())
                        or "journal" not in reply or not isinstance(reply["journal"], (str, type(None)))
                        or reply["phase"] not in ("serving", "draining", "sealed", "stopping", "starting")):
                    raise ValueError("invalid Host control response")
                return reply
            yield command


def sync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def select_release(root, release):
    # Both entries are on the same filesystem. Never modify a running venv.
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        link = Path(tmp) / "current"
        link.symlink_to(release)
        link.replace(root / "current")
        sync_directory(root)


class Deployment:
    def __init__(self, args, lock_fd=None):
        self.root = args.root.resolve()
        self.current = self.root / "current"
        self.journal = self.root / "upgrade.json"
        self.args = args
        self.lock_fd = lock_fd

    def systemctl(self, *args):
        command = ["systemctl", *(["--user"] if self.args.user else []), *args, "--", self.args.unit]
        # A surviving systemctl child still owns the deployment lock until its job finishes.
        inherited = () if self.lock_fd is None else (self.lock_fd,)
        return subprocess.check_output(command, text=True, pass_fds=inherited).strip()

    def bind_target(self, saved=None):
        defaults = dict(unit="proofmesh.service", user=False, port=8765, socket="/run/proofmesh/upgrade.sock")
        if saved is not None:
            if (not isinstance(saved, dict) or any(type(saved.get(k)) is not type(v) for k, v in defaults.items())
                    or not saved["unit"] or not 0 < saved["port"] < 65536 or not Path(saved["socket"]).is_absolute()
                    or (saved["user"] and saved.get("uid") != os.geteuid())):
                raise ValueError("invalid systemd target in upgrade journal")
        target = {}
        for name, default in defaults.items():
            option = getattr(self.args, name)
            if name == "socket" and option is not None:
                option = str(Path(option).absolute())
            if saved is not None and option is not None and option != saved[name]:
                raise ValueError(f"--{name} conflicts with the recorded systemd target")
            value = default if option is None else option
            if saved is not None:
                value = saved[name]
            target[name] = value
            setattr(self.args, name, value)
        if not target["unit"] or any(c in target["unit"] for c in "*?[]"):
            raise ValueError("expected a single systemd unit name")
        if target["user"]:
            target["uid"] = os.geteuid()
        return target

    def write_journal(self, record):
        staged = self.root / "upgrade.json.tmp"
        with staged.open("w") as stream:
            json.dump(record, stream)
            # The service account reads release metadata on startup. Only the deployer writes it.
            os.fchmod(stream.fileno(), 0o644)
            stream.flush()
            os.fsync(stream.fileno())
        staged.replace(self.journal)
        sync_directory(self.root)

    def check_identity(self, status, version):
        if Path(status["venv"]) != self.current.resolve(strict=True):
            raise ValueError("running Host installation does not match current")
        if status["journal"] != str(self.journal) or status["version"] != version:
            raise ValueError("Host upgrade journal or version does not match deployment")
        if str(status["pid"]) != self.systemctl("show", "--property=MainPID", "--value"):
            raise ValueError("control socket does not belong to the selected unit")

    def check_configuration(self, status, version, mode):
        self.check_identity(status, version)
        if status["port"] != self.args.port or status["mode"] != mode:
            raise ValueError("Host port or verifier mode does not match deployment")

    def check(self, status, version, mode):
        self.check_configuration(status, version, mode)
        request = Request(f"http://127.0.0.1:{self.args.port}/api/health")
        token = os.environ.get("PROOFMESH_UPGRADE_TOKEN")
        if token:
            request.add_header("Authorization", "Bearer " + token)
        # A local health credential must never follow redirects or environment proxies.
        with build_opener(ProxyHandler({}), NoRedirect()).open(request, timeout=3) as response:
            health = json.load(response)
        if (not isinstance(health, dict) or health.get("ok") is not True
                or health.get("version") != version or health.get("verifier_mode") != mode):
            raise ValueError("HTTP health version or verifier mode mismatch")

    def approve_release(self, record, side, deadline):
        approved = dict(record, approved_release=side)
        if side == "new":
            approved["activation_requested"] = True
        while True:
            try:
                self.write_journal(approved)
                break
            except OSError as exc:
                if time.monotonic() >= deadline:
                    raise ApprovalPersistenceError("could not persist Host approval; retry --recover") from exc
                time.sleep(0.25)
        record.update(approved)

    def ready(self, version, mode, *, record, side):
        deadline = time.monotonic() + self.args.health_timeout
        while True:
            try:
                with control(self.args.socket) as command:
                    state = command("status")
                    self.check(state, version, mode)
                    if state["phase"] not in ("serving", "starting"):
                        raise ValueError("unexpected Host phase")
                    self.approve_release(record, side, deadline)
                    # Confirm the same live process after the approval became durable.
                    state = command("activate" if state["phase"] == "starting" else "status")
                    if state["phase"] != "serving":
                        raise ValueError("unexpected Host phase")
                    return
            except (OSError, ValueError, RecursionError, HTTPException, subprocess.CalledProcessError) as exc:
                if time.monotonic() >= deadline:
                    raise RuntimeError(f"Host readiness failed for {version}") from exc
                time.sleep(0.25)

    def prepare(self, version):
        # The systemd service runs as a different user from the deployment CLI.
        previous_umask = os.umask(0o022)
        try:
            releases = self.root / "releases"
            releases.mkdir(exist_ok=True)
            release = Path(tempfile.mkdtemp(prefix=version + "-", dir=releases))
            release.chmod(0o755)
            venv.EnvBuilder(with_pip=True).create(release)
            result = perform_upgrade(version, source=self.args.source, python_executable=str(release / "bin/python"))
        finally:
            os.umask(previous_umask)
        if not result["ok"]:
            raise RuntimeError(f"installation failed: {result['error']}")
        subprocess.run([release / "bin/proofmesh-server", "--help"], cwd=release, check=True,
                       stdout=subprocess.DEVNULL)
        # Exercise the documented recovery entry point without a live deployment or journal.
        with tempfile.TemporaryDirectory() as empty_root:
            subprocess.run([release / "bin/proofmesh-host-upgrade", "--recover", "--root", empty_root],
                           cwd=release, check=True, stdout=subprocess.DEVNULL)
        return release

    def prune_releases(self):
        releases = self.root / "releases"
        active = self.current.resolve(strict=True)
        if releases.is_symlink() or active.parent != releases:
            return
        previous = [path for path in releases.iterdir()
                    if path != active and not path.is_symlink() and path.is_dir()]
        previous.sort(key=lambda path: (path.stat().st_mtime_ns, path.name), reverse=True)
        for path in previous[2:]:
            def on_error(func, target, exc):
                if not os.path.islink(target):
                    mode = stat.S_IWRITE | stat.S_IREAD | (stat.S_IEXEC if os.path.isdir(target) else 0)
                    os.chmod(target, mode)
                parent = os.path.dirname(target)
                if parent and os.path.isdir(parent):
                    os.chmod(parent, os.stat(parent).st_mode | stat.S_IWRITE)
                func(target)

            try:
                if sys.version_info >= (3, 12):
                    shutil.rmtree(path, onexc=on_error)
                else:
                    shutil.rmtree(path, onerror=lambda f, p, ei: on_error(f, p, ei[1]))
            except FileNotFoundError:
                continue
            except OSError as exc:
                print(f"Warning: failed to prune release {path}: {exc}", file=sys.stderr)

    def switch(self, version):
        if self.journal.exists():
            raise ValueError("interrupted upgrade: run --recover")
        if not self.current.is_symlink():
            raise ValueError("current must point to the active Host venv")
        target = self.bind_target()
        old = self.current.resolve(strict=True)
        with control(self.args.socket) as command:
            before = command("status")
            previous = before["version"]
            mode = before["mode"]
            self.check(before, previous, mode)
        if version == previous and not (self.args.source and Path(self.args.source).is_dir()):
            print(f"Host already runs {version}")
            return
        pairs = (self.root / "compatible-releases").read_text().splitlines()
        if [previous, version] not in [line.split() for line in pairs]:
            raise ValueError(f"untested database compatibility: {previous} -> {version}")
        release = self.prepare(version)
        record = dict(old=str(old), new=str(release), previous=previous, target=version, mode=mode,
                      systemd=target, activation_requested=False)
        with control(self.args.socket) as command:
            live = command("status")
            if live["pid"] != before["pid"] or live["mode"] != mode or live["phase"] != "serving":
                raise ValueError("Host changed during installation")
            started = time.monotonic()
            state = command("drain")
            while not state["ready"]:
                if time.monotonic() - started >= self.args.drain_timeout:
                    raise RuntimeError(f"drain timed out: {state}")
                time.sleep(0.2)
                state = command("status")
            print(f"Host drained in {time.monotonic() - started:.2f}s", flush=True)
            self.write_journal(record)
            if command("commit-stop")["phase"] != "stopping":
                raise RuntimeError("Host did not confirm cutover")
            cutover = time.monotonic()
            self.systemctl("stop")
        try:
            select_release(self.root, release)
            self.systemctl("start")
            self.ready(version, mode, record=record, side="new")
        except (OSError, RuntimeError, subprocess.CalledProcessError):
            self.restore(record)
            raise
        self.journal.unlink()
        sync_directory(self.root)
        self.prune_releases()
        print(f"Host upgraded from {previous} to {version}; stop through readiness {time.monotonic() - cutover:.2f}s")

    def stopped_unit_state(self):
        fields = "LoadState,ActiveState,SubState,MainPID,ControlPID,Job,ControlGroup,TasksCurrent"
        output = self.systemctl("show", "--all", "--property=" + fields)
        state = dict(line.split("=", 1) for line in output.splitlines())
        phase = state.get("ActiveState"), state.get("SubState")
        # MainPID alone misses children that survived the Host. A retained cgroup
        # needs an explicit zero task count, including its descendant groups.
        empty_group = state.get("ControlGroup") == "" or state.get("TasksCurrent") == "0"
        if (state.get("LoadState") == "loaded" and phase in (("inactive", "dead"), ("failed", "failed"))
                and state.get("MainPID") == state.get("ControlPID") == "0"
                and state.get("Job") == "" and empty_group):
            return state["ActiveState"]
        return None

    def start_previous(self):
        stopped = self.stopped_unit_state()
        # Unlike show, list-units does not load an inactive unit. Once unloaded,
        # systemd has already discarded its start counter and reset-failed would fail.
        if stopped == "failed" or (stopped == "inactive" and self.systemctl("list-units", "--all", "--no-legend")):
            self.systemctl("reset-failed")
        self.systemctl("start")

    def restore(self, record):
        # A newly started candidate only accepts health requests until ready().
        # If activation succeeded but its acknowledgement was lost, members may
        # already be working. Leave the journal for recovery instead of killing them.
        try:
            with control(self.args.socket) as command:
                state = command("status")
        except (OSError, ValueError, RecursionError) as exc:
            if record["activation_requested"]:
                socket_unavailable = isinstance(exc, (FileNotFoundError, ConnectionRefusedError))
                stopped = self.stopped_unit_state() if socket_unavailable else None
                if stopped is None:
                    raise RuntimeError("candidate activation uncertain; retry --recover") from exc
            else:
                self.systemctl("stop")
        else:
            # Identity errors must propagate, even before an activation request.
            # A changed port or verifier mode can be the reason readiness failed.
            self.check_identity(state, record["target"])
            if state["phase"] != "starting" or record.get("approved_release") == "new":
                raise RuntimeError("candidate may be serving; retry --recover")
            self.systemctl("stop")
        select_release(self.root, record["old"])
        self.start_previous()
        self.ready(record["previous"], record["mode"], record=record, side="old")
        self.journal.unlink()
        sync_directory(self.root)
        print(f"Restored Host {record['previous']}", flush=True)

    def recover(self):
        if not self.journal.exists():
            print("No pending Host upgrade")
            return
        record = json.loads(self.journal.read_text())
        if (not isinstance(record, dict) or not isinstance(record.get("systemd"), dict)
                or type(record.get("activation_requested")) is not bool
                or any(not isinstance(record.get(k), str) for k in ("old", "new", "mode", "target", "previous"))):
            raise ValueError("upgrade journal lacks deployment identity or activation state; inspect it before recovery")
        self.bind_target(record["systemd"])
        if not self.current.is_symlink() or self.current.resolve() not in (Path(record["old"]), Path(record["new"])):
            raise ValueError("current points outside the interrupted switch")
        target_selected = self.current.resolve() == Path(record["new"])
        version = record["target"] if target_selected else record["previous"]
        # A crash before stop may have left the original Host serving requests.
        # A crash after activation may also have left a healthy serving target.
        if not target_selected:
            try:
                with control(self.args.socket) as command:
                    state = command("status")
                    if state["phase"] == "stopping":
                        self.check_configuration(state, version, record["mode"])
                        self.systemctl("stop")
            except (FileNotFoundError, ConnectionRefusedError):
                pass
        try:
            if target_selected:
                self.systemctl("start")
            else:
                self.start_previous()
            self.ready(version, record["mode"], record=record, side="new" if target_selected else "old")
        except (RuntimeError, subprocess.CalledProcessError):
            if not target_selected:
                raise
            self.restore(record)
            return
        self.journal.unlink()
        sync_directory(self.root)
        if target_selected:
            self.prune_releases()
        print(f"Recovered Host {version}")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--version", type=normalize_version)
    action.add_argument("--recover", action="store_true")
    parser.add_argument("--root", type=Path, default=Path("/opt/proofmesh"))
    parser.add_argument("--socket", type=Path)
    parser.add_argument("--user", action="store_true", default=None, help="manage a user-level systemd unit")
    parser.add_argument("--unit")
    parser.add_argument("--source", help="trusted local checkout or HTTPS Git repository")
    parser.add_argument("--port", type=int)
    parser.add_argument("--drain-timeout", type=float, default=1200)
    parser.add_argument("--health-timeout", type=float, default=30)
    args = parser.parse_args(argv)
    if not sys.platform.startswith("linux"):
        parser.error("Host release switching requires Linux and systemd")
    import fcntl
    if not all(math.isfinite(t) and t > 0 for t in (args.drain_timeout, args.health_timeout)):
        parser.error("timeouts must be finite and positive")
    try:
        with (args.root / "upgrade.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            deploy = Deployment(args, lock.fileno())
            if args.recover:
                deploy.recover()
            else:
                deploy.switch(args.version)
    except (ApprovalPersistenceError, OSError, RuntimeError, ValueError, subprocess.CalledProcessError) as exc:
        parser.exit(1, f"Host upgrade failed: {exc}\n")


if __name__ == "__main__":
    main()
