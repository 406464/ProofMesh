"""Exercise a binary rollback on a disposable PostgreSQL 16 cluster, never a live DSN."""

import argparse
from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import threading
import time

import psycopg
from psycopg import sql

LOCAL = "127.0.0.1"


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def port():
    with socket.socket() as sock:
        sock.bind((LOCAL, 0))
        return sock.getsockname()[1]


def command(args, env):
    # On Windows pg_ctl may leave its stdout handle open in the server.
    output = subprocess.PIPE if args[1] == "--version" else subprocess.DEVNULL
    result = subprocess.run(args, env=env, timeout=120, stdout=output,
                            stderr=subprocess.STDOUT)
    require(result.returncode == 0, f"{Path(args[0]).name} {args[1]} failed ({result.returncode})")
    return (result.stdout or b"").decode("utf-8", "replace")


@contextmanager
def cluster(root, pg_bin, env):
    """Start a private data directory. No connection or login is inherited."""
    suffix = ".exe" if os.name == "nt" else ""
    init, ctl = (pg_bin / (name + suffix) for name in ("initdb", "pg_ctl"))
    require("PostgreSQL) 16." in command([init, "--version"], env), "requires PostgreSQL 16")
    data = root / "data"
    password = secrets.token_hex(24)
    pwfile = root / "initial"
    pwfile.write_text(password + "\n", encoding="ascii")
    try:
        command([init, "-D", data, "--auth=scram-sha-256", "--pwfile", pwfile,
                 "-U", "rollback_test", "--locale=C", "--encoding=UTF8", "--no-sync"], env)
    finally:
        pwfile.unlink()
    listen = port()
    opts = f"-h {LOCAL} -p {listen} -c jit=off"
    if os.name != "nt":
        opts += " -c unix_socket_directories=''"
    try:
        command([ctl, "start", "-D", data, "-w", "-l", root / "pg.log", "-o", opts], env)
        url = f"postgresql://rollback_test:{password}@{LOCAL}:{listen}/"
        with psycopg.connect(url + "postgres", autocommit=True) as admin:
            version, host = admin.execute("SELECT current_setting('server_version'), "
                                          "current_setting('listen_addresses')").fetchone()
            require(version.startswith("16.") and host == LOCAL, "wrong test cluster")
            print(f"PostgreSQL {version}, loopback only")
            admin.execute("CREATE DATABASE drill")
            yield admin, url
    finally:
        if (data / "postmaster.pid").exists():
            command([ctl, "stop", "-D", data, "-w", "-m", "fast"], env)


class PointsStub(BaseHTTPRequestHandler):
    """Acknowledge only the synthetic outbox traffic. No real points ledger."""

    def log_message(self, *args):
        pass

    def reply(self, data):
        body = json.dumps(data).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.reply({})

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/v1/claims":
            self.reply({"idempotency_key": data["idempotency_key"], "granted": True})
        else:
            self.reply({"quotes": []})


def request(address, identity, payload=None):
    http = HTTPConnection(LOCAL, address, timeout=8)
    try:
        http.request("GET" if payload is None else "POST",
                     "/api/health" if payload is None else "/mcp",
                     None if payload is None else json.dumps(payload),
                     {"Content-Type": "application/json", "Authorization": "Bearer " + identity})
        response = http.getresponse()
        require(response.status == 200, f"unexpected HTTP status {response.status}")
        return json.loads(response.read())
    finally:
        http.close()


@contextmanager
def host(binary, env):
    address = port()
    settings = dict(env, PROOFMESH_RUST_BIND=f"{LOCAL}:{address}")
    with tempfile.TemporaryFile() as log:
        process = subprocess.Popen([binary], env=settings, stdout=log, stderr=subprocess.STDOUT)
        try:
            deadline = time.monotonic() + 30
            while process.poll() is None and time.monotonic() < deadline:
                try:
                    request(address, settings["PROOFMESH_RUST_HOST_TOKEN"])
                except OSError:
                    time.sleep(0.1)
                    continue
                yield address
                return
            require(process.poll() is not None, "Host readiness timed out")
            raise RuntimeError(f"Host exited before readiness ({process.returncode})")
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=20)


def enqueue(address, key, label, previous):
    def call(member, name, **args):
        data = request(address, member + "-" + key, {
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": args},
        })
        result = data.get("result", {})
        require(result.get("isError") is False, f"{name} failed")
        return json.loads(result["content"][0]["text"])

    if previous is not None:
        call("Ada", "decompose_node", **previous)
    task = "task_" + secrets.token_hex(16)
    node = "node_" + secrets.token_hex(16)
    call("Plan", "manage_task", action="create", task_id=task, root_node_id=node,
         module_name="Conjectures.Rollback." + label, backend="mock", imports=["Init"],
         frozen_statement="theorem rollback : (∀ a b : Nat, a + b = b + a) ∧ (∀ n : Nat, n * 1 = n)")
    lease = call("Ada", "claim_node", node_id=node, agent_id="Ada:1",
                 model_id="gpt-6-luna", model_family="test", harness="rollback", harness_version="1")
    args = dict(mode="refinement", node_id=node, agent_id="Ada:1", lease_epoch=lease["lease_epoch"],
                submission_id=label, glue_proof="by constructor <;> assumption",
                child_specs=[{"node_id": "node_" + secrets.token_hex(16), "statement": stmt}
                             for stmt in ("∀ a b : Nat, a + b = b + a", "∀ n : Nat, n * 1 = n")])
    call("Ada", "decompose_node", **args)
    call("Ada", "decompose_node", **args)
    return task, args


def state(db):
    """Compare all fixture rows and sequences, including the migration ledger."""
    tables = db.execute("SELECT tablename FROM pg_tables WHERE schemaname='public'").fetchall()
    result = {}
    for (name,) in tables:
        rows = sql.SQL("SELECT to_jsonb(t)::text FROM {} t ORDER BY 1").format(sql.Identifier(name))
        result[name] = db.execute(rows).fetchall()
    result["sequences"] = db.execute(
        "SELECT sequencename,last_value FROM pg_sequences WHERE schemaname='public' ORDER BY 1"
    ).fetchall()
    return result


def exercise(binary, env, key, label, total, previous=None):
    command([binary, "--check-migrations"], env)
    with host(binary, env) as address, psycopg.connect(env["PROOFMESH_DATABASE_URL"],
                                                       autocommit=True) as db:
        prior = db.execute("SELECT event_id, task_id, delivered_at FROM points_claim_outbox "
                           "ORDER BY event_id").fetchall()
        require(len(prior) == total - 1, f"{label}: unexpected initial queue size")
        task, args = enqueue(address, key, label, previous)
        for _ in range(100):
            rows = db.execute(
                "SELECT claim_type, wire_key_version, delivered_at IS NOT NULL "
                "FROM points_claim_outbox WHERE task_id=%s", (task,)
            ).fetchall()
            if rows == [("DECOMP_ACCEPTED", 2, True)]:
                break
            time.sleep(0.1)
        require(rows == [("DECOMP_ACCEPTED", 2, True)], f"{label}: v2 outbox write or replay failed")
        require(db.execute(
            "SELECT count(*), count(*) FILTER (WHERE delivered_at IS NULL OR wire_key_version<>2) "
            "FROM points_claim_outbox"
        ).fetchone() == (total, 0), f"{label}: expected delivered v2 events only")
        require(db.execute("SELECT event_id, task_id, delivered_at FROM points_claim_outbox "
                           "WHERE task_id<>%s ORDER BY event_id", (task,)).fetchall() == prior,
                f"{label}: earlier events changed during replay")
        print(f"{label}: preflight passed, health 200, MCP split + replay, {total} delivered v2 event(s), 0 pending")
        return args


def drill(admin, url, env, old, candidate, key):
    live = dict(env, PROOFMESH_DATABASE_URL=url + "drill")
    command([old, "--migrate"], live)
    before = exercise(old, live, key, "Before", 1)
    with psycopg.connect(live["PROOFMESH_DATABASE_URL"]) as db:
        snapshot = state(db)
    # Clone only after the Host is stopped. The original database is kept for inspection.
    admin.execute("CREATE DATABASE snapshot_before TEMPLATE drill")
    command([candidate, "--migrate"], live)
    with psycopg.connect(live["PROOFMESH_DATABASE_URL"]) as db:
        require(db.execute("SELECT enabled FROM points_subtree_policy").fetchall() == [(False,)],
                "new policy must default to off")
    exercise(candidate, live, key, "Upgraded", 2)
    with psycopg.connect(live["PROOFMESH_DATABASE_URL"]) as db:
        require(db.execute("SELECT enabled FROM points_subtree_policy").fetchall() == [(False,)],
                "new policy must stay off")
        require(db.execute(
            "SELECT count(*) FROM schema_migrations WHERE version IN (26123078,26123079,26123080,26123081)"
        ).fetchone() == (4,), "missing migration")
        upgraded = state(db)
        # EXPLAIN only plans the old conflict target. It never executes the insert.
        try:
            db.execute("EXPLAIN INSERT INTO points_claim_outbox DEFAULT VALUES "
                       "ON CONFLICT (claim_type, task_id, node_id, node_version, source_leaf) "
                       "DO NOTHING")
        except psycopg.errors.InvalidColumnReference as exc:
            require(exc.sqlstate == "42P10", "unexpected database error")
            db.rollback()
        else:
            raise RuntimeError("old conflict target still matches")
    check = subprocess.run([old, "--check-migrations"], env=live, timeout=60,
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    require(check.returncode == 2 and b"schema ledger does not match this release" in check.stdout,
            "rollback must stop on migration ledger drift")
    print("old Host --check-migrations rejected upgraded schema (exit 2)")
    with psycopg.connect(live["PROOFMESH_DATABASE_URL"]) as db:
        require(state(db) == upgraded, "old Host changed upgraded data")
    print("policy off, five-column conflict target rejected (42P10), all rows and sequences unchanged")
    # Negative control only: 86e1540 accepts newer ledger rows on ordinary
    # startup. Use a separate clone and send no MCP calls to this process.
    admin.execute("CREATE DATABASE readiness_only TEMPLATE drill")
    with host(old, dict(env, PROOFMESH_DATABASE_URL=url + "readiness_only")):
        print("negative control: old Host health 200 on a separate upgraded clone")
    admin.execute("CREATE DATABASE restored TEMPLATE snapshot_before")
    restored = dict(env, PROOFMESH_DATABASE_URL=url + "restored")
    with psycopg.connect(restored["PROOFMESH_DATABASE_URL"]) as db:
        require(state(db) == snapshot, "restored data differs from pre-upgrade snapshot")
    exercise(old, restored, key, "Restored", 2, previous=before)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("pg-bin", "old-host", "candidate-host"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    require(not args.old_host.samefile(args.candidate_host), "supply two distinct builds")
    for name in list(os.environ):
        if name.upper().startswith("PG"):
            os.environ.pop(name)
    os.environ["PGHOSTADDR"] = LOCAL
    key = secrets.token_hex(24)
    env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "TEMP", "TMP", "TMPDIR") if k in os.environ}
    with tempfile.TemporaryDirectory(prefix="pm-rollback-") as directory, \
            HTTPServer((LOCAL, 0), PointsStub) as stub:
        thread = threading.Thread(target=stub.serve_forever, daemon=True)
        thread.start()
        try:
            with cluster(Path(directory), args.pg_bin.absolute(), env) as (admin, url):
                local = f"http://{LOCAL}:{stub.server_port}"
                env.update(
                    PROOFMESH_RUST_BACKEND="mock", PROOFMESH_RUST_BACKGROUND_TASKS="1",
                    PROOFMESH_CAPABILITIES="health,mcp,live", PROOFMESH_RUST_PLANNER_CAN_CREATE_TASKS="true",
                    PROOFMESH_RUST_HOST_TOKEN="Host-" + key,
                    PROOFMESH_RUST_MEMBER_TOKENS=f"Plan:Plan-{key}:planner;Ada:Ada-{key}:prover",
                    PROOFMESH_SCORING_MODE="microservice", PROOFMESH_POINTS_SERVICE_URL=local,
                    PROOFMESH_POINTS_SERVICE_TOKEN=secrets.token_hex(24),
                    PM_VERIFY_URL=local, PM_VERIFY_WORKER_ID="test-rollback",
                    PM_VERIFY_SUBMIT_TOKEN=secrets.token_hex(24), PM_VERIFY_RECEIPT_KEY=secrets.token_hex(24),
                )
                drill(admin, url, env, args.old_host.resolve(), args.candidate_host.resolve(), key)
        finally:
            stub.shutdown()
            thread.join()


if __name__ == "__main__":
    main()
