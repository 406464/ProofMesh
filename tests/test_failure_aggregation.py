from contextlib import closing
from dataclasses import replace
import sqlite3

import pytest

from proofmesh.db import ProofMeshDB
from proofmesh.rpc import dispatch, tool_definition, tools_for_role
from proofmesh.service import ProofMeshService, authenticated_as
from proofmesh.verifier import Verifier
from test_v20a_multi_planner_dispatch import task


def enable_checked_failures(service, digest):
    """Simulate compiler-checked failures without requiring a Lean toolchain."""
    original = service.verifier.verify

    def checked(*args, **kwargs):
        return replace(original(*args, **kwargs), backend="lean", compiler_checked=True, ok=False,
                       lean_error_digest=digest)

    service.verifier.verify = checked


def fail(service, node_id, member, *, failure_class="MISSING_MATHLIB_LEMMA", cause="", digest="",
         checked=True, model_id="gpt-6.2-astra"):
    service.claim_node(node_id, member, model_id=model_id)
    if checked:
        service.verify_draft(node_id, member, "by fail")
    return service.report_failure(
        node_id, member, failure_class, f"attempt for {cause or failure_class}",
        strategy_fingerprint=f"{member}:{cause or failure_class}",
        lean_error_digest=digest, missing_prerequisite=cause,
    )


def test_same_prerequisite_cluster_pauses_only_the_threshold_node_and_resolves_batch():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=3)
        service.create_task(**task("cluster", 2))
        digest = "Candidate.lean:4:2: error: Unknown identifier `PrimeNumberTheorem`"
        enable_checked_failures(service, digest)

        first = fail(service, "cluster0", "alice", digest=digest)
        second = fail(service, "cluster1", "bob", digest=digest)
        third = fail(service, "cluster0", "carol", digest=digest)

        aggregate = third["failure_aggregate"]
        assert first["failure_aggregate"]["status"] == "OPEN"
        assert second["failure_aggregate"]["status"] == "OPEN"
        assert aggregate["status"] == "PAUSED"
        assert aggregate["prerequisite"] == "PrimeNumberTheorem"
        assert aggregate["failure_count"] == 3
        assert aggregate["streak_count"] == aggregate["member_count"] == 3
        assert aggregate["auto_paused_node_ids"] == ["cluster0"]

        overview = service.get_task_overview("cluster")
        paused = {node["node_id"]: node for node in overview["nodes"] if node["dispatch_paused"]}
        assert set(paused) == {"cluster0"}
        assert "PrimeNumberTheorem" in paused["cluster0"]["pause_reason"]
        assert overview["failure_aggregates"][0]["aggregate_id"] == aggregate["aggregate_id"]
        assert service.claim_next_node("dave", model_id="gpt-5.4")["node_id"] == "cluster1"

        resolved = service.resolve_failure_aggregate(aggregate["aggregate_id"], "Mathlib module is now ready")
        assert resolved["status"] == "RESOLVED"
        assert resolved["resumed_node_ids"] == ["cluster0"]
        assert service.claim_next_node("dave", model_id="gpt-5.4")["node_id"] == "cluster0"


def test_cluster_requires_multiple_members_and_resets_after_unrelated_failure():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=3)
        service.create_task(**task("reset"))
        enable_checked_failures(service, "")

        for _ in range(3):
            result = fail(service, "resetRoot", "alice", cause="missing lemma")
            assert result["failure_aggregate"]["status"] == "OPEN"
        assert result["failure_aggregate"]["member_count"] == 1

        fail(service, "resetRoot", "bob", failure_class="LOCAL_STUCK")
        for member in ("alice", "bob"):
            result = fail(service, "resetRoot", member, cause="missing lemma")
            assert result["failure_aggregate"]["status"] == "OPEN"
        assert result["failure_aggregate"]["streak_count"] == 2
        result = fail(service, "resetRoot", "carol", cause="missing lemma")
        assert result["failure_aggregate"]["status"] == "PAUSED"
        assert result["failure_aggregate"]["streak_count"] == 3


def test_resolution_preserves_a_later_manual_pause():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("manual", 2))
        digest = "Candidate.lean:1:1: error: import Private.Shared is not allowed"
        enable_checked_failures(service, digest)
        fail(service, "manual0", "alice", cause="Finset.sieve", digest=digest)
        result = fail(service, "manual1", "bob", cause="Finset.sieve", digest=digest)
        aggregate_id = result["failure_aggregate"]["aggregate_id"]
        service.set_node_dispatch(["manual0"], True, "retain for review", "MANUAL")

        resolved = service.resolve_failure_aggregate(aggregate_id, "Shared lemma imported")
        assert resolved["resumed_node_ids"] == ["manual1"]
        assert resolved["skipped_manual_pause_ids"] == ["manual0"]
        nodes = {node["node_id"]: node for node in service.get_task_overview("manual")["nodes"]}
        assert nodes["manual0"]["dispatch_paused"] == 1
        assert nodes["manual0"]["pause_reason"] == "retain for review"
        assert nodes["manual1"]["dispatch_paused"] == 0


@pytest.mark.parametrize("failure_class", ["LOCAL_STUCK", "MISSING_HYPOTHESIS"])
def test_late_failure_does_not_erase_nodes_paused_by_the_prior_prerequisite(failure_class):
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("late", 2))
        enable_checked_failures(service, "")
        fail(service, "late0", "alice", cause="Finset.sieve")
        service.claim_node("late0", "carol", model_id="gpt-6.2-astra")
        aggregate = fail(service, "late1", "bob", cause="Finset.sieve")["failure_aggregate"]
        assert aggregate["paused_node_ids"] == ["late1"]

        service.report_failure("late0", "carol", failure_class, "An unrelated route failed",
                               missing_prerequisite="another hypothesis" if failure_class == "MISSING_HYPOTHESIS" else "")
        resolved = service.resolve_failure_aggregate(aggregate["aggregate_id"], "Shared lemma imported")
        assert resolved["resumed_node_ids"] == ["late1"]


@pytest.mark.parametrize("cause", ["", "MISSING_MATHLIB_LEMMA"])
def test_generic_reports_keep_negative_cache_but_never_form_an_aggregate(cause):
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("generic"))
        enable_checked_failures(service, "")

        first = fail(service, "genericRoot", "alice", cause=cause)
        second = fail(service, "genericRoot", "bob", cause=cause)

        assert "failure_aggregate" not in first
        assert "failure_aggregate" not in second
        assert service.get_task_overview("generic")["failure_aggregates"] == []
        with service.db.transaction(write=False) as conn:
            assert conn.execute("SELECT count(*) FROM negative_cache").fetchone()[0] == 2


def test_unchecked_verbal_reports_do_not_advance_a_compiler_checked_aggregate():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("unchecked"))
        digest = "Candidate.lean:4:2: error: Unknown identifier `PrimeNumberTheorem`"
        enable_checked_failures(service, digest)

        first = fail(service, "uncheckedRoot", "alice", cause="PrimeNumberTheorem", digest=digest)
        assert first["failure_aggregate"]["streak_count"] == 1
        unchecked = fail(service, "uncheckedRoot", "bob", cause="PrimeNumberTheorem", digest=digest, checked=False)
        assert "failure_aggregate" not in unchecked
        reset = service.get_task_overview("unchecked")["failure_aggregates"][0]
        assert reset["streak_count"] == reset["member_count"] == 0
        assert reset["node_ids"] == []
        with service.db.transaction(write=False) as conn:
            rows = conn.execute("SELECT compiler_digest FROM negative_cache ORDER BY id").fetchall()
        assert rows[-1]["compiler_digest"] == ""


def test_mock_draft_is_not_compiler_checked_evidence():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("mock_draft"))

        first = fail(service, "mock_draftRoot", "alice", cause="PrimeNumberTheorem")
        second = fail(service, "mock_draftRoot", "bob", cause="PrimeNumberTheorem")
        assert "failure_aggregate" not in first
        assert "failure_aggregate" not in second
        assert service.get_task_overview("mock_draft")["failure_aggregates"] == []


def test_bare_class_with_concrete_compiler_diagnostic_uses_the_symbol():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("bare"))
        digest = "Candidate.lean:4:2: error: Unknown identifier `PrimeNumberTheorem`"
        enable_checked_failures(service, digest)

        fail(service, "bareRoot", "alice", cause="MISSING_MATHLIB_LEMMA", digest=digest)
        result = fail(service, "bareRoot", "bob", cause="MISSING_MATHLIB_LEMMA", digest=digest)
        assert result["failure_aggregate"]["prerequisite"] == "PrimeNumberTheorem"
        assert result["failure_aggregate"]["status"] == "PAUSED"


@pytest.mark.parametrize("minimum,expected", [(None, "A"), ("S", "S")])
def test_low_tier_lemma_aggregate_escalates_instead_of_pausing(minimum, expected):
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("low"))
        if minimum:
            service.set_node_routing("lowRoot", min_tier=minimum)
        digest = "Candidate.lean:4:2: error: Unknown identifier `PrimeNumberTheorem`"
        enable_checked_failures(service, digest)

        def attempt(member):
            if minimum:
                with authenticated_as("admin", member):
                    return fail(service, "lowRoot", member, digest=digest, model_id="gpt-5.4")
            return fail(service, "lowRoot", member, digest=digest, model_id="gpt-5.4")

        attempt("alice")
        result = attempt("bob")

        assert result["status"] == "OPEN"
        assert result["escalated"] and not result["replan_triggered"]
        assert (result["difficulty"], result["min_tier"]) == ("hard", expected)
        aggregate = result["failure_aggregate"]
        assert aggregate["status"] == "OPEN"
        assert aggregate["auto_paused_node_ids"] == []
        assert aggregate["escalated_node_ids"] == ["lowRoot"]
        node = service.get_task_overview("low")["nodes"][0]
        assert (node["status"], node["dispatch_paused"], node["difficulty"], node["min_tier"]) == (
            "OPEN", 0, "hard", expected)


def test_one_high_tier_participant_keeps_auto_pause_enabled():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("mixed"))
        digest = "Candidate.lean:4:2: error: Unknown identifier `PrimeNumberTheorem`"
        enable_checked_failures(service, digest)

        fail(service, "mixedRoot", "alice", digest=digest, model_id="gpt-5.4")
        result = fail(service, "mixedRoot", "bob", digest=digest, model_id="gpt-6.2-astra")

        assert result["failure_aggregate"]["status"] == "PAUSED"
        assert result["failure_aggregate"]["auto_paused_node_ids"] == ["mixedRoot"]
        assert service.get_task_overview("mixed")["nodes"][0]["dispatch_paused"] == 1


@pytest.mark.parametrize("digest,prerequisite", [
    ("Candidate.lean:1:1: error: import Private.Secret is not allowed", "Private.Secret"),
    ("Candidate.lean:1:1: error: object file '/deps/Mathlib/Missing.olean' of module Mathlib.Missing does not exist",
     "Mathlib.Missing"),
])
def test_concrete_import_blocks_cascade_pause_across_nodes_even_for_low_tier(digest, prerequisite):
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("imports", 2))
        enable_checked_failures(service, digest)

        fail(service, "imports0", "alice", digest=digest, model_id="gpt-5.4")
        result = fail(service, "imports1", "bob", digest=digest, model_id="gpt-5.4")

        aggregate = result["failure_aggregate"]
        assert aggregate["prerequisite"] == prerequisite
        assert aggregate["status"] == "PAUSED"
        assert aggregate["auto_paused_node_ids"] == ["imports0", "imports1"]
        nodes = service.get_task_overview("imports")["nodes"]
        assert {node["node_id"] for node in nodes if node["dispatch_paused"]} == {"imports0", "imports1"}


def test_import_block_participant_keeps_cascade_when_latest_digest_is_empty():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("mixed_import", 2))
        digest = "Candidate.lean:1:1: error: import Private.Secret is not allowed"
        enable_checked_failures(service, digest)
        fail(service, "mixed_import0", "alice", digest=digest, model_id="gpt-5.4")

        enable_checked_failures(service, "")
        result = fail(service, "mixed_import1", "bob", cause="Private.Secret", model_id="gpt-5.4")
        assert result["failure_aggregate"]["auto_paused_node_ids"] == ["mixed_import0", "mixed_import1"]


def test_failure_aggregation_contract_is_planner_only():
    assert "resolve_failure_aggregate" in tools_for_role("planner")
    assert "resolve_failure_aggregate" in tools_for_role("admin")
    assert "resolve_failure_aggregate" not in tools_for_role("prover")
    failure_schema = tool_definition("report_failure")["inputSchema"]["properties"]
    assert failure_schema["missing_prerequisite"]["maxLength"] == 160
    resolve_schema = tool_definition("resolve_failure_aggregate")["inputSchema"]
    assert resolve_schema["required"] == ["aggregate_id"]

    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"))
        service.create_task(**task("rpc"))
        denied = dispatch(service, {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "resolve_failure_aggregate", "arguments": {"aggregate_id": 1}}}, role="prover")
        assert denied["error"]["code"] == -32003


@pytest.mark.parametrize("value", [1, 51, "3", True])
def test_failure_pause_threshold_validation(value):
    with closing(ProofMeshDB(":memory:")) as db:
        with pytest.raises(ValueError, match="failure threshold"):
            ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=value)


def test_existing_database_gets_aggregate_schema_and_pause_provenance(tmp_path):
    path = tmp_path / "legacy.db"
    with closing(ProofMeshDB(path)) as db:
        ProofMeshService(db, Verifier("mock")).create_task(**task("legacy"))
    connection = sqlite3.connect(path)
    connection.execute("ALTER TABLE nodes DROP COLUMN dispatch_pause_origin")
    connection.execute("DROP TABLE failure_aggregates")
    connection.commit()
    connection.close()

    with closing(ProofMeshDB(path)) as db:
        with db.transaction(write=False) as conn:
            columns = {row["name"] for row in conn.execute("PRAGMA table_info(nodes)")}
            table = conn.execute("SELECT name FROM sqlite_master WHERE name='failure_aggregates'").fetchone()
        assert "dispatch_pause_origin" in columns
        assert table["name"] == "failure_aggregates"
        assert ProofMeshService(db, Verifier("mock")).get_task_overview("legacy")["task_id"] == "legacy"
