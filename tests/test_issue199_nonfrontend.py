import json
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from dataclasses import asdict

import pytest

from proofmesh.db import ProofMeshDB
from proofmesh.guard import check_lean_source
from proofmesh.rpc import tool_definition
from proofmesh.service import ProofMeshService, authenticated_as
from proofmesh.submissions import Submission
from proofmesh.verifier import Verifier, VerifyResult
from proofmesh.verifier_pool import RemoteVerifier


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


def test_remote_draft_status_tracks_queue_and_retry_reuses_one_job():
    with closing(ProofMeshDB(":memory:")) as db:
        seed = ProofMeshService(db, Verifier("mock"))
        seed.create_task(**TASK, task_id="remote_status", root_node_id="root")
        claim = seed.claim_node("root", "peer", model_id="gpt-6-sol")
        pool = RemoteVerifier(db, "mock")
        pool.record_heartbeat("worker", trusted=True, backend="mock")
        svc = ProofMeshService(db, pool)
        arguments = dict(node_id="root", agent_id="peer", proof_body="by trivial",
                         lease_epoch=claim["lease_epoch"], submission_id="remote-draft")

        with ThreadPoolExecutor(2) as clients:
            first = clients.submit(svc.verify_draft, **arguments)
            with db.verification_changed:
                assert db.verification_changed.wait_for(lambda: pool.pool_status()["jobs"]["QUEUED"] == 1, 2)
            second = clients.submit(svc.verify_draft, **arguments)
            time.sleep(0.05)
            queued = svc.get_lease_status("root", "peer")
            assert queued["latest_submission"]["state"] == "QUEUED"
            job = pool.claim_job("worker", trusted=True, backend="mock")["job"]
            running = svc.get_lease_status("root", "peer")
            assert running["latest_submission"]["state"] == "RUNNING"
            fault = VerifyResult.failure("mock", "docker: No such image: fixture")
            pool.complete_job(job["job_id"], "worker", job["lease_epoch"], asdict(fault), trusted=True)
            requeued = svc.get_lease_status("root", "peer")
            assert requeued["latest_submission"]["state"] == "QUEUED"
            replacement = pool.claim_job("replacement", trusted=True, backend="mock")["job"]
            assert replacement["job_id"] == job["job_id"]
            result = Verifier("mock").verify(replacement["source"], replacement["expected_signature"], allow_sorry=True)
            pool.complete_job(replacement["job_id"], "replacement", replacement["lease_epoch"],
                              asdict(result), trusted=True)
            receipt = first.result(timeout=2)
            assert receipt == second.result(timeout=2)
            assert receipt["budget"]["verify_attempts_used"] == 1

        with db.transaction(write=False) as conn:
            assert conn.execute("SELECT count(*) FROM verification_jobs").fetchone()[0] == 1
            assert conn.execute("SELECT count(*) FROM submission_receipts").fetchone()[0] == 1
        completed = svc.get_lease_status("root", "peer")
        assert completed["latest_submission"]["state"] == "DONE"
        with authenticated_as("prover", "mallory"):
            with pytest.raises(PermissionError):
                svc.get_lease_status("root", "peer")


def test_remote_fault_classification_is_visible_after_completion():
    with closing(ProofMeshDB(":memory:")) as db:
        seed = ProofMeshService(db, Verifier("mock"))
        seed.create_task(**TASK, task_id="remote_fault", root_node_id="root")
        claim = seed.claim_node("root", "peer", model_id="gpt-6-sol")
        pool = RemoteVerifier(db, "mock", l1_timeout=1)
        pool.record_heartbeat("worker", trusted=True, backend="mock")
        svc = ProofMeshService(db, pool)
        with ThreadPoolExecutor(1) as clients:
            pending = clients.submit(svc.verify_draft, "root", "peer", "by trivial",
                                     lease_epoch=claim["lease_epoch"], submission_id="fault")
            with db.verification_changed:
                assert db.verification_changed.wait_for(lambda: pool.pool_status()["jobs"]["QUEUED"] == 1, 2)
            job = pool.claim_job("worker", trusted=True, backend="mock")["job"]
            failure = VerifyResult.failure("mock", "[Errno 28] No space left on device: '/tmp/proofmesh'")
            pool.complete_job(job["job_id"], "worker", job["lease_epoch"], asdict(failure), trusted=True)
            receipt = pending.result(timeout=2)
        status = svc.get_lease_status("root", "peer")["latest_submission"]
        assert receipt["execution_class"] == status["execution_class"] == "ENV_FAULT"
        assert status["state"] == "QUEUED" and status["retryable"] is True
        assert receipt["verification_pending"] and receipt["budget"]["verify_attempts_used"] == 0
        assert status["suggested_action"]


def test_remote_split_checks_child_templates_before_committing():
    with closing(ProofMeshDB(":memory:")) as db:
        seed = ProofMeshService(db, Verifier("mock"))
        seed.create_task(**TASK, task_id="remote_split", root_node_id="root")
        claim = seed.claim_node("root", "peer", model_id="gpt-6-sol")
        pool = RemoteVerifier(db, "mock")
        pool.record_heartbeat("worker", trusted=True, backend="mock")
        svc = ProofMeshService(db, pool)
        children = [dict(node_id="leftChild", statement="True"), dict(node_id="rightChild", statement="True")]
        with ThreadPoolExecutor(1) as clients:
            pending = clients.submit(svc.submit_refinement, "root", "peer", children, "by exact leftChild",
                                     lease_epoch=claim["lease_epoch"], submission_id="split")
            with db.verification_changed:
                assert db.verification_changed.wait_for(lambda: pool.pool_status()["jobs"]["QUEUED"] == 1, 2)
            glue = pool.claim_job("worker", trusted=True, backend="mock")["job"]
            result = Verifier("mock").verify(glue["source"], glue["expected_signature"])
            assert result.ok
            pool.complete_job(glue["job_id"], "worker", glue["lease_epoch"], asdict(result), trusted=True)

            with db.verification_changed:
                assert db.verification_changed.wait_for(lambda: pool.pool_status()["jobs"]["QUEUED"] == 1, 2)
            status = svc.get_lease_status("root", "peer")
            assert status["node_status"] == "LEASED"
            assert status["latest_submission"]["state"] == "RUNNING"
            child = pool.claim_job("worker", trusted=True, backend="mock")["job"]
            assert child["job_id"] != glue["job_id"]
            assert "namespace ProofMesh.Node_leftChild" in child["source"]
            failure = VerifyResult.failure("mock", "child template did not compile")
            pool.complete_job(child["job_id"], "worker", child["lease_epoch"], asdict(failure), trusted=True)
            with pytest.raises(ValueError, match="frozen template leftChild"):
                pending.result(timeout=2)

        assert svc.get_lease_status("root", "peer")["latest_submission"]["state"] == "FAILED"
        with db.transaction(write=False) as conn:
            assert [tuple(row) for row in conn.execute("SELECT node_id,status FROM nodes")] == [("root", "LEASED")]
            assert conn.execute("SELECT count(*) FROM submission_receipts").fetchone()[0] == 0


def test_expired_remote_draft_retries_same_id_with_a_new_job():
    with closing(ProofMeshDB(":memory:")) as db:
        seed = ProofMeshService(db, Verifier("mock"))
        seed.create_task(**TASK, task_id="retry_remote", root_node_id="root")
        claim = seed.claim_node("root", "peer", model_id="gpt-6-sol", max_verify_attempts=1)
        pool = RemoteVerifier(db, "mock")
        pool.record_heartbeat("worker", trusted=True, backend="mock")
        svc = ProofMeshService(db, pool)
        arguments = dict(lease_epoch=claim["lease_epoch"], submission_id="retry-draft")
        with ThreadPoolExecutor(1) as clients:
            pending = clients.submit(svc.verify_draft, "root", "peer", "by trivial", **arguments)
            with db.verification_changed:
                assert db.verification_changed.wait_for(lambda: pool.pool_status()["jobs"]["QUEUED"] == 1, 2)
            first = pool.claim_job("worker", trusted=True, backend="mock")["job"]
            with db.transaction() as conn:
                conn.execute("""UPDATE verification_jobs SET lease_expires_at=0
                    WHERE job_id=?""", (first["job_id"],))
            db.reclaim_expired_verification_jobs()
            with db.transaction(write=False) as conn:
                history = json.loads(conn.execute("SELECT attempt_class_history FROM verification_jobs WHERE job_id=?",
                                                 (first["job_id"],)).fetchone()[0])
                assert [attempt["execution_class"] for attempt in history] == ["TRANSPORT"]
                assert conn.execute("SELECT jobs_failed_transport FROM verifier_workers").fetchone()[0] == 1
            replacement = pool.claim_job("worker", trusted=True, backend="mock")["job"]
            assert replacement["job_id"] == first["job_id"] and replacement["lease_epoch"] != first["lease_epoch"]
            with db.transaction() as conn:
                conn.execute("UPDATE verification_jobs SET lease_expires_at=0,max_attempts=attempts WHERE job_id=?",
                             (replacement["job_id"],))
            db.reclaim_expired_verification_jobs()
            assert pending.result(timeout=2)["retryable"] is True

            retry = clients.submit(svc.verify_draft, "root", "peer", "by trivial", **arguments)
            with db.verification_changed:
                assert db.verification_changed.wait_for(lambda: pool.pool_status()["jobs"]["QUEUED"] == 1, 2)
            second = pool.claim_job("worker", trusted=True, backend="mock")["job"]
            assert second["job_id"] != first["job_id"]
            assert svc.get_lease_status("root", "peer")["latest_submission"]["state"] == "RUNNING"
            result = Verifier("mock").verify(second["source"], second["expected_signature"], allow_sorry=True)
            pool.complete_job(second["job_id"], "worker", second["lease_epoch"], asdict(result), trusted=True)
            response = retry.result(timeout=2)
        assert response["ok"] and response["budget"]["verify_attempts_used"] == 1
        assert svc.get_lease_status("root", "peer")["latest_submission"]["state"] == "DONE"


def test_repeating_a_budget_rejection_does_not_reserve_a_draft():
    with service() as svc:
        svc.create_task(**TASK, task_id="draft_budget", root_node_id="root")
        claim = svc.claim_node("root", "peer", model_id="gpt-6-sol", max_verify_attempts=1)
        svc.verify_draft("root", "peer", "by trivial", lease_epoch=claim["lease_epoch"], submission_id="allowed")
        for _ in range(2):
            with pytest.raises(ValueError, match="verify attempt budget exhausted"):
                svc.verify_draft("root", "peer", "by trivial", lease_epoch=claim["lease_epoch"], submission_id="over-budget")
        lease = svc.renew_lease("root", "peer")
        assert lease["budget"]["verify_attempts_used"] == 1


def test_reconnect_status_does_not_expose_a_new_holders_lease_epoch():
    with service() as svc:
        svc.create_task(**TASK, task_id="epoch_visibility", root_node_id="root")
        first = svc.claim_node("root", "peer", model_id="gpt-6-sol")
        svc.verify_draft("root", "peer", "by trivial", lease_epoch=first["lease_epoch"],
                         submission_id="old-holder")
        svc.force_release_node("root")
        second_epoch = svc.claim_node("root", "mallory", model_id="gpt-6-sol")["lease_epoch"]
        status = svc.get_lease_status("root", "peer")
        assert second_epoch != first["lease_epoch"]
        assert status["lease_active"] is False
        assert status["lease_epoch"] == first["lease_epoch"]


def test_restart_and_lease_expiry_fail_stale_submission_attempts(tmp_path):
    path = tmp_path / "restart.db"
    db = ProofMeshDB(path)
    svc = ProofMeshService(db, Verifier("mock"))
    svc.create_task(**TASK, task_id="restart_status", root_node_id="root")
    claim = svc.claim_node("root", "peer", model_id="gpt-6-sol")
    submission = Submission.from_request("verify_draft", "peer", "peer", "root", claim["lease_epoch"],
                                         "interrupted", {"proof_body": "by trivial", "helpers": ""})
    with db.transaction() as conn:
        submission.start(conn)
        submission.mark(conn, "RUNNING")
    db.close()

    with closing(ProofMeshDB(path)) as online_reader:
        status = ProofMeshService(online_reader, Verifier("mock")).get_lease_status("root", "peer")
        assert status["latest_submission"]["state"] == "RUNNING"

    with closing(ProofMeshDB(path, recover_submissions=True)) as reopened:
        status = ProofMeshService(reopened, Verifier("mock")).get_lease_status("root", "peer")
    assert status["latest_submission"]["state"] == "FAILED"
    assert "restarted" in status["latest_submission"]["error"]

    with closing(ProofMeshDB(tmp_path / "expiry.db")) as expired_db:
        expired = ProofMeshService(expired_db, Verifier("mock"))
        expired.create_task(**TASK, task_id="expiry_status", root_node_id="root")
        lease = expired.claim_node("root", "peer", model_id="gpt-6-sol")
        attempt = Submission.from_request("verify_draft", "peer", "peer", "root", lease["lease_epoch"],
                                          "expired", {"proof_body": "by trivial", "helpers": ""})
        with expired_db.transaction() as conn:
            attempt.start(conn)
            attempt.mark(conn, "RUNNING")
            conn.execute("UPDATE nodes SET lease_expires_at=0 WHERE node_id='root'")
        expired_db.reclaim_expired_leases()
        status = expired.get_lease_status("root", "peer")
        assert status["lease_active"] is False
        assert status["latest_submission"]["state"] == "FAILED"
        assert "Lease expired" in status["latest_submission"]["error"]


def test_lease_expiry_cancels_its_correlated_remote_job():
    with closing(ProofMeshDB(":memory:")) as db:
        seed = ProofMeshService(db, Verifier("mock"))
        seed.create_task(**TASK, task_id="cancel_remote", root_node_id="root")
        claim = seed.claim_node("root", "peer", model_id="gpt-6-sol")
        pool = RemoteVerifier(db, "mock")
        svc = ProofMeshService(db, pool)
        with ThreadPoolExecutor(1) as clients:
            pending = clients.submit(svc.verify_draft, "root", "peer", "by trivial",
                                     lease_epoch=claim["lease_epoch"], submission_id="cancel")
            with db.verification_changed:
                assert db.verification_changed.wait_for(lambda: pool.pool_status()["jobs"]["QUEUED"] == 1, 2)
            with db.transaction() as conn:
                conn.execute("UPDATE nodes SET lease_expires_at=0 WHERE node_id='root'")
            db.reclaim_expired_leases()
            with pytest.raises(ValueError, match="active lease"):
                pending.result(timeout=2)
        with db.transaction(write=False) as conn:
            job = conn.execute("""SELECT status,execution_class FROM verification_jobs
                WHERE submission_id='cancel'""").fetchone()
        assert tuple(job) == ("EXPIRED", "TRANSPORT")


def test_host_restart_distinguishes_verified_job_from_committed_receipt(tmp_path):
    path = tmp_path / "verified.db"
    args = dict(lease_epoch=1, submission_id="verified-before-restart")
    with closing(ProofMeshDB(path)) as db:
        seed = ProofMeshService(db, Verifier("mock"))
        seed.create_task(**TASK, task_id="verified_restart", root_node_id="root")
        seed.claim_node("root", "peer", model_id="gpt-6-sol")
        submission = Submission.from_request("submit_proof", "peer", "peer", "root", **args,
                                             payload=dict(proof_body="by trivial", helpers="", tokens=(0, 0, 0)))
        result = VerifyResult(True, True, [], "", "", 0, None, "mock", False)
        with db.transaction() as conn:
            submission.start(conn)
            submission.mark(conn, "RUNNING")
            now = time.time()
            conn.execute("""INSERT INTO verification_jobs(job_id,kind,backend,source,status,created_at,expires_at,
                completed_at,result_json,node_id,submission_operation,submission_agent_id,submission_member_id,
                submission_lease_epoch,submission_id,submission_request_digest) VALUES
                ('pre-restart','L1','mock','','DONE',?,?,?,?,'root','submit_proof','peer','peer',1,?,?)""",
                (now, now + 60, now, json.dumps(asdict(result)), args["submission_id"], submission.request_digest))

    with closing(ProofMeshDB(path, recover_submissions=True)) as db:
        svc = ProofMeshService(db, RemoteVerifier(db, "mock"))
        status = svc.get_lease_status("root", "peer")
        assert status["node_status"] == "LEASED"
        assert status["latest_submission"]["state"] == "FAILED"
        assert "before applying the verified result" in status["latest_submission"]["error"]
        assert svc.submit_proof("root", "peer", "by trivial", **args)["ok"]
        status = svc.get_lease_status("root", "peer")
        assert status["node_status"] == "VERIFIED"
        assert status["latest_submission"]["state"] == "DONE"
        with db.transaction(write=False) as conn:
            assert conn.execute("SELECT count(*) FROM verification_jobs").fetchone()[0] == 1
            assert conn.execute("SELECT count(*) FROM submission_receipts").fetchone()[0] == 1
