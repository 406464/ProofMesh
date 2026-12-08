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
        assert nodes[0]["claim_block"] == "catalogue_paused"
        assert "claimable" not in nodes[0]
        with authenticated_as("prover", "alice"):
            try:
                service.claim_node("rootcutx", "alice", model_id="gpt-5.4")
                raise AssertionError("claim must be refused")
            except ValueError as exc:
                assert "catalogue-paused" in str(exc)


def test_active_task_nodes_carry_no_claim_block(tmp_path):
    with mock_service(tmp_path / "live.db") as service:
        service.create_task(**task("livey"))
        nodes = service.list_open_nodes("livey")
        assert nodes
        assert "claim_block" not in nodes[0]
        assert "node_claim_block" not in nodes[0]
        assert "claimable" not in nodes[0]


def test_dispatch_disabled_does_not_block_a_manual_claim(tmp_path):
    """dispatch_enabled gates automatic dispatch and the task counters, not manual claims."""
    with mock_service(tmp_path / "disabled.db") as service:
        service.create_task(**task("disabledx", dispatch_enabled=False))
        nodes = service.list_open_nodes("disabledx")
        assert nodes
        assert "claim_block" not in nodes[0]
        assert "node_claim_block" not in nodes[0]
        with authenticated_as("prover", "alice"):
            claimed = service.claim_node(nodes[0]["node_id"], "alice", model_id="gpt-5.4")
        assert claimed["node_id"] == nodes[0]["node_id"]


def test_node_dispatch_pause_is_reported_per_row_and_claim_refuses(tmp_path):
    with mock_service(tmp_path / "nodepause.db") as service:
        service.create_task(**task("pausedx"))
        node_id = service.list_open_nodes("pausedx")[0]["node_id"]
        service.set_node_dispatch([node_id], paused=True, reason="planner review")
        nodes = service.list_open_nodes("pausedx")
        assert [n["node_id"] for n in nodes] == [node_id]
        assert nodes[0]["node_claim_block"] == "node_dispatch_paused"
        assert "claim_block" not in nodes[0]
        with authenticated_as("prover", "alice"):
            try:
                service.claim_node(node_id, "alice", model_id="gpt-5.4")
                raise AssertionError("claim must be refused")
            except ValueError as exc:
                assert "node dispatch paused: planner review" in str(exc)
