"""Shared Lean toolchain probe for test guards (issue #300).

``shutil.which("lake")`` / ``which("lean")`` find the elan shims even when no
toolchain is installed; guards based on them pass, and the first real probe
inside the test then fails with ``CalledProcessError`` — an environment gap
that should SKIP shows up as ERROR/FAILED and buries the signal of a full run.
Probe the pinned toolchain for real, cache the answer, share it everywhere.
"""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess

import pytest

PINNED_TOOLCHAIN_BIN = Path.home() / ".elan" / "toolchains" / "leanprover--lean4---v4.36.0" / "bin"
REQUIRED_ENV = "PROOFMESH_REQUIRE_TEST_LEAN"
_VERSION_MARK = "version 4.36.0,"
_TIMEOUT_SECONDS = 60

_probe_state: tuple[bool, str] | None = None


def _run(binary, *args):
    try:
        result = subprocess.run([str(binary), *args], capture_output=True,
                                text=True, timeout=_TIMEOUT_SECONDS)
    except (OSError, subprocess.TimeoutExpired):
        return None
    if result.returncode != 0:
        return None
    return result.stdout


def _probe_lake() -> tuple[bool, str]:
    """``lake env lean --version`` must run and report the pinned 4.36.0."""
    lake = PINNED_TOOLCHAIN_BIN / "lake"
    if not lake.is_file():
        found = shutil.which("lake")
        if not found:
            return False, "lake is unavailable"
        lake = Path(found)
    output = _run(lake, "env", "lean", "--version")
    if output is None:
        return False, "the configured Lean toolchain is not usable (lake env lean --version failed)"
    if _VERSION_MARK not in output:
        return False, "requires Lean 4.36.0"
    return True, ""


def _state() -> tuple[bool, str]:
    global _probe_state
    if _probe_state is None:
        _probe_state = _probe_lake()
    return _probe_state


def lake_usable() -> bool:
    """True when a working Lean 4.36.0 toolchain answers through ``lake``."""
    return _state()[0]


def lean_skip_reason() -> str:
    return _state()[1] or "Lean 4.36.0 toolchain unavailable"


def lean_bin_dir() -> Path | None:
    """Directory holding a working Lean 4.36.0 ``lean`` binary, else None."""
    for candidate in (PINNED_TOOLCHAIN_BIN / "lean", shutil.which("lean")):
        if not candidate or not Path(candidate).is_file():
            continue
        output = _run(candidate, "--version")
        if output and _VERSION_MARK in output:
            return Path(candidate).resolve().parent
    return None


def require_lean_toolchain() -> None:
    """Skip — or fail when ``PROOFMESH_REQUIRE_TEST_LEAN=1`` — without a toolchain."""
    if lake_usable():
        return
    reason = lean_skip_reason()
    if os.getenv(REQUIRED_ENV) == "1":
        pytest.fail(f"Lean 4.36.0 is required in this job: {reason}")
    pytest.skip(reason)