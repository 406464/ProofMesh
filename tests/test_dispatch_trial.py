import json

import pytest

from proofmesh import cli
from proofmesh.dispatch_trial import FORMAT, analyze_trial


START = 1_800_000_000.0


def timestamp(seconds):
    from datetime import datetime, timezone
    return datetime.fromtimestamp(seconds, timezone.utc).isoformat().replace("+00:00", "Z")


def arm(run_id, accepted, tokens, compute, waits, duplicates, observations, tier_c, length):
    return {
        "run_id": run_id,
        "started_at": timestamp(START),
        "finished_at": timestamp(START + length),
        "completed": True,
        "accepted_nodes": accepted,
        "tokens_used": tokens,
        "compute_seconds": compute,
        "duplicate_attempts": duplicates,
        "verifier_queue_wait_ms": waits,
        "observations": observations,
        "tier_c_sessions": tier_c,
    }


def trial_records():
    baseline = arm(
        "run-baseline", 10, 1000, 300, [100, 200, 400, 1000], 2,
        observations=[
            dict(capture_id="baseline-1", captured_at=timestamp(START + 10),
                 actual_claim=dict(node_id="root", claimed_at=timestamp(START + 20),
                                   dispatch_reason="baseline order")),
            dict(capture_id="baseline-2", captured_at=timestamp(START + 30), actual_claim=None),
        ],
        tier_c=[
            dict(session_id="tier-c-claimed", first_eligible_capture_id="baseline-1",
                 first_claim_capture_id="baseline-1"),
            dict(session_id="tier-c-waiting", first_eligible_capture_id="baseline-2",
                 first_claim_capture_id=None),
        ],
        length=600,
    )
    recommended = arm(
        "run-recommended", 15, 1500, 360, [50, 100, 150, 200, 300], 1,
        observations=[
            dict(capture_id="recommended-1", captured_at=timestamp(START + 10),
                 actual_claim=dict(node_id="root", claimed_at=timestamp(START + 15),
                                   dispatch_reason="recommended order")),
        ],
        tier_c=[
            dict(session_id="tier-c-claimed", first_eligible_capture_id="recommended-1",
                 first_claim_capture_id="recommended-1"),
        ],
        length=500,
    )
    return {
        "format": FORMAT,
        "trial_id": "trial-55",
        "task_id": "toy-55",
        "budget": {"kind": "decision_opportunities", "value": 3},
        "baseline": baseline,
        "recommended": recommended,
    }


def capture_documents(records):
    result = []
    for arm_name in ("baseline", "recommended"):
        for observation in records[arm_name]["observations"]:
            result.append(dict(format="proofmesh-dispatch-capture-v1", task_id="toy-55",
                               capture_id=observation["capture_id"], captured_at=START + (
                                   10 if arm_name == "baseline" and observation["capture_id"].endswith("1")
                                   else 30 if arm_name == "baseline" else 10),
                               role="prover", sessions=[]))
    return result


def test_analyzes_paired_measured_outcomes_and_censoring():
    records = trial_records()
    report = analyze_trial(records, capture_documents(records))
    assert report["format"] == "proofmesh-dispatch-field-trial-analysis-v1"
    assert report["paired"] is True and report["provenance"]["captures_verified"] is True
    assert report["provenance"]["baseline_run_id"] == "run-baseline"
    assert report["provenance"]["recommended_run_id"] == "run-recommended"
    baseline, recommended = report["arms"]["baseline"], report["arms"]["recommended"]
    assert baseline["completion_seconds"] == baseline["observed_seconds"] == 600
    assert recommended["completion_seconds"] == recommended["observed_seconds"] == 500
    assert baseline["accepted_nodes_per_1k_tokens"] == pytest.approx(10)
    assert recommended["accepted_nodes_per_1k_tokens"] == pytest.approx(10)
    assert baseline["accepted_nodes_per_compute_hour"] == pytest.approx(120)
    assert recommended["accepted_nodes_per_compute_hour"] == pytest.approx(150)
    assert baseline["verifier_queue_wait_ms"] == {"samples": 4, "p95": 1000.0, "p50": 400.0}
    assert recommended["verifier_queue_wait_ms"] == {"samples": 5, "p95": 300.0, "p50": 150.0}
    assert (baseline["duplicate_attempts"], recommended["duplicate_attempts"]) == (2, 1)
    assert [(item["wait_lower_bound_seconds"], item["censored"]) for item in baseline["tier_c_waits"]] == [
        (10, False), (570, True)]
    assert recommended["tier_c_waits"][0]["wait_lower_bound_seconds"] == 5
    assert report["deltas"]["completion_seconds"] == -100
    assert report["deltas"]["accepted_nodes"] == 5
    assert report["deltas"]["verifier_queue_wait_p95_ms"] == -700


def test_requires_measured_resource_and_duplicate_attempt_fields():
    records = trial_records()
    records["baseline"]["tokens_used"] = None
    records["baseline"]["compute_seconds"] = None
    with pytest.raises(ValueError, match="tokens_used or compute_seconds"):
        analyze_trial(records)
    records = trial_records()
    del records["recommended"]["duplicate_attempts"]
    with pytest.raises(ValueError, match="duplicate_attempts"):
        analyze_trial(records)


def test_incomplete_run_and_empty_queue_samples_remain_null():
    records = trial_records()
    records["recommended"]["completed"] = False
    records["recommended"]["verifier_queue_wait_ms"] = []
    report = analyze_trial(records)
    recommended = report["arms"]["recommended"]
    assert recommended["completion_seconds"] is None
    assert recommended["completion_censored"] is True
    assert recommended["verifier_queue_wait_ms"] == {"samples": 0, "p95": None, "p50": None}
    assert report["deltas"]["completion_seconds"] is None
    assert report["deltas"]["verifier_queue_wait_p95_ms"] is None


def test_capture_provenance_must_match_exactly(tmp_path):
    records = trial_records()
    captures = capture_documents(records)
    with pytest.raises(ValueError, match="exactly match"):
        analyze_trial(records, captures[:-1])
    captures[0]["captured_at"] += 1
    with pytest.raises(ValueError, match="timestamp differs"):
        analyze_trial(records, captures)


def test_cli_invocation(tmp_path, capsys):
    records = trial_records()
    paths = []
    for index, capture in enumerate(capture_documents(records)):
        path = tmp_path / f"capture-{index}.json"
        path.write_text(json.dumps(capture), encoding="utf-8")
        paths.append(path)
    records_path = tmp_path / "trial.json"
    records_path.write_text(json.dumps(records), encoding="utf-8")
    argv = ["dispatch-trial", "--records", str(records_path)]
    for path in paths:
        argv.extend(["--capture", str(path)])
    assert cli.main(argv) == 0
    output = json.loads(capsys.readouterr().out)
    assert output["task_id"] == "toy-55" and output["provenance"]["captures_verified"] is True
