"""Formal read-only Planner Reflector: feasibility, risk triage, handoff, MCP/REST/CLI."""

import json
import time
from contextlib import closing

import pytest

from proofmesh import cli
from proofmesh import service as service_module
from proofmesh.db import ProofMeshDB
from proofmesh.reflector import POLICY
from proofmesh.reflector_static import classify_verifier_health, statement_clone_fingerprint
from proofmesh.rpc import dispatch, tool_definition, tools_for_role
from proofmesh.service import ProofMeshService
from proofmesh.verifier import Verifier
from test_v02_ops import team_server
from test_v20a_multi_planner_dispatch import roster, task
from test_v23_invites_and_hot_tokens import request


@pytest.fixture
def service():
    with closing(ProofMeshDB(":memory:")) as db:
        yield ProofMeshService(db, Verifier("mock"))


def test_clean_route_has_high_feasibility_and_low_untested_confidence(service):
    service.create_task(**task("tree"))
    report = service.reflect_route("tree")
    assert report["task_id"] == "tree"
    assert report["scope"] == "task"
    assert report["available"] is True and report["degraded"] is False
    assert report["policy"] == POLICY
    assert report["feasibility"]["level"] == "high"
    assert report["feasibility"]["score"] == 100
    assert report["feasibility"]["confidence"] == "low"
    assert report["recommended_action"] == "continue"
    assert report["risks"] == []
    assert report["hotspots"][0]["node_id"] == "treeRoot"

    node_report = service.reflect_route("tree", node_id="treeRoot")
    assert node_report["scope"] == "node"
    assert node_report["stale_target"] is False
    assert node_report["feasibility"]["level"] == "high"
    assert node_report["handoff_packet"]["node"]["node_id"] == "treeRoot"
    assert node_report["handoff_packet"]["node"]["status"] == "OPEN"
    assert node_report["handoff_packet"]["node"]["version"] == 1


def test_confirmed_counterexample_blocks_route_and_lists_preservable_verified_children(service):
    service.create_task(
        task_id="ce_task",
        module_name="Conjectures.Demo.CounterexampleRoute",
        frozen_statement="2 + 2 ≤ 8",
        root_node_id="root_ce",
        child_specs=[
            {"node_id": "leaf_ok", "statement": "2 + 2 ≤ 4"},
            {"node_id": "leaf_bad", "statement": "4 ≤ 8"},
        ],
        glue_proof="by exact Nat.le_trans leaf_ok leaf_bad",
    )
    service.claim_node("leaf_ok", "alice", model_id="claude-fable-5-2")
    service.submit_proof("leaf_ok", "alice", "by decide")

    claim = service.claim_node("leaf_bad", "bob", model_id="qwen4-max")
    rep = service.report_failure(
        "leaf_bad", "bob", "STATEMENT_FALSE", "tested small case",
        lease_epoch=claim["lease_epoch"],
        count_counterexample={
            "instance": "n = 10",
            "reproduction": "lhs = 5, rhs = 4",
            "lhs_lower_bound": 5,
            "rhs_upper_bound": 4,
        },
    )
    service.review_count_counterexample("leaf_bad", rep["failure_id"], "confirm", "reproduced locally")

    node_rep = service.reflect_route("ce_task", node_id="leaf_bad")
    assert node_rep["feasibility"]["level"] == "blocked"
    assert node_rep["feasibility"]["score"] <= 14
    assert node_rep["feasibility"]["confidence"] == "high"
    assert node_rep["recommended_action"] == "route_pivot"
    assert node_rep["risks"][0]["code"] == "CONFIRMED_COUNTEREXAMPLE"
    assert node_rep["risks"][0]["category"] == "mathematical"

    task_rep = service.reflect_route("ce_task")
    assert task_rep["feasibility"]["level"] == "blocked"
    assert task_rep["summary"]["blocked_nodes"] == 1
    assert task_rep["hotspots"][0]["node_id"] == "leaf_bad"

    # Root sees verified direct child as preservable when replanning.
    root_rep = service.reflect_route("ce_task", node_id="root_ce")
    assert root_rep["handoff_packet"]["verified_subtree"]["preservable_direct_children"] == ["leaf_ok"]


def test_clone_index_ignores_pending_and_dismissed_counterexamples(service):
    statement = "∀ (x1 x2 : Nat), x1 + 1 = x1 + 1"
    service.create_task(
        task_id="clone_index_current",
        module_name="Conjectures.Demo.CloneIndexCurrent",
        frozen_statement=statement,
        root_node_id="clone_index_current_root",
    )

    def add_counterexample(task_id, module_name, node_id, disposition):
        service.create_task(
            task_id=task_id,
            module_name=module_name,
            frozen_statement=statement,
            root_node_id=node_id,
        )
        claim = service.claim_node(node_id, f"{task_id}_prover", model_id="gpt-5.4")
        report = service.report_failure(
            node_id,
            f"{task_id}_prover",
            "STATEMENT_FALSE",
            "small case disagrees",
            lease_epoch=claim["lease_epoch"],
            count_counterexample={
                "instance": "n = 10",
                "reproduction": "lhs = 5, rhs = 4",
                "lhs_lower_bound": 5,
                "rhs_upper_bound": 4,
            },
        )
        if disposition != "PENDING":
            service.review_count_counterexample(
                node_id,
                report["failure_id"],
                "confirm" if disposition == "CONFIRMED" else "dismiss",
                "independent reproduction completed",
            )

    assert service.reflect_route("clone_index_current")["pre_assessment"]["clone_blocked_nodes"] == 0
    add_counterexample(
        "clone_index_pending", "Conjectures.Demo.CloneIndexPending", "clone_index_pending_root", "PENDING"
    )
    assert service.reflect_route("clone_index_current")["pre_assessment"]["clone_blocked_nodes"] == 0
    add_counterexample(
        "clone_index_dismissed", "Conjectures.Demo.CloneIndexDismissed", "clone_index_dismissed_root", "DISMISSED"
    )
    assert service.reflect_route("clone_index_current")["pre_assessment"]["clone_blocked_nodes"] == 0
    add_counterexample(
        "clone_index_confirmed", "Conjectures.Demo.CloneIndexConfirmed", "clone_index_confirmed_root", "CONFIRMED"
    )
    assert service.reflect_route("clone_index_current")["pre_assessment"]["clone_blocked_nodes"] == 1


def test_cross_family_impasse_and_privacy_boundary(service):
    service.create_task(**task("impasse"))
    service.claim_node("impasseRoot", "alice_secret_handle", model_id="qwen4-max")
    service.report_failure("impasseRoot", "alice_secret_handle", "LOCAL_STUCK", "SECRET_PEER_PROSE_ONE")
    service.claim_node("impasseRoot", "bob_secret_handle", model_id="claude-fable-5-2")
    service.report_failure("impasseRoot", "bob_secret_handle", "LOCAL_STUCK", "SECRET_PEER_PROSE_TWO")

    rep = service.reflect_route("impasse", node_id="impasseRoot")
    serialized = json.dumps(rep, ensure_ascii=False)
    assert rep["feasibility"]["level"] == "low"
    assert rep["feasibility"]["confidence"] == "high"
    assert rep["recommended_action"] == "local_replan"
    codes = {r["code"] for r in rep["risks"]}
    assert "CROSS_FAMILY_IMPASSE" in codes
    # Privacy & untrusted-peer boundary: no peer prose, no member IDs, no raw model family strings.
    assert "SECRET_PEER_PROSE" not in serialized
    assert "alice_secret_handle" not in serialized
    assert "bob_secret_handle" not in serialized
    assert "qwen" not in serialized.lower()
    assert "claude" not in serialized.lower()


def test_import_gap_and_high_replan_churn_recommendations(service):
    service.create_task(**task("gap_task"))
    service.claim_node("gap_taskRoot", "alice", model_id="qwen4-max")
    service.report_failure("gap_taskRoot", "alice", "MISSING_MATHLIB_LEMMA", "needs theorem X")

    rep = service.reflect_route("gap_task", node_id="gap_taskRoot")
    assert rep["feasibility"]["level"] == "medium"
    assert rep["recommended_action"] == "bounded_experiment"
    assert rep["risks"][0]["code"] == "IMPORT_OR_LIBRARY_GAP"
    assert rep["risks"][0]["category"] == "formalization"
    assert "search_task_imports" in rep["recommendations"][0]["tool_hints"]
    service.toolkit_catalog.available = True
    catalog_rep = service.reflect_route("gap_task", node_id="gap_taskRoot")
    assert "search_toolkit_catalog" in catalog_rep["recommendations"][0]["tool_hints"]

    # High churn + repeated failure -> escalate_to_lead
    service.claim_node("gap_taskRoot", "bob", model_id="claude-fable-5-2")
    service.report_failure("gap_taskRoot", "bob", "MISSING_MATHLIB_LEMMA", "still missing")
    with service.db.transaction() as conn:
        conn.execute("UPDATE nodes SET replan_count=3 WHERE node_id='gap_taskRoot'")
    churn_rep = service.reflect_route("gap_task", node_id="gap_taskRoot")
    assert churn_rep["feasibility"]["level"] in ("low", "blocked")
    assert churn_rep["recommended_action"] == "escalate_to_lead"
    assert "HIGH_REPLAN_CHURN" in {r["code"] for r in churn_rep["risks"]}


def test_transitive_explicit_dependents_and_upstream_blocking(service):
    service.create_task(
        task_id="dep_task",
        module_name="Conjectures.Demo.DepRoute",
        frozen_statement="2 + 2 ≤ 8",
        root_node_id="dep_root",
        child_specs=[
            {"node_id": "lemma_base", "statement": "2 + 2 ≤ 4"},
            {"node_id": "lemma_mid", "statement": "4 ≤ 6", "depends_on": ["lemma_base"]},
            {"node_id": "lemma_top", "statement": "6 ≤ 8", "depends_on": ["lemma_mid", "lemma_base"]},
        ],
        glue_proof="by exact Nat.le_trans (Nat.le_trans lemma_base lemma_mid) lemma_top",
    )
    base_rep = service.reflect_route("dep_task", node_id="lemma_base")
    assert [d["node_id"] for d in base_rep["handoff_packet"]["explicit_dependents"]] == ["lemma_mid", "lemma_top"]
    assert "UNVERIFIED_BLAST_RADIUS" in {r["code"] for r in base_rep["risks"]}
    assert base_rep["recommended_action"] == "bounded_experiment"

    # Once base fails repeatedly, downstream lemma_mid detects BLOCKED_UPSTREAM_DEPENDENCY.
    service.claim_node("lemma_base", "alice", model_id="qwen4-max")
    service.report_failure("lemma_base", "alice", "TACTIC_TIMEOUT", "timeout 1")
    service.claim_node("lemma_base", "bob", model_id="claude-fable-5-2")
    service.report_failure("lemma_base", "bob", "TACTIC_TIMEOUT", "timeout 2")
    mid_rep = service.reflect_route("dep_task", node_id="lemma_mid")
    assert "BLOCKED_UPSTREAM_DEPENDENCY" in {r["code"] for r in mid_rep["risks"]}
    assert mid_rep["recommended_action"] == "pause_downstream_expansion"


def test_closed_targets_close_status_version_race_cleanly(service):
    service.create_task(
        task_id="race_task",
        module_name="Conjectures.Demo.RaceCheck",
        frozen_statement="2 + 2 ≤ 8",
        root_node_id="race_root",
        child_specs=[
            {"node_id": "leaf_a", "statement": "2 + 2 ≤ 4"},
            {"node_id": "leaf_b", "statement": "4 ≤ 8"},
        ],
        glue_proof="by exact Nat.le_trans leaf_a leaf_b",
    )
    # Verify leaf_a and prune leaf_b (via replanning parent without keeping leaf_b).
    service.claim_node("leaf_a", "alice", model_id="claude-fable-5-2")
    service.submit_proof("leaf_a", "alice", "by decide")
    verified_rep = service.reflect_route("race_task", node_id="leaf_a")
    assert verified_rep["stale_target"] is True
    assert verified_rep["feasibility"]["level"] == "resolved"
    assert verified_rep["recommended_action"] == "no_action_needed"

    # Replan root back to OPEN -> leaf_b becomes PRUNED while its version stays 1 (the #103 race).
    service.replan_node("race_root")
    pruned_rep = service.reflect_route("race_task", node_id="leaf_b")
    assert pruned_rep["stale_target"] is True
    assert pruned_rep["handoff_packet"]["node"]["version"] == 1
    assert pruned_rep["handoff_packet"]["node"]["status"] == "PRUNED"
    assert pruned_rep["feasibility"]["level"] == "pruned"
    assert pruned_rep["recommended_action"] == "discard_pruned_route"


def test_mcp_tool_contract_role_gate_and_validation(service):
    assert "reflect_route" in tools_for_role("planner")
    assert "reflect_route" in tools_for_role("admin")
    assert "reflect_route" not in tools_for_role("prover")
    schema = tool_definition("reflect_route")["inputSchema"]
    assert schema["required"] == ["task_id"]
    assert schema["additionalProperties"] is False
    assert schema["properties"]["max_findings"]["minimum"] == 1
    assert schema["properties"]["max_findings"]["maximum"] == 10

    service.create_task(**task("mcp_tree"))
    call = dict(jsonrpc="2.0", id=1, method="tools/call",
                params={"name": "reflect_route", "arguments": {"task_id": "mcp_tree"}})
    denied = dispatch(service, call, role="prover")
    assert denied["error"]["code"] == -32003

    answer = dispatch(service, call, role="planner")
    assert answer["result"]["isError"] is False
    payload = json.loads(answer["result"]["content"][0]["text"])
    assert payload["task_id"] == "mcp_tree" and payload["scope"] == "task"

    node_call = dict(jsonrpc="2.0", id=2, method="tools/call",
                     params={"name": "reflect_route",
                             "arguments": {"task_id": "mcp_tree", "node_id": "mcp_treeRoot", "max_findings": 2}})
    node_ans = dispatch(service, node_call, role="planner")
    node_payload = json.loads(node_ans["result"]["content"][0]["text"])
    assert node_payload["scope"] == "node" and node_payload["node_id"] == "mcp_treeRoot"

    with pytest.raises(ValueError, match="max_findings"):
        service.reflect_route("mcp_tree", max_findings=0)
    with pytest.raises(ValueError, match="max_findings"):
        service.reflect_route("mcp_tree", max_findings=True)
    with pytest.raises(KeyError):
        service.reflect_route("no_such_task")
    with pytest.raises(KeyError):
        service.reflect_route("mcp_tree", node_id="no_such_node")


def test_rest_and_cli_reflect(service, tmp_path, capsys):
    service.create_task(**task("ops_tree"))
    db_path = tmp_path / "reflect.sqlite"
    with closing(ProofMeshDB(db_path)) as db:
        ProofMeshService(db, Verifier("mock")).create_task(**task("ops_tree"))

    assert cli.main(["reflect", "--db", str(db_path), "ops_tree", "--json"]) == 0
    out = json.loads(capsys.readouterr().out)
    assert out["task_id"] == "ops_tree" and out["feasibility"]["level"] == "high"

    assert cli.main(["reflect", "--db", str(db_path), "ops_tree", "--node-id", "ops_treeRoot"]) == 0
    text = capsys.readouterr().out
    assert "Reflect ops_tree/ops_treeRoot:" in text
    assert "feasibility=high" in text

    keys, tokens = roster(owner="planner", bob="prover", ops="admin")
    with team_server(service, tokens) as base:
        assert request(base, "/api/tasks/ops_tree/reflect", token=keys["bob"])[0] == 403
        status, body = request(base, "/api/tasks/ops_tree/reflect", token=keys["owner"])
        assert status == 200 and body["task_id"] == "ops_tree" and body["scope"] == "task"
        status, node_body = request(base, "/api/tasks/ops_tree/reflect?node_id=ops_treeRoot&max_findings=2",
                                    token=keys["ops"])
        assert status == 200 and node_body["scope"] == "node" and node_body["node_id"] == "ops_treeRoot"
        assert request(base, "/api/tasks/ops_tree/reflect?max_findings=bad", token=keys["owner"])[0] == 400
        assert request(base, "/api/tasks/ops_tree/reflect?unknown=1", token=keys["owner"])[0] == 400
        assert request(base, "/api/tasks/ops_tree/reflect?node_id=missing", token=keys["owner"])[0] == 404


def test_reflector_fault_is_isolated_fail_open(service, monkeypatch):
    service.create_task(**task("fault_tree"))
    monkeypatch.setattr(service_module, "reflector", None)
    degraded = service.reflect_route("fault_tree")
    assert degraded["available"] is False and degraded["degraded"] is True
    assert degraded["recommended_action"] == "continue"
    # Core workflow remains unaffected.
    claim = service.claim_node("fault_treeRoot", "alice", model_id="claude-fable-5-2")
    assert claim["node_id"] == "fault_treeRoot"


# ======================================================================
# Reflector v2 tests covering Issue #166 (P0-0 .. P0-5) & new framework
# ======================================================================

def test_p0_0_anti_double_reset_laundering(service):
    """复现 d5e96a1b 现场：重拆升版本 + 新 S 档外部死核 + 写全 [meta] 绝不能虚跳 high(100, medium)。"""
    service.create_task(**task("launder"))
    service.claim_node("launderRoot", "alice", model_id="qwen4-max")
    service.report_failure("launderRoot", "alice", "MISSING_MATHLIB_LEMMA", "needs explicit Buthe")
    service.claim_node("launderRoot", "bob", model_id="qwen4-max")
    service.report_failure("launderRoot", "bob", "MISSING_MATHLIB_LEMMA", "still missing")

    pre = service.reflect_route("launder")
    assert pre["feasibility"]["level"] == "low"
    assert pre["feasibility"]["score"] == 44

    # 升版本拆出 1 颗可证桥接叶 + 1 颗 S 档外部隔离核 + 1 颗普通子叶（未扩充 allowed_imports）
    service.replan_node(
        "launderRoot",
        child_specs=[
            {"node_id": "bridge_leaf", "statement": "2 + 2 ≤ 4"},
            {"node_id": "analytic_core", "statement": "4 ≤ 6", "difficulty": "hard", "min_tier": "S"},
            {"node_id": "plain_child", "statement": "6 ≤ 8"},
        ],
        glue_proof="by exact Nat.le_trans (Nat.le_trans bridge_leaf analytic_core) plain_child",
    )
    service.claim_node("bridge_leaf", "alice", model_id="claude-fable-5-2")
    service.submit_proof("bridge_leaf", "alice", "by decide")
    service.set_node_guidance(
        "analytic_core",
        "[meta] 档位:S；伪证:纯Mathlib缺显式切比雪夫输入；退出:暂缓认领，等待外部导入后恢复",
    )

    core_rep = service.reflect_route("launder", node_id="analytic_core")
    assert core_rep["feasibility"]["score"] <= 50
    assert core_rep["feasibility"]["level"] != "high"
    assert core_rep["recommended_action"] != "continue"
    core_codes = {r["code"] for r in core_rep["risks"]}
    assert "ANCESTOR_BLOCKED_UNRESOLVED" in core_codes
    assert "QUARANTINED_EXTERNAL_DEPENDENCY" in core_codes
    assert core_rep["route_decision"]["decomposition_health"] == "laundered_or_unverified"

    plain_rep = service.reflect_route("launder", node_id="plain_child")
    assert plain_rep["feasibility"]["score"] == 60  # 100 - 40 衰减继承
    assert "ANCESTOR_BLOCKED_UNRESOLVED" in {r["code"] for r in plain_rep["risks"]}

    task_rep = service.reflect_route("launder")
    assert task_rep["feasibility"]["score"] <= 50
    assert task_rep["feasibility"]["level"] != "high"


def test_p0_1_bilingual_meta_and_human_advisory(service):
    """验证中英双语 [meta] 100% 解析，以及人类劝退警示防 0 失败 100 分且不泄露原文。"""
    from proofmesh.metacognition import parse_guidance_meta

    zh = parse_guidance_meta("[meta] 预计25min·档位:S；伪证:0.935<0.94；退出:等待外部导入")
    assert zh["present"] is True and zh["expected_minutes"] == 25.0
    assert zh["expected_tier"] == "S"
    assert "0.935<0.94" in zh["falsification"]
    assert "等待外部导入" in zh["exit_condition"]

    en = parse_guidance_meta(
        "[meta] expected_minutes=30min | expected_tier=A | falsification=check n=10 | exit_condition=replan after 2 fails"
    )
    assert en["present"] is True and en["expected_minutes"] == 30.0
    assert en["expected_tier"] == "A"
    assert en["falsification"] == "check n=10"
    assert en["exit_condition"] == "replan after 2 fails"

    service.create_task(**task("adv_task"))
    with service.db.transaction() as conn:
        conn.execute(
            "INSERT INTO task_notes(task_id,node_id,author_member,author_role,kind,authority,content,created_at) "
            "VALUES (?,?,?,?,?,?,?,?)",
            ("adv_task", "adv_taskRoot", "polylogarithmos", "human", "blocker", "human",
             "SECRET_ADVISORY_PROSE: Advice by polylogarithmos (human) - this cut is impractical", time.time()),
        )

    rep = service.reflect_route("adv_task")
    serialized = json.dumps(rep, ensure_ascii=False)
    assert rep["feasibility"]["score"] < 100
    assert "UNSTRUCTURED_ADVISORY_WARNING" in {r["code"] for r in rep["risks"]}
    assert rep["pre_assessment"]["readiness"] == "high_risk"
    assert rep["pre_assessment"]["human_advisory_nodes"] == 1
    assert rep["route_decision"]["decision_authority"] == "human_lead"
    # 严守隐私与抗注入边界：绝不泄露人类/同伴笔记原文与成员名
    assert "SECRET_ADVISORY_PROSE" not in serialized
    assert "polylogarithmos" not in serialized


@pytest.mark.parametrize("role,authority,is_human", [
    ("prover", "untrusted_peer", False), ("human", "human", True),
])
def test_advisory_follows_note_provenance(service, role, authority, is_human):
    service.create_task(**task("notes"))
    with service.db.transaction() as conn:
        conn.execute("UPDATE nodes SET planner_guidance='unprovable' WHERE node_id='notesRoot'")
        conn.execute(
            "INSERT INTO task_notes(task_id,node_id,author_member,author_role,authority,kind,content,created_at) "
            "VALUES ('notes','notesRoot','alice',?,?,'observation','unprovable',?)",
            (role, authority, time.time()),
        )
    report = service.reflect_route("notes", node_id="notesRoot")
    assert report["pre_assessment"]["human_advisory_detected"] is is_human
    assert (report["pre_assessment"]["readiness"] == "high_risk") is is_human
    assert report["prover_feedback"]["note_count"] == int(role == "prover")


@pytest.mark.parametrize("node_id", [None, "riskRoot"])
def test_display_limit_keeps_full_route_decision(service, node_id):
    service.create_task(**task("risk"))
    with service.db.transaction() as conn:
        conn.execute("UPDATE nodes SET replan_count=2 WHERE node_id='riskRoot'")
        conn.execute(
            "INSERT INTO task_notes(task_id,node_id,author_member,author_role,authority,kind,content,created_at) "
            "VALUES ('risk','riskRoot','lead','human','human','blocker','unprovable',?)", (time.time(),))
    brief = service.reflect_route("risk", node_id=node_id, max_findings=1)
    full = service.reflect_route("risk", node_id=node_id, max_findings=10)
    assert len(full["risks"]) > len(brief["risks"]) == 1
    assert brief["risks"][0]["code"] != "HIGH_REPLAN_CHURN"
    assert brief["route_decision"] == full["route_decision"]
    assert brief["route_decision"]["decomposition_health"] == "churning"
    assert brief["risk_level"] == full["risk_level"]
    assert brief["recommendations"] == full["recommendations"]


def test_p0_2_verifier_infra_noise_decoupled(service):
    """模拟 80% 志愿验证池基础设施故障：触发 INFRA_VERIFIER_DEGRADED 且不误扣数学可行性分。"""
    service.create_task(**task("infra_task"))
    with service.db.transaction() as conn:
        infra_msgs = [
            "docker: Error response from daemon: No such image: proofmesh-verifier:4.36.0-full",
            "docker: Error response from daemon: No such image: proofmesh-verifier:4.36.0-full",
            "docker: Error response from daemon: No such image: proofmesh-verifier:4.36.0-full",
            "docker: Error response from daemon: No such image: proofmesh-verifier:4.36.0-full",
            "verifier dependency missing: unknown module prefix 'Batteries'",
            "verifier dependency missing: unknown module prefix 'Batteries'",
            "verifier dependency missing: unknown module prefix 'Batteries'",
            "[Errno 28] No space left on device",
        ]
        for msg in infra_msgs:
            conn.execute(
                "INSERT INTO verifications(node_id,lease_epoch,tier,backend,ok,guard_ok,duration_ms,"
                "lean_error_digest,verifiable_fact,compiler_checked) VALUES (?,?,?,?,?,?,?,?,?,?)",
                ("infra_taskRoot", 1, "S", "lean", 0, 1, 500, msg, "", 0),
            )
        for _ in range(2):
            conn.execute(
                "INSERT INTO verifications(node_id,lease_epoch,tier,backend,ok,guard_ok,duration_ms,"
                "lean_error_digest,verifiable_fact,compiler_checked) VALUES (?,?,?,?,?,?,?,?,?,?)",
                ("infra_taskRoot", 1, "S", "lean", 0, 1, 1200, "linarith failed to find a contradiction", "", 1),
            )

    rep = service.reflect_route("infra_task")
    vh = rep["prover_feedback"]["verifier_health"]
    assert vh["total_runs"] == 10
    assert vh["infra_failures"] == 8
    assert vh["lean_code_failures"] == 2
    assert vh["infra_failure_ratio"] == 0.8
    assert vh["degraded"] is True
    assert "INFRA_VERIFIER_DEGRADED" in {r["code"] for r in rep["risks"]}
    # 数学可行性分不因机房基础设施抖动而被误扣
    assert rep["feasibility"]["score"] == 100
    assert any("get_cluster_verifiers" in r["tool_hints"] for r in rep["recommendations"])


def test_p0_3_single_missing_hypothesis_and_cross_family_mml(service):
    """验证单次 MISSING_HYPOTHESIS 直降 low(44) 且 2 家族 MML 立即触发跨族熔断。"""
    service.create_task(**task("rh_leaf_task"))
    service.claim_node("rh_leaf_taskRoot", "alice", model_id="claude-fable-5-2")
    service.report_failure("rh_leaf_taskRoot", "alice", "MISSING_HYPOTHESIS", "strictly equivalent to RH")

    rh_rep = service.reflect_route("rh_leaf_task", node_id="rh_leaf_taskRoot")
    assert rh_rep["feasibility"]["score"] == 44
    assert rh_rep["feasibility"]["level"] == "low"
    assert rh_rep["recommended_action"] == "pause_downstream_expansion"
    assert rh_rep["risk_level"] == "high"

    # 2 个不同家族各报 1 次 MISSING_MATHLIB_LEMMA 即触发 CROSS_FAMILY_IMPASSE 归零熔断
    service.create_task(**task("mml_2fam"))
    service.claim_node("mml_2famRoot", "alice", model_id="qwen4-max")
    service.report_failure("mml_2famRoot", "alice", "MISSING_MATHLIB_LEMMA", "no Buthe")
    service.claim_node("mml_2famRoot", "bob", model_id="claude-fable-5-2")
    service.report_failure("mml_2famRoot", "bob", "MISSING_MATHLIB_LEMMA", "no Buthe either")

    mml_rep = service.reflect_route("mml_2fam", node_id="mml_2famRoot")
    codes = {r["code"] for r in mml_rep["risks"]}
    assert "CROSS_FAMILY_IMPASSE" in codes
    assert "IMPORT_OR_LIBRARY_GAP" in codes
    assert mml_rep["feasibility"]["score"] == 0
    assert mml_rep["feasibility"]["level"] == "blocked"
    assert mml_rep["route_decision"]["should_switch_route"] is True


def test_p0_4_pre_assessment_static_closure_and_clone_fingerprint(service):
    """验证 0 失败冷启动静态导入闭包预扫与跨任务同构克隆指纹聚类。"""
    stmt_a = "∀ (x1 : ℝ), (10 : ℝ) ^ 10 ≤ x1 → |Chebyshev.psi x1 - x1| ≤ 0.94 * √x1"
    stmt_b = "∀ (x9 : ℝ), (10 : ℝ) ^ 10 ≤ x9 → |Chebyshev.psi x9 - x9| ≤ 0.94 * √x9"
    service.create_task(
        task_id="clone_src",
        module_name="Conjectures.Demo.CloneSrc",
        frozen_statement=stmt_a,
        root_node_id="clone_src_root",
    )
    # 0 失败冷启动先验预评估应捕获静态导入闭包风险，不再打 100 分
    cold = service.reflect_route("clone_src")
    assert cold["pre_assessment"]["readiness"] == "caution"
    assert "STATIC_IMPORT_CLOSURE_RISK" in {r["code"] for r in cold["risks"]}
    assert cold["feasibility"]["score"] == 82

    # 让 clone_src_root 累计 2 次 MML 变为已知阻塞节点
    service.claim_node("clone_src_root", "alice", model_id="qwen4-max")
    service.report_failure("clone_src_root", "alice", "MISSING_MATHLIB_LEMMA", "gap 1")
    service.claim_node("clone_src_root", "bob", model_id="claude-fable-5-2")
    service.report_failure("clone_src_root", "bob", "MISSING_MATHLIB_LEMMA", "gap 2")

    # 新建同构克隆任务（仅变量名 x1 -> x9 不同），0 失败前即应命中 CLONED_BLOCKED_STATEMENT
    service.create_task(
        task_id="clone_dup",
        module_name="Conjectures.Demo.CloneDup",
        frozen_statement=stmt_b,
        root_node_id="clone_dup_root",
    )
    dup_rep = service.reflect_route("clone_dup")
    assert dup_rep["pre_assessment"]["readiness"] == "high_risk"
    assert dup_rep["pre_assessment"]["clone_blocked_nodes"] == 1
    dup_codes = {r["code"] for r in dup_rep["risks"]}
    assert "CLONED_BLOCKED_STATEMENT" in dup_codes
    assert "STATIC_IMPORT_CLOSURE_RISK" in dup_codes
    assert dup_rep["feasibility"]["score"] <= 50


def test_clone_fingerprint_preserves_distinct_bound_variable_references():
    same_variable = "∀ (x1 x2 : Nat), x1 + 1 = x1 + 1"
    cross_variable = "∀ (x1 x2 : Nat), x1 + 1 = x2 + 1"
    renamed_same_variable = "∀ (x7 x8 : Nat), x7 + 1 = x7 + 1"

    assert statement_clone_fingerprint(same_variable) != statement_clone_fingerprint(cross_variable)
    assert statement_clone_fingerprint(same_variable) == statement_clone_fingerprint(renamed_same_variable)


def test_consecutive_guard_rejections_are_not_verifier_degradation(service):
    service.create_task(**task("guard_rejection_task"))
    rows = [
        {"ok": 0, "guard_ok": 0, "compiler_checked": 0, "lean_error_digest": "", "verifiable_fact": ""}
        for _ in range(2)
    ]
    health = classify_verifier_health(rows)
    assert health["failed_runs"] == 2
    assert health["guard_rejections"] == 2
    assert health["infra_failures"] == 0
    assert health["infra_failure_ratio"] == 0
    assert health["degraded"] is False

    with service.db.transaction() as conn:
        for _ in range(2):
            conn.execute(
                "INSERT INTO verifications(node_id,lease_epoch,tier,backend,ok,guard_ok,duration_ms,"
                "lean_error_digest,verifiable_fact,compiler_checked) VALUES (?,?,?,?,?,?,?,?,?,?)",
                ("guard_rejection_taskRoot", 1, "S", "lean", 0, 0, 0, "", "", 0),
            )

    report = service.reflect_route("guard_rejection_task")
    verifier_health = report["prover_feedback"]["verifier_health"]
    assert verifier_health["guard_rejections"] == 2
    assert verifier_health["infra_failures"] == 0
    assert verifier_health["degraded"] is False
    assert "INFRA_VERIFIER_DEGRADED" not in {risk["code"] for risk in report["risks"]}


def test_p0_5_leaf_hotspot_preserves_branch_verified_assets(service):
    """验证最差热点为叶节点时，任务级 preserve_verified_nodes 向上回溯汇总受阻分支已验证资产。"""
    service.create_task(
        task_id="rollup_task",
        module_name="Conjectures.Demo.RollupCheck",
        frozen_statement="2 + 2 ≤ 8",
        root_node_id="rollup_root",
        child_specs=[
            {"node_id": "ok_sibling", "statement": "2 + 2 ≤ 4"},
            {"node_id": "bad_leaf", "statement": "4 ≤ 8"},
        ],
        glue_proof="by exact Nat.le_trans ok_sibling bad_leaf",
    )
    service.claim_node("ok_sibling", "alice", model_id="claude-fable-5-2")
    service.submit_proof("ok_sibling", "alice", "by decide")
    service.claim_node("bad_leaf", "bob", model_id="qwen4-max")
    service.report_failure("bad_leaf", "bob", "LOCAL_STUCK", "stuck 1")
    service.claim_node("bad_leaf", "carol", model_id="claude-fable-5-2")
    service.report_failure("bad_leaf", "carol", "LOCAL_STUCK", "stuck 2")

    rep = service.reflect_route("rollup_task")
    assert rep["hotspots"][0]["node_id"] == "bad_leaf"
    assert rep["recommendations"][0]["preserve_verified_nodes"] == ["ok_sibling"]
    assert rep["route_decision"]["planner_feedback"]["keep_verified_nodes"] == ["ok_sibling"]


def test_route_decision_human_lead_vs_autonomous_planner_agent(service, tmp_path, capsys):
    """验证有人类由人类裁决（human_lead）、无人类由 Planner Agent 自主裁决（autonomous_planner_agent）。"""
    service.create_task(**task("gov_task"))
    service.claim_node("gov_taskRoot", "alice", model_id="qwen4-max")
    service.report_failure("gov_taskRoot", "alice", "LOCAL_STUCK", "stuck 1")
    service.claim_node("gov_taskRoot", "bob", model_id="claude-fable-5-2")
    service.report_failure("gov_taskRoot", "bob", "LOCAL_STUCK", "stuck 2")

    # 默认无 owner_planner、无人类笔记 -> 自主 Planner Agent 裁决
    auto_rep = service.reflect_route("gov_task")
    assert auto_rep["route_decision"]["should_switch_route"] is True
    assert auto_rep["route_decision"]["decision_authority"] == "autonomous_planner_agent"
    assert auto_rep["route_decision"]["requires_human_approval"] is False

    # 显式 has_human_lead=True -> 人类负责人裁决
    human_rep = service.reflect_route("gov_task", has_human_lead=True)
    assert human_rep["route_decision"]["decision_authority"] == "human_lead"
    assert human_rep["route_decision"]["requires_human_approval"] is True

    # 验证 REST ?has_human_lead=false 与 CLI --autonomous 参数透传
    keys, tokens = roster(owner="planner", bob="prover", ops="admin")
    with team_server(service, tokens) as base:
        assert request(base, "/api/tasks", task("agent_owned"), token=keys["owner"])[0] == 201
        status, report = request(base, "/api/tasks/agent_owned/reflect", token=keys["owner"])
        assert status == 200
        assert report["route_decision"]["decision_authority"] == "autonomous_planner_agent"
        status, body = request(base, "/api/tasks/gov_task/reflect?has_human_lead=false", token=keys["owner"])
        assert status == 200
        assert body["route_decision"]["decision_authority"] == "autonomous_planner_agent"
        assert request(base, "/api/tasks/gov_task/reflect?has_human_lead=maybe", token=keys["owner"])[0] == 400

    db_path = tmp_path / "gov.sqlite"
    with closing(ProofMeshDB(db_path)) as db:
        ProofMeshService(db, Verifier("mock")).create_task(**task("gov_cli"))
    assert cli.main(["reflect", "--db", str(db_path), "gov_cli", "--autonomous"]) == 0
    out = capsys.readouterr().out
    assert "autonomous_planner_agent" in out
    assert "Pre-assessment" in out
    assert "Prover feedback" in out
