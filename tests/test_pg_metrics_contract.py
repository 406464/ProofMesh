"""Contract tests for pool and transaction observability (issue #285 P0.2).

Pins the /metrics surface added on top of the psycopg_pool connection pool:
live occupancy gauges, pool timeout/discard counters, and transaction
count/duration counters rendered live from in-memory accumulators (runtime
transactions never write the observability table).
"""

import json
from contextlib import closing

import psycopg
import psycopg_pool
import pytest

from pg_test_helpers import schema_for_path, test_database_url
from proofmesh import metrics
from proofmesh.db import ProofMeshDB


@pytest.fixture
def db(tmp_path):
    with closing(ProofMeshDB(tmp_path / "pg_metrics.db")) as board:
        yield board


POOL_COUNTERS = (
    "proofmesh_pool_requests_total",
    "proofmesh_pool_queued_total",
    "proofmesh_pool_wait_ms_total",
    "proofmesh_pool_connections_created_total",
    "proofmesh_pool_connect_ms_total",
    "proofmesh_pool_get_timeout_total",
    "proofmesh_pool_release_discarded_total",
)


def _key(labels) -> str:
    """Hashable key for a proofmesh_metrics labels column."""
    return json.dumps(json.loads(labels), sort_keys=True)


def test_render_exposes_pool_gauges_and_counters(db):
    held = db.pool.acquire()
    try:
        body = metrics.render(db)
    finally:
        db.pool.release(held)
    assert '# TYPE proofmesh_pool_connections gauge' in body
    assert '# TYPE proofmesh_pool_max gauge' in body
    assert '# TYPE proofmesh_pool_waiting gauge' in body
    assert f'proofmesh_pool_max {db.pool.max_size}' in body
    in_use = next(line for line in body.splitlines()
                  if line.startswith('proofmesh_pool_connections{state="in_use"}'))
    assert int(in_use.rsplit(" ", 1)[1]) >= 1
    for name in POOL_COUNTERS:
        assert f"# TYPE {name} counter" in body
        assert any(line.startswith(name + " ") for line in body.splitlines())


def test_transaction_counters_render_live_without_persisting(db):
    for _ in range(2):
        with db.transaction() as conn:
            conn.execute("SELECT 1")
    with pytest.raises(RuntimeError):
        with db.transaction() as conn:
            conn.execute("SELECT 1")
            raise RuntimeError("business failure")
    body = metrics.render(db)
    assert 'proofmesh_db_transactions_total{mode="write",outcome="ok"} 2' in body
    assert 'proofmesh_db_transactions_total{mode="write",outcome="error"} 1' in body
    assert 'proofmesh_db_transaction_seconds_total{mode="write"} ' in body
    assert "# TYPE proofmesh_db_transaction_seconds_total counter" in body
    # Live counters are rendered without persisting: read-only CLI paths and
    # whole-DB snapshots keep seeing an unchanged database.
    with db.transaction(write=False) as conn:
        persisted = conn.execute(
            "SELECT count(*) FROM proofmesh_metrics WHERE name LIKE 'proofmesh_db_%'").fetchone()[0]
    assert persisted == 0


def test_pool_counts_get_timeouts(db, monkeypatch):
    def explode(timeout=None):
        raise psycopg_pool.PoolTimeout("boom")

    monkeypatch.setattr(db.pool._pool, "getconn", explode)
    with pytest.raises(psycopg_pool.PoolTimeout):
        db.pool.acquire()
    assert db.pool.stats()["get_timeouts"] == 1


def test_pool_counts_discarded_releases(db):
    conn = db.pool.acquire()
    conn.close()
    db.pool.release(conn)
    assert db.pool.stats()["release_discards"] == 1


def test_close_does_not_persist_transaction_metrics(tmp_path):
    path = tmp_path / "close_no_flush.db"
    schema = schema_for_path(str(path))
    db = ProofMeshDB(path)
    try:
        with db.transaction() as conn:
            conn.execute("SELECT 1")
        db.close()
    finally:
        db.close()  # idempotent; keeps cleanup_active happy
    with psycopg.connect(test_database_url(), autocommit=True) as raw:
        with raw.cursor() as cur:
            cur.execute(f'SET search_path TO "{schema}", public')
            cur.execute("SELECT count(*) FROM proofmesh_metrics "
                        "WHERE name LIKE 'proofmesh_db_%'")
            assert cur.fetchone()[0] == 0