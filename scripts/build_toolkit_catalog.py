#!/usr/bin/env python3
"""Build a deterministic ProofMesh toolkit catalog from a pinned local checkout."""

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path


PROOFMESH_ROOT = Path(__file__).resolve().parents[1]
if str(PROOFMESH_ROOT) not in sys.path:
    sys.path.insert(0, str(PROOFMESH_ROOT))

from proofmesh.signatures import contains_local_path
from proofmesh.toolkit_catalog import validate_catalog_payload


SCHEMA_VERSION = 1
DEFAULT_REPO = "https://github.com/goldbach-proofs-resources/goldbach-grh-circle-toolkit"
REVISION = re.compile(r"[a-f0-9]{40}")


def git(root, *args):
    return subprocess.check_output(["git", "-C", str(root), *args], text=True).strip()


def is_git_worktree(root):
    result = subprocess.run(
        ["git", "-C", str(root), "rev-parse", "--is-inside-work-tree"],
        capture_output=True, text=True, check=False,
    )
    return result.returncode == 0 and result.stdout.strip() == "true"


def canonical_repo(value):
    if value.startswith("git@github.com:"):
        return "https://github.com/" + value.removeprefix("git@github.com:").removesuffix(".git")
    return value.removesuffix(".git")


def load_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def mathlib_revision(root):
    manifest = root / "lake-manifest.json"
    if not manifest.is_file():
        return None
    payload = load_json(manifest)
    packages = payload.get("packages", []) if isinstance(payload, dict) else []
    for package in packages:
        if isinstance(package, dict) and str(package.get("name", "")).lower() == "mathlib":
            revision = package.get("rev")
            if isinstance(revision, str) and REVISION.fullmatch(revision):
                return revision
    return None


def normalize_tool(entry):
    if not isinstance(entry, dict):
        raise ValueError("tool_catalog entries must be objects")
    required = {"id", "kind", "stage", "summary", "path"}
    if not required <= entry.keys():
        raise ValueError("tool_catalog entry is missing required fields")
    result = dict(kind="kit", id=entry["id"], source_kind=entry["kind"], stage=entry["stage"],
                  summary=entry["summary"])
    for field in ("symbols", "import", "imports", "references"):
        if entry.get(field):
            result[field] = entry[field]
    if entry["kind"] == "lean":
        imported = set(entry.get("imports", []))
        imported.discard(entry.get("import"))
        result["pure_mathlib"] = all(name == "Mathlib" or name.startswith("Mathlib.") for name in imported)
    if entry["kind"] == "document":
        result["doc_path"] = entry["path"]
    return result


def normalize_barrier(entry):
    required = {"id", "category", "status", "title", "summary"}
    if not isinstance(entry, dict) or not required <= entry.keys():
        raise ValueError("route barrier entry is missing required fields")
    result = dict(kind="barrier", **{field: entry[field] for field in required})
    for field in ("quantitative_barrier", "tags", "toolkit_symbols"):
        if entry.get(field):
            result[field] = entry[field]
    return result


def reject_local_paths(value, field="catalog"):
    if isinstance(value, str):
        if contains_local_path(value):
            raise ValueError(f"{field} contains an embedded local path")
        return
    if isinstance(value, list):
        for index, item in enumerate(value):
            reject_local_paths(item, f"{field}[{index}]")
        return
    if isinstance(value, dict):
        for key, item in value.items():
            reject_local_paths(item, f"{field}.{key}")


def build_catalog(toolkit_dir, *, revision, source_repo=DEFAULT_REPO, lean_toolchain=None, mathlib_rev=None):
    root = Path(toolkit_dir)
    if not REVISION.fullmatch(revision):
        raise ValueError("revision must be a 40-character lowercase Git SHA")
    catalog = load_json(root / "docs/tool_catalog.json")
    barriers = load_json(root / "docs/route_barriers_2026.json")
    if catalog.get("schema_version") != 1 or not isinstance(catalog.get("entries"), list):
        raise ValueError("unsupported toolkit tool_catalog schema")
    if barriers.get("schema_version") != 1 or not isinstance(barriers.get("entries"), list):
        raise ValueError("unsupported toolkit route barrier schema")
    if lean_toolchain is None:
        toolchain_path = root / "lean-toolchain"
        if toolchain_path.is_file():
            lean_toolchain = toolchain_path.read_text(encoding="utf-8").strip()
    if mathlib_rev is None:
        mathlib_rev = mathlib_revision(root)
    if not isinstance(lean_toolchain, str) or not lean_toolchain.strip():
        raise ValueError("lean_toolchain is required when the toolkit has no lean-toolchain file")
    if mathlib_rev is not None and not REVISION.fullmatch(mathlib_rev):
        raise ValueError("mathlib_rev must be a 40-character lowercase Git SHA")
    entries = [normalize_tool(entry) for entry in catalog["entries"]]
    entries.extend(normalize_barrier(entry) for entry in barriers["entries"])
    reject_local_paths(entries, "entries")
    entries.sort(key=lambda entry: (entry["kind"], entry["id"]))
    if len({entry["id"] for entry in entries}) != len(entries):
        raise ValueError("toolkit and barrier IDs must be unique")
    payload = dict(schema_version=SCHEMA_VERSION, revision=revision, source_repo=canonical_repo(source_repo),
                   lean_toolchain=lean_toolchain.strip(), mathlib_rev=mathlib_rev, entries=entries)
    return validate_catalog_payload(payload)


def write_json(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary = tempfile.mkstemp(prefix=".toolkit-catalog-", dir=path.parent)
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as stream:
            json.dump(value, stream, ensure_ascii=False, indent=2, sort_keys=True)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
    finally:
        Path(temporary).unlink(missing_ok=True)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--toolkit-dir", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--revision", help="fixed toolkit Git commit; defaults to HEAD")
    parser.add_argument("--source-repo", default=None)
    parser.add_argument("--lean-toolchain")
    parser.add_argument("--mathlib-rev")
    parser.add_argument("--allow-dirty", action="store_true")
    args = parser.parse_args(argv)
    root = args.toolkit_dir.resolve()
    in_git_worktree = is_git_worktree(root)
    if args.revision:
        revision = args.revision
    elif in_git_worktree:
        revision = git(root, "rev-parse", "HEAD")
    else:
        parser.error("--revision is required when --toolkit-dir is not inside a Git worktree")
    if in_git_worktree:
        dirty = bool(git(root, "status", "--porcelain", "--untracked-files=no", "--", "."))
        if dirty and (not args.revision or not args.allow_dirty):
            parser.error("toolkit checkout has tracked changes; commit them or pass both --allow-dirty and an explicit --revision")
    if args.source_repo is None:
        try:
            source_repo = git(root, "remote", "get-url", "origin")
        except subprocess.CalledProcessError:
            source_repo = DEFAULT_REPO
    else:
        source_repo = args.source_repo
    payload = build_catalog(root, revision=revision, source_repo=source_repo,
                            lean_toolchain=args.lean_toolchain, mathlib_rev=args.mathlib_rev)
    write_json(args.out, payload)
    print(args.out)


if __name__ == "__main__":
    main()
