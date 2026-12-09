"""Frozen obligations, verifier arrival and cross-connection replan contention."""

import json
import multiprocessing
import os
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from dataclasses import asdict

import pytest

from proofmesh.db import ProofMeshDB
from proofmesh.service import ProofMeshService
from proofmesh.verifier import Verifier
from proofmesh.verifier_pool import RemoteVerifier
from test_v20a_multi_planner_dispatch import task


MODEL = {"model_id": "gpt-5.4"}


def test_real_lean_legacy_and_new_frozen_templates(lean_project, tmp_path):
    project, lake = lean_project
    verifier = Verifier("lean", project_dir=project, lean_bin=lake.parent)
    bad = "∀ (s : Finset Nat), {x ∈ s | x = 2}.card ≤ 1"
    with closing(ProofMeshDB(tmp_path / "board.db")) as db:
        service = ProofMeshService(db, verifier)
        with pytest.raises(ValueError, match=r"frozen template.*\.lean:\d+:\d+"):
            service.create_task(**dict(task("new"), frozen_statement=bad))
        assert service.list_tasks() == []
        # Reopen pre-upgrade records, including an allowed but missing import.
        seed = ProofMeshService(db, Verifier("mock"))
        seed.create_task(**dict(task("bad"), frozen_statement=bad))
        seed.create_task(**dict(task("repair"), frozen_statement="fixtureCustom = fixtureCustom", allowed_imports=["Audit"]))
        with db.transaction() as conn:
            conn.execute("UPDATE tasks SET backend='lean'")
        service.create_task(**task("valid"))
        with pytest.raises(ValueError, match=r"\.lean:\d+:\d+"):
            service.claim_node("badRoot", "one", **MODEL)
        with pytest.raises(ValueError, match=r"\.lean:\d+:\d+"):
            service.claim_node("badRoot", "two", **MODEL)
        assert service.claim_next_node("two", **MODEL)["node_id"] == "validRoot"
        assert not service.claim_next_node("three", **MODEL)["dispatched"]
        assert not service.get_dispatch_queue(**MODEL)["queue"]
        assert [r[0] for r in db.conn.execute("SELECT lease_epoch FROM nodes WHERE task_id IN ('bad','repair')")] == [0, 0]
        service.replan_node("repairRoot", imports=["Audit"])
        assert service.claim_node("repairRoot", "four", **MODEL)["template"].startswith("import Audit")


@pytest.mark.parametrize("backend", ["mock", "lean"])
def test_remote_admission_recovers_and_rechecks_live_worker(tmp_path, request, backend):
    with closing(ProofMeshDB(tmp_path / "remote.db")) as db:
        if backend == "lean":
            project, lake = request.getfixturevalue("lean_project")
            compiler = Verifier("lean", project_dir=project, lean_bin=lake.parent)
            module = "Audit"
        else:
            compiler = Verifier("mock")
            module = "Mordell.Local"
        pool = RemoteVerifier(db, backend, l1_timeout=10)
        svc = ProofMeshService(db, pool)
        created = svc.create_task(**task("mordell", imports=[module]))
        assert module in created["dispatch_blocker"]
        with pytest.raises(ValueError, match=module):
            svc.create_task(**task("split", count=2, imports=[module]))
        for capabilities in ({"toolchain": "leanprover/lean4:v4.36.0", "modules": []},
                             {"toolchain": "leanprover/lean4:v4.36.0", "modules": [module], "only_own": True}):
            pool.record_heartbeat("box", member_id="member", trusted=True, backend=backend,
                                  worker_version="2.11.0", capabilities=capabilities)
            queue = svc.get_dispatch_queue(**MODEL)
            assert not queue["queue"] and module in queue["unavailable_nodes"]["mordellRoot"]
            learned = queue["active_tasks"][0]["solvability"]
            assert learned["modules"] == [{"name": module, "mounted": False, "signature_index_ready": False}]
            assert module in svc.claim_next_node("one", **MODEL)["reason"]
            with pytest.raises(ValueError, match=module):
                svc.claim_node("mordellRoot", "two", **MODEL)
        assert db.conn.execute("SELECT count(*) FROM contribution_sessions").fetchone()[0] == 0
        pool.record_heartbeat("box", member_id="member", trusted=True, backend=backend,
                              worker_version="2.11.0",
                              capabilities={"toolchain": "leanprover/lean4:v4.36.0", "modules": [module]})
        learned = svc.get_task_overview("mordell")["solvability"]
        assert learned["modules"] == [{"name": module, "mounted": True, "signature_index_ready": False}]
        with ThreadPoolExecutor(1) as clients:
            pending = clients.submit(svc.claim_next_node, "one", **MODEL)
            job = pool.claim_job("box", member_id="member", trusted=True, backend=backend, wait_seconds=2)["job"]
            assert job["trust_tier"] == "AUTHORITATIVE" and job["allow_sorry"]
            result = compiler.verify(job["source"], job["expected_signature"], allow_sorry=True,
                                     allowed_imports=[module])
            assert result.ok and result.compiler_checked == (backend == "lean")
            pool.complete_job(job["job_id"], "box", job["lease_epoch"], asdict(result), member_id="member", trusted=True)
            claim = pending.result()
        assert claim["template"] == job["source"] and claim["lease_epoch"] == 1
        svc.save_checkpoint("mordellRoot", "one", release=True)
        with db.transaction() as conn:
            conn.execute("UPDATE verifier_workers SET last_heartbeat_at=0")
        with pytest.raises(ValueError, match=module):
            svc.claim_node("mordellRoot", "two", **MODEL)


@pytest.mark.parametrize("outcome", ["apply", "failure", "expired"])
def test_replan_reservation_across_connections(tmp_path, monkeypatch, outcome):
    path = tmp_path / "race.db"
    with closing(ProofMeshDB(path)) as db, closing(ProofMeshDB(path)) as peer_db:
        planner = ProofMeshService(db, Verifier("mock"))
        peer = ProofMeshService(peer_db, Verifier("mock"))
        planner.create_task(**task("tree", 2))
        started, finish = threading.Event(), threading.Event()
        verify = planner.verifier.verify

        def delay(*args, **kwargs):
            started.set()
            assert finish.wait(5)
            if outcome == "failure":
                raise TimeoutError("compiler timeout")
            return verify(*args, **kwargs)

        monkeypatch.setattr(planner.verifier, "verify", delay)
        with ThreadPoolExecutor(1) as clients:
            pending = clients.submit(planner.replan_node, "tree0", child_specs=[dict(node_id="fresh", statement="True")],
                                     glue_proof="by exact fresh")
            try:
                assert started.wait(5)
                with pytest.raises(ValueError, match="reserved"):
                    peer.claim_node("tree0", "one", **MODEL)
                assert peer.claim_next_node("two", **MODEL)["node_id"] == "tree1"
                with pytest.raises(ValueError, match="active lease"):
                    peer.replan_node("tree1")
                if outcome == "expired":
                    with peer_db.transaction() as conn:
                        conn.execute("UPDATE nodes SET lease_expires_at=0 WHERE node_id='tree0'")
                    assert peer.claim_node("tree0", "one", **MODEL)["lease_epoch"] == 1
            finally:
                finish.set()
            if outcome == "apply":
                assert pending.result()["nodes"][1]["status"] == "DECOMPOSED"
                assert peer.claim_next_node("one", **MODEL)["node_id"] == "fresh"
            elif outcome == "expired":
                with pytest.raises(ValueError, match="reservation expired"):
                    pending.result()
                assert peer.renew_lease("tree0", "one")
            else:
                with pytest.raises(TimeoutError):
                    pending.result()
                assert peer.claim_node("tree0", "one", **MODEL)["lease_epoch"] == 1
            assert bool(db.conn.execute("SELECT 1 FROM nodes WHERE node_id='fresh'").fetchone()) == (outcome == "apply")


def abandon_replan(dsn, schema):
    db = ProofMeshDB(dsn, schema=schema)
    svc = ProofMeshService(db, Verifier("mock"))
    svc.verifier.verify = lambda *args, **kwargs: os._exit(17)
    svc.replan_node("treeRoot", child_specs=[dict(node_id="never", statement="True")], glue_proof="by trivial")


def test_recover_after_planner_process_exit(tmp_path, monkeypatch):
    path = tmp_path / "crash.db"
    with closing(ProofMeshDB(path)) as db:
        peer = ProofMeshService(db, Verifier("mock"))
        peer.create_task(**task("tree"))
        process = multiprocessing.get_context("spawn").Process(target=abandon_replan, args=(db.dsn, db.schema))
        process.start()
        process.join(10)
        assert process.exitcode == 17
        root, = peer.get_task_overview("tree")["nodes"]
        assert root["status"] == "OPEN" and not peer.claim_next_node("p", **MODEL)["dispatched"]
        monkeypatch.setattr(time, "time", lambda: root["replan_expires_at"] + 1)
        assert peer.claim_next_node("p", **MODEL)["lease_epoch"] == 1


def test_real_mathlib_filter_recovers_after_import_repair(lean_project, tmp_path):
    project = os.getenv("PROOFMESH_LEAN_PROJECT")
    if not project:
        pytest.skip("requires a built Mathlib project")
    _, lake = lean_project
    with closing(ProofMeshDB(tmp_path / "filter.db")) as db:
        seed = ProofMeshService(db, Verifier("mock"))
        seed.create_task(**dict(task("filter"), frozen_statement="∀ (s : Finset Nat), {x ∈ s | x = 2}.card ≤ 1"))
        with db.transaction() as conn:
            conn.execute("UPDATE tasks SET backend='lean'")
        svc = ProofMeshService(db, Verifier("lean", project_dir=project, lean_bin=lake.parent))
        with pytest.raises(ValueError, match=r"\.lean:\d+:\d+"):
            svc.claim_node("filterRoot", "first", **MODEL)
        svc.replan_node("filterRoot", imports=["Mathlib"])
        claim = svc.claim_next_node("second", **MODEL)
        assert claim["imports"] == ["Mathlib"] and claim["lease_epoch"] == 1


def test_keep_hole_rechecks_environment_in_lease_transaction(tmp_path, monkeypatch):
    with closing(ProofMeshDB(tmp_path / "skeleton.db")) as db:
        svc = ProofMeshService(db, Verifier("mock"))
        svc.create_task(**dict(task("split"), frozen_statement="True ∧ True"))
        claim = svc.claim_node("splitRoot", "author", model_id="gpt-6-sol")
        args = dict(lease_epoch=claim["lease_epoch"], submission_id="split", keep_hole="part")
        skeleton = "by\n  have part : True := by sorry\n  exact ⟨part, part⟩"
        with monkeypatch.context() as patch:
            patch.setattr(svc.verifier, "template_environment_error", lambda conn, imports: "worker offline")
            with pytest.raises(ValueError, match="worker offline"):
                svc.submit_skeleton("splitRoot", "author", skeleton, **args)
        root, = svc.get_task_overview("split")["nodes"]
        assert root["status"] == "LEASED" and root["claimed_by"] == "author"
        kept = svc.submit_skeleton("splitRoot", "author", skeleton, **args)["kept_claim"]
        assert kept["lease_epoch"] == 1


def test_solvability_metadata_and_ready_only_filters(tmp_path):
    index_path = tmp_path / "signatures.json"
    index_path.write_text(json.dumps({
        "revision": "test-1",
        "modules": {"Mathlib": [{"name": "Mathlib.demo", "type": "Nat"}]},
    }), encoding="utf-8")
    with closing(ProofMeshDB(tmp_path / "readiness.db")) as db:
        svc = ProofMeshService(db, Verifier("mock"), import_signature_index=index_path)
        svc.create_task(**task("unready", imports=["Mathlib", "Audit.Parsing"]))
        svc.create_task(**task("ready"))

        catalogue = {item["task_id"]: item for item in svc.list_tasks()}
        unready = catalogue["unready"]["solvability"]
        assert not unready["ready"]
        assert unready["missing_signature_indexes"] == ["Audit.Parsing"]
        audit = next(module for module in unready["modules"] if module["name"] == "Audit.Parsing")
        assert audit == {"name": "Audit.Parsing", "mounted": True, "signature_index_ready": False}
        assert [item["task_id"] for item in svc.list_tasks(ready_only=True)] == ["ready"]
        assert svc.list_open_nodes("unready", ready_only=True) == []
        assert svc.get_dispatch_queue(model_id="gpt-5.4", ready_only=True)["queue"][0]["task_id"] == "ready"
        with pytest.raises(ValueError, match="signature index unavailable: Audit.Parsing"):
            svc.claim_node("unreadyRoot", "blocked", model_id="gpt-5.4", ready_only=True)

        svc.claim_node("unreadyRoot", "probe", model_id="gpt-5.4")
        svc.report_failure("unreadyRoot", "probe", "MISSING_MATHLIB_LEMMA", "search the unavailable module")
        node = svc.list_open_nodes("unready")[0]
        history = node["solvability"]["failure_history"]
        assert history["same_cause_failure_count"] == 1
        assert history["latest_failure_class"] == "MISSING_MATHLIB_LEMMA"
        assert history["known_missing_prerequisites"] == [
            {"failure_class": "MISSING_MATHLIB_LEMMA", "count": 1}]
        assert "MISSING_MATHLIB_LEMMA" in node["solvability_tags"]

        # Solvability is a ranking preference unless the caller explicitly requires it.
        assert svc.get_dispatch_queue(model_id="gpt-5.4")["queue"][0]["task_id"] == "ready"
        claim = svc.claim_next_node("filtered", model_id="gpt-5.4", ready_only=True)
        assert claim["task_id"] == "ready" and claim["solvability"]["ready"]


def test_offline_publication_with_shared_prelude(tmp_path):
    with closing(ProofMeshDB(tmp_path / "offline.db")) as db:
        svc = ProofMeshService(db, RemoteVerifier(db, "lean"))
        with pytest.raises(ValueError, match="No compatible online authoritative L1 verifier"):
            svc.create_task(**task("prelude", shared_prelude="def value : Nat := missingTerm"))
        assert svc.list_tasks() == []
        assert svc.create_task(**task("plain"))["dispatch_blocker"]


def test_real_lean_initial_split_import_scopes(lean_project, tmp_path):
    project, lake = lean_project
    module = "Std.Data.HashMap"
    statement = "∀ x : Std.HashMap Nat Nat, x = x"
    with closing(ProofMeshDB(tmp_path / "imports.db")) as db:
        svc = ProofMeshService(db, Verifier("lean", project_dir=project, lean_bin=lake.parent))
        child = dict(node_id="witness", statement=statement, imports=[module])
        args = dict(task("tree"), frozen_statement=statement, allowed_imports=[module], glue_proof="by exact witness")
        # Each published leaf must elaborate with its own imports.
        with pytest.raises(ValueError, match="frozen template sibling"):
            svc.create_task(**args, child_specs=[child, dict(node_id="sibling", statement=statement)])
        assert svc.list_tasks() == []
        svc.create_task(**args, child_specs=[child])
        assert svc.claim_node("witness", "peer", **MODEL)["imports"] == [module]
        assert svc.submit_proof("witness", "peer", "by intro x; rfl")["ok"]
        assert svc.get_merged_proof("tree")["status"] == "MERGED"


@pytest.mark.parametrize(("reopen", "expected_checks"), [(False, 5), (True, 2)])
def test_shared_prelude_replan_deadline(tmp_path, monkeypatch, reopen, expected_checks):
    with closing(ProofMeshDB(tmp_path / "deadline.db")) as db:
        verifier = Verifier("mock", l1_timeout=180)
        ProofMeshService(db, verifier).create_task(**task("tree", shared_prelude="def value := 1",
                                                          allowed_imports=["Init"]))
        svc = ProofMeshService(db, verifier)  # Fresh host, no cached checks.
        now = time.time()
        checks = 0
        monkeypatch.setattr(time, "time", lambda: now)
        original_check = verifier._check

        def slow_success(*args, **kwargs):
            nonlocal now, checks
            now += 130
            checks += 1
            return original_check(*args, **kwargs)

        monkeypatch.setattr(verifier, "_check", slow_success)
        if reopen:
            svc.replan_node("treeRoot")
        else:
            children = [dict(node_id="first", statement="True"), dict(node_id="second", statement="True", imports=["Init"])]
            svc.replan_node("treeRoot", child_specs=children, glue_proof="by exact first")
        assert checks == expected_checks
        assert svc.claim_next_node("peer", **MODEL)["lease_epoch"] == 1
