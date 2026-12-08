"""Dependency-free Prometheus metrics for the coordinator."""

import json

CONTENT_TYPE = "text/plain; version=0.0.4; charset=utf-8"


def escape_label(value):
    return str(value).replace("\\", "\\\\").replace("\n", "\\n").replace('"', '\\"')


def increment(conn, name, amount=1, **labels):
    encoded = json.dumps(labels, sort_keys=True, separators=(",", ":"))
    conn.execute("""INSERT INTO proofmesh_metrics(name,labels,value) VALUES(?,?,?)
        ON CONFLICT(name,labels) DO UPDATE SET value=value+excluded.value""", (name, encoded, amount))


def _samples(rows):
    for name, labels, value in rows:
        yield name, json.loads(labels), int(value) if float(value).is_integer() else value


def render(db):
    with db.transaction(write=False) as conn:
        counters = list(_samples(conn.execute("SELECT name,labels,value FROM proofmesh_metrics ORDER BY name,labels")))
        jobs = list(conn.execute("SELECT status,memory_tier,count(*) FROM verification_jobs GROUP BY status,memory_tier"))
        attempts = conn.execute("""SELECT count(*),coalesce(sum(wait_seconds),0),
            coalesce(sum(max(0,finished_at-verification_jobs.started_at)),0)
            FROM verification_attempts JOIN verification_jobs USING(job_id)
            WHERE finished_at IS NOT NULL AND wait_seconds>=0 AND started_at IS NOT NULL""").fetchone()
        sampled = conn.execute("SELECT coalesce(sum(value),0) FROM proofmesh_metrics WHERE name='proofmesh_shared_sampling_total'").fetchone()[0]
        if not sampled:
            sampled = conn.execute("SELECT coalesce(sum(total_sampled),0) FROM verifier_consistency").fetchone()[0]
        trips = conn.execute("SELECT coalesce(sum(value),0) FROM proofmesh_metrics WHERE name='proofmesh_circuit_breaker_trips_total'").fetchone()[0]
        if not trips:
            trips = conn.execute("SELECT count(*) FROM verifier_consistency WHERE tripped_at IS NOT NULL").fetchone()[0]
    definitions = {
        "proofmesh_verification_jobs": ("gauge", "Verification jobs by status and required memory tier."),
        "proofmesh_verification_wait_seconds": ("summary", "Time from enqueue to first claim in seconds."),
        "proofmesh_verification_execution_seconds": ("summary", "Claimed verification execution time in seconds."),
        "proofmesh_verification_errors_total": ("counter", "Completed verification attempts by error class."),
        "proofmesh_verification_cache_total": ("counter", "Verification cache lookups by outcome."),
        "proofmesh_shared_sampling_total": ("counter", "Shared-worker replay jobs created."),
        "proofmesh_circuit_breaker_trips_total": ("counter", "Shared-worker circuits tripped."),
        "proofmesh_worker_memory_backoff_total": ("counter", "Worker entries into host-memory backoff."),
    }
    samples = {name: [] for name in definitions}
    samples["proofmesh_verification_jobs"] = [(dict(status=status, memory_tier=tier), count)
                                             for status, tier, count in jobs]
    for name, index in (("proofmesh_verification_wait_seconds", 1),
                        ("proofmesh_verification_execution_seconds", 2)):
        samples[name] = [({}, attempts[index])]
    samples["proofmesh_shared_sampling_total"] = [({}, sampled)]
    samples["proofmesh_circuit_breaker_trips_total"] = [({}, trips)]
    for name, labels, value in counters:
        if name in ("proofmesh_shared_sampling_total", "proofmesh_circuit_breaker_trips_total"):
            continue  # The live aggregate above already includes durable counter rows.
        samples.setdefault(name, []).append((labels, value))
        definitions.setdefault(name, ("counter", "ProofMesh operational counter."))
    for name, (kind, help_text) in list(definitions.items()):
        if kind == "summary":
            definitions[name + "_sum"] = ("summary", help_text)
            samples[name + "_sum"] = samples[name]
            samples[name] = []
            definitions[name + "_count"] = ("summary", help_text)
            samples[name + "_count"] = []
    lines = []
    for name, (kind, help_text) in definitions.items():
        lines.extend((f"# HELP {name} {help_text}", f"# TYPE {name} {kind}"))
        for labels, value in samples[name]:
            label_text = "{" + ",".join(f'{key}="{escape_label(value)}"' for key, value in sorted(labels.items())) + "}" if labels else ""
            lines.append(f"{name}{label_text} {value}")
            if kind == "summary" and name.endswith("_sum"):
                count_name = name.removesuffix("_sum") + "_count"
                lines.append(f"{count_name}{label_text} {attempts[0]}")
    return "\n".join(lines) + "\n"
