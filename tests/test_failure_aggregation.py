from contextlib import closing
from dataclasses import replace
import json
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


def test_reused_negative_cache_rowids_do_not_collapse_streak():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=3)
        service.create_task(**task("reused_ids"))
        digest = "Candidate.lean:4:2: error: Unknown identifier `PrimeNumberTheorem`"
        enable_checked_failures(service, digest)

        fail(service, "reused_idsRoot", "alice", digest=digest)
        fail(service, "reused_idsRoot", "alice", digest=digest)
        result = fail(service, "reused_idsRoot", "bob", digest=digest)

        aggregate = result["failure_aggregate"]
        assert aggregate["streak_count"] == aggregate["failure_count"] == 3
        assert aggregate["member_count"] == 2
        assert aggregate["status"] == "PAUSED"
        with service.db.transaction(write=False) as conn:
            reports = json.loads(conn.execute("SELECT streak_reports FROM failure_aggregates").fetchone()[0])
        alice_runs = {report["run_id"] for report in reports if report["member_key"] == "alice"}
        assert len(alice_runs) == 2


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
        fail(service, "manual0", "alice", cause="Private.Shared", digest=digest)
        result = fail(service, "manual1", "bob", cause="Private.Shared", digest=digest)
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


def test_real_guard_import_rejection_is_verified_aggregate_evidence(monkeypatch):
    verifier = Verifier("lean", l1_sandbox="none", unsafe_host_l1=True)
    monkeypatch.setattr(verifier, "_compile", lambda *args, **kwargs: ([], True, None))
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, verifier, auto_pause_failure_threshold=2)
        service.create_task(**task("guard", 2), imports=["Sneaky.Mod"], allowed_imports=["Sneaky.Mod"])

        reports = []
        for index, member in enumerate(("alice", "bob")):
            node_id = f"guard{index}"
            service.claim_node(node_id, member, model_id="gpt-6.2-astra")
            with service.db.transaction() as conn:
                conn.execute("UPDATE tasks SET allowed_imports='[]' WHERE task_id='guard'")
            draft = service.verify_draft(node_id, member, "by fail")
            assert draft["backend"] == "lean" and not draft["guard_ok"] and not draft["compiler_checked"]
            assert "import Sneaky.Mod is not allowed" in draft["diagnostic"]
            reports.append(service.report_failure(
                node_id, member, "MISSING_MATHLIB_LEMMA", "blocked import", missing_prerequisite="Sneaky.Mod"))
            with service.db.transaction() as conn:
                conn.execute("UPDATE tasks SET allowed_imports='[\"Sneaky.Mod\"]' WHERE task_id='guard'")

        aggregate = reports[-1]["failure_aggregate"]
        assert aggregate["prerequisite"] == "Sneaky.Mod"
        assert aggregate["status"] == "PAUSED"
        assert aggregate["auto_paused_node_ids"] == ["guard0", "guard1"]
        with service.db.transaction(write=False) as conn:
            assert [tuple(row) for row in conn.execute(
                "SELECT backend,guard_ok,compiler_checked FROM verifications WHERE guard_ok=0 ORDER BY run_id")] == [
                    ("lean", 0, 0), ("lean", 0, 0)]


def test_real_missing_olean_env_fault_aggregates_without_releasing_retry_lease(monkeypatch):
    diagnostic = ("Proof.lean:1:0: error: object file '/tmp/lib/lean/Mathlib/Missing.olean' "
                  "of module Mathlib.Missing does not exist")
    verifier = Verifier("lean", l1_sandbox="none", unsafe_host_l1=True)

    def compile_result(source, *args, **kwargs):
        return ([diagnostic], True, None) if "by fail" in source else ([], True, None)

    monkeypatch.setattr(verifier, "_compile", compile_result)
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, verifier, auto_pause_failure_threshold=2)
        service.create_task(**task("olean", 2), imports=["Mathlib.Missing"], allowed_imports=["Mathlib.Missing"])

        reports = []
        for index, member in enumerate(("alice", "bob")):
            node_id = f"olean{index}"
            service.claim_node(node_id, member, model_id="gpt-6.2-astra")
            draft = service.verify_draft(node_id, member, "by fail")
            assert draft["compiler_checked"] and draft["execution_class"] == "ENV_FAULT"
            report = service.report_failure(
                node_id, member, "MISSING_MATHLIB_LEMMA", "missing compiled module")
            assert report["environment_unavailable"] and report["status"] == "LEASED"
            assert report["failure_aggregate"]["prerequisite"] == "Mathlib.Missing"
            reports.append(report)
            nodes = {node["node_id"]: node for node in service.get_task_overview("olean")["nodes"]}
            assert nodes[node_id]["status"] == "LEASED" and nodes[node_id]["claimed_by"] == member
            assert nodes[node_id]["lease_expires_at"] is not None

        aggregate = reports[-1]["failure_aggregate"]
        assert aggregate["status"] == "PAUSED"
        assert aggregate["auto_paused_node_ids"] == ["olean0", "olean1"]
        nodes = {node["node_id"]: node for node in service.get_task_overview("olean")["nodes"]}
        assert all(nodes[node_id]["status"] == "LEASED" and nodes[node_id]["dispatch_paused"]
                   for node_id in ("olean0", "olean1"))


def test_repeated_missing_olean_report_is_idempotent_on_retained_lease(monkeypatch):
    diagnostic = ("Proof.lean:1:0: error: object file '/tmp/lib/lean/Mathlib/Missing.olean' "
                  "of module Mathlib.Missing does not exist")
    verifier = Verifier("lean", l1_sandbox="none", unsafe_host_l1=True)
    monkeypatch.setattr(verifier, "_compile", lambda source, *args, **kwargs: (
        ([diagnostic], True, None) if "by fail" in source else ([], True, None)))
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, verifier, auto_pause_failure_threshold=3)
        service.create_task(**task("idempotent", 2), imports=["Mathlib.Missing"], allowed_imports=["Mathlib.Missing"])

        reports = []
        for index, (member, tokens) in enumerate((("alice", 5), ("bob", 7))):
            node_id = f"idempotent{index}"
            service.claim_node(node_id, member, model_id="gpt-6.2-astra")
            service.verify_draft(node_id, member, "by fail")
            reports.append(service.report_failure(
                node_id, member, "MISSING_MATHLIB_LEMMA", "missing compiled module",
                strategy_fingerprint="same", tokens_used=tokens))
        assert reports[-1]["failure_aggregate"]["streak_count"] == 2
        with service.db.transaction() as conn:
            conn.execute("DELETE FROM negative_cache WHERE node_id='idempotent0'")

        replay = service.report_failure(
            "idempotent0", "alice", "MISSING_MATHLIB_LEMMA", "duplicate report",
            strategy_fingerprint="different", tokens_used=99)
        assert replay["idempotent_replay"] and replay["failure_aggregate"]["streak_count"] == 2
        assert replay["failure_aggregate"]["status"] == "OPEN"
        with service.db.transaction(write=False) as conn:
            assert conn.execute("SELECT count(*) FROM negative_cache").fetchone()[0] == 0
            assert conn.execute("SELECT count(*) FROM dispatch_events").fetchone()[0] == 0
            tokens = {row["member_key"]: row["reported_total_tokens"] for row in conn.execute(
                "SELECT member_key,reported_total_tokens FROM contribution_sessions")}
        assert tokens == {"alice": 5, "bob": 7}


def test_optional_draft_missing_olean_keeps_retry_semantics_without_cascade(monkeypatch):
    diagnostic = ("error: object file '/tmp/lib/lean/Mathlib/Optional.olean' "
                  "of module Mathlib.Optional does not exist")
    verifier = Verifier("lean", l1_sandbox="none", unsafe_host_l1=True)
    monkeypatch.setattr(verifier, "_compile", lambda source, *args, **kwargs: (
        ([diagnostic], True, None) if "by fail" in source else ([], True, None)))
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, verifier, auto_pause_failure_threshold=2)
        service.create_task(**task("optional", 2), allowed_imports=["Mathlib.Optional"])

        for index, member in enumerate(("alice", "bob")):
            node_id = f"optional{index}"
            service.claim_node(node_id, member, model_id="gpt-6.2-astra")
            draft = service.verify_draft(node_id, member, "by fail", imports=["Mathlib.Optional"])
            assert draft["execution_class"] == "ENV_FAULT"
            result = service.report_failure(node_id, member, "MISSING_MATHLIB_LEMMA", "optional draft import")
            assert result["environment_unavailable"] and result["status"] == "LEASED"
            assert "failure_aggregate" not in result

        assert service.get_task_overview("optional")["failure_aggregates"] == []
        with service.db.transaction(write=False) as conn:
            assert conn.execute("SELECT count(*) FROM negative_cache").fetchone()[0] == 0
        nodes = {node["node_id"]: node for node in service.get_task_overview("optional")["nodes"]}
        assert all(nodes[node_id]["status"] == "LEASED" and not nodes[node_id]["dispatch_paused"]
                   for node_id in ("optional0", "optional1"))


def test_env_fault_reports_do_not_count_as_checked_proof_failures(monkeypatch):
    diagnostic = ("Proof.lean:1:0: error: object file '/tmp/lib/lean/Mathlib/Missing.olean' "
                  "of module Mathlib.Missing does not exist")
    verifier = Verifier("lean", l1_sandbox="none", unsafe_host_l1=True)
    monkeypatch.setattr(verifier, "_compile", lambda source, *args, **kwargs: (
        ([diagnostic], True, None) if "by fail" in source else ([], True, None)))
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, verifier, auto_pause_failure_threshold=2)
        service.create_task(**task("env_checked"), imports=["Mathlib.Missing"], allowed_imports=["Mathlib.Missing"])
        service.claim_node("env_checkedRoot", "alice", model_id="gpt-6.2-astra")
        service.verify_draft("env_checkedRoot", "alice", "by fail")
        service.report_failure("env_checkedRoot", "alice", "MISSING_MATHLIB_LEMMA", "first env report",
                               strategy_fingerprint="one")
        service.verify_draft("env_checkedRoot", "alice", "by fail")
        service.report_failure("env_checkedRoot", "alice", "MISSING_MATHLIB_LEMMA", "second env report",
                               strategy_fingerprint="two")
        service.save_checkpoint("env_checkedRoot", "alice", "by sorry", release=True)
        service.claim_node("env_checkedRoot", "bob", model_id="gpt-6.2-astra")

        result = service.report_failure("env_checkedRoot", "bob", "MISSING_MATHLIB_LEMMA", "verbal report",
                                        strategy_fingerprint="verbal", missing_prerequisite="Mathlib.Missing")
        assert result["status"] == "OPEN" and not result["replan_triggered"]
        with service.db.transaction(write=False) as conn:
            rows = conn.execute("SELECT compiler_fact,compiler_digest FROM negative_cache ORDER BY id").fetchall()
        assert [(row["compiler_fact"], row["compiler_digest"]) for row in rows] == [("", "")]


def test_env_fault_mixed_with_checked_proof_failure_does_not_trigger_replan(monkeypatch):
    env_diag = ("Proof.lean:1:0: error: object file '/tmp/lib/lean/Mathlib/Missing.olean' "
                "of module Mathlib.Missing does not exist")
    proof_diag = "Proof.lean:2:2: error: unknown constant `SomeMissingLemma`"
    verifier = Verifier("lean", l1_sandbox="none", unsafe_host_l1=True)
    def fake_compile(source, *args, **kwargs):
        if "by env_fail" in source:
            return ([env_diag], True, None)
        if "by proof_fail" in source:
            return ([proof_diag], True, None)
        return ([], True, None)
    monkeypatch.setattr(verifier, "_compile", fake_compile)
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, verifier, auto_pause_failure_threshold=3)
        service.create_task(**task("env_mixed"), imports=["Mathlib.Missing"], allowed_imports=["Mathlib.Missing"])
        # 1. Checked proof failure by alice
        service.claim_node("env_mixedRoot", "alice", model_id="gpt-6.2-astra")
        service.verify_draft("env_mixedRoot", "alice", "by proof_fail")
        r1 = service.report_failure("env_mixedRoot", "alice", "MISSING_MATHLIB_LEMMA", "checked proof fail",
                                    strategy_fingerprint="fp-proof")
        assert r1["status"] == "OPEN" and not r1["replan_triggered"]
        # 2. ENV_FAULT missing .olean by bob (must not count toward NEEDS_REPLAN failure count)
        service.claim_node("env_mixedRoot", "bob", model_id="gpt-6.2-astra")
        service.verify_draft("env_mixedRoot", "bob", "by env_fail")
        r2 = service.report_failure("env_mixedRoot", "bob", "MISSING_MATHLIB_LEMMA", "missing olean",
                                    strategy_fingerprint="fp-env")
        assert r2["execution_class"] == "ENV_FAULT" and not r2["replan_triggered"]
        service.save_checkpoint("env_mixedRoot", "bob", "by sorry", release=True)
        # 3. Verbal report by carol: total non-env failures is 2 (< 3), so must stay OPEN
        service.claim_node("env_mixedRoot", "carol", model_id="gpt-6.2-astra")
        r3 = service.report_failure("env_mixedRoot", "carol", "MISSING_MATHLIB_LEMMA", "verbal report",
                                    strategy_fingerprint="fp-verbal")
        assert r3["status"] == "OPEN" and not r3["replan_triggered"]


def test_non_import_env_fault_keeps_existing_retry_semantics(monkeypatch):
    verifier = Verifier("lean", l1_sandbox="none", unsafe_host_l1=True)

    def compile_result(source, *args, **kwargs):
        return (["docker: Cannot connect to the Docker daemon"], True, None) if "by fail" in source else ([], True, None)

    monkeypatch.setattr(verifier, "_compile", compile_result)
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, verifier, auto_pause_failure_threshold=2)
        service.create_task(**task("env_retry"))
        service.claim_node("env_retryRoot", "alice", model_id="gpt-6.2-astra")
        draft = service.verify_draft("env_retryRoot", "alice", "by fail")
        assert draft["execution_class"] == "ENV_FAULT"

        result = service.report_failure("env_retryRoot", "alice", "MISSING_MATHLIB_LEMMA", "retry worker")
        assert result["environment_unavailable"] and result["status"] == "LEASED"
        assert "failure_aggregate" not in result
        with service.db.transaction(write=False) as conn:
            assert conn.execute("SELECT count(*) FROM negative_cache").fetchone()[0] == 0
        node = service.get_task_overview("env_retry")["nodes"][0]
        assert node["status"] == "LEASED" and node["claimed_by"] == "alice"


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


def test_unrelated_import_record_does_not_cascade_an_ordinary_lemma_streak():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("ordinary", 2))
        digest = "Candidate.lean:1:1: error: import Private.Unrelated is not allowed"
        enable_checked_failures(service, digest)
        fail(service, "ordinary0", "alice", cause="Private.Unrelated", digest=digest)

        enable_checked_failures(service, "")
        fail(service, "ordinary0", "alice", cause="SharedLemma")
        result = fail(service, "ordinary1", "bob", cause="SharedLemma")

        assert result["failure_aggregate"]["prerequisite"] == "SharedLemma"
        assert result["failure_aggregate"]["auto_paused_node_ids"] == ["ordinary1"]
        nodes = {node["node_id"]: node for node in service.get_task_overview("ordinary")["nodes"]}
        assert nodes["ordinary0"]["dispatch_paused"] == 0
        assert nodes["ordinary1"]["dispatch_paused"] == 1


def test_report_time_tier_snapshot_survives_later_lower_tier_reclaim():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("tier_snapshot"))
        digest = "Candidate.lean:4:2: error: Unknown identifier `PrimeNumberTheorem`"
        enable_checked_failures(service, digest)

        fail(service, "tier_snapshotRoot", "alice", digest=digest, model_id="gpt-6.2-astra")
        service.claim_node("tier_snapshotRoot", "alice", model_id="gpt-5.4")
        service.save_checkpoint("tier_snapshotRoot", "alice", "by sorry", release=True)
        result = fail(service, "tier_snapshotRoot", "bob", digest=digest, model_id="gpt-5.4")

        assert result["failure_aggregate"]["status"] == "PAUSED"
        assert result["failure_aggregate"]["auto_paused_node_ids"] == ["tier_snapshotRoot"]
        assert result["failure_aggregate"]["escalated_node_ids"] == []


def test_report_time_tier_uses_member_override():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("tier_override"))
        service.member_tier_overrides["alice"] = {"gpt-5.4": "S"}
        digest = "Candidate.lean:4:2: error: Unknown identifier `PrimeNumberTheorem`"
        enable_checked_failures(service, digest)

        with authenticated_as("prover", "alice"):
            fail(service, "tier_overrideRoot", "alice", digest=digest, model_id="gpt-5.4")
        result = fail(service, "tier_overrideRoot", "bob", digest=digest, model_id="gpt-5.4")

        assert result["failure_aggregate"]["status"] == "PAUSED"
        assert result["failure_aggregate"]["auto_paused_node_ids"] == ["tier_overrideRoot"]


def test_replan_invalidates_old_version_import_pause_participant():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("replan_import", 3))
        digest = "Candidate.lean:1:1: error: import Private.Secret is not allowed"
        enable_checked_failures(service, digest)

        fail(service, "replan_import0", "alice", digest=digest)
        service.replan_node("replan_import0")
        fail(service, "replan_import1", "bob", digest=digest)
        result = fail(service, "replan_import2", "carol", digest=digest)

        assert result["failure_aggregate"]["auto_paused_node_ids"] == ["replan_import1", "replan_import2"]
        nodes = {node["node_id"]: node for node in service.get_task_overview("replan_import")["nodes"]}
        assert nodes["replan_import0"]["version"] == 2
        assert nodes["replan_import0"]["dispatch_paused"] == 0
        assert nodes["replan_import1"]["dispatch_paused"] == nodes["replan_import2"]["dispatch_paused"] == 1


def test_legacy_unchecked_streak_is_ignored_but_failure_count_is_preserved():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("legacy_streak"))
        enable_checked_failures(service, "")
        with service.db.transaction() as conn:
            conn.execute("""INSERT INTO failure_aggregates(
                task_id,node_version,failure_class,prerequisite,status,failure_count,streak_count,
                member_keys,node_ids,paused_node_ids,pause_threshold,created_at,updated_at)
                VALUES('legacy_streak',1,'MISSING_MATHLIB_LEMMA','SharedLemma','OPEN',2,2,
                       '[\"alice\",\"bob\"]','[\"legacy_streakRoot\"]','[]',2,0,0)""")

        result = fail(service, "legacy_streakRoot", "carol", cause="SharedLemma")
        aggregate = result["failure_aggregate"]
        assert aggregate["status"] == "OPEN"
        assert aggregate["streak_count"] == aggregate["member_count"] == 1
        assert aggregate["node_ids"] == ["legacy_streakRoot"]
        assert aggregate["failure_count"] == 3


def test_legacy_paused_node_ids_survive_streak_rebuild():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("legacy_paused"))
        enable_checked_failures(service, "")
        service.claim_node("legacy_pausedRoot", "carol", model_id="gpt-6.2-astra")
        service.verify_draft("legacy_pausedRoot", "carol", "by fail")
        with service.db.transaction() as conn:
            aggregate_id = conn.execute("""INSERT INTO failure_aggregates(
                task_id,node_version,failure_class,prerequisite,status,failure_count,streak_count,
                member_keys,node_ids,paused_node_ids,pause_threshold,created_at,updated_at)
                VALUES('legacy_paused',1,'MISSING_MATHLIB_LEMMA','SharedLemma','PAUSED',2,2,
                       '[\"alice\",\"bob\"]','[\"legacy_pausedRoot\"]','[\"legacy_pausedRoot\"]',2,0,0)""").lastrowid
            conn.execute("""UPDATE nodes SET dispatch_paused=1,pause_reason='legacy',pause_category='MISSING_IMPORT',
                            dispatch_pause_origin=? WHERE node_id='legacy_pausedRoot'""",
                         (f"FAILURE_AGGREGATE:{aggregate_id}",))

        result = service.report_failure("legacy_pausedRoot", "carol", "MISSING_MATHLIB_LEMMA", "checked",
                                        missing_prerequisite="SharedLemma")
        aggregate = result["failure_aggregate"]
        assert aggregate["status"] == "PAUSED"
        assert aggregate["paused_node_ids"] == ["legacy_pausedRoot"]
        assert aggregate["streak_count"] == 1
        assert aggregate["failure_count"] == 3


def test_threshold_with_only_manual_pause_keeps_aggregate_open():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("manual_threshold"))
        enable_checked_failures(service, "")
        fail(service, "manual_thresholdRoot", "alice", cause="SharedLemma")
        service.claim_node("manual_thresholdRoot", "bob", model_id="gpt-6.2-astra")
        service.set_node_dispatch(["manual_thresholdRoot"], True, "manual review", "MANUAL")
        service.verify_draft("manual_thresholdRoot", "bob", "by fail")

        result = service.report_failure("manual_thresholdRoot", "bob", "MISSING_MATHLIB_LEMMA", "checked",
                                        missing_prerequisite="SharedLemma")
        aggregate = result["failure_aggregate"]
        assert aggregate["streak_count"] == 2
        assert aggregate["status"] == "OPEN"
        assert aggregate["paused_node_ids"] == aggregate["auto_paused_node_ids"] == []
        node = service.get_task_overview("manual_threshold")["nodes"][0]
        assert node["dispatch_paused"] == 1 and node["pause_reason"] == "manual review"


def test_failure_aggregation_contract_is_planner_only():
    assert "resolve_failure_aggregate" in tools_for_role("planner")
    assert "resolve_failure_aggregate" in tools_for_role("admin")
    assert "resolve_failure_aggregate" not in tools_for_role("prover")
    failure_schema = tool_definition("report_failure")["inputSchema"]["properties"]
    assert failure_schema["missing_prerequisite"]["maxLength"] == 160
    assert "never a fallback key" in failure_schema["missing_prerequisite"]["description"]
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
        service = ProofMeshService(db, Verifier("mock"))
        service.create_task(**task("legacy"))
        with db.transaction() as conn:
            aggregate_id = conn.execute("""INSERT INTO failure_aggregates(
                task_id,node_version,failure_class,prerequisite,status,failure_count,streak_count,
                member_keys,node_ids,paused_node_ids,pause_threshold,created_at,updated_at)
                VALUES('legacy',1,'MISSING_MATHLIB_LEMMA','SharedLemma','PAUSED',7,3,
                       '[\"alice\",\"bob\"]','[\"legacyRoot\"]','[\"legacyRoot\"]',2,0,0)""").lastrowid
            conn.execute("""UPDATE nodes SET dispatch_paused=1,pause_reason='legacy',pause_category='MISSING_IMPORT',
                            dispatch_pause_origin=? WHERE node_id='legacyRoot'""",
                         (f"FAILURE_AGGREGATE:{aggregate_id}",))
    connection = sqlite3.connect(path)
    connection.execute("ALTER TABLE nodes DROP COLUMN dispatch_pause_origin")
    connection.execute("ALTER TABLE failure_aggregates DROP COLUMN streak_reports")
    connection.commit()
    connection.close()

    with closing(ProofMeshDB(path)) as db:
        with db.transaction(write=False) as conn:
            columns = {row["name"] for row in conn.execute("PRAGMA table_info(nodes)")}
            aggregate_columns = {row["name"] for row in conn.execute("PRAGMA table_info(failure_aggregates)")}
            table = conn.execute("SELECT name FROM sqlite_master WHERE name='failure_aggregates'").fetchone()
        assert "dispatch_pause_origin" in columns
        assert "streak_reports" in aggregate_columns
        assert table["name"] == "failure_aggregates"
        with db.transaction(write=False) as conn:
            aggregate = conn.execute("SELECT * FROM failure_aggregates").fetchone()
        assert aggregate["failure_count"] == 7
        assert aggregate["streak_count"] == 0
        assert aggregate["member_keys"] == aggregate["node_ids"] == aggregate["streak_reports"] == "[]"
        assert json.loads(aggregate["paused_node_ids"]) == ["legacyRoot"]
        assert ProofMeshService(db, Verifier("mock")).get_task_overview("legacy")["task_id"] == "legacy"


@pytest.mark.parametrize("names", [("Pkg.First", "Pkg.Second"), ("Pkg.map", "Pkg.map'"),
                                   ("''", '""'), ("   ", "   ")])
def test_checked_diagnostics_preserve_distinct_names_and_ignore_empty_names(names):
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("names", 2))
        for index, name in enumerate(names):
            digest = f"unknown constant `{name}`"
            enable_checked_failures(service, digest)
            result = fail(service, f"names{index}", f"member{index}", digest=digest)
            if name.startswith("Pkg."):
                assert result["failure_aggregate"]["prerequisite"] == name
            else:
                assert "failure_aggregate" not in result
        assert not any(n["dispatch_paused"] for n in service.get_task_overview("names")["nodes"])


def test_low_tier_aggregate_preserves_two_family_replan():
    with closing(ProofMeshDB(":memory:")) as db:
        service = ProofMeshService(db, Verifier("mock"), auto_pause_failure_threshold=2)
        service.create_task(**task("repl"))
        enable_checked_failures(service, "Unknown identifier 'Shared'")
        for member, model, family in [("alice", "gpt-5.4", "openai"), ("bob", "qwen4-max", "qwen")]:
            service.claim_node("replRoot", member, model_id=model, model_family=family)
            service.verify_draft("replRoot", member, "by fail")
            result = service.report_failure("replRoot", member, "MISSING_HYPOTHESIS", "try",
                                            missing_prerequisite="Shared", model_family=family)
        assert result["status"] == "NEEDS_REPLAN" and result["replan_triggered"]
        assert not result["escalated"] and not result["failure_aggregate"]["escalated_node_ids"]
