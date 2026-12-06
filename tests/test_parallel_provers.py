"""Exercise the dashboard contract, real HTTP claims, independent local processes, and stdio attachment."""

import json
import multiprocessing
import os
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

from proofmesh.instances import HANDOFF_COOLDOWN, HEARTBEAT_TTL
from proofmesh.provider import API, Connection, claim_next, client_command, run_slot, supervise
from suite_helpers import mock_service
from test_v02_ops import team_server
from test_v03_planner_and_flex import call, success
from test_v20a_multi_planner_dispatch import roster, task
from test_v23_invites_and_hot_tokens import request


def until(check, timeout=25):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(0.05)
    raise AssertionError("timed out waiting for Prover lifecycle")


def test_local_model_endpoint_stays_with_its_credential(monkeypatch):
    monkeypatch.setenv("OPENAI_BASE_URL", "http://localhost:9876/v1")
    args = client_command(["codex"], "codex", "toy-model", "http://localhost:9877")
    assert 'openai_base_url="http://localhost:9876/v1"' in args
    assert 'mcp_servers.proofmesh.url="http://localhost:9877/mcp"' in args


def test_member_slots_and_quota(tmp_path):
    with mock_service(tmp_path / "test.db") as svc:
        keys, tokens = roster(owner="prover", other="prover", compiler="verifier")
        for i in range(6):
            svc.create_task(**task("Toy" + str(i)))
        with team_server(svc, tokens) as base:
            owner = Connection(base, keys["owner"])
            assert request(base, API)[0] == 401
            assert request(base, API, token=keys["compiler"])[0] == 403
            assert owner.request(API)["desired_count"] == 1
            for bad in (True, 1.5, -1, 33):
                assert request(base, API, {"count": bad}, owner.token)[0] == 400
            five = owner.request(API, {"count": 5})
            assert five == owner.request(API, {"count": 5})
            assert five["lease_limit"] == 4 and all(a["status"] == "offline" for a in five["agents"])
            assert Connection(base, keys["other"]).request(API)["desired_count"] == 1
            with ThreadPoolExecutor(2) as pool:
                race = list(pool.map(lambda _: request(base, API + "/attach", {"slot": 1}, owner.token), range(2)))
            assert sorted(status for status, _ in race) == [201, 409]
            sessions = [next(data for status, data in race if status == 201)]
            sessions.extend(owner.request(API + "/attach", {"slot": n}) for n in range(2, 6))
            assert all(a["status"] == "idle" for a in owner.request(API)["agents"])
            with ThreadPoolExecutor(5) as pool:
                replies = list(pool.map(lambda s: call(base, s["token"], "claim_next_node", model_id="gpt-5.4")["result"], sessions))
            held = [json.loads(r["content"][0]["text"])["node_id"] for r in replies if not r["isError"]]
            assert len(held) == len(set(held)) == 4
            assert [r["content"][0]["text"] for r in replies if r["isError"]] == ["active lease limit reached for member"]
            agents = owner.request(API)["agents"]
            i = next(i for i, row in enumerate(agents) if row["status"] == "working")
            current = sessions[i]
            node = agents[i]["node_id"]
            assert "already has a task" in call(base, current["token"], "claim_next_node", model_id="gpt-5.4")["result"]["content"][0]["text"]
            assert request(base, API, {"count": 0}, current["token"])[0] == 403
            assert call(base, current["token"], "renew_lease", node_id=node,
                        agent_id=sessions[(i + 1) % 5]["agent_id"])["error"]["code"] == -32003
            owner.request(API, {"stop": [i + 1]})
            success(base, current["token"], "renew_lease", node_id=node)
            success(base, current["token"], "save_checkpoint", node_id=node, note="toy handoff", release=True)
            assert "stopping" in call(base, current["token"], "claim_next_node", model_id="gpt-5.4")["result"]["content"][0]["text"]
            assert Connection(base, current["token"]).request(API + "/heartbeat", {})["stop"]
            assert owner.request(API)["agents"][i]["status"] == "offline"
            assert len([a for a in owner.request(API)["agents"] if a["status"] == "working"]) == 3


def test_provider_checkpoint_handoff_is_per_instance_and_node(tmp_path):
    with mock_service(tmp_path / "handoff.db") as svc:
        svc.create_task(**task("First"))
        keys, tokens = roster(owner="planner")
        with team_server(svc, tokens) as base:
            owner = Connection(base, keys["owner"])
            owner.request(API, {"count": 2})
            first, peer = (owner.request(API + "/attach", {"slot": slot}) for slot in (1, 2))

            def next_node(instance):
                return claim_next(Connection(base, instance["token"]), instance["agent_id"], "codex", "gpt-5.4", None)

            def handoff(instance):
                success(base, instance["token"], "save_checkpoint", node_id="FirstRoot", note="try induction", release=True)

            assert next_node(first)["node_id"] == "FirstRoot"
            handoff(first)
            assert next_node(first) is None
            direct = call(base, first["token"], "claim_node", node_id="FirstRoot", model_id="gpt-5.4")
            assert "recently handed off" in direct["result"]["content"][0]["text"]
            assert next_node(peer)["node_id"] == "FirstRoot"
            handoff(peer)
            assert next_node(first) is None and next_node(peer) is None
            svc.create_task(**task("Second"))
            assert next_node(first)["node_id"] == "SecondRoot"
            with svc.db.transaction() as conn:
                conn.execute("UPDATE contribution_sessions SET ended_at=ended_at-? WHERE agent_id=? AND outcome='CHECKPOINT'",
                             (HANDOFF_COOLDOWN, peer["agent_id"]))
            assert next_node(peer)["node_id"] == "FirstRoot"


def test_idle_slot_stops_successfully_and_can_restart(tmp_path):
    keys, tokens = roster(owner="prover")
    with mock_service(tmp_path / "idle.db") as svc, team_server(svc, tokens) as base:
        owner = Connection(base, keys["owner"])
        ctx = multiprocessing.get_context("spawn")
        stop = ctx.Event()
        for _ in range(2):
            owner.request(API, {"count": 1})
            worker = ctx.Process(target=run_slot, args=(owner, 1, [sys.executable], "codex", "gpt-5.4", None, stop, 0.05))
            worker.start()
            try:
                until(lambda: owner.request(API)["agents"][0]["status"] == "idle")
                owner.request(API, {"count": 0})
                worker.join(5)
                assert worker.exitcode == 0
            finally:
                if worker.is_alive():
                    stop.set()
                    worker.join(5)
                worker.close()


def test_stale_attachment_and_revocation(tmp_path):
    with mock_service(tmp_path / "test.db") as svc, team_server(svc) as base:
        svc.create_task(**task("Toy"))
        invite = svc.create_invite(role="prover")
        _, member = request(base, "/api/invites/redeem", {"code": invite["code"], "member_id": "ada"})
        owner = Connection(base, member["token"])
        first = owner.request(API + "/attach", {"slot": 1})
        success(base, first["token"], "claim_next_node", model_id="gpt-5.4")
        success(base, first["token"], "save_checkpoint", node_id="ToyRoot", note="keep my checkpoint")
        with svc.db.transaction() as conn:
            conn.execute("UPDATE prover_instances SET last_seen_at=?", (time.time() - HEARTBEAT_TTL - 1,))
        assert owner.request(API)["agents"][0]["status"] == "offline"
        new = owner.request(API + "/attach", {"slot": 1})
        assert new["agent_id"] == first["agent_id"] and new["token"] != first["token"]
        assert request(base, API + "/heartbeat", {}, first["token"])[0] == 401
        claim = success(base, new["token"], "claim_next_node", model_id="gpt-5.4")
        assert "keep my checkpoint" in claim["draft_checkpoint"]["note"]
        svc.revoke_member_token(member["token_id"])
        assert request(base, API + "/heartbeat", {}, new["token"])[0] == 401
        with svc.db.transaction(write=False) as conn:
            assert conn.execute("SELECT status FROM nodes WHERE node_id='ToyRoot'").fetchone()[0] == "OPEN"


@pytest.mark.parametrize("client", ["codex", "claude-code"])
def test_provider_starts_real_independent_processes_and_drains(tmp_path, client, monkeypatch):
    monkeypatch.setenv("PROOFMESH_MAX_ACTIVE_LEASES_PER_MEMBER", "5")
    with mock_service(tmp_path / "provider.db") as svc:
        keys, tokens = roster(ada="prover")
        for i in range(5):
            svc.create_task(**task("Demo" + str(i)))
        with team_server(svc, tokens) as base:
            owner = Connection(base, keys["ada"])
            stop = multiprocessing.get_context("spawn").Event()
            program = [sys.executable, str(Path(__file__).with_name("prover_client_fixture.py").resolve()), str(tmp_path)]
            manager = threading.Thread(target=supervise, args=(owner, program, client, "gpt-5.4", None, 5, stop),
                                       kwargs={"interval": 0.12})
            manager.start()
            try:
                for count in (1, 3, 5):
                    owner.request(API, {"count": count})
                    until(lambda: len(list(tmp_path.glob("*.ready"))) == count)
                traces = [json.loads(p.read_text(encoding="utf-8")) for p in tmp_path.glob("*.ready")]
                for field in ("pid", "worker", "cwd"):
                    assert len({trace[field] for trace in traces}) == 5
                busy = owner.request(API)["agents"]
                assert len({a["node_id"] for a in busy if a["status"] == "working"}) == 5
                owner.request(API, {"stop": [2, 4]})
                drained = owner.request(API, {"count": 1})
                assert [a["slot"] for a in drained["agents"] if a["enabled"]] == [1]
                assert all(a["status"] == "working" for a in drained["agents"])
                (tmp_path / "finish").touch()
                until(lambda: [a["status"] for a in owner.request(API)["agents"]] == ["idle"] + ["offline"] * 4)
                with svc.db.transaction(write=False) as conn:
                    assert {r[0] for r in conn.execute("SELECT contributor FROM nodes WHERE status='VERIFIED'")} == {
                        a["agent_id"] for a in busy}
                owner.request(API, {"count": 0})
                until(lambda: all(a["status"] == "offline" for a in owner.request(API)["agents"]))
            finally:
                stop.set()
                (tmp_path / "finish").touch()
                manager.join(15)
                assert not manager.is_alive()


def test_attach_an_existing_stdio_client(tmp_path):
    with mock_service(tmp_path / "stdio.db") as svc:
        svc.create_task(**task("Single"))
        keys, tokens = roster(member="prover")
        with team_server(svc, tokens) as base:
            calls = [("claim_next_node", {"model_id": "gpt-5.4"}), ("submit_proof", {"node_id": "SingleRoot", "proof_body": "by trivial"})]
            data = "".join(json.dumps({"jsonrpc": "2.0", "id": i, "method": "tools/call",
                                       "params": {"name": name, "arguments": args}}) + "\n"
                           for i, (name, args) in enumerate(calls))
            process = subprocess.run([sys.executable, "-m", "proofmesh.mcp_stdio", "--url", base + "/mcp",
                                      "--agent-slot", "1"], input=data, text=True, encoding="utf-8", capture_output=True,
                                     check=True, timeout=15, env={**os.environ, "PROOFMESH_TOKEN": keys["member"]})
            replies = [json.loads(line)["result"] for line in process.stdout.splitlines()]
            assert len(replies) == 2 and all(not r["isError"] for r in replies)
            row = Connection(base, keys["member"]).request(API)["agents"][0]
            assert row["status"] == "offline" and row["last_seen_at"]


def test_member_device_activity_and_access_revocation(tmp_path):
    from proofmesh.demo_task import seed_demo
    with mock_service(tmp_path / "devices.db") as svc:
        seed_demo(svc)
        keys, tokens = roster(owner="prover", other="prover")
        with team_server(svc, tokens) as base:
            owner = Connection(base, keys["owner"])
            agent = owner.request(API + "/attach", {"slot": 1})
            success(base, agent["token"], "claim_node", node_id="sub_1", model_id="gpt-5.4")
            success(base, agent["token"], "submit_proof", node_id="sub_1", proof_body="by decide")
            success(base, agent["token"], "claim_node", node_id="sub_2", model_id="gpt-5.4")
            detail = owner.request(API + "?activity=1")
            assert detail["solved_hour"] == detail["online_count"] == 1
            row = detail["agents"][0]
            assert row["status"] == "working" and row["node_id"] == "sub_2"
            revoke = {k: row[k] for k in ("access_id", "agent_id")}
            assert request(base, API + "/revoke", revoke, keys["other"])[0] == 404
            assert request(base, API + "/revoke", revoke, agent["token"])[0] == 403
            assert request(base, API + "/revoke", {**revoke, "access_id": "stale"}, owner.token)[0] == 409
            owner.request(API + "/revoke", revoke)
            assert request(base, API + "/heartbeat", {}, agent["token"])[0] == 401
            assert request(base, API + "/attach", {"slot": 1}, owner.token)[0] == 409
            detail = owner.request(API + "?activity=1")
            assert detail["online_count"] == detail["active_leases"] == 0
            assert detail["solved_hour"] == 1 and not detail["agents"][0]["enabled"]
            with svc.db.transaction() as conn:
                conn.execute("UPDATE contribution_sessions SET ended_at=ended_at-3601 WHERE outcome='VERIFIED'")
            assert owner.request(API + "?activity=1")["solved_hour"] == 0
