"""Module names shared by the verifier queue and worker inventories."""

import json
import re
import subprocess
from pathlib import Path, PurePosixPath


MODULE_NAME = re.compile(r"[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z][A-Za-z0-9_]*)*")
LIBRARY = ".lake/build/lib/lean"


def extension_imports(imports):
    return sorted({name for name in imports if name != "Mathlib" and not name.startswith("Mathlib.")})


def module_inventory(paths):
    return extension_imports(
        ".".join(path.with_suffix("").parts) for path in paths
        if path.suffix == ".olean" and MODULE_NAME.fullmatch(".".join(path.with_suffix("").parts))
    )


def lake_metadata(read):
    toolchain = read("lean-toolchain").strip()
    try:
        packages = json.loads(read("lake-manifest.json")).get("packages", [])
        mathlib_rev = next((package.get("rev") for package in packages if package.get("name") == "mathlib"), None)
    except (ValueError, AttributeError, TypeError):
        mathlib_rev = None
    return {"toolchain": toolchain or None, "mathlib_rev": mathlib_rev}


def project_inventory(project_dir):
    project = Path(project_dir or ".")
    library = project / LIBRARY

    def read(name):
        try:
            return (project / name).read_text(encoding="utf-8")
        except (OSError, UnicodeError):
            return ""

    modules = module_inventory(path.relative_to(library) for path in library.rglob("*.olean") if path.is_file())
    return dict(modules=modules, **lake_metadata(read))


def image_inventory(image):
    output = subprocess.check_output(
        ["docker", "run", "--rm", "--pull=never", "--network", "none", "--read-only",
         "--pids-limit", "64", "--memory", "256m", "--cap-drop", "ALL",
         "--security-opt", "no-new-privileges", "--user", "1000:1000", "--entrypoint", "sh", "--", image,
         "-c", f"cat lean-toolchain 2>/dev/null; printf '\\0'; "
               f"cat lake-manifest.json 2>/dev/null; printf '\\0'; "
               f"if [ -d {LIBRARY} ]; then cd {LIBRARY} && find . -type f -name '*.olean' -print; fi"],
        timeout=10, stderr=subprocess.DEVNULL, encoding="utf-8", errors="replace",
    )
    toolchain, manifest, paths = output.split("\0", 2)
    files = {"lean-toolchain": toolchain, "lake-manifest.json": manifest}
    return dict(modules=module_inventory(map(PurePosixPath, paths.splitlines())), **lake_metadata(files.get))
