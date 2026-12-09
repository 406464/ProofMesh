from contextlib import closing
import sqlite3

import pytest

from proofmesh.db import ProofMeshDB
from proofmesh.rpc import dispatch, tool_definition, tools_for_role
from proofmesh.service import ProofMeshService
from proofmesh.verifier import Verifier
from test_v20a_multi_planner_dispatch import task


def fail(service, node_id, member, *, failure_class="MISSING_MATHLIB_LEMMA", cause="", digest=""):
    service.claim_node(node_id, member, model_id="gpt-6.2-astra")
    return service.report_failure(
        node_id, member, failure_class, f"attempt for {cause or failure_class}",
        strategy_fingerprint=f"{member}:{cause or failure_class}",
        lean_error_digest=digest, missing_prerequisite=cause,
    )


def test_same_prerequisite_cluster_pauses_all_known_nodes_and_resolves_batch():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=3)
        service.create_task(**task("cluster", 2))
        digest = "Candidate.lean:4:2: error: Unknown identifier `PrimeNumberTheorem`"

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
        assert aggregate["auto_paused_node_ids"] == ["cluster0", "cluster1"]

        overview = service.get_task_overview("cluster")
        paused = {node["node_id"]: node for node in overview["nodes"] if node["dispatch_paused"]}
        assert set(paused) == {"cluster0", "cluster1"}
        assert all("PrimeNumberTheorem" in node["pause_reason"] for node in paused.values())
        assert overview["failure_aggregates"][0]["aggregate_id"] == aggregate["aggregate_id"]
        assert not service.claim_next_node("dave", model_id="gpt-5.4")["dispatched"]

        resolved = service.resolve_failure_aggregate(aggregate["aggregate_id"], "Mathlib module is now ready")
        assert resolved["status"] == "RESOLVED"
        assert resolved["resumed_node_ids"] == ["cluster0", "cluster1"]
        assert service.claim_next_node("dave", model_id="gpt-5.4")["dispatched"]


def test_cluster_requires_multiple_members_and_resets_after_unrelated_failure():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=3)
        service.create_task(**task("reset"))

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
        fail(service, "manual0", "alice", cause="Finset.sieve")
        result = fail(service, "manual1", "bob", cause="Finset.sieve")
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
        fail(service, "late0", "alice", cause="Finset.sieve")
        service.claim_node("late0", "carol", model_id="gpt-6.2-astra")
        aggregate = fail(service, "late1", "bob", cause="Finset.sieve")["failure_aggregate"]
        assert aggregate["paused_node_ids"] == ["late0", "late1"]

        service.report_failure("late0", "carol", failure_class, "An unrelated route failed",
                               missing_prerequisite="another hypothesis" if failure_class == "MISSING_HYPOTHESIS" else "")
        resolved = service.resolve_failure_aggregate(aggregate["aggregate_id"], "Shared lemma imported")
        assert resolved["resumed_node_ids"] == ["late0", "late1"]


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


def test_unnamed_verbal_reports_do_not_aggregate_or_pause_across_nodes():
    """Issue #256: zero-draft verbal reports (no lean_error_digest and no explicit
    missing_prerequisite) must not merge into a degenerate failure_class bucket or
    auto-pause nodes across a task. They stay in negative_cache only."""
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=3)
        service.create_task(**task("verbal", 2))
        first = fail(service, "verbal0", "alice")
        second = fail(service, "verbal1", "bob")
        third = fail(service, "verbal0", "carol")
        assert "failure_aggregate" not in first
        assert "failure_aggregate" not in second
        assert "failure_aggregate" not in third
        overview = service.get_task_overview("verbal")
        assert overview["failure_aggregates"] == []
        assert not any(node["dispatch_paused"] for node in overview["nodes"])
        assert service.claim_next_node("dave", model_id="gpt-5.4")["dispatched"]


def test_named_reports_still_aggregate_and_pause_after_unnamed_gate():
    """Issue #256 acceptance: a report carrying a named prerequisite (explicit or a
    matched unknown-constant digest) still aggregates, auto-pauses and resolves."""
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("named", 2))
        digest = "Candidate.lean:7:3: error: unknown constant `TauBoundLemma`"
        first = fail(service, "named0", "alice", digest=digest)
        assert first["failure_aggregate"]["prerequisite"] == "TauBoundLemma"
        second = fail(service, "named1", "bob", digest=digest)
        assert second["failure_aggregate"]["status"] == "PAUSED"
        assert second["failure_aggregate"]["auto_paused_node_ids"] == ["named0", "named1"]
        resolved = service.resolve_failure_aggregate(
            second["failure_aggregate"]["aggregate_id"], "TauBoundLemma is now in Mathlib")
        assert resolved["status"] == "RESOLVED"
        assert resolved["resumed_node_ids"] == ["named0", "named1"]


def test_whitespace_only_and_truncated_qualified_captures_never_share_a_key():
    """#257 review: quoted whitespace-only captures and dot-truncated unqualified
    names used to collapse into one aggregate key and auto-pause unrelated nodes
    across a task (two members, two nodes). Sanitized captures must stay distinct
    or stay unnamed; qualified names keep their full dotted form."""
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("wskey", 2))
        first = fail(service, "wskey0", "alice", digest='unknown constant "   "')
        second = fail(service, "wskey1", "bob", digest='unknown identifier "   "')
        assert "failure_aggregate" not in first
        assert "failure_aggregate" not in second
        overview = service.get_task_overview("wskey")
        assert overview["failure_aggregates"] == []
        assert not any(node["dispatch_paused"] for node in overview["nodes"])
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("qkey", 2))
        first = fail(service, "qkey0", "alice", digest="error: unknown constant Pkg.First")
        second = fail(service, "qkey1", "bob", digest="error: unknown constant Pkg.Second")
        assert first["failure_aggregate"]["prerequisite"] == "Pkg.First"
        assert second["failure_aggregate"]["prerequisite"] == "Pkg.Second"
        assert second["failure_aggregate"]["status"] != "PAUSED"
        overview = service.get_task_overview("qkey")
        assert not any(node["dispatch_paused"] for node in overview["nodes"])


def test_empty_quote_captures_do_not_share_a_key():
    """#257 review round 2: `unknown constant ''` fell through to the unquoted
    branch and captured the two quote characters as a shared aggregate key,
    auto-pausing both nodes at threshold 2. Quote-only captures stay unnamed."""
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("emptyq", 2))
        first = fail(service, "emptyq0", "alice", digest="unknown constant ''")
        second = fail(service, "emptyq1", "bob", digest="unknown identifier ''")
        assert "failure_aggregate" not in first
        assert "failure_aggregate" not in second
        overview = service.get_task_overview("emptyq")
        assert overview["failure_aggregates"] == []
        assert not any(node["dispatch_paused"] for node in overview["nodes"])
