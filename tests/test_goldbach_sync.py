import json
import subprocess
from pathlib import Path

import pytest

from proofmesh import goldbach_sync as sync
from proofmesh.import_gap import public_gap
from proofmesh.service import authenticated_as
from suite_helpers import mock_service
from test_exploration import orders, setup_task

MODULE = "Conjectures.Demo.EvenSumBound"
MODEL = "gpt-5.5"


def gap(key):
    return {"id": key, "module": MODULE, "statement": "True", "imports": ["Mathlib"]}


def desk(tmp_path, monkeypatch, keys):
    proved = dict.fromkeys(keys, False)
    targets = [{"id": key, "checkout": str(tmp_path / key)} for key in keys]
    config = dict(owner="operator", tool=__file__, focus_limit=1, targets=targets)

    def catalogue(tool, checkout, action, *args):
        assert action == "catalogue-status"
        return json.dumps({"gaps": [{"id": k, "proved": v} for k, v in proved.items()]})

    monkeypatch.setattr(sync, "official", catalogue)
    monkeypatch.setattr(sync, "proved_target", lambda key: (MODULE, "True"))
    monkeypatch.setattr(sync, "gateway_gap", lambda tool, key, checkout: public_gap(gap(key)))
    return config, proved


def test_rotation_planner_priority_and_authoritative_stop(tmp_path, monkeypatch):
    config, proved = desk(tmp_path, monkeypatch, ["L-first", "L-next"])
    with mock_service(tmp_path / "host.db") as svc:
        for _ in range(2):
            assert sync.reconcile(svc, config) == dict(focused=["L-first"], retired=[], errors=[])
        with authenticated_as("prover", "alice"):
            assert len(svc.list_exploration("L-first")["orders"]) == 2
            research = svc.claim_next_exploration("alice")
        claim = svc.claim_next_node("bob", model_id=MODEL)
        assert claim["task_id"] == research["task_id"] == "L-first"
        svc.save_checkpoint(claim["node_id"], "bob", note="working on induction")
        setup_task(svc)
        planner_work, = orders(svc, ["planner priority"])
        with authenticated_as("prover", "charlie"):
            assert svc.claim_next_exploration("charlie")["work_id"] == planner_work
        assert svc.claim_next_node("dana", model_id=MODEL)["task_id"] == "toy"
        proved["L-first"] = True
        assert sync.reconcile(svc, config) == dict(focused=["L-next"], retired=["L-first"], errors=[])
        assert sync.reconcile(svc, config)["retired"] == []
        assert svc.list_open_nodes("L-first") == []
        assert svc.list_tasks()[0]["open_nodes"] == 0
        with pytest.raises(ValueError, match="not open"):
            svc.claim_node(claim["node_id"], "eve", model_id=MODEL)
        with pytest.raises(ValueError, match="active lease"):
            svc.renew_lease(claim["node_id"], "bob")
        with authenticated_as("prover", "alice"), pytest.raises(ValueError):
            svc.renew_exploration(research["work_id"], "alice", research["epoch"])
        with svc.db.transaction(write=False) as conn:
            node = conn.execute("SELECT draft_checkpoint FROM nodes WHERE node_id=?", (claim["node_id"],)).fetchone()
            assert "working on induction" in node[0]
        assert svc.claim_next_node("eve", model_id=MODEL)["task_id"] == "L-next"


def test_explicit_preference_falls_back_only_after_planner_work(tmp_path, monkeypatch):
    config, _ = desk(tmp_path, monkeypatch, ["L-first"])
    with mock_service(tmp_path / "host.db") as svc:
        sync.reconcile(svc, config)
        setup_task(svc)
        orders(svc, ["private"], assigned_to=None)
        assert svc.claim_next_node("one", model_id=MODEL, preferred_task_id="L-first")["task_id"] == "toy"
        with authenticated_as("prover", "two"):
            assert svc.claim_next_exploration("two")["task_id"] == "toy"
            assert svc.claim_next_exploration("two")["task_id"] == "L-first"
        assert svc.claim_next_node("three", model_id=MODEL)["task_id"] == "L-first"


def test_confirm_legacy_target_before_retirement_and_preserve_partial_snapshot(tmp_path, monkeypatch):
    config, proved = desk(tmp_path, monkeypatch, ["L-first", "L-plan", "L-different"])
    with mock_service(tmp_path / "host.db") as svc:
        for key in ("L-plan", "L-different"):
            payload = public_gap(gap(key))
            if key == "L-different":
                payload["frozen_statement"] = "False"
            svc.create_task(**payload)
            proved[key] = True
        result = sync.reconcile(svc, config)
        assert result["retired"] == ["L-plan"] and len(result["errors"]) == 1
        assert svc.get_task_overview("L-different")["status"] == "ACTIVE"
        del proved["L-first"]
        result = sync.reconcile(svc, config)
        assert not result["retired"]
        assert svc.get_task_overview("L-first")["status"] == sync.STANDBY
        proved["L-first"] = False
        assert sync.reconcile(svc, config)["focused"] == ["L-first"]


def test_official_commands_on_named_checkout_and_refusal_is_not_repolled(tmp_path, monkeypatch):
    subprocess.run(["git", "init", "-q", str(tmp_path)], check=True)
    key = "L-demo"
    calls = []

    def official(tool, checkout, action, *args):
        calls.append(action)
        if action == "claim":
            assert args == (key, "--problem", "goldbach")
            raise ValueError("claim refused")
        return json.dumps(dict(gap=key, kind="prove", state="working"))

    monkeypatch.setattr(sync, "official", official)
    for _ in range(2):
        with pytest.raises(ValueError):
            sync.gateway_gap(Path(__file__), key, tmp_path)
    assert calls == ["claim"]
    lease = tmp_path / ".git/goldbach-lease.json"
    lease.write_text(json.dumps(dict(kind="prove", problem="goldbach", gap=gap(key))))
    assert sync.gateway_gap(Path(__file__), key, tmp_path) == public_gap(gap(key))
    lease.write_text(json.dumps(dict(kind="cut", problem="goldbach", gap=gap(key))))
    with pytest.raises(ValueError, match="different"):
        sync.gateway_gap(Path(__file__), key, tmp_path)


def test_verdict_during_compilation_blocks_late_write(tmp_path, monkeypatch):
    config, proved = desk(tmp_path, monkeypatch, ["L-first"])
    with mock_service(tmp_path / "host.db") as svc:
        sync.reconcile(svc, config)
        claim = svc.claim_next_node("bob", model_id=MODEL)
        verify = svc.verifier.verify

        def verdict_during_check(*args, **kwargs):
            proved["L-first"] = True
            assert sync.reconcile(svc, config)["retired"] == ["L-first"]
            return verify(*args, **kwargs)

        monkeypatch.setattr(svc.verifier, "verify", verdict_during_check)
        with pytest.raises(ValueError, match="active lease"):
            svc.submit_proof(claim["node_id"], "bob", "by trivial")
        overview = svc.get_task_overview("L-first")
        assert overview["status"] == sync.PROVED
        assert not svc.get_merged_proof("L-first")["merged_source"]


def test_automatic_research_dispatch_over_http_and_scope(tmp_path):
    from test_v02_ops import team_server
    from test_v03_planner_and_flex import call, success
    from test_v20a_multi_planner_dispatch import roster

    keys, tokens = roster(operator="admin", alice="prover")
    with mock_service(tmp_path / "host.db") as svc, team_server(svc, tokens) as base:
        with authenticated_as("admin", "operator"):
            sync.activate(svc, public_gap(gap("L-first")), "operator")
        lease = success(base, keys["alice"], "claim_next_exploration", agent_id="alice:one")
        assert lease["dispatched"] and lease["task_id"] == "L-first"
        blocked = call(base, lease["delegation_token"], "claim_next_exploration", agent_id="alice:one")
        assert blocked["error"]["code"] == -32003


def test_conflicting_focus_does_not_starve_next_target(tmp_path, monkeypatch):
    config, _ = desk(tmp_path, monkeypatch, ["L-conflict", "L-next"])
    with mock_service(tmp_path / "host.db") as svc:
        payload = public_gap(gap("L-conflict"))
        svc.create_task(**{**payload, "frozen_statement": "False"})
        result = sync.reconcile(svc, config)
        assert result["focused"] == ["L-next"] and len(result["errors"]) == 1
        assert svc.get_task_overview("L-conflict")["frozen_statement"] == "False"
