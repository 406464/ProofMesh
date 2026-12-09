from contextlib import closing
from dataclasses import replace

from proofmesh.db import ProofMeshDB
from proofmesh.service import ProofMeshService, authenticated_as
from proofmesh.verifier import Verifier
from test_v20a_multi_planner_dispatch import task


def report(service, member, failure_class="HYPOTHESIS_WEAK"):
    service.claim_node("treeRoot", member, model_id="gpt-6.2-astra")
    return service.report_failure("treeRoot", member, failure_class, f"{member} attempt")


def test_managed_only_task_list_preserves_issue196_solvability_metadata():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"))
        service.create_task(**task("owned", owner_planner="alice"))
        service.create_task(**task("other", owner_planner="bob"))

        with authenticated_as("planner", "alice"):
            managed = service.list_tasks(managed_only=True)

        assert [item["task_id"] for item in managed] == ["owned"]
        assert managed[0]["solvability"]["ready"] is True
        assert managed[0]["solvability_tags"] == managed[0]["solvability"]["tags"]
        assert {"solvable", "imports_ready", "signature_index_ready", "dependencies_ready"} <= set(
            managed[0]["solvability_tags"])


def test_managed_ready_only_filter_uses_the_same_solvability_snapshot():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"))
        service.create_task(**task("owned", owner_planner="alice"))

        with authenticated_as("planner", "alice"):
            managed = service.list_tasks(managed_only=True)
            ready = service.list_tasks(managed_only=True, ready_only=True)

        assert managed[0]["solvability"] == ready[0]["solvability"]
        assert managed[0]["solvability_tags"] == ready[0]["solvability_tags"]


def test_aggregate_resolution_never_releases_an_issue199_initial_pause():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(
            module_name="Conjectures.Demo.Integration",
            frozen_statement="True",
            task_id="mixed",
            root_node_id="mixedRoot",
            child_specs=[
                dict(node_id="external", statement="True", dispatch_paused=True,
                     pause_category="HARD_WALL", pause_reason="External dependency"),
                dict(node_id="work", statement="True"),
            ],
            glue_proof="by exact external",
        )

        original = service.verifier.verify

        def checked(*args, **kwargs):
            return replace(original(*args, **kwargs), backend="lean", compiler_checked=True, ok=False,
                           lean_error_digest="")

        service.verifier.verify = checked

        def fail_work(member):
            service.claim_node("work", member, model_id="gpt-6.2-astra")
            service.verify_draft("work", member, "by fail")
            return service.report_failure(
                "work", member, "MISSING_MATHLIB_LEMMA", "missing shared lemma",
                missing_prerequisite="SharedLemma",
            )

        fail_work("alice")
        result = fail_work("bob")
        aggregate_id = result["failure_aggregate"]["aggregate_id"]
        resolved = service.resolve_failure_aggregate(aggregate_id, "SharedLemma is ready")

        assert resolved["resumed_node_ids"] == ["work"]
        nodes = {node["node_id"]: node for node in service.get_task_overview("mixed")["nodes"]}
        assert nodes["external"]["dispatch_paused"] == 1
        assert nodes["external"]["pause_reason"] == "External dependency"
        assert nodes["work"]["dispatch_paused"] == 0


def test_generic_class_reports_do_not_auto_pause_or_survive_replan():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("tree"))
        first = report(service, "alice")
        result = report(service, "bob")
        assert "failure_aggregate" not in first
        assert "failure_aggregate" not in result

        service.replan_node("treeRoot")

        overview = service.get_task_overview("tree")
        node = overview["nodes"][0]
        assert node["version"] == 2
        assert node["dispatch_paused"] == 0
        assert node["pause_reason"] == node["pause_category"] == ""
        assert overview["failure_aggregates"] == []


def test_replan_preserves_manual_dispatch_pause():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"))
        service.create_task(**task("tree"))
        service.set_node_dispatch(["treeRoot"], True, "Planner review required", "MANUAL")

        service.replan_node("treeRoot")

        node = service.get_task_overview("tree")["nodes"][0]
        assert node["version"] == 2
        assert node["dispatch_paused"] == 1
        assert node["pause_reason"] == "Planner review required"
        assert node["pause_category"] == "MANUAL"
