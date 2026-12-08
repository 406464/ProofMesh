"""Offline analysis of paired baseline and recommended field-trial records."""

import math
import re
from datetime import datetime

from .dispatch_pilot import FORMAT as CAPTURE_FORMAT


FORMAT = "proofmesh-dispatch-field-trial-v1"
ANALYSIS_FORMAT = "proofmesh-dispatch-field-trial-analysis-v1"
ARMS = ("baseline", "recommended")
IDENTIFIER = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.:-]{0,511}")
MAX_ROWS = 10_000
MAX_TEXT = 4096


def _identifier(value, name):
    if not isinstance(value, str) or not IDENTIFIER.fullmatch(value):
        raise ValueError(f"{name} must be a nonempty identifier")
    return value


def _timestamp(value, name):
    if not isinstance(value, str) or not value:
        raise ValueError(f"{name} must be an ISO-8601 timestamp")
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError as exc:
        raise ValueError(f"{name} must be an ISO-8601 timestamp") from exc
    if parsed.tzinfo is None:
        raise ValueError(f"{name} must include a timezone")
    return parsed.timestamp()


def _number(value, name, *, integer=False, optional=False, positive=False):
    if value is None and optional:
        return None
    expected = int if integer else (int, float)
    if type(value) not in (expected if isinstance(expected, tuple) else (expected,)):
        raise ValueError(f"{name} must be {'an integer' if integer else 'a number'}")
    if not math.isfinite(value) or (value <= 0 if positive else value < 0):
        raise ValueError(f"{name} must be {'positive' if positive else 'nonnegative'}")
    return value


def _percentile(values, fraction):
    if not values:
        return None
    ordered = sorted(values)
    return round(ordered[int(round(fraction * (len(ordered) - 1)))], 1)


def _observation_map(arm, arm_name, start, finish):
    observations = arm.get("observations")
    if (not isinstance(observations, list) or not observations
            or len(observations) > MAX_ROWS):
        raise ValueError(f"{arm_name}.observations must contain at least one capture")
    result = {}
    previous = start
    for observation in observations:
        if not isinstance(observation, dict):
            raise ValueError(f"{arm_name}.observations must contain objects")
        capture_id = _identifier(observation.get("capture_id"), f"{arm_name}.capture_id")
        if capture_id in result:
            raise ValueError(f"{arm_name} has a duplicate capture_id")
        captured_at = _timestamp(observation.get("captured_at"), f"{arm_name}.captured_at")
        if not start <= captured_at <= finish or captured_at < previous:
            raise ValueError(f"{arm_name}.captured_at must be ordered within the run")
        previous = captured_at
        claim = observation.get("actual_claim")
        if claim is not None:
            if not isinstance(claim, dict):
                raise ValueError(f"{arm_name}.actual_claim must be an object or null")
            node_id = _identifier(claim.get("node_id"), f"{arm_name}.actual_claim.node_id")
            claimed_at = _timestamp(claim.get("claimed_at"), f"{arm_name}.actual_claim.claimed_at")
            reason = claim.get("dispatch_reason")
            if not isinstance(reason, str) or not reason or len(reason) > MAX_TEXT:
                raise ValueError(f"{arm_name}.actual_claim.dispatch_reason must be nonempty")
            if not captured_at <= claimed_at <= finish:
                raise ValueError(f"{arm_name}.actual_claim.claimed_at must be between capture and finish")
            claim = dict(node_id=node_id, claimed_at=claimed_at, dispatch_reason=reason)
        result[capture_id] = dict(captured_at=captured_at, actual_claim=claim)
    return result


def _tier_c_waits(arm, arm_name, observations, start, finish):
    sessions = arm.get("tier_c_sessions", [])
    if not isinstance(sessions, list) or len(sessions) > MAX_ROWS:
        raise ValueError(f"{arm_name}.tier_c_sessions must be a list")
    seen = set()
    waits = []
    for session in sessions:
        if not isinstance(session, dict):
            raise ValueError(f"{arm_name}.tier_c_sessions must contain objects")
        session_id = _identifier(session.get("session_id"), f"{arm_name}.session_id")
        if session_id in seen:
            raise ValueError(f"{arm_name} has a duplicate tier C session")
        seen.add(session_id)
        first_id = _identifier(session.get("first_eligible_capture_id"),
                               f"{arm_name}.first_eligible_capture_id")
        if first_id not in observations:
            raise ValueError(f"{arm_name} tier C session references an unknown first capture")
        eligible_at = observations[first_id]["captured_at"]
        claim_id = session.get("first_claim_capture_id")
        if claim_id is not None:
            claim_id = _identifier(claim_id, f"{arm_name}.first_claim_capture_id")
            claim_observation = observations.get(claim_id)
            if claim_observation is None or claim_observation["actual_claim"] is None:
                raise ValueError(f"{arm_name} tier C session references a capture without an actual claim")
            claimed_at = claim_observation["actual_claim"]["claimed_at"]
            censored = False
            observed_until = claimed_at
        else:
            observed_until = _timestamp(session["last_observed_at"], f"{arm_name}.last_observed_at") \
                if session.get("last_observed_at") is not None else finish
            censored = True
        if not start <= observed_until <= finish or observed_until < eligible_at:
            raise ValueError(f"{arm_name} tier C observation interval is invalid")
        waits.append(dict(session_id=session_id, first_eligible_capture_id=first_id,
                          first_eligible_at=eligible_at, first_claim_capture_id=claim_id,
                          observed_until=observed_until, wait_lower_bound_seconds=observed_until - eligible_at,
                          censored=censored))
    return waits


def _arm_metrics(arm, arm_name):
    if not isinstance(arm, dict):
        raise ValueError(f"{arm_name} must be an object")
    run_id = _identifier(arm.get("run_id"), f"{arm_name}.run_id")
    start = _timestamp(arm.get("started_at"), f"{arm_name}.started_at")
    finish = _timestamp(arm.get("finished_at"), f"{arm_name}.finished_at")
    if finish < start:
        raise ValueError(f"{arm_name}.finished_at precedes started_at")
    completed = arm.get("completed")
    if type(completed) is not bool:
        raise ValueError(f"{arm_name}.completed must be boolean")
    accepted_nodes = _number(arm.get("accepted_nodes"), f"{arm_name}.accepted_nodes", integer=True)
    tokens_used = _number(arm.get("tokens_used"), f"{arm_name}.tokens_used", integer=True, optional=True)
    compute_seconds = _number(arm.get("compute_seconds"), f"{arm_name}.compute_seconds",
                              optional=True, positive=True)
    if tokens_used is None and compute_seconds is None:
        raise ValueError(f"{arm_name} must record tokens_used or compute_seconds")
    duplicates = _number(arm.get("duplicate_attempts"), f"{arm_name}.duplicate_attempts", integer=True)
    waits = arm.get("verifier_queue_wait_ms")
    if not isinstance(waits, list) or len(waits) > MAX_ROWS:
        raise ValueError(f"{arm_name}.verifier_queue_wait_ms must be a list")
    waits = [_number(value, f"{arm_name}.verifier_queue_wait_ms", positive=False) for value in waits]
    observations = _observation_map(arm, arm_name, start, finish)
    tier_c = _tier_c_waits(arm, arm_name, observations, start, finish)
    elapsed = finish - start
    return dict(run_id=run_id, started_at=start, finished_at=finish,
                completion_seconds=elapsed if completed else None,
                observed_seconds=elapsed, completion_censored=not completed,
                accepted_nodes=accepted_nodes, tokens_used=tokens_used,
                compute_seconds=compute_seconds,
                accepted_nodes_per_1k_tokens=(accepted_nodes * 1000 / tokens_used
                                               if tokens_used else None),
                accepted_nodes_per_compute_hour=(accepted_nodes * 3600 / compute_seconds
                                                  if compute_seconds else None),
                verifier_queue_wait_ms=dict(samples=len(waits), p95=_percentile(waits, .95),
                                            p50=_percentile(waits, .5)),
                duplicate_attempts=duplicates,
                captures=[dict(capture_id=capture_id, **observation)
                          for capture_id, observation in observations.items()],
                tier_c_waits=tier_c,
                tier_c_claimed=sum(not item["censored"] for item in tier_c),
                tier_c_censored=sum(item["censored"] for item in tier_c),
                longest_tier_c_wait_lower_bound_seconds=(max(
                    item["wait_lower_bound_seconds"] for item in tier_c) if tier_c else None))


def _validate_captures(capture_documents, task_id, arms):
    if not capture_documents:
        return dict(captures_verified=False, supplied=0,
                    limitation="No capture files were supplied; run/capture IDs were checked only inside the trial record.")
    supplied = {}
    for document in capture_documents:
        if (not isinstance(document, dict) or document.get("format") != CAPTURE_FORMAT
                or document.get("task_id") != task_id):
            raise ValueError("capture files must be dispatch-capture records for the same task")
        capture_id = _identifier(document.get("capture_id"), "capture.capture_id")
        when = _number(document.get("captured_at"), "capture.captured_at", positive=True)
        if capture_id in supplied:
            raise ValueError("duplicate supplied capture_id")
        supplied[capture_id] = when
    observed = {capture["capture_id"]: capture["captured_at"]
                for arm in arms.values() for capture in arm["captures"]}
    if set(supplied) != set(observed):
        raise ValueError("supplied capture files must exactly match the trial record capture IDs")
    for capture_id, when in supplied.items():
        if not math.isclose(when, observed[capture_id], rel_tol=0, abs_tol=1e-6):
            raise ValueError("capture timestamp differs from the trial record")
    return dict(captures_verified=True, supplied=len(supplied), limitation=None)


def analyze_trial(records, capture_documents=None):
    """Validate and summarize one paired trial without inferring missing outcomes."""
    if not isinstance(records, dict) or records.get("format") != FORMAT:
        raise ValueError(f"records must use {FORMAT}")
    trial_id = _identifier(records.get("trial_id"), "trial_id")
    task_id = _identifier(records.get("task_id"), "task_id")
    budget = records.get("budget")
    if not isinstance(budget, dict) or budget.keys() != {"kind", "value"}:
        raise ValueError("budget must contain exactly kind and value")
    _identifier(budget["kind"], "budget.kind")
    budget_value = _number(budget["value"], "budget.value", positive=True)
    arms = {name: _arm_metrics(records.get(name), name) for name in ARMS}
    if arms["baseline"]["run_id"] == arms["recommended"]["run_id"]:
        raise ValueError("baseline and recommended must use distinct run_id values")
    all_capture_ids = [capture["capture_id"] for arm in arms.values() for capture in arm["captures"]]
    if len(all_capture_ids) != len(set(all_capture_ids)):
        raise ValueError("capture_id must be unique across both arms")
    provenance = dict(trial_id=trial_id, task_id=task_id,
                      baseline_run_id=arms["baseline"]["run_id"],
                      recommended_run_id=arms["recommended"]["run_id"], **
                      _validate_captures(capture_documents, task_id, arms))
    deltas = {
        "completion_seconds": (arms["recommended"]["completion_seconds"] - arms["baseline"]["completion_seconds"]
                               if arms["baseline"]["completion_seconds"] is not None
                               and arms["recommended"]["completion_seconds"] is not None else None),
        "accepted_nodes": arms["recommended"]["accepted_nodes"] - arms["baseline"]["accepted_nodes"],
        "duplicate_attempts": arms["recommended"]["duplicate_attempts"] - arms["baseline"]["duplicate_attempts"],
        "accepted_nodes_per_1k_tokens": (
            arms["recommended"]["accepted_nodes_per_1k_tokens"] - arms["baseline"]["accepted_nodes_per_1k_tokens"]
            if arms["baseline"]["accepted_nodes_per_1k_tokens"] is not None
            and arms["recommended"]["accepted_nodes_per_1k_tokens"] is not None else None),
        "accepted_nodes_per_compute_hour": (
            arms["recommended"]["accepted_nodes_per_compute_hour"] - arms["baseline"]["accepted_nodes_per_compute_hour"]
            if arms["baseline"]["accepted_nodes_per_compute_hour"] is not None
            and arms["recommended"]["accepted_nodes_per_compute_hour"] is not None else None),
        "verifier_queue_wait_p95_ms": (
            arms["recommended"]["verifier_queue_wait_ms"]["p95"] - arms["baseline"]["verifier_queue_wait_ms"]["p95"]
            if arms["baseline"]["verifier_queue_wait_ms"]["p95"] is not None
            and arms["recommended"]["verifier_queue_wait_ms"]["p95"] is not None else None),
    }
    return dict(format=ANALYSIS_FORMAT, trial_id=trial_id, task_id=task_id,
                budget=dict(kind=budget["kind"], value=budget_value),
                paired=True, provenance=provenance, arms=arms, deltas=deltas,
                limitations=["Tier C waits are lower bounds because eligibility can begin between captures.",
                             "Unclaimed Tier C sessions are right-censored at the observation end.",
                             "Queue p95 uses recorded verifier queue-wait samples only; an empty sample remains null."])
