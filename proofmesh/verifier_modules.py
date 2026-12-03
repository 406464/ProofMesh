"""Module names shared by the verifier queue and worker inventories."""

import json
import os
import re
import subprocess
import tempfile
import tomllib
import uuid
from contextlib import suppress
from pathlib import Path, PurePosixPath

from .verifier import build_l1_bwrap_command, run_compiler


MODULE_IDENTIFIER = re.compile(r"[A-Za-z][A-Za-z0-9_]*")
MODULE_NAME = re.compile(rf"{MODULE_IDENTIFIER.pattern}(?:\.{MODULE_IDENTIFIER.pattern})*")
MODULE_FIELDS = ("modules", "l2_modules")
MAX_MODULE_COUNT = 16384
MAX_MODULE_NAME_LENGTH = 512
MAX_MODULE_INVENTORY_BYTES = 8 * 1024 * 1024 - 4096
SCAN_TIMEOUT = 10
CLEANUP_TIMEOUT = 15
IMAGE_SCAN = """
set -eu
cat lean-toolchain 2>/dev/null || true
printf '\\0'
cat lake-manifest.json 2>/dev/null || true
printf '\\0'
exec lake env sh -c '
    set -efu
    IFS=:
    for library in ${LEAN_PATH:-}; do
        case "$library" in
            ""|"${LEAN_SYSROOT:-}/lib/lean"|"${LAKE_HOME:-}/lib/lean") continue ;;
        esac
        if [ -d "$library" ]; then
            (cd "$library" && find . -path ./Mathlib -prune -o -type f -name "*.olean" -print)
        fi
    done
'
"""


def extension_imports(imports):
    return sorted({name for name in imports if name != "Mathlib" and not name.startswith("Mathlib.")})


def module_inventory(paths):
    names = []
    for path in paths:
        if path.suffix != ".olean":
            continue
        parts = path.with_suffix("").parts
        if all(MODULE_IDENTIFIER.fullmatch(part) for part in parts):
            names.append(".".join(parts))
    return extension_imports(names)


def modules_for_heartbeat(modules):
    reported = []
    bytes_left = MAX_MODULE_INVENTORY_BYTES - 2
    for name in sorted(name for name in modules if len(name) <= MAX_MODULE_NAME_LENGTH):
        json_bytes = len(name) + len('"", ')
        if len(reported) == MAX_MODULE_COUNT or json_bytes > bytes_left:
            break
        reported.append(name)
        bytes_left -= json_bytes
    return reported


def lake_metadata(read):
    toolchain = read("lean-toolchain").strip()
    try:
        packages = json.loads(read("lake-manifest.json")).get("packages", [])
        mathlib_rev = next((package.get("rev") for package in packages if package.get("name") == "mathlib"), None)
    except (ValueError, AttributeError, TypeError):
        mathlib_rev = None
    return {"toolchain": toolchain or None, "mathlib_rev": mathlib_rev}


def _installed_packages(project, manifest):
    yield project
    packages_dir = manifest.get("packagesDir") or ".lake/packages"
    for package in manifest.get("packages", []):
        if package.get("type") == "path":
            yield project / package["dir"]
        elif package.get("type") == "git":
            yield project / packages_dir / package["name"] / (package.get("subDir") or "")


def _installed_libraries(project, manifest_text):
    try:
        packages = list(_installed_packages(project, json.loads(manifest_text)))
    except (ValueError, AttributeError, KeyError, TypeError):
        packages = [project]
    for package in packages:
        try:
            config = tomllib.loads((package / "lakefile.toml").read_text(encoding="utf-8"))
            library = package / config.get("buildDir", ".lake/build") / config.get("leanLibDir", "lib/lean")
        except (OSError, ValueError, TypeError):
            library = package / ".lake/build/lib/lean"
        yield library


def _sandbox_libraries(project, verifier):
    command = build_l1_bwrap_command(None, lean_bin=verifier.lean_bin, project_dir=project,
                                     memory=verifier.l1_memory_limit, pids_limit=verifier.l1_pids_limit,
                                     cpus=verifier.l1_cpus, use_systemd_scope=verifier.use_systemd_scope,
                                     timeout=SCAN_TIMEOUT, lake_args=())
    with tempfile.TemporaryFile() as output:
        status, _ = run_compiler(command, output=output, cwd=project, timeout=SCAN_TIMEOUT + 6, local=True,
                                 lean_bin=verifier.lean_bin)
        if status:
            raise ValueError("could not read Lake library paths in the verifier sandbox")
        output.seek(0)
        for line in output.read(256 * 1024).decode("utf-8").splitlines():
            if line.startswith("LEAN_PATH="):
                return [project / path for path in line.removeprefix("LEAN_PATH=").split(os.pathsep) if path]
    raise ValueError("missing LEAN_PATH in Lake environment")


def _library_modules(library):
    for root, dirs, files in os.walk(library):
        directory = Path(root)
        if directory == library and "Mathlib" in dirs:
            dirs.remove("Mathlib")
        for name in files:
            path = directory / name
            if path.suffix == ".olean" and path.is_file():
                yield path.relative_to(library)


def project_inventory(project_dir, *, verifier=None):
    project = Path(project_dir or ".").resolve()

    def read(name):
        try:
            return (project / name).read_text(encoding="utf-8")
        except (OSError, UnicodeError):
            return ""

    if verifier is not None and verifier.active_sandbox == "bwrap":
        libraries = _sandbox_libraries(project, verifier) if project_dir else ()
        libraries = [path for path in libraries if path.resolve().is_relative_to(project)]
    else:
        libraries = _installed_libraries(project, read("lake-manifest.json"))
    modules = module_inventory(path for library in dict.fromkeys(libraries) for path in _library_modules(library))
    return dict(modules=modules, **lake_metadata(read))


def image_inventory(image):
    container = f"proofmesh-inventory-{uuid.uuid4().hex}"
    try:
        output = subprocess.check_output(
            ["docker", "run", "--rm", "--name", container, "--pull=never", "--network", "none", "--read-only",
             "--pids-limit", "64", "--memory", "256m", "--cap-drop", "ALL",
             "--security-opt", "no-new-privileges", "--user", "1000:1000",
             "--tmpfs", "/tmp:rw,nosuid,nodev,noexec,size=256m", "--entrypoint", "sh", "--", image, "-c", IMAGE_SCAN],
            timeout=SCAN_TIMEOUT, stderr=subprocess.DEVNULL, encoding="utf-8", errors="replace",
        )
    except subprocess.TimeoutExpired:
        with suppress(OSError, subprocess.TimeoutExpired):
            subprocess.run(["docker", "rm", "--force", container], timeout=CLEANUP_TIMEOUT, check=False,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        raise
    toolchain, manifest, paths = output.split("\0", 2)
    files = {"lean-toolchain": toolchain, "lake-manifest.json": manifest}
    return dict(modules=module_inventory(map(PurePosixPath, paths.splitlines())), **lake_metadata(files.get))
