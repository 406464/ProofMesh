"""Verifier self-check reports, dispatch health and cooldown transitions."""

import json
import logging
import math
import os
import re
import secrets
from dataclasses import dataclass

from .verifier_modules import IMAGE_ID, IMAGE_ID_FIELDS


LOG = logging.getLogger(__name__)
SELFCHECK_INTERVAL = 1800
MAX_SELFCHECK_INTERVAL = 86400
SELFCHECK_CONFIRM_SECONDS = 60
SELFCHECK_CHALLENGE_SECONDS = 180
PROBE_PATHS = ("L1", "L2", "CERTIFICATE")
COOLDOWN_FLOOR_SECONDS = 1
COOLDOWN_FIELDS = ("health_status", "last_selfcheck", "selfcheck_due_at", "cooldown_reason", "cooldown_until", "cooldown_note",
                   "capability_health", "probe_pending")


@dataclass(frozen=True)
class HealthPolicy:
    env_streak: int = 3
    env_window_seconds: int = 300
    env_min_samples: int = 5
    env_fault_ratio: float = 0.5
    cooldown_min_seconds: int = 60
    cooldown_max_seconds: int = 1800
    selfcheck_grace_seconds: int = 1200

    @classmethod
    def from_environment(cls):
        return cls(**{name: type(default)(os.getenv("PROOFMESH_VERIFIER_" + name.upper(), str(default)))
                      for name, default in vars(cls()).items()})

    def __post_init__(self):
        for name, value in vars(self).items():
            if type(value) not in (int, float) or not 0 < value <= 86400:
                raise ValueError(f"invalid verifier health setting {name}")
            if name != "env_fault_ratio" and type(value) is not int:
                raise ValueError(f"{name} must be an integer")
        if self.env_fault_ratio >= 1 or self.cooldown_min_seconds > self.cooldown_max_seconds:
            raise ValueError("invalid verifier fault ratio or cooldown bounds")


def valid_interval(value):
    return type(value) in (int, float) and 0 < value <= MAX_SELFCHECK_INTERVAL


def validate_selfcheck(report):
    if not isinstance(report, dict) or report.keys() != {"interval_seconds", "result"}:
        raise ValueError("invalid verifier self-check")
    interval, result = report["interval_seconds"], report["result"]
    if not valid_interval(interval):
        raise ValueError("invalid verifier self-check interval")
    if result is None:
        return interval, None
    if (not isinstance(result, dict) or result.keys() != {"id", "checks"}
            or not isinstance(result["id"], str) or not re.fullmatch(r"[a-f0-9]{32}", result["id"])
            or not isinstance(result["checks"], dict) or not result["checks"]
            or not result["checks"].keys() <= set(PROBE_PATHS)):
        raise ValueError("invalid verifier self-check result")
    for check in result["checks"].values():
        if (not isinstance(check, dict) or check.keys() !=
                {"ok", "execution_class", "duration_ms", "image_id", "lean_version"}
                or type(check["ok"]) is not bool
                or type(check["duration_ms"]) is not int or not 0 <= check["duration_ms"] < 2**63
                or (check["image_id"] is not None and (not isinstance(check["image_id"], str)
                                                     or not IMAGE_ID.fullmatch(check["image_id"])))
                or (check["lean_version"] is not None and (not isinstance(check["lean_version"], str)
                    or not re.fullmatch(r"[0-9A-Za-z.+-]{1,80}", check["lean_version"])))
                or check["execution_class"] not in ((None,) if check["ok"] else
                                                   ("ENV_FAULT", "RESOURCE_LIMIT", "TRANSPORT"))):
            raise ValueError("invalid verifier self-check measurement")
    return interval, result


def cooldown_deadline():
    return f"""max(COALESCE(worker.cooldown_until,0), COALESCE(worker.manual_cooldown_until,0),
        COALESCE((SELECT MAX(max(COALESCE(peer.cooldown_until,0),COALESCE(peer.manual_cooldown_until,0)))
                  FROM verifier_workers peer WHERE worker.member_id IS NOT NULL AND peer.member_id=worker.member_id),0))"""


def dispatch_health(now=":now", kind="'L1'"):
    path = f"(CASE WHEN {kind} IN ('L2','CERTIFICATE') THEN {kind} ELSE 'L1' END)"
    return f"""{cooldown_deadline()}<={now} AND (worker.selfcheck_interval IS NULL OR (
        json_extract(worker.selfcheck_state,'$.' || {path} || '.ok')=1
        AND json_extract(worker.selfcheck_state,'$.' || {path} || '.due_at')>{now}))"""


def dispatch_mathlib(kind):
    path = f"(CASE WHEN {kind}='L2' THEN 'L2' ELSE 'L1' END)"
    return f"""(worker.backend='mock' OR worker.selfcheck_interval IS NULL OR EXISTS(
        SELECT 1 FROM json_each(worker.selfcheck_state,'$.' || {path} || '.environment.imports')
        WHERE value='Mathlib'))"""


def capability_status(worker, path, now):
    if worker.get("selfcheck_interval") is None:
        return "LEGACY"
    check = json.loads(worker.get("selfcheck_state") or "{}").get(path, {})
    if "ok" not in check:
        return "SELFCHECK_PENDING"
    if not check["ok"]:
        return "SELFCHECK_FAILED"
    if check["due_at"] <= now:
        return "SELFCHECK_STALE"
    return "HEALTHY"


def health_status(worker, now):
    if max(worker.get("cooldown_until") or 0, worker.get("principal_cooldown_until") or 0,
           worker.get("manual_cooldown_until") or 0) > now:
        return "COOLDOWN"
    return capability_status(worker, "L1", now)


def probe_plan(capabilities, backend, policy):
    sandbox = capabilities.get("selfcheck_sandbox", "none")
    plan = {}
    for path in PROBE_PATHS:
        l2 = path == "L2"
        certificate = path == "CERTIFICATE"
        if l2 and (not isinstance(capabilities.get("kinds"), list) or "L2" not in capabilities["kinds"]):
            continue
        if certificate and capabilities.get("selfcheck_certificate") is not True:
            continue
        field = "l2_modules" if l2 else "modules"
        image = capabilities.get(field + "_image")
        baseline = capabilities.get(field + "_baseline_id")
        toolchain = capabilities.get("selfcheck_l2_toolchain" if l2 else "toolchain")
        mathlib = capabilities.get("selfcheck_l2_mathlib_rev" if l2 else "mathlib_rev")
        imports = {"Lean"}
        if mathlib or capabilities.get("selfcheck_l2_mathlib_available" if l2 else "mathlib_available") is True:
            imports.add("Mathlib")
        modules = capabilities.get(field, ())
        if isinstance(modules, list) and "Batteries" in modules:
            imports.add("Batteries")
        if policy and baseline == policy.baseline_id and isinstance(image, str) and image in policy.images:
            toolchain = policy.baseline["lean_toolchain"]
            imports.update(module for probe in (policy.probes or {"mathlib": ["Mathlib"]}).values()
                           for module in probe)
        image_field = "selfcheck_certificate_image_id" if certificate else IMAGE_ID_FIELDS[field]
        plan[path] = dict(backend=backend, instance=capabilities.get("selfcheck_instance"),
                          sandbox="docker" if l2 or certificate else sandbox,
                          image_id=capabilities.get(image_field), image=image if isinstance(image, str) else None,
                          toolchain=toolchain, mathlib_rev=mathlib, baseline=baseline if isinstance(baseline, str) else None,
                          imports=["Lean", *sorted(imports - {"Lean"})])
    return plan


def record_event(conn, worker_id, now, event, reason, *, actor=None, until=None, previous_until=None, **details):
    payload = dict(worker_id=worker_id, at=now, event=event, reason=reason,
                   actor=actor, cooldown_until=until, previous_cooldown_until=previous_until, **details)
    conn.execute("""INSERT INTO verifier_health_events(worker_id,at,event,payload) VALUES(?,?,?,?)""",
                 (worker_id, now, event, json.dumps(payload, sort_keys=True)))
    return payload


def log_event(event):
    if event:
        LOG.info("verifier_health %s", json.dumps(event, sort_keys=True))


def record_selfcheck(conn, worker_id, now, declaration, policy, plan, running):
    worker = conn.execute("SELECT * FROM verifier_workers WHERE worker_id=?", (worker_id,)).fetchone()
    interval, result = declaration if declaration is not None else (worker["selfcheck_interval"], None)
    if interval is None:
        return {}, []
    state = json.loads(worker["selfcheck_state"] or "{}")
    state = {path: state[path] if state.get(path, {}).get("environment") == env else {"environment": env}
             for path, env in plan.items()}
    challenge = json.loads(worker["selfcheck_challenge"] or "null")
    if challenge and (challenge["environments"] != plan or challenge["expires_at"] <= now):
        challenge = None
    if challenge and running == challenge["id"]:
        challenge["running"] = True
    events = []
    accepted = None
    if (result and challenge and secrets.compare_digest(result["id"], challenge["id"])
            and result["checks"].keys() == plan.keys()):
        # Consume the round even if its measurement fails validation.
        challenge = None
        if all(valid_measurement(result["checks"][path], env) for path, env in plan.items()):
            accepted = result["id"]
            for path, check in result["checks"].items():
                previous = state[path]
                if check["ok"]:
                    ok, due_at = True, now + interval + policy.selfcheck_grace_seconds
                elif previous.get("ok") and previous["due_at"] > now and previous["last"]["ok"]:
                    ok, due_at = True, min(previous["due_at"], now + SELFCHECK_CONFIRM_SECONDS)
                else:
                    ok, due_at = False, now
                if previous.get("ok") != ok and (not ok or previous.get("ok") is False):
                    event = "SELFCHECK_RECOVERED" if ok else "SELFCHECK_FAILED"
                    events.append(record_event(conn, worker_id, now, event, event, capability=path))
                state[path] = dict(environment=plan[path], ok=ok, due_at=due_at, at=now, last=check)
    if declaration is not None and challenge is None:
        challenge = dict(id=secrets.token_hex(16), expires_at=now + SELFCHECK_CHALLENGE_SECONDS,
                         environments=plan)
    checks = {path: entry["last"] for path, entry in state.items() if "last" in entry}
    l1 = state["L1"]
    conn.execute("""UPDATE verifier_workers SET selfcheck_interval=?,selfcheck_state=?,selfcheck_challenge=?,
        selfcheck_at=?,selfcheck_due_at=?,selfcheck_ok=?,selfcheck_result=? WHERE worker_id=?""",
                 (interval, json.dumps(state), json.dumps(challenge) if challenge else None, l1.get("at"),
                  l1.get("due_at"), l1.get("ok"), json.dumps(checks) if checks else None, worker_id))
    response = {"selfcheck_challenge": challenge} if declaration is not None else {}
    if accepted:
        response["selfcheck_accepted"] = accepted
    return response, events


def valid_measurement(check, environment):
    if not check["ok"]:
        return check["image_id"] in (None, environment["image_id"])
    if (not check["lean_version"] or check["image_id"] != environment["image_id"]
            or (environment["sandbox"] == "docker" and not environment["image_id"])):
        return False
    toolchain = environment["toolchain"]
    expected = toolchain.rpartition(":v")[2] if toolchain else ""
    return not expected or check["lean_version"] == expected


def assess_completions(conn, worker_id, now, policy):
    worker = conn.execute(f"""SELECT worker.member_id,worker.env_streak,worker.cooldown_until,worker.cooldown_level,
        worker.health_reset_at,{cooldown_deadline()} AS effective_cooldown
        FROM verifier_workers worker WHERE worker.worker_id=?""", (worker_id,)).fetchone()
    if worker["effective_cooldown"] > now:
        return None
    member = worker["member_id"]
    field, identity = ("member_id", member) if member is not None else ("worker_id", worker_id)
    cutoff = max(now - policy.env_window_seconds, worker["health_reset_at"] or 0)
    samples, faults = conn.execute(f"""SELECT count(*),count(CASE WHEN execution_class='ENV_FAULT' THEN 1 END)
        FROM verification_attempts WHERE {field}=? AND finished_at>=? AND completion_digest IS NOT NULL""",
        (identity, cutoff)).fetchone()
    streak = worker["env_streak"]
    if member is not None and streak < policy.env_streak:
        recent = conn.execute("""SELECT execution_class FROM verification_attempts
            WHERE member_id=? AND finished_at>=? AND completion_digest IS NOT NULL
            ORDER BY finished_at DESC,rowid DESC LIMIT ?""", (member, cutoff, policy.env_streak))
        consecutive = 0
        for attempt in recent:
            if attempt["execution_class"] != "ENV_FAULT":
                break
            consecutive += 1
        streak = max(streak, consecutive)
    if streak >= policy.env_streak:
        reason = "ENV_FAULT_STREAK"
    elif samples >= policy.env_min_samples and faults > samples * policy.env_fault_ratio:
        reason = "ENV_FAULT_RATIO"
    else:
        return None
    level = min(worker["cooldown_level"] + 1, math.ceil(math.log2(policy.cooldown_max_seconds)) + 1)
    until = now + min(policy.cooldown_max_seconds, policy.cooldown_min_seconds * (2 ** (level - 1)))
    conn.execute("""UPDATE verifier_workers SET cooldown_until=?,cooldown_reason=?,cooldown_level=?,cooldown_note=NULL
        WHERE worker_id=?""", (until, reason, level, worker_id))
    return record_event(conn, worker_id, now, "AUTO_COOLDOWN", reason, until=until,
                        previous_until=worker["cooldown_until"], streak=streak, samples=samples,
                        env_faults=faults, level=level)
