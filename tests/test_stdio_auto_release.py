"""stdio proxy releases an active node lease on exit when --auto-release is set (issue #141)."""

import json
import os
import subprocess
import sys

from proofmesh.mcp_stdio import claim_window
from suite_helpers import mock_service
from test_exploration import setup_task
from test_v02_ops import team_server
from test_v20a_multi_planner_dispatch import roster


def start_proxy(base, token, auto_release):
    arguments = [sys.executable, "-m", "proofmesh.mcp_stdio", "--url", base + "/mcp"]
    if auto_release:
        arguments.append("--auto-release")
    return subprocess.Popen(arguments, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            text=True, encoding="utf-8", env={**os.environ, "PROOFMESH_TOKEN": token})


def read_reply(process, identifier):
    while True:
        line = process.stdout.readline()
        assert line, process.stderr.read()
        reply = json.loads(line)
        if reply.get("id") == identifier:
            return reply


def call(process, identifier, name, arguments):
    request = {"jsonrpc": "2.0", "id": identifier, "method": "tools/call",
               "params": {"name": name, "arguments": arguments}}
    process.stdin.write(json.dumps(request) + "\n")
    process.stdin.flush()
    reply = read_reply(process, identifier)
    assert "error" not in reply, reply
    return reply


def finish(process):
    process.stdin.close()
    process.wait(timeout=30)
    process.stdout.close()
    process.stderr.close()


def claim_and_exit(base, token, auto_release):
    process = start_proxy(base, token, auto_release)
    try:
        reply = call(process, 1, "claim_node",
                     {"node_id": "toyRoot", "agent_id": "alice", "model_id": "gpt-5.4"})
        assert not reply["result"]["isError"], reply
    finally:
        finish(process)


def node_state(svc):
    with svc.db.transaction(write=False) as conn:
        row = conn.execute("SELECT status,claimed_by FROM nodes WHERE node_id='toyRoot'").fetchone()
    return row["status"], row["claimed_by"]


def node_checkpoint(svc):
    with svc.db.transaction(write=False) as conn:
        row = conn.execute("SELECT draft_checkpoint FROM nodes WHERE node_id='toyRoot'").fetchone()
    return json.loads(row["draft_checkpoint"]) if row["draft_checkpoint"] else None


def test_auto_release_returns_the_lease_on_exit(tmp_path):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "release.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        claim_and_exit(base, keys["alice"], auto_release=True)
        assert node_state(svc) == ("OPEN", None)


def test_lease_stays_without_auto_release(tmp_path):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "release.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        claim_and_exit(base, keys["alice"], auto_release=False)
        assert node_state(svc) == ("LEASED", "alice")


def test_auto_release_preserves_the_saved_draft(tmp_path):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "release.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        process = start_proxy(base, keys["alice"], auto_release=True)
        try:
            assert not call(process, 1, "claim_node",
                            {"node_id": "toyRoot", "agent_id": "alice", "model_id": "gpt-5.4"})["result"]["isError"]
            saved = call(process, 2, "save_checkpoint", {
                "node_id": "toyRoot", "agent_id": "alice", "partial_code": "draft",
                "helpers": "def helper := 1", "note": "progress note"})
            assert not saved["result"]["isError"], saved
        finally:
            finish(process)
        assert node_state(svc) == ("OPEN", None)
        checkpoint = node_checkpoint(svc)
        assert checkpoint["partial_code"] == "draft"
        assert checkpoint["helpers"] == "def helper := 1"
        assert checkpoint["note"] == "progress note"


def test_dispatched_false_keeps_the_held_claim_for_release(tmp_path):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "release.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        process = start_proxy(base, keys["alice"], auto_release=True)
        try:
            assert not call(process, 1, "claim_node",
                            {"node_id": "toyRoot", "agent_id": "alice", "model_id": "gpt-5.4"})["result"]["isError"]
            empty = call(process, 2, "claim_next_node",
                         {"agent_id": "alice", "preferred_task_id": "toy", "model_id": "gpt-5.4"})
            assert json.loads(empty["result"]["content"][0]["text"])["dispatched"] is False
        finally:
            finish(process)
        assert node_state(svc) == ("OPEN", None)


def test_claim_window_accepts_an_omitted_agent_id():
    response = {"result": {"isError": False, "content": [
        {"type": "text", "text": json.dumps({"node_id": "root", "lease_epoch": 2})}]}}
    assert claim_window("claim_node", {"node_id": "root"}, response) == {
        "node_id": "root", "agent_id": "", "lease_epoch": 2}

