"""Local stdio budget boundary: only the exact verified draft may submit after the cap (issue #139)."""

import json
import os
import subprocess
import sys

import pytest

from proofmesh.mcp_stdio import submit_matches
from suite_helpers import mock_service
from test_exploration import setup_task
from test_v02_ops import team_server
from test_v20a_multi_planner_dispatch import roster


def run_proxy(base, token, lines, *extra):
    proc = subprocess.run([sys.executable, "-m", "proofmesh.mcp_stdio", "--url", base + "/mcp", *extra],
                          env={**os.environ, "PROOFMESH_TOKEN": token},
                          input="".join(line + "\n" for line in lines),
                          text=True, capture_output=True, check=True, timeout=20)
    return [json.loads(line) for line in proc.stdout.splitlines() if "id" in json.loads(line)]


def packet(identifier, name, arguments):
    return json.dumps({"jsonrpc": "2.0", "id": identifier, "method": "tools/call",
                       "params": {"name": name, "arguments": arguments}})


def node_status(svc):
    with svc.db.transaction(write=False) as conn:
        return conn.execute("SELECT status FROM nodes WHERE node_id='toyRoot'").fetchone()["status"]


CLAIM = packet(1, "claim_node", {"node_id": "toyRoot", "agent_id": "alice", "model_id": "gpt-5.4"})
VERIFY = packet(2, "verify_draft", {"node_id": "toyRoot", "agent_id": "alice", "proof_body": "by trivial"})
SUBMIT = packet(3, "submit_proof", {"node_id": "toyRoot", "agent_id": "alice", "proof_body": "by trivial",
                                    "lease_epoch": 1, "submission_id": "leaf-1"})


def test_verified_draft_can_submit_after_the_cap(tmp_path):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "budget.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        claimed, verified, submitted = run_proxy(base, keys["alice"], [CLAIM, VERIFY, SUBMIT], "--max-calls", "2")
        assert "error" not in claimed and not claimed["result"]["isError"], claimed
        assert "error" not in verified and not verified["result"]["isError"], verified
        # Third call is past the cap, but the exact draft verified in this session may settle it.
        assert "error" not in submitted, submitted
        assert submitted["result"]["isError"] is False, submitted
        assert node_status(svc) == "VERIFIED"


@pytest.mark.parametrize("changed", [
    {"proof_body": "by exact trivial"},
    {"helpers": "def helper := 1"},
])
def test_capped_submit_rejects_a_changed_draft(tmp_path, changed):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "budget.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        submit = json.loads(SUBMIT)
        submit["params"]["arguments"].update(changed)
        claimed, verified, blocked = run_proxy(base, keys["alice"],
                                               [CLAIM, VERIFY, json.dumps(submit)], "--max-calls", "2")
        assert "error" not in claimed and "error" not in verified
        assert blocked["error"]["code"] == -32010
        assert node_status(svc) == "LEASED"


def test_unverified_submit_is_blocked_at_the_cap(tmp_path):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "budget.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        claimed, blocked = run_proxy(base, keys["alice"], [CLAIM, SUBMIT], "--max-calls", "1")
        assert "error" not in claimed
        assert blocked["error"]["code"] == -32010
        assert "calls 2/1" in blocked["error"]["message"]


def test_malformed_line_does_not_break_the_next_request(tmp_path):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "budget.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        replies = run_proxy(base, keys["alice"], ["not-json", CLAIM], "--max-calls", "2")
        assert replies[0]["error"]["code"] == -32700 and replies[0]["id"] is None
        assert replies[1]["id"] == 1 and "error" not in replies[1]


def test_submit_matches_requires_the_exact_verified_draft():
    drafts = {("root", "alice", 3): {("by trivial", ""), ("by exact trivial", "")}}
    epochs = {("root", "alice"): 3}
    exact = {"node_id": "root", "agent_id": "alice", "lease_epoch": 3, "proof_body": "by trivial"}
    assert submit_matches(exact, drafts, epochs)
    assert submit_matches(dict(exact, proof_body="by exact trivial"), drafts, epochs)
    assert not submit_matches(dict(exact, proof_body="unverified body"), drafts, epochs)
    assert not submit_matches(dict(exact, helpers="def helper := 1"), drafts, epochs)
    assert not submit_matches(dict(exact, lease_epoch=2), drafts, epochs)
    # Omitting lease_epoch uses only the latest claimed epoch.
    assert submit_matches({key: value for key, value in exact.items() if key != "lease_epoch"}, drafts, epochs)


