#!/usr/bin/env python3
"""Reproducible #317 acceptance: two Python Host fixtures over one throwaway schema.

Boots two ProofMesh Host instances against a single throwaway PostgreSQL schema
(random local fixture tokens, schema dropped at the end) and runs the #317
acceptance chain in order:

1. the #326 contract checker against Host A (fixture sanity),
2. `read_load` baseline against Host A, anonymous and with a member token,
3. `parity_run` dual run, Host A vs Host B, with member and verifier tokens.

Every step must exit zero; the first non-zero exit aborts the run.

Env:
    PROOFMESH_DATABASE_URL   required PostgreSQL URL (schema is throwaway)
    BENCH_OPS                per-route op count for read_load (default 10)
    PARITY_SCHEMA_PREFIX     throwaway schema prefix (default pm_parity)
    BENCH_RELEASE            any non-empty value runs the Rust drivers with
                             `cargo run --release` (release-caliber baselines;
                             debug and release numbers are not comparable)

Tokens are random local fixtures following the same convention as
tests/test_host_http_contract.py; nothing here touches real credentials.

@author 署名：406464 — 大肥鱼 @ DeepSeek Harness
"""

import os
import secrets
import subprocess
import sys
from contextlib import closing
from pathlib import Path
from threading import Thread

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO))

from proofmesh.db import ProofMeshDB
from proofmesh.demo_task import TASK, seed_demo
from proofmesh.pg import temporary_schema
from proofmesh.server import ProofMeshHTTPServer
from proofmesh.service import ProofMeshService
from proofmesh.verifier import Verifier

RUST = REPO / "rust"


def serve(db, tokens):
    service = ProofMeshService(db, Verifier("mock"))
    host = ProofMeshHTTPServer(
        ("127.0.0.1", 0),
        service,
        tokens=tokens,
        public_dashboard=True,
        public_live_cache_seconds=30,
    )
    thread = Thread(target=host.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True)
    thread.start()
    return host


def cargo_cmd(*args):
    cmd = ["cargo", "run", "--quiet", "-p", "pm-bench"]
    if os.environ.get("BENCH_RELEASE"):
        cmd.append("--release")
    return cmd + list(args)


def run(cmd, env, timeout):
    printable = " ".join(str(part) for part in cmd)
    print(f"$ {printable}", flush=True)
    result = subprocess.run([str(part) for part in cmd], env=env, cwd=str(RUST), timeout=timeout)
    print(f"  exit={result.returncode}", flush=True)
    if result.returncode != 0:
        raise SystemExit(f"acceptance step failed: {printable}")
    return result


def main():
    dsn = os.environ.get("PROOFMESH_DATABASE_URL")
    if not dsn:
        raise SystemExit("PROOFMESH_DATABASE_URL required")
    ops = os.environ.get("BENCH_OPS", "10")
    prefix = os.environ.get("PARITY_SCHEMA_PREFIX", "pm_parity")
    member_token = "pm_" + secrets.token_urlsafe()
    verifier_token = "pm_" + secrets.token_urlsafe()
    tokens = {
        member_token: {"member_id": "parity-member", "role": "prover"},
        verifier_token: {"member_id": "parity-verifier", "role": "verifier"},
    }
    contract_env = {
        **os.environ,
        "PROOFMESH_CONTRACT_MEMBER_TOKEN": member_token,
        "PROOFMESH_CONTRACT_VERIFIER_TOKEN": verifier_token,
        "PROOFMESH_CONTRACT_TASK_ID": TASK,
    }
    with temporary_schema(dsn, prefix=prefix) as (schema_dsn, schema):
        with closing(ProofMeshDB(schema_dsn, schema=schema)) as db_a, closing(
            ProofMeshDB(schema_dsn, schema=schema)
        ) as db_b:
            seed_demo(ProofMeshService(db_a, Verifier("mock")))
            host_a = serve(db_a, tokens)
            host_b = serve(db_b, tokens)
            base_a = f"http://127.0.0.1:{host_a.server_port}"
            base_b = f"http://127.0.0.1:{host_b.server_port}"
            print(f"host A = {base_a}\nhost B = {base_b}", flush=True)
            try:
                run(
                    [sys.executable, REPO / "scripts" / "check_host_contract.py", "--base-url", base_a],
                    contract_env,
                    120,
                )
                base_env = {**os.environ, "BENCH_BASE_URL": base_a, "BENCH_OPS": ops}
                run(
                    cargo_cmd("--bin", "read_load"),
                    base_env,
                    600,
                )
                run(
                    cargo_cmd("--bin", "read_load"),
                    {**base_env, "BENCH_MEMBER_TOKEN": member_token},
                    600,
                )
                run(
                    cargo_cmd("--bin", "parity_run"),
                    {
                        **os.environ,
                        "BENCH_PYTHON_BASE": base_a,
                        "BENCH_RUST_BASE": base_b,
                        "BENCH_MEMBER_TOKEN": member_token,
                        "BENCH_VERIFIER_TOKEN": verifier_token,
                    },
                    300,
                )
            finally:
                host_a.shutdown()
                host_b.shutdown()
    print("acceptance chain green", flush=True)


if __name__ == "__main__":
    main()