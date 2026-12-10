"""Dependency-free Prometheus metrics for the coordinator."""

import json

CONTENT_TYPE = "text/plain; version=0.0.4; charset=utf-8"


def escape_label(value):
    return str(value).replace("\\", "\\\\").replace("\n", "\\n").replace('"', '\\"')


def increment(conn, name, amount=1, **labels):
    encoded = json.dumps(labels, sort_keys=True, separators=(",", ":"))
    conn.execute("""INSERT INTO proofmesh_metrics(name,labels,value) VALUES(?,?,?)
        ON CONFLICT(name,labels) DO UPDATE SET value=proofmesh_metrics.value+excluded.value""", (name, encoded, amount))


def _samples(rows):
    for name, labels, value in rows:
        yield name, json.loads(labels), int(value) if float(value).is_integer() else value


def render(db):
    pool = getattr(db, "pool", None)
    stats = pool.stats() if callable(getattr(pool, "stats", None)) else {}
    # Captured before render's own transaction: its counters must not leak
    # into this render's output.
    memory = db.tx_metric_counters() if callable(getattr(db, "tx_metric_counters", None)) else {}
    with db.transaction(write=False) as conn:
        counters = list(_samples(conn.execute("SELECT name,labels,value FROM proofmesh_metrics ORDER BY name,labels")))
        jobs = list(conn.execute("SELECT status,memory_tier,count(*) FROM verification_jobs GROUP BY status,memory_tier"))
        wait = conn.execute("""SELECT count(*),coalesce(sum(first_claimed_at-created_at),0)
            FROM verification_jobs WHERE first_claimed_at>=created_at""").fetchone()
        execution = conn.execute("""SELECT count(*),coalesce(sum(duration_seconds),0)
            FROM verification_attempts WHERE duration_seconds>=0""").fetchone()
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
    summaries = {
        "proofmesh_verification_wait_seconds": wait,
        "proofmesh_verification_execution_seconds": execution,
    }
    samples = {name: [] for name in definitions}
    samples["proofmesh_verification_jobs"] = [(dict(status=status, memory_tier=tier), count)
                                             for status, tier, count in jobs]
    samples["proofmesh_shared_sampling_total"] = [({}, sampled)]
    samples["proofmesh_circuit_breaker_trips_total"] = [({}, trips)]
    for name, labels, value in counters:
        if name in ("proofmesh_shared_sampling_total", "proofmesh_circuit_breaker_trips_total"):
            continue  # The live aggregate above already includes durable counter rows.
        key = (name, json.dumps(labels, sort_keys=True, separators=(",", ":")))
        if key in memory:
            value += memory[key][1]  # unflushed in-memory delta on top of flushed rows
            memory.pop(key)
        samples.setdefault(name, []).append((labels, value))
        definitions.setdefault(name, ("counter", "ProofMesh operational counter."))
    for (name, _labels_json), (labels, value) in memory.items():
        samples.setdefault(name, []).append((labels, value))
        definitions.setdefault(name, ("counter", "ProofMesh operational counter."))
    if stats:
        definitions["proofmesh_pool_connections"] = ("gauge", "Connection pool occupancy by state.")
        samples["proofmesh_pool_connections"] = [({"state": "in_use"}, stats.get("in_use", 0)),
                                                 ({"state": "idle"}, stats.get("idle", 0))]
        definitions["proofmesh_pool_max"] = ("gauge", "Connection pool size limit.")
        samples["proofmesh_pool_max"] = [({}, stats.get("max", 0))]
        definitions["proofmesh_pool_waiting"] = ("gauge", "Clients waiting for a pooled connection.")
        samples["proofmesh_pool_waiting"] = [({}, stats.get("waiting", 0))]
        for metric, key, help_text in (
            ("proofmesh_pool_requests_total", "requests", "Connection checkout requests."),
            ("proofmesh_pool_queued_total", "queued", "Checkout requests that had to queue for a connection."),
            ("proofmesh_pool_wait_ms_total", "wait_ms", "Milliseconds clients spent waiting for a connection."),
            ("proofmesh_pool_connections_created_total", "connections_created",
             "Physical connections created by the pool."),
            ("proofmesh_pool_connect_ms_total", "connect_ms", "Milliseconds spent establishing connections."),
            ("proofmesh_pool_get_timeout_total", "get_timeouts",
             "Checkout attempts that timed out waiting for a connection."),
            ("proofmesh_pool_release_discarded_total", "release_discards",
             "Released connections found closed or broken."),
        ):
            definitions[metric] = ("counter", help_text)
            samples[metric] = [({}, stats.get(key, 0))]
    lines = []
    for name, (kind, help_text) in definitions.items():
        lines.extend((f"# HELP {name} {help_text}", f"# TYPE {name} {kind}"))
        if kind == "summary":
            count, total = summaries[name]
            lines.extend((f"{name}_sum {total}", f"{name}_count {count}"))
            continue
        for labels, value in samples[name]:
            label_text = "{" + ",".join(f'{key}="{escape_label(value)}"' for key, value in sorted(labels.items())) + "}" if labels else ""
            lines.append(f"{name}{label_text} {value}")
    return "\n".join(lines) + "\n"
