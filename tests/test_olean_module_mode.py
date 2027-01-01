"""The v1 slice format cannot reconstruct Lean's multi-part module output."""
import json
import os
import shutil
import subprocess

import pytest

import test_olean_export as exporter


def module_project(root):
    review = exporter.fixture(root)
    source = root / "project/Demo/Shared.lean"
    data = b"-- header\r\n/- /- nested -/ -/module\npublic def demoShared : Nat := 42\n"
    source.write_bytes(data)
    path = root / "project/manifest.json"
    manifest = json.loads(path.read_bytes())
    del manifest["manifest_sha256"]
    item = next(f for f in manifest["files"] if f["module_name"] == "Demo.Shared")
    manifest["total_source_bytes"] += len(data) - item["bytes"]
    item["bytes"] = len(data)
    item["sha256"] = review["modules"]["Demo.Shared"]["source_sha256"] = exporter.sha(data)
    manifest["manifest_sha256"] = review["manifest_sha256"] = exporter.sha(exporter.canonical(manifest))
    path.write_bytes(exporter.canonical(manifest))
    return review


@pytest.mark.parametrize("compile_subset", [False, True])
def test_module_dependency_rejected_before_cache_or_compiler(tmp_path, monkeypatch, compile_subset):
    review = module_project(tmp_path)
    monkeypatch.setattr(exporter, "LEAN", str(tmp_path / "absent-lean"))
    exporter.export(tmp_path, review, "allowlist", "--modules", "Demo.B", compile_subset=compile_subset,
                    fail="unsupported Lean module header in Demo.Shared")


@pytest.mark.skipif(not exporter.LEAN, reason="requires Lean 4.36 via PM_TEST_LEAN")
def test_lean_module_needs_sidecars_without_source(tmp_path):
    review = module_project(tmp_path)
    (tmp_path / "baseline").mkdir()
    exporter.pin_demo_oleans(tmp_path, review, names=("Shared",))
    ref = tmp_path / "reference/Demo"
    assert (ref / "Shared.olean.server").is_file() and (ref / "Shared.olean.private").is_file()
    use = tmp_path / "downstream"
    lib = use / "lib"
    (lib / "Demo").mkdir(parents=True)
    shutil.copyfile(ref / "Shared.olean", lib / "Demo/Shared.olean")
    (use / "Use.lean").write_bytes(b"import Demo.Shared\nexample : demoShared = 42 := by rfl\n")

    def compile_use():
        return subprocess.run([exporter.LEAN, "-o", "Use.olean", "Use.lean"], cwd=use, timeout=60,
                              env={**os.environ, "LEAN_PATH": str(lib)}, capture_output=True)

    partial = compile_use()
    assert partial.returncode and b"Shared.olean.server" in partial.stdout + partial.stderr
    for artifact in ref.glob("Shared.*"):
        assert artifact.suffix != ".lean"
        shutil.copyfile(artifact, lib / "Demo" / artifact.name)
    assert compile_use().returncode == 0
    assert (use / "Use.olean").stat().st_size > 0
