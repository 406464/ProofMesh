"""Deterministic red-team audit: split shape, hygiene and transport."""

import json
from contextlib import closing

import pytest

from proofmesh import cli
from proofmesh.db import ProofMeshDB
from proofmesh.redteam import POLICY
from proofmesh.rpc import dispatch, tool_definition, tools_for_role
from proofmesh.service import ProofMeshService
from proofmesh.verifier import Verifier
from test_v02_ops import team_server
from test_v20a_multi_planner_dispatch import roster
from test_v23_invites_and_hot_tokens import request


@pytest.fixture
def service():
    with closing(ProofMeshDB(":memory:")) as db:
        yield ProofMeshService(db, Verifier("mock"))


def _split_args():
    return dict(task_id="tree", root_node_id="treeRoot", module_name="Conjectures.Demo.RedTeam",
                frozen_statement="2 + 2 ≤ 8",
                child_specs=[{"node_id": "left", "statement": "2 + 2 ≤ 6"},
                             {"node_id": "right", "statement": "6 ≤ 8"}],
                glue_proof="by\n  exact Nat.le_trans left right")


def _split(service):
    service.create_task(**_split_args())


def _codes(report):
    return {finding["code"] for finding in report["findings"]}


def test_clean_split_passes(service):
    _split(service)
    report = service.run_red_team_audit("tree")
    assert report["policy"] == POLICY and report["scope"] == "task"
    assert report["summary"]["ok"] is True and report["findings"] == []
    assert report["summary"]["nodes"] == 3


def test_statement_drift_is_a_hard_finding(service):
    _split(service)
    with service.db.transaction() as conn:
        conn.execute("UPDATE nodes SET statement='False' WHERE node_id='treeRoot'")
    report = service.run_red_team_audit("tree")
    assert "STATEMENT_MISMATCH" in _codes(report)
    assert report["summary"]["highest_severity"] == "high" and report["summary"]["ok"] is False


def test_duplicate_and_self_similar_children(service):
    _split(service)
    with service.db.transaction() as conn:
        conn.execute("UPDATE nodes SET statement='2 + 2 ≤ 6' WHERE node_id='right'")
    assert "DUPLICATE_CHILD" in _codes(service.run_red_team_audit("tree"))
    with service.db.transaction() as conn:
        conn.execute("UPDATE nodes SET statement='2 + 2 ≤ 8' WHERE node_id='right'")
    assert "CHILD_EQUALS_PARENT" in _codes(service.run_red_team_audit("tree"))


def test_glue_missing_and_unused_child(service):
    _split(service)
    with service.db.transaction() as conn:
        conn.execute("UPDATE nodes SET glue_proof=NULL WHERE node_id='treeRoot'")
    assert "GLUE_MISSING" in _codes(service.run_red_team_audit("tree"))
    with service.db.transaction() as conn:
        conn.execute("UPDATE nodes SET glue_proof='by trivial' WHERE node_id='treeRoot'")
    assert "GLUE_UNUSED_CHILD" in _codes(service.run_red_team_audit("tree"))


def test_dependency_reference_and_cycle(service):
    _split(service)
    with service.db.transaction() as conn:
        conn.execute("UPDATE nodes SET depends_on='[\"missing\"]' WHERE node_id='left'")
    assert "DEPENDS_ON_MISSING" in _codes(service.run_red_team_audit("tree"))
    with service.db.transaction() as conn:
        conn.execute("UPDATE nodes SET depends_on='[\"right\"]' WHERE node_id='left'")
        conn.execute("UPDATE nodes SET depends_on='[\"left\"]' WHERE node_id='right'")
    report = service.run_red_team_audit("tree")
    assert "DEPENDS_ON_CYCLE" in _codes(report)
    assert report["summary"]["highest_severity"] == "high"


def test_stored_proof_hygiene(service):
    _split(service)
    with service.db.transaction() as conn:
        conn.execute("UPDATE nodes SET verified_body='by sorry' WHERE node_id='left'")
    report = service.run_red_team_audit("tree")
    assert "PROOF_HYGIENE" in _codes(report) and report["summary"]["ok"] is False


def test_hygiene_lexer_tracks_nested_comments_and_strings(service):
    _split(service)
    body = "/- outer\n  /- inner -/\n  sorry\n-/\nby exact \"sorry -- /- -/\""
    with service.db.transaction() as conn:
        conn.execute("UPDATE nodes SET verified_body=? WHERE node_id='left'", (body,))
    report = service.run_red_team_audit("tree")
    assert "PROOF_HYGIENE" not in _codes(report) and report["summary"]["ok"] is True
    with service.db.transaction() as conn:
        conn.execute("UPDATE nodes SET verified_body=? WHERE node_id='left'", (body + " sorry",))
    report = service.run_red_team_audit("tree")
    assert "PROOF_HYGIENE" in _codes(report) and report["summary"]["ok"] is False


def test_reopened_parent_ignores_pruned_descendants(service):
    _split(service)
    service.replan_node("treeRoot")
    report = service.run_red_team_audit("tree")
    assert report["summary"]["nodes"] == 1
    assert report["findings"] == [] and report["summary"]["ok"] is True


def test_proposed_split_is_read_only(service):
    _split(service)
    with service.db.transaction(write=False) as conn:
        before = conn.execute("SELECT COUNT(*) FROM nodes WHERE task_id='tree'").fetchone()[0]
    report = service.run_red_team_audit(
        "tree", node_id="treeRoot",
        child_specs=[{"node_id": "a", "statement": "2 + 2 ≤ 6"},
                     {"node_id": "b", "statement": "2 + 2 ≤ 6"}],
        glue_proof="by exact a")
    assert report["scope"] == "proposed" and report["parent_node_id"] == "treeRoot"
    assert {"DUPLICATE_CHILD", "GLUE_UNUSED_CHILD"} <= _codes(report)
    with service.db.transaction(write=False) as conn:
        after = conn.execute("SELECT COUNT(*) FROM nodes WHERE task_id='tree'").fetchone()[0]
    assert before == after
    with pytest.raises(ValueError, match="child_specs"):
        service.run_red_team_audit("tree", child_specs=[])


def test_proposed_split_resolves_active_sibling_dependencies(service):
    _split(service)
    service.replan_node(
        "left", child_specs=[{"node_id": "inner", "statement": "2 + 2 ≤ 5"}],
        glue_proof="by exact inner")
    report = service.run_red_team_audit(
        "tree", node_id="right",
        child_specs=[{"node_id": "other", "statement": "5 ≤ 8", "depends_on": ["inner"]}],
        glue_proof="by exact other")
    assert "DEPENDS_ON_MISSING" not in _codes(report)
    assert report["summary"]["ok"] is True


def test_proposed_split_supports_kept_children(service):
    _split(service)
    report = service.run_red_team_audit(
        "tree", node_id="treeRoot", keep_children=["left"],
        child_specs=[{"node_id": "third", "statement": "6 ≤ 8", "depends_on": ["left"]}],
        glue_proof="by exact Nat.le_trans left third")
    assert report["summary"]["nodes"] == 2
    assert report["findings"] == [] and report["summary"]["ok"] is True


def test_kept_and_new_children_share_the_replan_limit(service):
    _split(service)
    report = service.run_red_team_audit(
        "tree", child_specs=[], keep_children=["left", "right"],
        glue_proof="by exact Nat.le_trans left right")
    assert report["summary"]["nodes"] == 2 and report["summary"]["ok"]
    new_children = [{"node_id": f"n{i}", "statement": f"{i} ≤ 8"} for i in range(8)]
    with pytest.raises(ValueError, match="1-8"):
        service.run_red_team_audit("tree", child_specs=new_children, keep_children=["left"])
    schema = tool_definition("run_red_team_audit")["inputSchema"]
    assert schema["properties"]["child_specs"]["minItems"] == 0


def test_proposed_split_reports_id_conflicts(service):
    _split(service)
    occupied = service.run_red_team_audit(
        "tree", node_id="treeRoot",
        child_specs=[{"node_id": "left", "statement": "2 + 2 ≤ 6"},
                     {"node_id": "fresh", "statement": "6 ≤ 8"}],
        glue_proof="by exact Nat.le_trans left fresh")
    assert "CHILD_ID_EXISTS" in _codes(occupied) and occupied["summary"]["ok"] is False
    duplicate = service.run_red_team_audit(
        "tree", node_id="treeRoot",
        child_specs=[{"node_id": "same", "statement": "2 + 2 ≤ 6"},
                     {"node_id": "same", "statement": "6 ≤ 8"}],
        glue_proof="by exact same")
    assert "DUPLICATE_CHILD_ID" in _codes(duplicate) and duplicate["summary"]["ok"] is False


def test_mcp_contract_and_role_gate(service):
    _split(service)
    assert "run_red_team_audit" in tools_for_role("planner")
    assert "run_red_team_audit" not in tools_for_role("prover")
    schema = tool_definition("run_red_team_audit")["inputSchema"]
    assert schema["required"] == ["task_id"] and schema["additionalProperties"] is False
    assert schema["properties"]["keep_children"]["maxItems"] == 8
    assert schema["properties"]["glue_proof"]["type"] == "string"
    call = dict(jsonrpc="2.0", id=1, method="tools/call",
                params={"name": "run_red_team_audit", "arguments": {"task_id": "tree"}})
    denied = dispatch(service, call, role="prover")
    assert denied["error"]["code"] == -32003
    answer = dispatch(service, call, role="planner")
    report = json.loads(answer["result"]["content"][0]["text"])
    assert report["summary"]["ok"] is True and answer["result"]["isError"] is False


def test_cli_and_rest(service, tmp_path, capsys):
    path = tmp_path / "redteam.sqlite"
    with closing(ProofMeshDB(path)) as db:
        ProofMeshService(db, Verifier("mock")).create_task(**_split_args())
    assert cli.main(["red-team", "--db", str(path), "tree", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["summary"]["ok"] is True
    assert cli.main(["red-team", "--db", str(path), "tree"]) == 0
    assert "Red team tree" in capsys.readouterr().out

    _split(service)
    keys, tokens = roster(owner="planner", bob="prover", ops="admin")
    with team_server(service, tokens) as base:
        assert request(base, "/api/tasks/tree/red-team", token=keys["bob"])[0] == 403
        status, report = request(base, "/api/tasks/tree/red-team", token=keys["owner"])
        assert status == 200 and report["summary"]["ok"] is True
        assert request(base, "/api/tasks/tree/red-team", token=keys["ops"])[0] == 200
