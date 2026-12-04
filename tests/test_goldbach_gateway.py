import io
import json
import secrets
import subprocess
from types import SimpleNamespace

import pytest

from proofmesh import goldbach_gateway as gw
from proofmesh.goldbach_host import gateway_report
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


def test_failed_preflight_accepts_only_a_current_ready_certificate(tmp_path, monkeypatch):
    token = secrets.token_urlsafe()
    ident = GAP["id"]
    with mock_service(tmp_path / "host.db") as svc, team_server(svc, token=token) as base:
        svc.create_task(**gw.contract(GAP))
        source = "theorem demo : True := by trivial"
        with svc.db.transaction() as conn:
            conn.execute("UPDATE tasks SET backend='lean',status='MERGED',merge_version=2,merged_source=?", (source,))
            conn.execute("""INSERT INTO certificate_jobs(task_id,merge_version,source_sha256,baseline_id,baseline_json,created_at)
                            VALUES(?,2,'fixture','fixture','{}',0)""", (ident,))
        monkeypatch.setattr(svc.verifier, "preflight", lambda *a, **kw:
                            VerifyResult(False, False, [], "worker unavailable", "", 0, None, "docker", False))
        assert not svc.run_preflight(ident)["ok"]

        def snapshot():
            code, task = request(base, gw.API + "/" + ident, token=token)
            assert code == 200 and task["status"] == "PREFLIGHT_FAILED"
            return task["source"]

        assert snapshot() is None
        with svc.db.transaction() as conn:
            conn.execute("UPDATE certificate_jobs SET status='READY'")
        assert snapshot() == source
        with svc.db.transaction() as conn:
            conn.execute("UPDATE tasks SET merge_version=3")
        assert snapshot() is None


@pytest.fixture
def official_repo(tmp_path, monkeypatch):
    repo = tmp_path / "official"
    repo.mkdir()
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
    return repo


@pytest.mark.parametrize(("mode", "interruption"), [("before_submit", "after"), ("on_progress", "after"),
                                                 ("before_submit", "partial"), ("before_submit", "replanned")])
def test_sync_claim_commit_submit_and_restart(tmp_path, monkeypatch, official_repo, mode, interruption):
    repo, state = official_repo, tmp_path / "state"
    state.mkdir(mode=0o700)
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


@pytest.fixture
def desk(tmp_path, monkeypatch, official_repo):
    ident = GAP["id"]
    args = SimpleNamespace(state=tmp_path, repo=official_repo, token=secrets.token_urlsafe())
    gw.save(tmp_path / "catalogue.json", {ident: dict(gap=GAP, root="root", problem="goldbach", inactive=False)})
    task = dict(**gw.contract(GAP), account="First", mode="on_progress", root="root", catalogue_paused=False,
                source=None, progress=True, backend="lean", merge_version=0)
    remote = dict(gap=ident, kind="prove", handle="First", state="working")
    claims, uploads, reports = [], [], []

    def host(args, endpoint, payload=None):
        if endpoint == gw.API:
            return dict(account=task["account"], mode=task["mode"], candidates=[ident])
        if endpoint == gw.API + "/" + ident:
            return task.copy()
        if endpoint.endswith("/credits"):
            return dict(primary_model="model", primary_harness="other")
        assert endpoint == gw.API + "/report"
        reports.append(gateway_report(payload)["jobs"][0])

    def official(repo, argv, env):
        lease = repo / ".git/goldbach-lease.json"
        if argv[0] == "claim":
            claims.append((repo, env["login"]))
            if remote["state"] == "busy":
                raise gw.DeskBusy("handle_already_active")
            assert not lease.exists()
            git(repo, "switch", "-qc", "proof")
            gw.save(lease, dict(handle=env["login"], branch="proof", gap=GAP))
            remote.update(handle=env["login"], state="working")
        elif argv == ["status", "--json"]:
            assert env["login"] == gw.read(lease)["handle"]
            return json.dumps(remote)
        elif argv == ["submit", "--help"]:
            return "--harness {other}"
        else:
            assert argv[0] == "submit"
            proof = (repo / GAP["file"]).read_text()
            uploads.append(proof)
            if proof == "B":
                raise gw.GatewayError("interrupted before registration")
            receipt = dict(submission_id=proof, head=git(repo, "rev-parse", "HEAD"), uploaded=True)
            gw.save(lease, {**gw.read(lease), "requested": receipt})
            remote.update(state="submitted", submission_id=proof)

    monkeypatch.setattr(gw, "request_json", host)
    monkeypatch.setattr(gw, "account_env", lambda repo, account: {"login": account})
    monkeypatch.setattr(gw, "official", official)

    def cycle():
        gateway = gw.Gateway(args)  # Load only what survived the previous cycle.
        gateway.cycle()
        return gateway.jobs[ident]

    return SimpleNamespace(task=task, remote=remote, claims=claims, uploads=uploads, reports=reports, cycle=cycle)


def test_expired_early_claim_restarts_in_a_clean_checkout(desk, monkeypatch):
    now = gw.time.time()
    monkeypatch.setattr(gw.time, "time", lambda: now)
    assert desk.cycle()["state"] == "claimed"
    desk.remote["state"] = "expired"
    now += 301
    assert desk.cycle()["state"] == "expired"
    desk.task.update(account="Second", mode="before_submit")
    assert desk.cycle()["state"] == "expired"
    desk.task.update(source="A", merge_version=1)
    assert desk.cycle()["state"] == "submitted"
    (old_repo, first), (new_repo, second) = desk.claims
    assert old_repo != new_repo and (first, second) == ("First", "Second")
    desk.remote["state"] = "accepted"
    assert desk.cycle()["state"] == "accepted"
    assert desk.uploads == ["A"]


@pytest.mark.parametrize("binding", [None, "goldbach-lease.json", "goldbach-claim-pending.json"])
def test_account_switch_after_quota_refusal(desk, binding):
    desk.remote["state"] = "busy"
    job = desk.cycle()
    assert job["state"] == "claiming" and job["retry_after"] > gw.time.time()
    repo, _ = desk.claims[0]
    if binding:
        gw.save(repo / ".git" / binding, {"handle": "First"})
    desk.task["account"] = "Second"
    desk.remote["state"] = "working"
    job = desk.cycle()
    if binding:
        assert job["account"] == "First" and len(desk.claims) == 1
    else:
        assert job["state"] == "claimed" and desk.claims == [(repo, "First"), (repo, "Second")]
        assert job["retry_after"] == 0


@pytest.mark.parametrize("lease_state", ["working", "expired"])
def test_restart_after_official_claim_is_saved_and_account_changes(desk, monkeypatch, lease_state):
    now = gw.time.time()
    monkeypatch.setattr(gw.time, "time", lambda: now)
    record_job = gw.Gateway.record

    def interrupt_before_claimed(gateway, ident, **fields):
        if fields.get("state") == "claimed":
            raise SystemExit("simulated process exit")
        record_job(gateway, ident, **fields)

    with monkeypatch.context() as patch:
        patch.setattr(gw.Gateway, "record", interrupt_before_claimed)
        with pytest.raises(SystemExit, match="simulated process exit"):
            desk.cycle()
    old_repo, original_account = desk.claims[0]
    assert gw.read(old_repo.parent / "jobs.json")[GAP["id"]]["state"] == "claiming"
    assert (old_repo / ".git/goldbach-lease.json").is_file()
    desk.task.update(account="Second", source="A", merge_version=1)
    desk.remote["state"] = lease_state
    if lease_state == "working":
        job = desk.cycle()
        assert (job["state"], job["account"]) == ("claimed", original_account)
        now += 301
        desk.remote["state"] = "expired"
    assert desk.cycle()["state"] == "expired"
    assert len(desk.claims) == 1 and not desk.uploads
    assert desk.cycle()["state"] == "submitted"
    assert len(desk.claims) == 2 and desk.claims[1][0] != old_repo
    assert desk.claims[1][1] == "Second" and desk.uploads == ["A"]


@pytest.mark.parametrize("registered", [False, True])
def test_new_verified_revision_after_interrupted_resubmission(desk, registered):
    desk.task.update(source="A", merge_version=1)
    assert desk.cycle()["state"] == "submitted"
    desk.remote.update(state="rejected")
    assert desk.cycle()["state"] == "rejected"
    desk.task.update(source="B", merge_version=2)
    job = desk.cycle()
    assert job["state"] == "submitting" and job["previous_id"] == "A"
    desk.task.update(source="C", merge_version=3)
    if registered:
        repo, _ = desk.claims[0]
        lease = repo / ".git/goldbach-lease.json"
        gw.save(lease, {**gw.read(lease), "requested": dict(head=job["head"], submission_id="B", uploaded=False)})
        assert desk.cycle()["state"] == "submitting"  # Desk status still shows A.
        desk.remote.update(state="submitted", submission_id="B")
        for _ in range(4):
            assert desk.cycle()["state"] == "submitting"
        assert desk.uploads == ["A", "B"]
        desk.remote.update(state="rejected")
        assert desk.cycle()["state"] == "rejected"
    assert desk.cycle()["state"] == "submitted"
    desk.remote.update(state="accepted")
    job = desk.cycle()
    assert (job["state"], job["version"], job["submission_id"]) == ("accepted", 3, "C")
    assert desk.uploads == ["A", "B", "C"]


def test_status_timeouts_after_upload_keep_polling(desk, monkeypatch):
    desk.task.update(source="A", merge_version=1)
    record_job = gw.Gateway.record

    def interrupt(gateway, ident, **fields):
        if fields.get("state") == "submitted":
            raise SystemExit
        record_job(gateway, ident, **fields)

    with monkeypatch.context() as patch:
        patch.setattr(gw.Gateway, "record", interrupt)
        with pytest.raises(SystemExit):
            desk.cycle()

    def timeout(repo, argv, env):
        assert argv == ["status", "--json"]
        raise gw.GatewayError("official status failed")

    with monkeypatch.context() as patch:
        patch.setattr(gw, "official", timeout)
        for _ in range(4):
            job = desk.cycle()
            assert job["state"] == "submitting" and job["failures"] == 0
    desk.remote.update(state="accepted")
    assert desk.cycle()["state"] == "accepted"
    assert desk.uploads == ["A"]


@pytest.mark.parametrize("interrupted", [False, True])
def test_rejected_receipt_keeps_its_version_when_a_revision_is_skipped(desk, interrupted):
    desk.task.update(source="A", merge_version=1)
    desk.cycle()
    desk.remote.update(state="rejected")
    assert desk.cycle()["state"] == "rejected"
    if interrupted:
        desk.task.update(source="B", merge_version=2)
        assert desk.cycle()["state"] == "submitting"
        assert desk.reports[-1]["submission_id"] == ""
    desk.task.update(source="A", merge_version=3)
    skipped = desk.cycle()
    assert skipped["skipped_version"] == 3
    assert (desk.reports[-1]["version"], desk.reports[-1]["submission_id"]) == (1, "A")
    assert "3" in desk.reports[-1]["diagnostic"]
    assert desk.cycle()["updated"] == skipped["updated"]
    desk.task.update(source="C", merge_version=4)
    assert desk.cycle()["state"] == "submitted"
    assert (desk.reports[-1]["version"], desk.reports[-1]["submission_id"]) == (4, "C")
    assert desk.reports[-1]["diagnostic"] == ""


def test_repeated_upload_failures_still_block_the_pending_version(desk):
    desk.task.update(source="A", merge_version=1)
    desk.cycle()
    desk.remote.update(state="rejected")
    desk.cycle()
    desk.task.update(source="B", merge_version=2)
    for attempt in range(1, 4):
        job = desk.cycle()
        assert job["failures"] == attempt
    assert job["state"] == "blocked" and desk.uploads == ["A", "B", "B", "B"]
    assert (desk.reports[-1]["version"], desk.reports[-1]["submission_id"]) == (2, "")


def test_legacy_skipped_receipt_does_not_guess_an_unknown_version(desk):
    desk.task.update(source="A", merge_version=1)
    desk.cycle()
    desk.remote.update(state="rejected")
    job = desk.cycle()
    journal = desk.claims[0][0].parent / "jobs.json"
    job.pop("skipped_version")
    job.update(version=5, diagnostic="证明与主站已拒绝的提交相同")
    gw.save(journal, {GAP["id"]: job})
    desk.task.update(merge_version=5)
    restored = desk.cycle()
    assert restored["skipped_version"] == 5
    assert (desk.reports[-1]["version"], desk.reports[-1]["submission_id"]) == (0, "A")
    assert desk.uploads == ["A"]


@pytest.mark.parametrize("paused_at", [None, "before_review", "during_review", "import_in_review"])
def test_catalogue_reopens_dispatch_without_overriding_local_policy(tmp_path, monkeypatch, official_repo, paused_at):
    keys, tokens = roster(lead="admin", planner="planner")
    ident = GAP["id"]
    policy = "/api/tasks/" + ident + "/policy"
    state = tmp_path / "gateway"
    state.mkdir()

    def official(repo, argv):
        assert argv == ["catalogue-status", "--problem", "goldbach"]
        return json.dumps({"catalogue_revision": git(repo, "rev-parse", "HEAD"),
                           "gaps": [dict(id=ident, proved=False, statement_sha256="same-statement")]})

    monkeypatch.setattr(gw, "official", official)

    def review(enabled):
        gap = dict(GAP, answer_review=True) if enabled else GAP
        (official_repo / "research/gaps.json").write_text(json.dumps({"gaps": [gap]}))
        git(official_repo, "commit", "-qam", "Change review status")

    with mock_service(tmp_path / "host.db") as svc, team_server(svc, tokens) as base:
        args = SimpleNamespace(url=base, token=keys["lead"], state=state, repo=official_repo)
        if paused_at == "import_in_review":
            review(True)
        assert gw.sync(args) == 0

        def visible():
            return bool(svc.get_dispatch_queue(model_id="gpt-5.4")["queue"])

        assert visible() == (paused_at != "import_in_review")
        if paused_at == "before_review":
            assert request(base, policy, dict(dispatch_enabled=False), keys["lead"])[0] == 200
        if paused_at != "import_in_review":
            review(True)
        assert gw.sync(args) == 0
        assert not svc.claim_next_node("worker", model_id="gpt-5.4")["dispatched"]
        if paused_at == "during_review":
            assert request(base, policy, dict(dispatch_enabled=False), keys["lead"])[0] == 200
        assert request(base, policy, dict(tags=["team"]), keys["lead"])[0] == 200
        assert request(base, gw.API + "/catalogue/" + ident, dict(catalogue_paused=False), keys["planner"])[0] == 403
        assert request(base, policy, dict(catalogue_paused=False), keys["planner"])[0] == 403
        details = svc.get_task_overview(ident)
        assert details["catalogue_paused"] and details["tags"] == ["team"]
        if paused_at == "import_in_review":
            assert request(base, policy, dict(dispatch_enabled=True), keys["lead"])[0] == 200
        assert not visible()
        review(False)
        assert gw.sync(args) == gw.sync(args) == 0
        assert visible() == (paused_at in (None, "import_in_review"))
        assert request(base, policy, dict(dispatch_enabled=True), keys["lead"])[0] == 200
        result = svc.claim_next_node("worker", model_id="gpt-5.4", required_tags=["team"])
        assert result["dispatched"] and result["task_id"] == ident


def test_generated_gap_reopens_after_catalogue_metadata_changes(tmp_path, monkeypatch, official_repo):
    ident = "L-demo-generated"
    gap = {**GAP, "id": ident, "answer_review": True}
    args = SimpleNamespace(repo=official_repo, state=tmp_path, token=secrets.token_urlsafe())
    fetches = []

    def official(repo, argv):
        assert argv == ["catalogue-status", "--problem", "goldbach"]
        return json.dumps(dict(catalogue_revision=git(repo, "rev-parse", "HEAD"),
                               gaps=[dict(id=ident, proved=False, statement_sha256="unchanged")]))

    def fetch(url, timeout):
        fetches.append(url)
        return io.BytesIO(json.dumps(gap).encode())

    monkeypatch.setattr(gw, "official", official)
    monkeypatch.setattr(gw, "build_opener", lambda *args: SimpleNamespace(open=fetch))
    with mock_service(tmp_path / "host.db") as svc, team_server(svc, token=args.token) as base:
        args.url = base
        assert gw.sync(args) == 0
        assert not svc.claim_next_node("worker", model_id="gpt-5.4")["dispatched"]
        gap.pop("answer_review")
        git(official_repo, "commit", "--allow-empty", "-qm", "New published catalogue")
        assert gw.sync(args) == gw.sync(args) == 0
        assert len(fetches) == 2
        assert svc.claim_next_node("worker", model_id="gpt-5.4")["task_id"] == ident


@pytest.mark.parametrize(("original", "revised"), [("True", "False"), ("/- License notice -/\nTrue", "True")])
def test_catalogue_pause_precedes_conflict_and_reopen_checks_frozen_task(tmp_path, monkeypatch, official_repo, original, revised):
    ident = GAP["id"]
    state = tmp_path / "state"
    state.mkdir()
    token = secrets.token_urlsafe()

    def manifest(repo, argv):
        assert argv == ["catalogue-status", "--problem", "goldbach"]
        return json.dumps(dict(catalogue_revision=git(repo, "rev-parse", "HEAD"),
                               gaps=[dict(id=ident, proved=False, statement_sha256="fixture")]))

    def publish(statement, review):
        gap = dict(GAP, statement=statement, answer_review=review)
        (official_repo / "research/gaps.json").write_text(json.dumps({"gaps": [gap]}))
        git(official_repo, "commit", "-qam", "Publish test catalogue")

    monkeypatch.setattr(gw, "official", manifest)
    with mock_service(tmp_path / "host.db") as svc, team_server(svc, token=token) as base:
        args = SimpleNamespace(url=base, token=token, state=state, repo=official_repo)
        publish(original, False)
        assert gw.sync(args) == 0
        for review in (True, False):
            publish(revised, review)
            assert gw.sync(args) == 1
            assert not svc.claim_next_node("worker", model_id="gpt-5.4")["dispatched"]
            task = svc.get_task_overview(ident)
            assert task["frozen_statement"] == "True" and task["dispatch_enabled"] and task["catalogue_paused"]
        publish(original, False)
        assert gw.sync(args) == 0
        assert svc.claim_next_node("worker", model_id="gpt-5.4")["task_id"] == ident


@pytest.mark.parametrize("pause_before", ["claim", "submit"])
def test_partial_refresh_blocks_official_actions_with_stale_catalogue(tmp_path, monkeypatch, official_repo, pause_before):
    ident = GAP["id"]
    state = tmp_path / "state"
    state.mkdir()
    token = secrets.token_urlsafe()
    writes = []
    proved = False

    def partial_refresh():
        nonlocal proved
        if proved:
            return
        proved = True
        save = gw.save

        def stop_before_cache(path, value):
            if path == state / "catalogue.json":
                raise TimeoutError("interrupted before local catalogue checkpoint")
            save(path, value)

        with monkeypatch.context() as patch:
            patch.setattr(gw, "save", stop_before_cache)
            with pytest.raises(TimeoutError):
                gw.sync(args)

    def official(repo, argv, env=None):
        if argv[0] == "catalogue-status":
            return json.dumps(dict(catalogue_revision=git(repo, "rev-parse", "HEAD"),
                                   gaps=[dict(id=ident, proved=proved, statement_sha256="fixture")]))
        if argv == ["submit", "--help"]:
            if pause_before == "submit":
                partial_refresh()
            return "--harness {other}"
        if argv == ["status", "--json"]:
            return json.dumps(dict(gap=ident, kind="prove", handle="Team", state="working"))
        writes.append(argv[0])
        if argv[0] == "claim":
            git(repo, "switch", "-qc", "proof")
            gw.save(repo / ".git/goldbach-lease.json", dict(handle="Team", gap=GAP, branch="proof"))
        else:
            raise gw.GatewayError("unexpected official write")

    def account_env(repo, account):
        if pause_before == "claim":
            partial_refresh()
        return {}

    monkeypatch.setattr(gw, "official", official)
    monkeypatch.setattr(gw, "account_env", account_env)
    with mock_service(tmp_path / "host.db") as svc, team_server(svc, token=token) as base:
        args = SimpleNamespace(url=base, token=token, state=state, repo=official_repo)
        assert gw.sync(args) == 0
        for key, old, new in [("goldbach_account", "", "Team"), ("goldbach_claim_mode", "disabled", "before_submit")]:
            assert request(base, "/api/admin/settings", dict(key=key, expected=old, value=new), token)[0] == 200
        with svc.db.transaction() as conn:
            conn.execute("UPDATE tasks SET backend='lean',status='PREFLIGHT_PASSED',merged_source='fixture',merge_version=1")
            conn.execute("UPDATE nodes SET status='VERIFIED'")
            root = conn.execute("SELECT node_id FROM nodes").fetchone()[0]
            record(conn, root, 0, VerifyResult(True, True, [], "", "", 1, 1, "docker", True, ""), tier="L2")
        gw.Gateway(args).cycle()
        assert svc.get_task_overview(ident)["catalogue_paused"]
        assert not gw.read(state / "catalogue.json")[ident]["inactive"]
        gw.Gateway(args).cycle()
        assert writes == ([] if pause_before == "claim" else ["claim"])
