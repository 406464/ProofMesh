import json
import secrets
import subprocess
from types import SimpleNamespace

import pytest

from proofmesh import goldbach_gateway as gw
from proofmesh.service import record
from proofmesh.verifier import VerifyResult
from suite_helpers import mock_service
from test_v02_ops import team_server
from test_v20a_multi_planner_dispatch import roster
from test_v23_invites_and_hot_tokens import request


GAP = dict(id="L-demo-even", module="Conjectures.Demo.Even", file="lean/Conjectures/Demo/Even.lean",
           imports=[], statement="True")


def git(repo, *args):
    return subprocess.check_output(["git", *args], cwd=repo, text=True).strip()


def test_admin_policy_and_permissions(tmp_path):
    keys, tokens = roster(lead="admin", planner="planner", peer="prover")
    path = tmp_path / "settings"
    with mock_service(tmp_path / "test.db") as svc, team_server(svc, tokens, admin_settings_file=path) as base:
        for member in ("planner", "peer"):
            assert request(base, gw.API, token=keys[member])[0] == 403
            assert request(base, gw.API + "/report", {"jobs": []}, keys[member])[0] == 403
        key = keys["lead"]
        assert request(base, gw.API, token=key)[1]["mode"] == "disabled"
        for field, old, new in (("goldbach_account", "", "ProofTeam"),
                                ("goldbach_claim_mode", "disabled", "on_progress")):
            assert request(base, "/api/admin/settings", dict(key=field, value=new, expected=old), key)[0] == 200
        assert json.loads(path.read_text()) == dict(goldbach_account="ProofTeam", goldbach_claim_mode="on_progress")
        assert request(base, "/api/admin/settings", dict(key="goldbach_account", value="../bad", expected="ProofTeam"), key)[0] == 400
        svc.create_task(**gw.contract(GAP))
        assert request(base, gw.API, token=key)[1]["candidates"] == []
        with svc.db.transaction() as conn:
            conn.execute("UPDATE nodes SET status='VERIFIED'")
            conn.execute("UPDATE tasks SET status='PREFLIGHT_PASSED',merged_source='mock'")
        assert request(base, gw.API + "/" + GAP["id"], token=key)[1]["source"] is None
        assert request(base, gw.API, token=key)[1]["candidates"] == []
        assert request(base, gw.API + "/report", {"jobs": []}, key)[0] == 200
        assert request(base, "/api/admin/overview", token=key)[1]["gateway"]["jobs"] == []


@pytest.mark.parametrize(("mode", "interruption"), [("before_submit", "after"), ("on_progress", "after"),
                                                 ("before_submit", "partial"), ("before_submit", "replanned")])
def test_sync_claim_commit_submit_and_restart(tmp_path, monkeypatch, mode, interruption):
    repo, state = tmp_path / "official", tmp_path / "state"
    repo.mkdir()
    state.mkdir(mode=0o700)
    git(repo, "init", "-q", "-b", "main")
    git(repo, "config", "user.name", "Test")
    git(repo, "config", "user.email", "test@example.invalid")
    (repo / "research").mkdir()
    (repo / "research/gaps.json").write_text(json.dumps({"gaps": [GAP]}))
    (repo / "research/problems.json").write_text("{}")
    git(repo, "add", "research")
    git(repo, "commit", "-qm", "fixture")
    # Redirect only the official clone URL to the synthetic repository for this test.
    monkeypatch.setenv("GIT_CONFIG_COUNT", "1")
    monkeypatch.setenv("GIT_CONFIG_KEY_0", "url." + repo.as_uri() + ".insteadOf")
    monkeypatch.setenv("GIT_CONFIG_VALUE_0", gw.UPSTREAM)
    calls = []
    submitted = False
    replanned = False

    def official(checkout, argv, env=None):
        nonlocal submitted, replanned
        cmd = argv[0]
        if argv == ["submit", "--help"]:
            if interruption == "replanned" and not replanned:
                with svc.db.transaction() as conn:
                    conn.execute("UPDATE tasks SET status='ACTIVE',merged_source=NULL")
                replanned = True
            return "--harness {codex,other,unknown}"
        calls.append(cmd)
        if cmd == "catalogue-status":
            return json.dumps({"catalogue_revision": git(repo, "rev-parse", "HEAD"),
                               "gaps": [dict(id=GAP["id"], proved=False, statement_sha256="revision")]})
        lease = checkout / ".git/goldbach-lease.json"
        if cmd == "claim":
            assert git(checkout, "status", "--porcelain") == ""
            git(checkout, "switch", "-qc", "fixture")
            gw.save(lease, dict(gap=GAP, handle="Team", branch="fixture"))
        elif cmd == "submit":
            assert "--no-kproof" in argv
            assert git(checkout, "diff", "--name-only", "main..HEAD") == GAP["file"]
            assert git(checkout, "status", "--porcelain") == ""
            if interruption == "partial" and calls.count("submit") == 1:
                gw.save(lease, {**gw.read(lease), "requested": {"uploaded": True, "submission_id": "older", "head": "previous"}})
                raise gw.GatewayError("interrupted before upload")
            gw.save(lease, {**gw.read(lease), "requested": dict(uploaded=True, head=git(checkout, "rev-parse", "HEAD"),
                                                                submission_id="receipt")})
            submitted = True
            if interruption in ("after", "replanned"):
                raise gw.GatewayError("simulated interruption after upload")
        else:
            assert cmd == "status"
            if not submitted:
                return json.dumps(dict(gap=GAP["id"], kind="prove", handle="Team", state="submitted", submission_id="receipt"))
            return json.dumps(dict(gap=GAP["id"], kind="prove", handle="Team", state="accepted", submission_id="receipt", published_sha="a"*40))

    monkeypatch.setattr(gw, "official", official)
    monkeypatch.setattr(gw, "account_env", lambda *a: {})
    token = secrets.token_urlsafe()
    with mock_service(tmp_path / "host.db") as svc, team_server(svc, token=token) as base:
        args = SimpleNamespace(url=base, token=token, state=state, repo=repo)
        assert gw.sync(args) == gw.sync(args) == 0
        assert len(svc.list_tasks()) == 1
        gateway = gw.Gateway(args)
        def setting(key, old, new):
            assert request(base, "/api/admin/settings", dict(key=key, value=new, expected=old), token)[0] == 200
        setting("goldbach_account", "", "Team")
        setting("goldbach_claim_mode", "disabled", mode)
        with svc.db.transaction() as conn:
            conn.execute("UPDATE tasks SET backend='lean'")
            conn.execute("UPDATE nodes SET status='LEASED'")
        gateway.cycle()
        assert "claim" not in calls
        with svc.db.transaction() as conn:
            conn.execute("UPDATE nodes SET status='DECOMPOSED'")
            root = conn.execute("SELECT node_id FROM nodes").fetchone()[0]
            record(conn, root, 0, VerifyResult(True, True, [], "", "", 1, 1, "lean", True, ""))
        gateway.cycle()
        assert calls.count("claim") == int(mode == "on_progress")
        if mode == "on_progress":
            setting("goldbach_account", "Team", "Other")
        with svc.db.transaction() as conn:
            conn.execute("UPDATE tasks SET status='PREFLIGHT_PASSED',merge_version=1,merged_source='fixture'")
            record(conn, root, 0, VerifyResult(True, True, [], "", "", 1, 1, "docker", True, ""), tier="L2")
        if mode == "on_progress":
            gateway.cycle()
            assert "submit" not in calls
            setting("goldbach_account", "Other", "Team")
        gateway.cycle()
        if interruption == "replanned":
            assert calls.count("submit") == 0
            with svc.db.transaction() as conn:
                conn.execute("UPDATE tasks SET status='PREFLIGHT_PASSED',merge_version=2,merged_source='revised'")
            gateway.cycle()
        assert calls.count("submit") == 1 and gateway.jobs[GAP["id"]]["state"] == "submitting"
        restarted = gw.Gateway(args)
        restarted.cycle()
        restarted.cycle()
        assert calls.count("submit") == (2 if interruption == "partial" else 1)
        assert calls.count("claim") == 1
        report = request(base, "/api/admin/overview", token=token)[1]["gateway"]["jobs"][0]
        assert report["state"] == "accepted" and report["version"] == (2 if replanned else 1) and report["published_sha"] == "a"*40


def test_official_license_comment_is_preserved_in_merged_prelude():
    comment = "/- Copyright (c) the author. Apache-2.0. -/"
    payload = gw.contract({**GAP, "statement": "(\n" + comment + "\nTrue\n)"})
    assert payload["shared_prelude"] == comment
    assert payload["frozen_statement"] == "(\n\nTrue\n)"
    with pytest.raises(ValueError):
        gw.contract({**GAP, "statement": "True /- unclosed"})

def test_gateway_pins_configured_gh_identity(monkeypatch, tmp_path):
    monkeypatch.delenv("GH_TOKEN", raising=False)
    monkeypatch.delenv("GITHUB_TOKEN", raising=False)
    monkeypatch.setenv("GH_HOST", "example.invalid")
    credential = secrets.token_urlsafe()
    calls = []

    def gh(repo, args, env):
        calls.append(args[1])
        if args[1] == "auth":
            assert args[-2:] == ["--user", "Team"]
            return credential
        assert env["GH_TOKEN"] == credential and env["GH_HOST"] == "github.com"
        return "team"

    monkeypatch.setattr(gw, "command", gh)
    assert gw.account_env(tmp_path, "Team")["GH_TOKEN"] == credential
    assert calls == ["auth", "api"]


def test_stale_local_lease_does_not_block_other_work(tmp_path, monkeypatch):
    first, second, third = ("L-demo-" + n for n in ("one", "two", "three"))
    gw.save(tmp_path / "catalogue.json", {i: {"inactive": False} for i in (first, second, third)})
    jobs = {first: dict(state="claimed", account="Team", updated=0, version=0, published_sha="", submission_id="")}
    gw.save(tmp_path / "jobs.json", jobs)
    gateway = gw.Gateway(SimpleNamespace(state=tmp_path))
    monkeypatch.setattr(gateway, "policy", lambda: dict(mode="on_progress", account="Team", candidates=[first, second, third]))
    monkeypatch.setattr(gw, "request_json", lambda *args: None)
    attempted = []

    def step(i):
        attempted.append(i)
        if i == second:
            gateway.record(i, **{**jobs[first], "state": "claiming"})
            raise gw.DeskBusy("fleet limit")

    monkeypatch.setattr(gateway, "step", step)
    gateway.cycle()
    assert attempted == [first, second]
    gateway.cycle()
    assert attempted == [first, second, first]

@pytest.mark.parametrize("remote", ["expired", "released"])
def test_desk_closes_a_lease_even_after_task_leaves_catalogue(tmp_path, monkeypatch, remote):
    ident = GAP["id"]
    gw.save(tmp_path / "catalogue.json", {})
    gw.save(tmp_path / "jobs.json", {ident: dict(state="claimed", account="Team", updated=0, version=0,
                                                 published_sha="", submission_id="")})
    gateway = gw.Gateway(SimpleNamespace(state=tmp_path, repo=tmp_path, token=secrets.token_urlsafe()))
    def official(repo, argv, env):
        assert argv == ["status", "--json"]
        return json.dumps(dict(gap=ident, kind="prove", handle="Team", state=remote))
    monkeypatch.setattr(gw, "account_env", lambda *a: {})
    monkeypatch.setattr(gw, "official", official)
    gateway.step(ident)
    assert gw.read(tmp_path / "jobs.json")[ident]["state"] == remote
