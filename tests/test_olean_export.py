"""CLI integration on synthetic, disposable inputs. No external calls."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tarfile

import pytest

TOOL = Path(os.getenv("PM_LAKE_MERGE", "rust/target/debug/pm-lake-merge" + (".exe" if os.name == "nt" else ""))).absolute()
LEAN = os.getenv("PM_TEST_LEAN")
TC = "leanprover/lean4:v4.36.0"
INDEX = "olean-manifest.v1.json"


def sha(data):
    return hashlib.sha256(data).hexdigest()


def canonical(obj):
    return json.dumps(obj, sort_keys=True, separators=(",", ":")).encode()


def fixture(root, draft=False):
    src = root / "project"
    (src / "Demo").mkdir(parents=True)
    (src / "lean-toolchain").write_bytes((TC + "\n").encode())
    (src / "lake-manifest.json").write_bytes(b"{}")
    graph = dict(format_version=1, task_id="test-1", merge_version=4, target="demo")
    manifest = dict(graph, module_name="Demo", files=[], node_count=3, total_source_bytes=0,
                    allowed_imports=[], frozen_statement_sha256=sha(b"demo"))
    graph["modules"] = []
    review = dict(task_id="test-1", merge_version=4, modules={}, lean_toolchain=TC,
                  lake_manifest_sha256=sha(b"{}"), env_fingerprint_sha256=sha(b"test"))
    states = {}
    for leaf, deps in [("Shared", []), ("Contract", ["Shared"]), ("A", ["Shared"]),
                       ("B", ["A"]), ("C", ["A"]), ("Root", ["B", "C"]), ("Audit", ["Root"])]:
        name = f"Demo.{leaf}"
        path = f"Demo/{leaf}.lean"
        source = "".join(f"import Demo.{d}\n" for d in deps)
        source += f"def demo{leaf} : Nat := " + (f"demo{deps[0]}" if deps else "42") + "\n"
        if draft and leaf == "A":
            source += "example : True := by sorry\n"
        data = source.encode()
        (src / path).write_bytes(data)
        parents = [f"Demo.{d}" for d in deps]
        graph["modules"].append(dict(module_name=name, rel_path=path, olean_rel_path=f"Demo/{leaf}.olean",
                                     deps=parents, is_audit=leaf == "Audit"))
        manifest["files"].append(dict(rel_path=path, module_name=name, node_id=None, seq=None,
                                      sha256=sha(data), bytes=len(data)))
        manifest["total_source_bytes"] += len(data)
        key = sha(canonical(dict(schema=2, task_id="test-1", toolchain=TC, baseline_manifest_sha256=sha(b"{}"),
                                 env_fingerprint_sha256=sha(b"test"), lean_args=["-DautoImplicit=false"],
                                 module_name=name, rel_path=path, source_sha256=sha(data),
                                 deps=[states[p] for p in parents])))
        payload = name.encode() * 250
        states[name] = (name, sha(payload), sha((key + ":" + sha(payload)).encode()))
        review["modules"][name] = dict(kind="BASE" if leaf in ("Shared", "Contract") else "L1",
                                       status="VERIFIED", source_sha256=sha(data), olean_sha256=sha(payload))
        cache = root / "cache/v2" / key[:2]
        cache.mkdir(parents=True, exist_ok=True)
        (cache / (key + ".olean")).write_bytes(payload)
        (cache / (key + ".meta.json")).write_bytes(canonical(dict(schema=2, key=key, module_name=name,
                                                                    size_bytes=len(payload), olean_sha256=sha(payload))))
    manifest["manifest_sha256"] = review["manifest_sha256"] = sha(canonical(manifest))
    review["dag_sha256"] = sha(canonical(graph))
    (src / "dag.json").write_bytes(canonical(graph))
    (src / "manifest.json").write_bytes(canonical(manifest))
    return review


def pin_demo_oleans(root, review, names=("Shared", "A", "B")):
    """Independently build approval digests for these trusted test fixtures."""
    source = root / "project"
    ref = root / "reference"
    (ref / "Demo").mkdir(parents=True)
    env = {**os.environ, "LEAN_PATH": os.pathsep.join(map(str, (ref, root / "baseline")))}
    for leaf in names:
        out = ref / "Demo" / f"{leaf}.olean"
        subprocess.run([LEAN, "-DautoImplicit=false", "-R", source, "-o", out,
                        source / "Demo" / f"{leaf}.lean"], cwd=source, env=env, check=True, timeout=60)
        review["modules"][f"Demo.{leaf}"]["olean_sha256"] = sha(out.read_bytes())


def export(root, review, mode, *args, dest="out", compile_subset=False, fail=None):
    if not TOOL.is_file():
        pytest.skip("build pm-lake-merge first")
    approval = root / "review.json"
    approval.write_bytes(canonical(review))
    out = root / dest
    source = (["--lean-bin", LEAN, "--lean-path", root / "baseline", "--sandbox", "direct-unsafe"]
              if compile_subset else ["--cache-dir", root / "cache"])
    p = subprocess.run([TOOL, "export-cache-slice", "--project-dir", root / "project", "--out-dir", out,
                        "--approval", approval, "--approval-sha256", sha(approval.read_bytes()), "--slice", mode,
                        *source, *args], capture_output=True, timeout=120)
    if fail:
        assert p.returncode and fail.encode() in p.stderr, p.stderr
        assert not out.exists()
        return
    assert p.returncode == 0, p.stderr
    return json.loads((out / INDEX).read_bytes())

@pytest.mark.parametrize("mode,args,want", [
    ("base", [], ["Contract", "Shared"]),
    ("frozen-ancestors", [], ["A", "Shared"]),
    ("frozen-ancestors", ["--max-depth", "1"], ["A", "Shared"]),
    ("allowlist", ["--modules", "Demo.B"], ["A", "B", "Shared"]),
    ("allowlist", ["--module-prefix", "Demo"], ["A", "B", "C", "Contract", "Shared"]),
])
def test_closure_and_determinism(tmp_path, mode, args, want):
    review = fixture(tmp_path)
    for dest in ("first", "again"):
        result = export(tmp_path, review, mode, *args, "--shard-bytes", "512", dest=dest)
        assert result["artifact_layout"] == "single-olean-v1"
        assert [m["module_name"] for m in result["modules"]] == ["Demo." + n for n in want]
        assert len(result["shards"]) == len(want)
        bindings = {m["rel_path"]: m["shard_asset"] for m in result["modules"]}
        assert all(m["rel_path"] == m["path"] for m in result["modules"])
        for s in result["shards"]:
            path = tmp_path / dest / s["asset_name"]
            assert path.stat().st_size == s["size_bytes"] <= 512
            assert sha(path.read_bytes()) == s["sha256"]
            with tarfile.open(path) as archive:
                for m in archive:
                    assert m.uid == m.gid == m.mtime == 0 and m.isfile()
                    assert bindings.pop(m.name) == s["asset_name"]
        assert not bindings
    for f in (tmp_path / "first").iterdir():
        assert f.read_bytes() == (tmp_path / "again" / f.name).read_bytes()


@pytest.mark.parametrize("kind", ["L1", "GLUE"])
def test_base_requires_explicit_base_approval(tmp_path, kind):
    review = fixture(tmp_path)
    review["modules"]["Demo.Shared"]["kind"] = kind
    export(tmp_path, review, "base", fail="unverified")
    private = export(tmp_path, review, "allowlist", "--modules", "Demo.Shared")
    assert private["modules"][0]["approval_kind"] == kind


@pytest.mark.parametrize("case,reason", [
    ("Audit", "excluded"), ("Root", "excluded"), ("unknown", "unknown"), ("DRAFT", "unverified"),
    ("PRUNED", "unverified"), ("sorry", "draft"), ("cache", "cache contents"),
    ("pin", "missing approved"), ("wrong_pin", "unapproved artifact"), ("changed", "changed"), ("graph", "DAG"),
    ("missing", "cache entry"), ("marked", "excluded"), ("cycle", "cycles"),
])
def test_fail_closed(tmp_path, case, reason):
    review = fixture(tmp_path, case == "sorry")
    proof = review["modules"]["Demo.A"]
    if case in {"DRAFT", "PRUNED"}:
        proof["status"] = case
    if case == "pin":
        proof.pop("olean_sha256")
    if case == "wrong_pin":
        proof["olean_sha256"] = sha(b"other reviewed artifact")
    if case in {"cache", "missing"}:
        for f in (tmp_path / "cache").rglob("*.olean"):
            if case == "cache":
                f.write_bytes(b"x" * f.stat().st_size)
            else:
                f.unlink()
    if case == "changed":
        (tmp_path / "project/Demo/A.lean").write_bytes(b"changed")
    if case in {"graph", "marked", "cycle"}:
        path = tmp_path / "project/dag.json"
        graph = json.loads(path.read_bytes())
        graph["modules"][2]["is_audit"] = case != "cycle"
        if case == "cycle":
            graph["modules"][2]["deps"] = ["Demo.B"]
        path.write_bytes(canonical(graph))
        if case != "graph":
            review["dag_sha256"] = sha(path.read_bytes())
    target = case if case in {"Audit", "Root", "unknown"} else "A"
    export(tmp_path, review, "allowlist", "--modules", "Demo." + target, fail=reason)


@pytest.mark.parametrize("digest", [None, "", "0" * 64, "A" * 64, "z" * 64])
def test_compile_requires_artifact_pins_for_entire_closure_before_lean(tmp_path, monkeypatch, digest):
    review = fixture(tmp_path)
    proof = review["modules"]["Demo.A"]
    if digest is None:
        proof.pop("olean_sha256")
    else:
        proof["olean_sha256"] = digest
    # Demo.Shared precedes Demo.A. Even the version probe must not run.
    monkeypatch.setitem(globals(), "LEAN", str(tmp_path / "absent-lean"))
    export(tmp_path, review, "allowlist", "--modules", "Demo.B", compile_subset=True,
           fail="missing approved artifact digest or invalid digest for Demo.A")


@pytest.mark.skipif(not LEAN, reason="set PM_TEST_LEAN to the absolute Lean 4.36 binary")
@pytest.mark.parametrize("driver", ["lean", "lake-env"])
def test_real_lean_import_without_any_upstream_sources(tmp_path, driver):
    review = fixture(tmp_path)
    downstream = tmp_path / "downstream"
    downstream.mkdir()
    env = dict(os.environ)
    if driver == "lake-env":
        lake = Path(LEAN).with_name("lake.exe" if os.name == "nt" else "lake")
        if not lake.is_file():
            pytest.skip("requires Lake alongside PM_TEST_LEAN")
        env.pop("LEAN_PATH", None)
        env["PATH"] = str(lake.parent) + os.pathsep + env["PATH"]
        (downstream / "lean-toolchain").write_bytes((TC + "\n").encode())
        (downstream / "lakefile.toml").write_bytes(
            b'name = "consumer"\n[[lean_lib]]\nname = "Demo"\n[[lean_lib]]\nname = "Use"\n')
        subprocess.run([lake, "--no-cache", "update"], cwd=downstream, env=env, check=True, timeout=60)
        baseline = (downstream / "lake-manifest.json").read_bytes()
        (tmp_path / "project/lake-manifest.json").write_bytes(baseline)
        review["lake_manifest_sha256"] = sha(baseline)
    review.pop("env_fingerprint_sha256")
    for entry in review["modules"].values():
        entry.pop("olean_sha256")
    base = tmp_path / "baseline"
    base.mkdir()
    (base / "Baseline.lean").write_bytes(b"def baseValue : Nat := 1\n")
    subprocess.run([LEAN, "-o", "Baseline.olean", "Baseline.lean"], cwd=base, check=True)
    pin_demo_oleans(tmp_path, review)
    last = review["modules"]["Demo.B"]
    approved = last["olean_sha256"]
    last["olean_sha256"] = sha(b"other reviewed artifact")
    export(tmp_path, review, "allowlist", "--modules", "Demo.B", compile_subset=True,
           fail="unapproved artifact Demo.B")
    last["olean_sha256"] = approved
    result = export(tmp_path, review, "allowlist", "--modules", "Demo.B", compile_subset=True)
    assert result["artifact_layout"] == "single-olean-v1"
    assert all(m["olean_sha256"] == review["modules"][m["module_name"]]["olean_sha256"]
               for m in result["modules"])
    lib = downstream / ".lake/build/lib/lean"
    lib.mkdir(parents=True, exist_ok=True)
    for s in result["shards"]:
        with tarfile.open(tmp_path / "out" / s["asset_name"]) as archive:
            for item in archive:
                assert item.isfile() and item.name in {"Demo/A.olean", "Demo/B.olean", "Demo/Shared.olean"}
                dest = lib / item.name
                dest.parent.mkdir(exist_ok=True)
                dest.write_bytes(archive.extractfile(item).read())
    def upstream():
        return {p.name: (p.stat().st_mtime_ns, sha(p.read_bytes()))
                for p in (lib / "Demo").iterdir()}

    before = upstream()
    assert set(before) == {"Shared.olean", "A.olean", "B.olean"}
    assert not list(downstream.rglob("*.lean"))
    (downstream / "Use.lean").write_bytes(b"import Demo.B\nexample : demoB = 42 := by rfl\n")
    if driver == "lake-env":
        command = [lake, "--no-cache", "env", "lean"]
    else:
        command = [LEAN]
        env["LEAN_PATH"] = str(lib)
    subprocess.run([*command, "-o", "Use.olean", "Use.lean"], cwd=downstream, check=True, env=env, timeout=60)
    assert (downstream / "Use.olean").stat().st_size > 0
    assert upstream() == before


@pytest.mark.skipif(not LEAN or not TOOL.is_file(), reason="requires pm-lake-merge and PM_TEST_LEAN")
def test_native_export_verify_and_readonly_v2(tmp_path):
    """Use the real exporter, audit and v2 cache writer. Never sign or settle."""
    base = tmp_path / "baseline"
    base.mkdir()
    (base / "BaseLib.lean").write_bytes(b"def baselineVal : Nat := 1\n")
    subprocess.run([LEAN, "-o", "BaseLib.olean", "BaseLib.lean"], cwd=base, check=True)
    statement = "theorem demo_root : baselineVal = 1"
    imports = ["Init", "BaseLib"]
    header = dict(kind="header", format_version=1, task_id="L-ci-cache", merge_version=1,
                  module_name="Demo.Cache", frozen_statement=statement, imports=imports,
                  allowed_imports=imports, shared_prelude="")
    node = dict(kind="node", id="root", seq=1, root=True, statement=statement, imports=imports, deps=[],
                children=[], body="by rfl", helpers="", decomposed=False)
    src = tmp_path / "project"
    inp = tmp_path / "task.ndjson"
    inp.write_bytes(canonical(header) + b"\n" + canonical(node) + b"\n")
    subprocess.run([TOOL, "export", "--input", inp, "--out-dir", src], check=True)
    (src / "lake-manifest.json").write_bytes(b"{}")
    outcome = tmp_path / "outcome.json"
    subprocess.run([TOOL, "verify", "--project-dir", src, "--lean-bin", LEAN, "--lean-path", base,
                    "--sandbox", "direct-unsafe", "--cache-dir", tmp_path / "cache",
                    "--baseline-manifest-sha256", sha(b"{}"), "--build-dir", tmp_path / "verify",
                    "--outcome-out", outcome, "--min-free-memory-mb", "0", "--jobs", "1"],
                   check=True, timeout=180)
    receipt = json.loads(outcome.read_bytes())["receipt_payload"]
    assert receipt["outcome"] == "passed"
    item = next(m for m in json.loads((src / "manifest.json").read_bytes())["files"]
                if m["module_name"] == "ProofMeshTask.Contract")
    proof = dict(kind="BASE", status="VERIFIED", source_sha256=item["sha256"])
    review = dict(task_id=receipt["task_id"], merge_version=1, manifest_sha256=receipt["manifest_sha256"],
                  lean_toolchain=TC, dag_sha256=sha((src / "dag.json").read_bytes()),
                  lake_manifest_sha256=sha(b"{}"), modules={item["module_name"]: proof})
    proof["olean_sha256"] = sha((tmp_path / "verify" / "ProofMeshTask/Contract.olean").read_bytes())
    build = export(tmp_path, review, "base", dest="built", compile_subset=True)
    review["env_fingerprint_sha256"] = build["env_fingerprint_sha256"]
    def entries():
        return {p: (p.stat().st_mtime_ns, sha(p.read_bytes())) for p in (tmp_path / "cache").rglob("*")
                if p.is_file()}
    before = entries()
    cached = export(tmp_path, review, "base")
    assert before and before == entries()
    assert cached["modules"] == build["modules"]
    assert cached["shards"] == build["shards"]


def test_exact_allowlist_file_is_closed_and_publisher_compatible(tmp_path):
    from scripts import publish_github_oleans as pub
    from test_publish_oleans import Server

    review = fixture(tmp_path)
    review["project_id"] = "demo-project"
    names = tmp_path / "names"
    names.write_bytes(b"Demo.B\r\nDemo.C\n")
    result = export(tmp_path, review, "allowlist", "--allowlist-file", names, "--shard-bytes", "3100")
    assert [m["module_name"] for m in result["modules"]] == ["Demo.A", "Demo.B", "Demo.C", "Demo.Shared"]
    assert result["project_id"] == "demo-project"
    assert len(result["shards"]) == 3
    root = tmp_path / "out"
    doc, assets = pub.preflight(root, sha((root / INDEX).read_bytes()), approval=tmp_path / "review.json",
                                approval_pin=sha(canonical(review)), expected_slice="allowlist")
    assert doc == result and len(assets) == 4
    server = Server()
    registration = pub.publish(root, sha((root / INDEX).read_bytes()), "allowlist", policy="project_members",
                                approval=tmp_path / "review.json", approval_pin=sha(canonical(review)),
                                expected_slice="allowlist", send=server)
    assert registration["project_id"] == "demo-project" and server.downloads == [1, 2, 3, 4]
    assert registration["toolchain"] == result["lean_toolchain"]
    assert all(registration[k] == result[k] for k in ("env_fingerprint_sha256", "lake_manifest_sha256",
                                                       "task_id", "merge_version", "module_count", "slice"))
    assert json.loads(pub.base64.b64decode(server.index)) == registration


@pytest.mark.parametrize("names,reason", [
    (b"", "empty"), (b"Demo.A\nDemo.A", "duplicate"), (b"Demo.A\n\n", "invalid"),
    (b"Demo", "unknown"), (b"Demo.B\nDemo.Root", "excluded"), (b"Demo.Audit", "excluded"),
    (b"Demo.B\n../Demo.C", "invalid"), (b"Demo.\xff", "allowlist"),
])
def test_allowlist_file_rejects_whole_export(tmp_path, names, reason):
    review = fixture(tmp_path)
    path = tmp_path / "names"
    path.write_bytes(names)
    export(tmp_path, review, "allowlist", "--allowlist-file", path, fail=reason)


@pytest.mark.parametrize("kind", ["symlink", "oversized", "directory"])
def test_allowlist_file_must_be_regular_and_bounded(tmp_path, kind):
    review = fixture(tmp_path)
    path = tmp_path / "names"
    if kind == "symlink":
        target = tmp_path / "target"
        target.write_bytes(b"Demo.A\n")
        try:
            path.symlink_to(target)
        except OSError as error:
            pytest.skip(f"symlink unavailable: {error}")
    elif kind == "oversized":
        with path.open("wb") as file:
            file.truncate(16 * 1024 * 1024 + 1)
    else:
        path.mkdir()
    export(tmp_path, review, "allowlist", "--allowlist-file", path, fail="regular allowlist")


def test_fail_before_reading_cache_for_invalid_project_or_toolchain(tmp_path):
    review = fixture(tmp_path)
    review["project_id"] = " "
    export(tmp_path, review, "base", fail="approval does not match")
    del review["project_id"]
    review["lean_toolchain"] = "anonymous/toolchain"
    (tmp_path / "project/lean-toolchain").write_text(review["lean_toolchain"], encoding="utf-8")
    export(tmp_path, review, "base", fail="approval does not match")


@pytest.mark.parametrize("bad", ["size_bytes", "schema", "olean_sha256", "key", "missing"])
def test_cache_metadata_must_match_the_artifact(tmp_path, bad):
    review = fixture(tmp_path)
    for path in (tmp_path / "cache").rglob("*.meta.json"):
        meta = json.loads(path.read_bytes())
        if meta["module_name"] == "Demo.Shared":
            if bad == "missing":
                path.unlink()
            else:
                meta[bad] = 1 if bad in ("schema", "size_bytes") else sha(b"mismatch")
                path.write_bytes(canonical(meta))
            break
    export(tmp_path, review, "allowlist", "--modules", "Demo.B", fail="cache")
