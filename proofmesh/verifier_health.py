"""Verifier self-check reports, dispatch health and cooldown transitions."""

import json
import logging
import math
import os
import re
from dataclasses import dataclass

from .verifier_modules import IMAGE_ID


LOG = logging.getLogger(__name__)
SELFCHECK_INTERVAL = 1800
MAX_SELFCHECK_INTERVAL = 86400
COOLDOWN_FIELDS = ("health_status", "last_selfcheck", "selfcheck_due_at", "cooldown_reason", "cooldown_until", "cooldown_note")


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
            or not isinstance(result["checks"], dict) or "L1" not in result["checks"]
            or not result["checks"].keys() <= {"L1", "L2"}):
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


def dispatch_health(now=":now"):
    return f"""COALESCE(worker.cooldown_until,0)<={now}
        AND (worker.selfcheck_interval IS NULL OR (worker.selfcheck_ok=1 AND worker.selfcheck_due_at>{now}))"""


def health_status(worker, now):
    if (worker.get("cooldown_until") or 0) > now:
        return "COOLDOWN"
    return selfcheck_status(worker, now)


def selfcheck_status(worker, now):
    if worker.get("selfcheck_interval") is None:
        return "LEGACY"
    if worker.get("selfcheck_ok") is None:
        return "SELFCHECK_PENDING"
    if not worker["selfcheck_ok"]:
        return "SELFCHECK_FAILED"
    if (worker["selfcheck_due_at"] or 0) <= now:
        return "SELFCHECK_STALE"
    return "HEALTHY"


def record_event(conn, worker_id, now, event, reason, *, actor=None, until=None, previous_until=None, **details):
    payload = dict(worker_id=worker_id, at=now, event=event, reason=reason,
                   actor=actor, cooldown_until=until, previous_cooldown_until=previous_until, **details)
    conn.execute("""INSERT INTO verifier_health_events(worker_id,at,event,payload) VALUES(?,?,?,?)""",
                 (worker_id, now, event, json.dumps(payload, sort_keys=True)))
    return payload


def log_event(event):
    if event:
        LOG.info("verifier_health %s", json.dumps(event, sort_keys=True))


def record_selfcheck(conn, worker_id, now, interval, result, policy):
    worker = conn.execute("""SELECT selfcheck_id,selfcheck_ok,cooldown_until,cooldown_reason
        FROM verifier_workers WHERE worker_id=?""", (worker_id,)).fetchone()
    conn.execute("UPDATE verifier_workers SET selfcheck_interval=? WHERE worker_id=?", (interval, worker_id))
    if result is None:
        conn.execute("UPDATE verifier_workers SET selfcheck_ok=NULL,selfcheck_due_at=NULL WHERE worker_id=?", (worker_id,))
        return None
    if result["id"] == worker["selfcheck_id"]:
        return None
    ok = all(check["ok"] for check in result["checks"].values())
    conn.execute("""UPDATE verifier_workers SET selfcheck_id=?,selfcheck_at=?,selfcheck_ok=?,
        selfcheck_due_at=?,selfcheck_result=? WHERE worker_id=?""",
                 (result["id"], now, ok, now + interval + policy.selfcheck_grace_seconds,
                  json.dumps(result["checks"], sort_keys=True), worker_id))
    manual = worker["cooldown_reason"] == "MANUAL" and (worker["cooldown_until"] or 0) > now
    if ok and not manual:
        if worker["cooldown_until"] is not None or worker["selfcheck_ok"] == 0:
            conn.execute("""UPDATE verifier_workers SET cooldown_until=NULL,cooldown_reason=NULL,cooldown_note=NULL,
                env_streak=0,cooldown_level=0,health_reset_at=?,expired_leases=0 WHERE worker_id=?""", (now, worker_id))
            return record_event(conn, worker_id, now, "SELFCHECK_RECOVERED", "SELFCHECK_PASSED",
                                previous_until=worker["cooldown_until"])
    elif not ok and worker["selfcheck_ok"] != 0:
        return record_event(conn, worker_id, now, "SELFCHECK_FAILED", "SELFCHECK_FAILED",
                            until=worker["cooldown_until"])
    return None


def assess_completions(conn, worker_id, now, policy):
    worker = conn.execute("""SELECT env_streak,cooldown_until,cooldown_level,health_reset_at
        FROM verifier_workers WHERE worker_id=?""", (worker_id,)).fetchone()
    if (worker["cooldown_until"] or 0) > now:
        return None
    samples, faults = conn.execute("""SELECT count(*),count(CASE WHEN execution_class='ENV_FAULT' THEN 1 END)
        FROM verification_attempts WHERE worker_id=? AND finished_at>=? AND completion_digest IS NOT NULL""",
        (worker_id, max(now - policy.env_window_seconds, (worker["health_reset_at"] or 0)))).fetchone()
    reason = None
    if worker["env_streak"] >= policy.env_streak:
        reason = "ENV_FAULT_STREAK"
    elif samples >= policy.env_min_samples and faults > samples * policy.env_fault_ratio:
        reason = "ENV_FAULT_RATIO"
    if reason is None:
        return None
    level = min(worker["cooldown_level"] + 1, math.ceil(math.log2(policy.cooldown_max_seconds)) + 1)
    until = now + min(policy.cooldown_max_seconds, policy.cooldown_min_seconds * (2 ** (level - 1)))
    conn.execute("""UPDATE verifier_workers SET cooldown_until=?,cooldown_reason=?,cooldown_level=?,cooldown_note=NULL
        WHERE worker_id=?""", (until, reason, level, worker_id))
    return record_event(conn, worker_id, now, "AUTO_COOLDOWN", reason, until=until,
                        previous_until=worker["cooldown_until"], streak=worker["env_streak"], samples=samples,
                        env_faults=faults, level=level)
