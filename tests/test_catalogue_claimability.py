from suite_helpers import mock_service
from test_v20a_multi_planner_dispatch import task
from proofmesh.service import authenticated_as

GAP = "L-goldbach-cut-aaaa1111bbbb2222cccc3333"


def test_catalogue_paused_nodes_are_listed_but_flagged_and_claim_error_is_specific(tmp_path):
    with mock_service(tmp_path / "paused.db") as service, authenticated_as("admin", "host"):
        args = task("cutx", catalogue_paused=True)
        args.update(task_id=GAP, root_node_id="rootcutx")
        service.create_task(**args)
        row, = [t for t in service.list_tasks() if t["task_id"] == GAP]
        assert row["catalogue_paused"] is True and row["open_nodes"] == 0
        nodes = service.list_open_nodes(GAP)
        assert [n["node_id"] for n in nodes] == ["rootcutx"]
        assert nodes[0]["claimable"] is False
        assert nodes[0]["claim_block"] == "catalogue_paused"
        with authenticated_as("prover", "alice"):
            try:
                service.claim_node("rootcutx", "alice", model_id="gpt-5.4")
                raise AssertionError("claim must be refused")
            except ValueError as exc:
                assert "catalogue-paused" in str(exc)


def test_active_task_nodes_are_claimable_true(tmp_path):
    with mock_service(tmp_path / "live.db") as service:
        service.create_task(**task("livey"))
        nodes = service.list_open_nodes("livey")
        assert nodes and nodes[0]["claimable"] is True
        assert "claim_block" not in nodes[0]
