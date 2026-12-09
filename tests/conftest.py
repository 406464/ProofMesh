import os
import shutil
import subprocess
from pathlib import Path

import pytest

from proofmesh.service import record
from proofmesh.verifier import VerifyResult
from pg_test_helpers import cleanup_active, install_harness

install_harness()


@pytest.fixture(autouse=True)
def _pg_test_isolation():
    install_harness()
    try:
        yield
    finally:
        cleanup_active()


def pytest_itemcollected(item):
    if "real_service" in getattr(item, "fixturenames", ()):
        item.add_marker(pytest.mark.uses_real_service)


@pytest.fixture
def checked_failure():
    """Seed the host's compiler observation for tests of downstream queue policy."""
    def seed(service, node_id, duration_ms=1):
        failure = VerifyResult(False, True, ["type mismatch"], "type mismatch", "", duration_ms, None, "lean", True)
        with service.db.transaction() as conn:
            epoch = conn.execute("SELECT lease_epoch FROM nodes WHERE node_id=?", (node_id,)).fetchone()[0]
            record(conn, node_id, epoch, failure)
    return seed


@pytest.fixture(scope="session")
def lean_project(tmp_path_factory):
    """Build the tiny imported library once with the same toolchain used to check it."""
    pinned = Path.home() / ".elan/toolchains/leanprover--lean4---v4.36.0/bin"
    search_path = os.pathsep.join((str(pinned), os.environ["PATH"]))
    lean = shutil.which("lean", path=search_path)
    lake = shutil.which("lake", path=search_path)
    if not lean or not lake or "version 4.36.0," not in subprocess.check_output([lean, "--version"], text=True):
        pytest.skip("requires Lean 4.36.0 and Lake")
    project = tmp_path_factory.mktemp("lean-fixture")
    (project / "lakefile.toml").write_text(
        'name = "fixtures"\n[[lean_lib]]\nname = "Fixture"\nroots = ["Fixture", "Audit"]\n', encoding="utf-8"
    )
    # Core Lean needs only the syntax alias for the multiline lemma tests.
    # Each axiom audit examines the dependencies of the named theorem in this library.
    (project / "Fixture.lean").write_text(
        'open Lean.Parser.Command in\n'
        'macro mods:declModifiers "lemma " id:declId sig:declSig val:declVal : command =>\n'
        '  `($mods:declModifiers theorem $id $sig:declSig $val:declVal)\n',
        encoding="utf-8",
    )
    (project / "Audit.lean").write_text(
        'axiom untrusted : False\naxiom fixtureCustom : True\ntheorem placeholder : True := by sorry\n',
        encoding="utf-8",
    )
    subprocess.run([lake, "build", "Fixture"], cwd=project, env={**os.environ, "PATH": search_path},
                   check=True, timeout=120)
    return project, Path(lake)
