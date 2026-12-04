"""Run the pinned Goldbach compiler and certificate checker in disposable containers."""

import base64
import hashlib
import json
import re
import subprocess
import tempfile
from pathlib import Path

from .admission import IMAGE, PROBES, digest
from .guard import check_lean_source
from .verifier import LEAN_OPTIONS, _sandbox_timeouts, docker_task_volume


COMMUNITY_PROBE = "Conjectures.Demo.ProofMeshBaseline"
CERT_MODULE = re.compile(r"Conjectures\.[A-Z][A-Za-z0-9]*\.[A-Z][A-Za-z0-9]*")
DEPENDENCY = re.compile(r"[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z][A-Za-z0-9_]*)*")
KPROOF_MAGIC = b"KPRF\x01"
MAX_KPROOF_BYTES = 8 * 1024 * 1024


_IDENTITY_PROBE = """
set -eu
test "$(id -u)" -ne 0
test ! -w .
test ! -S /var/run/docker.sock
test "$(cat lean-toolchain)" = "$1"
test "$(sha256sum lake-manifest.json | cut -d' ' -f1)" = "$2"
test "$(lake env lean --short-version)" = "${1##*:v}"
"""


_CERTIFICATE = """
set -eu
umask 022
module=$1
relative=$2
overlays=$3
shift 3
if [ -n "$overlays" ]; then export LEAN_PATH="$overlays${LEAN_PATH:+:$LEAN_PATH}"; fi
build=/tmp/proofmesh-build
mkdir -p "$build/$(dirname "$relative")"
cp /proofmesh-in/source.lean "$build/$relative.lean"
lean "$@" -R "$build" -o "$build/$relative.olean" "$build/$relative.lean"
export LEAN_PATH="$build${LEAN_PATH:+:$LEAN_PATH}"
checker=.lake/build/bin/checklemma
statement=/proofmesh-in/statement.txt
if ! "$checker" "$module" "$statement" check >/proofmesh-out/check.log 2>&1; then
    cat /proofmesh-out/check.log
    exit 1
fi
grep -q '^MODULES ' /proofmesh-out/check.log
dependencies=$(sed -n 's/^MODULES //p' /proofmesh-out/check.log)
set --
for dependency in $dependencies; do
    test "$dependency" != "$module" || continue
    case "$dependency" in ''|*[!A-Za-z0-9_.]*) exit 1;; esac
    dep_path="/proofmesh-out/$dependency.kproof"
    "$checker" --export-kproof "$dependency" "$dep_path"
    printf '%s\\n' "$dependency"
    set -- "$@" "$dep_path"
done >/proofmesh-out/dependencies
leaf=/proofmesh-out/leaf.kproof
"$checker" --export-kproof "$module" "$leaf"
"$checker" --check-kproof "$module" "$statement" check "$leaf" "$@"
"""


def _docker(image, args, *, timeout, memory, cpus, mounts=(), overlays=()):
    if not isinstance(image, str) or not IMAGE.fullmatch(image):
        raise ValueError("Goldbach verifier images must use an approved SHA-256 digest")
    inner, kill_after, outer = _sandbox_timeouts(timeout)
    command = ["docker", "run", "--rm", "--pull=never", "--network", "none", "--read-only",
               "--pids-limit", "128", "--cpus", str(cpus), "--memory", memory, "--memory-swap", memory,
               "--ulimit", "fsize=268435456:268435456", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
               "--user", "1000:1000", "--tmpfs", "/tmp:rw,nosuid,nodev,noexec,size=256m"]
    for host, guest, readonly in mounts:
        command.extend(docker_task_volume(host, guest, readonly=readonly))
    for host, guest in overlays:
        command.extend(docker_task_volume(host, guest, readonly=True, shared=True))
    command.extend((image, "timeout", f"--kill-after={kill_after}", str(inner), *args))
    with tempfile.TemporaryFile() as log:
        result = subprocess.run(command, stdout=log, stderr=subprocess.STDOUT, timeout=outer, check=False)
        if result.returncode:
            log.seek(0)
            diagnostic = log.read(1024).decode("utf-8", errors="replace").strip()
            raise ValueError(f"Goldbach container failed (exit {result.returncode}): {diagnostic}")


def _read_artifact(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError("missing or invalid KProof file")
    with path.open("rb") as stream:
        data = stream.read(MAX_KPROOF_BYTES + 1)
    if len(data) > MAX_KPROOF_BYTES or not data.startswith(KPROOF_MAGIC) or len(data) <= len(KPROOF_MAGIC):
        raise ValueError("invalid or oversized KProof file")
    return data


def _dependency_digest(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError("missing KProof dependency")
    with path.open("rb") as stream:
        if stream.read(len(KPROOF_MAGIC)) != KPROOF_MAGIC:
            raise ValueError("invalid KProof dependency")
        stream.seek(0)
        return hashlib.file_digest(stream, "sha256").hexdigest()


def certificate(verifier, source, module, statement, allowed_imports, *, overlays=()):
    if not isinstance(module, str) or not CERT_MODULE.fullmatch(module):
        raise ValueError("invalid Goldbach proof module")
    guard = check_lean_source(source, allowed_imports=set(allowed_imports), target_module=module, forbid_global_simp=True)
    if not guard.ok:
        raise ValueError("merged source failed certificate guard: " + ", ".join(guard.errors)[:600])
    with tempfile.TemporaryDirectory(prefix="proofmesh-kproof-") as temporary:
        inputs, outputs = (Path(temporary).resolve() / name for name in ("input", "output"))
        inputs.mkdir(mode=0o755)
        inputs.chmod(0o755)
        outputs.mkdir()
        outputs.chmod(0o777)
        for name, value in (("source.lean", source), ("statement.txt", statement)):
            path = inputs / name
            path.write_bytes(value.encode("utf-8"))
            path.chmod(0o644)
        mounts = [(path, f"/tmp/proofmesh-overlay-{i}") for i, path in enumerate(overlays)]
        _docker(verifier.l1_image, ["lake", "env", "sh", "-c", _CERTIFICATE, "proofmesh-certificate", module,
                                  module.replace(".", "/"), ":".join(guest for _, guest in mounts),
                                  f"--threads={verifier.l1_cpus}", *LEAN_OPTIONS],
                timeout=verifier.l2_timeout, memory=verifier.l1_memory_limit, cpus=verifier.l1_cpus,
                mounts=((inputs, "/proofmesh-in", True), (outputs, "/proofmesh-out", False)), overlays=mounts)
        proof = _read_artifact(outputs / "leaf.kproof")
        listing = outputs / "dependencies"
        if listing.is_symlink() or not listing.is_file() or listing.stat().st_size > 128 * 1024:
            raise ValueError("invalid KProof dependency list")
        dependencies = []
        for name in listing.read_text(encoding="utf-8").splitlines():
            if not DEPENDENCY.fullmatch(name):
                raise ValueError("invalid KProof dependency name")
            dependencies.append(dict(module=name, sha256=_dependency_digest(outputs / (name + ".kproof"))))
    return dict(source_sha256=digest(source.encode("utf-8")), kproof_sha256=digest(proof),
                kproof=base64.b64encode(proof).decode("ascii"), dependencies=dependencies)


def verify_image_baseline(verifier, image, baseline):
    if not isinstance(image, str) or not IMAGE.fullmatch(image):
        raise ValueError("admission requires a Docker sandbox and an approved digest")
    inspect = ["docker", "image", "inspect", image]
    result = subprocess.run(inspect, capture_output=True, timeout=15, check=False)
    if result.returncode:
        subprocess.run(["docker", "pull", image], timeout=1800, check=True)
        result = subprocess.run(inspect, capture_output=True, timeout=15, check=True)
    metadata, = json.loads(result.stdout)
    label = (metadata["Config"].get("Labels") or {}).get("org.opencontainers.image.revision")
    image_digest = image.partition("@")[2]
    if label != baseline["goldbach_commit"] or not any(
            ref.partition("@")[2] == image_digest for ref in metadata.get("RepoDigests", [])):
        raise ValueError("container digest or revision does not match the pinned baseline")
    _docker(image, ["sh", "-c", _IDENTITY_PROBE, "proofmesh-probe", baseline["lean_toolchain"],
                    baseline["lake_manifest_sha256"]], timeout=30, memory=verifier.l1_memory_limit,
            cpus=verifier.l1_cpus)


def probe(verifier, baseline, *, advanced=False):
    if verifier.active_sandbox != "docker":
        raise ValueError("admission requires a Docker sandbox")
    verify_image_baseline(verifier, verifier.l1_image, baseline)
    signature = "theorem proofMeshAdmission : True"
    for name, imports in zip(PROBES, (("Mathlib",), ("Main", "Statements"), (COMMUNITY_PROBE,)), strict=True):
        source = "".join(f"import {module}\n" for module in imports) + signature + " := by trivial\n"
        result = verifier.verify(source, signature, allow_sorry=True, allowed_imports=imports)
        if not result.ok or not result.compiler_checked:
            raise ValueError(f"{name} compilation probe failed: {result.lean_error_digest}")
    passed = dict.fromkeys(PROBES, True)
    if advanced:
        module = "Conjectures.Demo.ProofMeshCertificateProbe"
        certificate(verifier, f"import Mathlib\n\ntheorem {module} : True := by trivial\n", module, "True", ["Mathlib"])
        passed["kproof"] = True
    return passed
