#!/usr/bin/env python3
"""Prepare a new private Olean cache with gh. Offline by default.

After review, run with --create from a trusted checkout using the maintainer's
gh session. This only targets a new private repository. Review the setup PR
and configure branch protection, the olean-publish environment and its pins
before dispatching. Never give the publishing workflow bootstrap privileges.
"""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import subprocess
import sys
from urllib.parse import quote

REPO = "ProofMesh-org/proofmesh-olean-cache"
BRANCH = "setup/olean-cache-v1"
FILES = (".github/workflows/publish-oleans.yml", "scripts/publish_github_oleans.py")


def templates(root):
    files = {".gitignore": "*.olean*\n*.ilean\n*.ir*\n.lake/\n.env*\n"}
    for name in FILES:
        path = root / name
        if not path.is_file() or any(p.is_symlink() for p in (path, *path.parents) if p != root):
            raise ValueError("unexpected template path")
        files[name] = path.read_text(encoding="utf-8")
    return files


def api(method, path, payload=None):
    args = ["gh", "api", "--hostname", "github.com", "--method", method, path]
    if payload is not None:
        args.extend(["--input", "-"])
    result = subprocess.run(args, input=json.dumps(payload).encode() if payload is not None else None,
                            capture_output=True, check=True, timeout=90)
    return json.loads(result.stdout) if result.stdout.strip() else {}


def create(files, send=api):
    # POST only. A name collision must stop setup before altering any existing repo.
    owner, name = REPO.split("/")
    info = send("POST", f"/orgs/{owner}/repos", dict(name=name, private=True, auto_init=True))
    if info["full_name"] != REPO or info["private"] is not True or info["visibility"] != "private":
        raise ValueError("unexpected repository")
    prefix = "/repos/" + REPO
    default = info["default_branch"]
    if default == BRANCH:
        raise ValueError("setup branch cannot be the default branch")
    send("PUT", prefix + "/immutable-releases")
    if send("GET", prefix + "/immutable-releases")["enabled"] is not True:
        raise ValueError("immutable releases required")
    sha = send("GET", prefix + "/git/ref/heads/" + quote(default))["object"]["sha"]
    send("POST", prefix + "/git/refs", dict(ref="refs/heads/" + BRANCH, sha=sha))
    for path, text in files.items():
        send("PUT", prefix + "/contents/" + path, dict(
            message="Install " + path, branch=BRANCH, content=base64.b64encode(text.encode()).decode()))
    return send("POST", prefix + "/pulls", dict(
        head=BRANCH, base=default, title="初始化私有 Lean 缓存发布工作流",
        body="Refs ProofMesh-org/ProofMesh#1461。仅包含发布工具、手动工作流和忽略规则。请先配置分支保护与 olean-publish 环境审批。"
    ))["html_url"]


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--create", action="store_true", help=f"create private {REPO} and open a setup PR")
    args = parser.parse_args()
    files = templates(Path(__file__).resolve().parents[1])
    for path, text in files.items():
        print(hashlib.sha256(text.encode()).hexdigest(), path)
    if args.create:
        print(create(files))
    else:
        print("Offline only. No repository, release or secret was changed.")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as exc:
        print(f"Setup stopped ({type(exc).__name__}). Inspect {REPO} before retrying.", file=sys.stderr)
        raise SystemExit(1) from None
