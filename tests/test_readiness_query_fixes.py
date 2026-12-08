import json
import types

from suite_helpers import mock_service
from test_v20a_multi_planner_dispatch import task
from proofmesh.service import authenticated_as


def test_ready_queries_exclude_paused_and_non_dispatchable_open_leaves(tmp_path):
    with mock_service(tmp_path / "readiness.db") as service:
        service.create_task(**task("paused"))
        with service.db.transaction() as conn:
            conn.execute("UPDATE nodes SET dispatch_paused=1 WHERE node_id='pausedRoot'")

        catalogue, = service.list_tasks()
        assert catalogue["open_nodes"] == 0
        assert catalogue["solvability"]["open_nodes"] == 0
        assert catalogue["solvability"]["ready_open_nodes"] == 0
        assert not catalogue["solvability"]["ready"]
        assert service.list_tasks(ready_only=True) == []
        assert service.list_open_nodes("paused", ready_only=True) == []
        assert service.get_task_summary("paused")["counts"]["OPEN"] == 0
        root, = service.get_task_overview("paused")["nodes"]
        assert not root["solvability"]["ready"]
        assert "node is not dispatchable" in root["solvability"]["blockers"]


def test_managed_only_filters_tasks_before_solvability_work(tmp_path, monkeypatch):
    with mock_service(tmp_path / "managed.db") as service:
        service.create_task(**task("owned", owner_planner="alice"))
        service.create_task(**task("other", owner_planner="carol"))
        original = service._solvability_snapshot
        seen = []

        def counted(this, conn, task_id, nodes, pins_json, *args, **kwargs):
            seen.append(task_id)
            return original(conn, task_id, nodes, pins_json, *args, **kwargs)

        monkeypatch.setattr(service, "_solvability_snapshot", types.MethodType(counted, service))
        with authenticated_as("planner", "alice"):
            managed = service.list_tasks(managed_only=True)
            ready = service.list_tasks(managed_only=True, ready_only=True)
        assert [item["task_id"] for item in managed] == ["owned"]
        assert [item["task_id"] for item in ready] == ["owned"]
        assert seen == ["owned", "owned"]


def test_public_snapshot_omits_failure_history_and_diagnostics(tmp_path):
    with mock_service(tmp_path / "public.db") as service:
        service.create_task(**task("public"))
        service.claim_node("publicRoot", "peer", model_id="gpt-5.4")
        service.report_failure("publicRoot", "peer", "MISSING_MATHLIB_LEMMA", "private route detail",
                               missing_prerequisite="Audit.Private.Lemma")

        public = service.get_cluster_live(public=True)["tasks_summary"][0]["solvability"]
        assert "failure_history" not in public
        assert "blockers" not in public
        assert "MISSING_MATHLIB_LEMMA" not in json.dumps(public)

        private = service.get_cluster_live()["tasks_summary"][0]["solvability"]
        assert private["failure_history"]["latest_failure_class"] == "MISSING_MATHLIB_LEMMA"
