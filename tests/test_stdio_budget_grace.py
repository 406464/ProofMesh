"""Local stdio budget boundary: a verified leaf can still be submitted (issue #139)."""

import json
import os
import subprocess
import sys

from suite_helpers import mock_service
from test_exploration import setup_task
from test_mcp_and_merger import rpc
from test_v02_ops import team_server
from test_v20a_multi_planner_dispatch import roster


def run_proxy(base, token, messages, *extra):
    proc = subprocess.run([sys.executable, "-m", "proofmesh.mcp_stdio", "--url", base + "/mcp", *extra],
                          env={**os.environ, "PROOFMESH_TOKEN": token},
                          input="".join(json.dumps(message) + "\n" for message in messages),
                          text=True, capture_output=True, check=True, timeout=20)
    return [json.loads(line) for line in proc.stdout.splitlines()]


def test_capped_proxy_forwards_submit_proof_after_verify(tmp_path):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "budget.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        claim = rpc("tools/call", {"name": "claim_node",
                                   "arguments": {"node_id": "toyRoot", "agent_id": "alice", "model_id": "gpt-5.4"}})
        submit = rpc("tools/call", {"name": "submit_proof",
                                    "arguments": {"node_id": "toyRoot", "agent_id": "alice", "proof_body": "by trivial",
                                                  "lease_epoch": 1, "submission_id": "leaf-1"}})
        verify = rpc("tools/call", {"name": "verify_draft", "arguments":
                     {"node_id":"toyRoot", "agent_id":"alice", "proof_body":"by trivial"}})
        def changed(**updates):
            return rpc("tools/call", {"name":"submit_proof","arguments":{**submit["params"]["arguments"], **updates}})
        replies = run_proxy(base, keys["alice"], [claim, verify, changed(helpers="open Nat"),
                            changed(lease_epoch=2), changed(proof_body="by simp"), submit, submit],
                            "--max-calls", "2")
        replies = [reply for reply in replies if "id" in reply]
        assert all(r["error"]["code"] == -32010 for r in replies[2:5])
        assert all(not r["result"]["isError"] for r in replies[5:])


def test_budget_error_names_the_exhausted_limit(tmp_path):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "budget.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        claim = rpc("tools/call", {"name": "claim_node",
                                   "arguments": {"node_id": "toyRoot", "agent_id": "alice", "model_id": "gpt-5.4"}})
        renew = rpc("tools/call", {"name": "renew_lease",
                                   "arguments": {"node_id": "toyRoot", "agent_id": "alice"}})
        claimed, blocked = run_proxy(base, keys["alice"], [claim, renew], "--max-calls", "1")
        assert "error" not in claimed
        assert blocked["error"]["code"] == -32010
        assert "calls 2/1" in blocked["error"]["message"]

def test_implicit_slot_lease_released_and_verified_draft_submitted(tmp_path):
    from proofmesh.provider import API, Connection

    keys, tokens = roster(lead="planner", alice="prover")
    for release in (True, False):
        with mock_service(tmp_path / f"slot-{release}.db") as svc, team_server(svc, tokens) as base:
            setup_task(svc)
            slot = Connection(base, keys["alice"]).request(API + "/attach", {"slot": 1})
            def tool(name, **args):
                return rpc("tools/call", {"name": name, "arguments": dict(node_id="toyRoot", **args)})
            calls = [tool("claim_node", model_id="gpt-5.4")]
            if not release:
                calls.extend([tool("verify_draft", proof_body="by trivial"),
                              tool("submit_proof", proof_body="by trivial", lease_epoch=1, submission_id="proof")])
            replies = run_proxy(base, slot["token"], calls, "--max-calls", "2", "--auto-release")
            assert all(not r["result"]["isError"] for r in replies if "id" in r)
            with svc.db.transaction(write=False) as conn:
                state = conn.execute("SELECT status FROM nodes WHERE node_id='toyRoot'").fetchone()[0]
                assert state == ("OPEN" if release else "VERIFIED")
