"""Research grants bind to existing participants and expire for every caller."""

from types import SimpleNamespace

import pytest

from proofmesh import exploration
from proofmesh.service import authenticated_as
from suite_helpers import mock_service
from test_exploration import claim, orders, setup_task
from test_mcp_and_merger import rpc
from test_v02_ops import team_server
from test_v03_planner_and_flex import call, success
from test_v20a_multi_planner_dispatch import roster
from test_v23_invites_and_hot_tokens import request


def test_formal_grantee_registration(tmp_path):
    keys, tokens = roster(lead="planner", admin="admin", alice="prover", check="trusted_verifier")
    with mock_service(tmp_path / "board.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        invite = svc.create_invite(max_uses=3)
        revoked = svc.redeem_invite(invite["code"], "retired")
        svc.revoke_member_token(revoked["token_id"])
        svc.redeem_invite(invite["code"], "draft", roles=["verifier"])
        for member in ("future", "retired", "draft", "check"):
            with pytest.raises(ValueError, match="registered participant"):
                orders(svc, ["Formal"], assigned_to=member, operations=["guide"])
        (open_order,) = orders(svc, ["Open"])
        with svc.db.transaction(write=False) as conn:
            assert conn.execute("SELECT COUNT(*) FROM explorations").fetchone()[0] == 1
        worker = svc.redeem_invite(invite["code"], "future")
        success(base, worker["token"], "claim_exploration", work_id=open_order, agent_id="future:agent")
        for member in ("lead", "admin", "alice", "future"):
            (wid,) = orders(svc, ["Formal " + member], assigned_to=member, operations=["guide"])
            success(base, worker["token"] if member == "future" else keys[member],
                    "claim_exploration", work_id=wid, agent_id=member + ":formal")


def test_formal_grant_without_registry_and_reused_static_name(tmp_path, monkeypatch):
    monkeypatch.delenv("PROOFMESH_TOKENS", raising=False)
    monkeypatch.delenv("PROOFMESH_TOKENS_FILE", raising=False)
    with mock_service(tmp_path / "board.db") as svc:
        setup_task(svc)
        with pytest.raises(ValueError, match="registered participant"):
            orders(svc, ["Formal"], assigned_to="alice", allow_apply=True)
        _, members = roster(lead="planner", alice="prover")
        with team_server(svc, members):
            (wid,) = orders(svc, ["Formal"], assigned_to="alice", allow_apply=True)
        _, members = roster(lead="planner")
        with team_server(svc, members):
            svc.redeem_invite(svc.create_invite()["code"], "alice")
            with pytest.raises(ValueError, match="registered participant"):
                claim(svc, "alice", wid)


def test_static_parent_downgrade_invalidates_scoped_token(tmp_path):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "board.db") as svc:
        with team_server(svc, tokens) as base:
            setup_task(svc)
            (wid,) = orders(svc, ["Collect evidence"])
            lease = success(base, keys["alice"], "claim_exploration", work_id=wid, agent_id="alice:agent")
        tokens[keys["alice"]]["role"] = "draft_verifier"
        with team_server(svc, tokens) as base:
            assert request(base, "/mcp", rpc("tools/list"), lease["delegation_token"])[0] == 401


@pytest.mark.parametrize("takeover", [False, True])
def test_local_handoff_deadline_survives_renewal_disable_and_takeover(tmp_path, monkeypatch, takeover):
    with mock_service(tmp_path / "board.db") as svc:
        setup_task(svc)
        first, second = orders(svc, ["A", "B"])
        now = 1_000.0
        monkeypatch.setattr(exploration, "time", SimpleNamespace(time=lambda: now))
        svc.db.lease_ttl = 60
        for wid in (first, second):
            assert claim(svc, "alice", wid)["delegation_token"] is None
        now += 50
        with authenticated_as("prover", "alice"):
            for wid in (first, second):
                deadline = svc.renew_exploration(wid, "alice:agent", 1)["expires_at"]
        if takeover:
            now = deadline + 1
            for wid in (first, second):
                assert claim(svc, "bob", wid)["epoch"] == 2
        else:
            with authenticated_as("admin", "admin"):
                svc.update_task_policy("toy", exploration_enabled=False)
            deadline = now
        with authenticated_as("prover", "alice"):
            now = deadline + exploration.HANDOFF_GRACE_SECONDS - 1
            svc.publish_exploration(first, "alice:agent", 1, "last update", category="handoff")
            now += 1
            with pytest.raises(PermissionError, match="window expired"):
                svc.publish_exploration(second, "alice:agent", 1, "late update", category="handoff")


def test_authenticated_parent_and_child_share_final_handoff_deadline(tmp_path, monkeypatch):
    keys, tokens = roster(lead="planner", alice="prover")
    with mock_service(tmp_path / "board.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        (wid,) = orders(svc, ["Open"])
        lease = success(base, keys["alice"], "claim_exploration", work_id=wid, agent_id="alice:agent")
        args = dict(work_id=wid, agent_id="alice:agent", epoch=1, content="late update", category="handoff")
        now = lease["expires_at"] + exploration.HANDOFF_GRACE_SECONDS
        monkeypatch.setattr(exploration, "time", SimpleNamespace(time=lambda: now))
        assert "error" in call(base, keys["alice"], "publish_exploration", **args)
        assert request(base, "/mcp", rpc("tools/list"), lease["delegation_token"])[0] == 401


def test_revocation_ends_handoff_even_for_same_named_local_operator(tmp_path):
    _, tokens = roster(lead="planner")
    with mock_service(tmp_path / "board.db") as svc, team_server(svc, tokens) as base:
        setup_task(svc)
        (wid,) = orders(svc, ["Open"])
        worker = svc.redeem_invite(svc.create_invite()["code"], "worker")
        lease = success(base, worker["token"], "claim_exploration", work_id=wid, agent_id="worker:agent")
        svc.revoke_member_token(worker["token_id"])
        assert request(base, "/mcp", rpc("tools/list"), lease["delegation_token"])[0] == 401
        with authenticated_as("prover", "worker"), pytest.raises(PermissionError, match="window expired"):
            svc.publish_exploration(wid, "worker:agent", 1, "late update", category="handoff")
