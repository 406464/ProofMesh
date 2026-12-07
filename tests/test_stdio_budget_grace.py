"""Local stdio budget boundary: only a just-verified leaf may submit after the cap (issue #139)."""

import json
import os
import subprocess
import sys

from suite_helpers import mock_service
from test_exploration import setup_task
from test_v02_ops import team_server
from test_v20a_multi_planner_dispatch import roster


def run_proxy(base, token, messages, *extra):
    proc = subprocess.run([sys.executable, "-m", "proofmesh.mcp_stdio", "--url", base + "/mcp", *extra],
                          env={**os.environ, "PROOFMESH_TOKEN": token},
                          input="".join(json.dumps(message) + "\n" for message in messages),
                          text=True, capture_output=True, check=True, timeout=20)
    return [json.loads(line) for line in proc.stdout.splitlines() if "id" in json.loads(line)]


def node_status(svc):
    with svc.db.transaction(write=False) as conn:
        return conn.execute("SELECT status FROM nodes WHERE node_id='toyRoot'").fetchone()["status"]


def claim_request():
    return {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "claim_node",
                       "arguments": {"node_id": "toyRoot", "agent_id": "alice", "model_id": "gpt-5.4"}}}


def test_verified_draft_can_submit_after_the_cap(tmp_path):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "budget.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        verify = {"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                  "params": {"name": "verify_draft",
                             "arguments": {"node_id": "toyRoot", "agent_id": "alice", "proof_body": "by trivial"}}}
        submit = {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                  "params": {"name": "submit_proof",
                             "arguments": {"node_id": "toyRoot", "agent_id": "alice", "proof_body": "by trivial",
                                           "lease_epoch": 1, "submission_id": "leaf-1"}}}
        claimed, verified, submitted = run_proxy(base, keys["alice"], [claim_request(), verify, submit],
                                                "--max-calls", "2")
        assert "error" not in claimed and not claimed["result"]["isError"], claimed
        assert "error" not in verified and not verified["result"]["isError"], verified
        # Third call is past the cap, but the draft verified in this session may settle the leaf.
        assert "error" not in submitted, submitted
        assert submitted["result"]["isError"] is False, submitted
        assert node_status(svc) == "VERIFIED"


def test_unverified_submit_is_blocked_at_the_cap(tmp_path):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "budget.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        submit = {"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                  "params": {"name": "submit_proof",
                             "arguments": {"node_id": "toyRoot", "agent_id": "alice", "proof_body": "by trivial",
                                           "lease_epoch": 1, "submission_id": "leaf-1"}}}
        claimed, blocked = run_proxy(base, keys["alice"], [claim_request(), submit], "--max-calls", "1")
        assert "error" not in claimed
        assert blocked["error"]["code"] == -32010
        assert "calls 2/1" in blocked["error"]["message"]
        assert node_status(svc) == "LEASED"


def test_budget_error_names_the_exhausted_limit(tmp_path):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "budget.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        renew = {"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                 "params": {"name": "renew_lease", "arguments": {"node_id": "toyRoot", "agent_id": "alice"}}}
        claimed, blocked = run_proxy(base, keys["alice"], [claim_request(), renew], "--max-calls", "1")
        assert "error" not in claimed
        assert blocked["error"]["code"] == -32010
        assert "calls 2/1" in blocked["error"]["message"]
