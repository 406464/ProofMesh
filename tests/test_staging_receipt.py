"""Offline checks for evidence from a single staging SSH receiver invocation."""
import hashlib
import io

import pytest

from scripts import check_staging_receipt as receipt

SHA = "a" * 40
DIGEST = hashlib.sha256(receipt.RECEIVER.read_bytes()).hexdigest()
START = f"STAGING_RECEIVER sha256={DIGEST} release={SHA}"
BACKUP = f"==> Verified pre-migration archive catalog: /private-marker/backups/{SHA}-Xy345678.dump"
CHECK = "STAGING_MIGRATION mode=check-only"
APPROVED = "STAGING_MIGRATION mode=approved"
FINISH = f"DEPLOY_OK sha={SHA} binary=/private-marker/bin worker=pm-worker 4.2.1"
DDL = "schema migrations: applied versions 43"


@pytest.mark.parametrize(("mode", "events"), [
    ("check-only", [START, CHECK, FINISH]),
    ("approved", [START, BACKUP, APPROVED, DDL, FINISH]),
])
def test_raw_and_actions_receipts(mode, events, capsys, monkeypatch):
    receipt.check(events, SHA, DIGEST, mode)
    log = "".join("deploy\tUpload\t2026-12-27T14:00:00.123Z " + e + "\r\n" for e in ["private-marker", *events])
    monkeypatch.setattr("sys.stdin", io.StringIO(log))
    assert receipt.main(["--release", SHA, "--mode", mode]) == 0
    out, err = capsys.readouterr()
    assert "private-marker" not in out + err
    assert f"mode={mode}" in out and DIGEST in out


@pytest.mark.parametrize("events", [
    [], [CHECK, FINISH], [START, CHECK], [START, FINISH, CHECK],
    [START, CHECK, DDL, FINISH], [START, APPROVED, FINISH], [START, BACKUP, APPROVED, FINISH],
    [START, CHECK, CHECK, FINISH], [START, CHECK, FINISH] * 2,
    [START.replace(DIGEST, "b" * 64), CHECK, FINISH],
    [START.replace(SHA, SHA[:12]), CHECK, FINISH],
    [START, CHECK, FINISH.replace(SHA, "b" * 40)],
    [f"compose-v1 host {SHA} healthy"],
    ["Pre-switch check: PostgreSQL 16 schema/migrations (pm-host --migrate)", DDL, FINISH],
])
def test_default_rejects_legacy_unapproved_ambiguous_and_incomplete_logs(events, capsys, monkeypatch):
    monkeypatch.setattr("sys.stdin", io.StringIO("\n".join(["private-marker", *events])))
    assert receipt.main(["--release", SHA]) == 1
    out, err = capsys.readouterr()
    assert err.startswith("FAIL ") and not out
    assert "private-marker" not in err


@pytest.mark.parametrize("events", [
    [START, APPROVED, FINISH], [START, DDL, BACKUP, APPROVED, FINISH],
    [START, BACKUP.replace(SHA, "b" * 40), APPROVED, FINISH],
    [START, BACKUP, APPROVED, DDL], [START, CHECK, FINISH],
])
def test_approved_mode_requires_a_matching_backup_before_ddl_and_a_completed_switch(events):
    with pytest.raises(receipt.InvalidReceipt):
        receipt.check(events, SHA, DIGEST, "approved")
