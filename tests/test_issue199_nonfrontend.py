import json
import threading
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager

import pytest

from proofmesh.db import ProofMeshDB
from proofmesh.guard import check_lean_source
from proofmesh.rpc import tool_definition
from proofmesh.service import ProofMeshService, authenticated_as
from proofmesh.verifier import Verifier


TASK = dict(module_name="Conjectures.Demo.Issue199", frozen_statement="True")


@contextmanager
def service():
    with closing(ProofMeshDB(":memory:")) as db:
        yield ProofMeshService(db, Verifier("mock"))


def test_create_task_writes_guidance_and_pause_state_atomically():
    with service() as svc:
        overview = svc.create_task(
            **TASK,
            task_id="atomic_create",
            root_node_id="root",
            child_specs=[
                dict(node_id="external_core", statement="True", planner_guidance="Keep this isolated.",
                     dispatch_paused=True, pause_category="HARD_WALL", pause_reason="External dependency"),
                dict(node_id="plain_core", statement="True"),
            ],
            glue_proof="by exact external_core",
        )
        nodes = {node["node_id"]: node for node in overview["nodes"]}
        assert nodes["external_core"]["planner_guidance"] == "Keep this isolated."
        assert (nodes["external_core"]["dispatch_paused"], nodes["external_core"]["pause_category"]) == (1, "HARD_WALL")
        assert (nodes["plain_core"]["dispatch_paused"], nodes["plain_core"]["planner_guidance"]) == (0, "")
        with pytest.raises(ValueError, match="dispatch paused"):
            svc.claim_node("external_core", "peer", model_id="gpt-6-sol")
        assert svc.claim_node("plain_core", "peer", model_id="gpt-6-sol")["planner_guidance"] == ""
        with svc.db.transaction(write=False) as conn:
            event = conn.execute("SELECT actor,paused,category,reason FROM dispatch_events").fetchone()
        assert tuple(event) == ("planner", 1, "HARD_WALL", "External dependency")


def test_replan_writes_planner_child_metadata_before_return():
    with service() as svc:
        svc.create_task(**TASK, task_id="atomic_replan", root_node_id="root")
        overview = svc.replan_node(
            "root",
            child_specs=[
                dict(node_id="replan_hard", statement="True", dispatch_paused=True,
                     pause_reason="Wait for an explicit planner decision"),
                dict(node_id="replan_ready", statement="True", planner_guidance="Finish with trivial."),
            ],
            glue_proof="by exact replan_hard",
        )
        nodes = {node["node_id"]: node for node in overview["nodes"]}
        assert nodes["replan_hard"]["dispatch_paused"] == 1
        assert nodes["replan_hard"]["pause_category"] == "MANUAL"
        assert nodes["replan_ready"]["planner_guidance"] == "Finish with trivial."
        with pytest.raises(ValueError, match="dispatch paused"):
            svc.claim_node("replan_hard", "peer", model_id="gpt-6-sol")
        assert svc.claim_node("replan_ready", "peer", model_id="gpt-6-sol")["planner_guidance"] == "Finish with trivial."


def test_planner_child_schema_is_scoped_and_validates_pause_fields():
    create_items = tool_definition("create_task")["inputSchema"]["properties"]["child_specs"]["items"]
    replan_items = tool_definition("replan_node")["inputSchema"]["properties"]["child_specs"]["items"]
    refinement_items = tool_definition("submit_refinement")["inputSchema"]["properties"]["child_specs"]["items"]
    for key in ("planner_guidance", "dispatch_paused", "pause_category", "pause_reason"):
        assert key in create_items["properties"] and key in replan_items["properties"]
        assert key not in refinement_items["properties"]
    with service() as svc:
        with pytest.raises(ValueError, match="dispatch_paused=true"):
            svc.create_task(**TASK, task_id="bad_pause", root_node_id="root",
                            child_specs=[dict(node_id="paused", statement="True", pause_reason="why")],
                            glue_proof="by exact paused")


def test_guard_uses_exact_ffi_tokens_and_reports_a_structured_finding():
    legal = "\n".join([
        "theorem external_bound : True := by",
        "  let external_input := True",
        "  exact external_input",
    ])
    result = check_lean_source(legal)
    assert result.ok, result.errors
    for forbidden in ('theorem goal : True := by trivial\n@[extern "c_fn"] opaque c_fn : Nat',
                      "theorem goal : True := by trivial\nextern external_fn : Nat"):
        result = check_lean_source(forbidden)
        assert not result.ok
        assert any(finding["rule"] == "forbidden-token" and finding["token"] in ("extern", "@[")
                   for finding in result.findings)


def test_managed_only_task_list_filters_compact_summaries_with_solvability():
    with service() as svc:
        svc.create_task(**TASK, task_id="owned", root_node_id="ownedRoot",
                        owner_planner="alice", co_planners=["bob"])
        svc.create_task(**TASK, task_id="other", root_node_id="otherRoot", owner_planner="carol")
        svc.claim_node("ownedRoot", "peer", model_id="gpt-6-sol")
        with authenticated_as("planner", "alice"):
            tasks = svc.list_tasks(managed_only=True)
        assert [task["task_id"] for task in tasks] == ["owned"]
        assert {"open_nodes", "leased_nodes", "verified_leaves", "needs_replan_nodes",
                "paused_count", "pending_replan_proposals", "recent_activity_at",
                "solvability", "solvability_tags"} <= tasks[0].keys()
        assert tasks[0]["recent_activity_at"] is not None
        assert "statement" not in json.dumps(tasks[0]) and "planner_guidance" not in tasks[0]
        with authenticated_as("prover", "peer"):
            with pytest.raises(PermissionError):
                svc.list_tasks(managed_only=True)
    assert tool_definition("list_tasks")["inputSchema"]["properties"]["managed_only"]["type"] == "boolean"


def test_submission_state_is_visible_while_running_and_after_completion(monkeypatch):
    with service() as svc:
        svc.create_task(**TASK, task_id="status", root_node_id="root")
        claim = svc.claim_node("root", "peer", model_id="gpt-6-sol")
        entered, release = threading.Event(), threading.Event()
        verify = svc.verifier.verify

        def delayed_verify(*args, **kwargs):
            entered.set()
            assert release.wait(timeout=5)
            return verify(*args, **kwargs)

        monkeypatch.setattr(svc.verifier, "verify", delayed_verify)
        with ThreadPoolExecutor(1) as pool:
            future = pool.submit(svc.submit_proof, "root", "peer", "by trivial",
                                 lease_epoch=claim["lease_epoch"], submission_id="long-run")
            assert entered.wait(timeout=5)
            running = svc.get_lease_status("root", "peer")
            assert running["lease_active"] is True
            assert running["latest_submission"]["submission_id"] == "long-run"
            assert running["latest_submission"]["state"] == "RUNNING"
            release.set()
            assert future.result(timeout=5)["submission_id"] == "long-run"
        completed = svc.get_lease_status("root", "peer")
        assert completed["lease_active"] is False and completed["node_status"] == "VERIFIED"
        assert completed["latest_submission"]["state"] == "DONE"


def test_failed_submission_state_is_durable_and_reflect_text_is_aligned(monkeypatch):
    with service() as svc:
        svc.create_task(**TASK, task_id="failed_status", root_node_id="root")
        claim = svc.claim_node("root", "peer", model_id="gpt-6-sol")
        monkeypatch.setattr(svc.verifier, "verify", lambda *args, **kwargs: (_ for _ in ()).throw(
            ValueError("simulated compile failure")))
        with pytest.raises(ValueError, match="simulated compile failure"):
            svc.submit_proof("root", "peer", "by trivial", lease_epoch=claim["lease_epoch"],
                             submission_id="failed-run")
        status = svc.get_lease_status("root", "peer")
        assert status["latest_submission"]["state"] == "FAILED"
        assert "simulated compile failure" in status["latest_submission"]["error"]
    reflect = tool_definition("reflect_route")["inputSchema"]["properties"]["has_human_lead"]["description"]
    assert reflect.endswith("omit to infer from human-authored notes).")


def test_verify_draft_can_use_a_reconnect_status_id():
    with service() as svc:
        svc.create_task(**TASK, task_id="draft_status", root_node_id="root")
        claim = svc.claim_node("root", "peer", model_id="gpt-6-sol")
        draft = svc.verify_draft("root", "peer", "by trivial", lease_epoch=claim["lease_epoch"],
                                 submission_id="draft-check")
        assert draft["ok"] is True and draft["submission_id"] == "draft-check"
        status = svc.get_lease_status("root", "peer")
        assert status["lease_active"] is True
        assert status["latest_submission"]["operation"] == "verify_draft"
        assert status["latest_submission"]["state"] == "DONE"
