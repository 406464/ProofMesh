"""Contract tests for the psycopg_pool-backed PGConnectionPool (issue #285 P0.1).

These pin the public pool contract the transaction layer depends on:
acquire()/release(conn, discard=)/close(), autocommit connections, schema
search_path semantics, replacement of broken connections, and live
occupancy stats.
"""

import threading
import time
import uuid

import psycopg
import pytest

import pg_test_helpers
from proofmesh.pg import DBOperationalError, PGConnectionPool


def _schema() -> str:
    return pg_test_helpers.schema_for_path(f"pool_contract_{uuid.uuid4().hex}")


@pytest.fixture
def dsn() -> str:
    return pg_test_helpers.test_database_url()


@pytest.fixture
def pools():
    created = []

    def make(dsn, schema=None, **kwargs):
        pool = PGConnectionPool(dsn, schema=schema, **kwargs)
        created.append(pool)
        return pool

    yield make
    for pool in created:
        try:
            pool.close()
        except Exception:
            pass


def test_acquire_is_autocommit_and_arms_search_path(dsn, pools):
    schema = _schema()
    pool = pools(dsn, schema)
    conn = pool.acquire()
    try:
        assert conn.autocommit is True
        with conn.cursor() as cur:
            cur.execute("SELECT current_schema()")
            assert cur.fetchone()[0] == schema
    finally:
        pool.release(conn)


def test_acquire_without_schema(dsn, pools):
    pool = pools(dsn, None)
    conn = pool.acquire()
    try:
        assert conn.autocommit is True
        with conn.cursor() as cur:
            cur.execute("SELECT 1")
            assert cur.fetchone()[0] == 1
    finally:
        pool.release(conn)


def test_idle_connection_is_reused(dsn, pools):
    pool = pools(dsn, _schema())
    first = pool.acquire()
    pool.release(first)
    second = pool.acquire()
    try:
        assert second is first
    finally:
        pool.release(second)


def test_discard_release_keeps_pool_usable(dsn, pools):
    pool = pools(dsn, _schema())
    conn = pool.acquire()
    pool.release(conn, discard=True)
    fresh = pool.acquire()
    try:
        with fresh.cursor() as cur:
            cur.execute("SELECT 1")
            assert cur.fetchone()[0] == 1
    finally:
        pool.release(fresh)


def test_broken_connection_is_replaced(dsn, pools):
    pool = pools(dsn, _schema())
    conn = pool.acquire()
    conn.close()  # simulate a dropped connection behind the pool's back
    pool.release(conn, discard=True)
    fresh = pool.acquire()
    try:
        assert fresh is not conn
        with fresh.cursor() as cur:
            cur.execute("SELECT 1")
            assert cur.fetchone()[0] == 1
    finally:
        pool.release(fresh)


def test_close_makes_acquire_fail(dsn, pools):
    pool = pools(dsn, _schema())
    conn = pool.acquire()
    pool.close()
    pool.release(conn)  # releasing into a closed pool must not raise
    with pytest.raises(DBOperationalError, match="database pool is closed"):
        pool.acquire()


def test_stats_occupancy_accounting(dsn, pools):
    pool = pools(dsn, _schema(), max_size=4)
    first = pool.acquire()
    second = pool.acquire()
    busy = pool.stats()
    assert busy["in_use"] == 2
    assert busy["idle"] == 0
    assert busy["max"] == 4
    pool.release(first)
    pool.release(second)
    idle = pool.stats()
    assert idle["in_use"] == 0
    assert idle["idle"] == 2
    for key in ("size", "idle", "in_use", "max", "waiting", "requests",
                "queued", "wait_ms", "connections_created", "connect_ms"):
        assert key in idle


def test_max_size_has_a_floor_of_two(dsn, pools):
    pool = pools(dsn, _schema(), max_size=1)
    assert pool.max_size == 2
    assert pool.stats()["max"] == 2


def test_schemas_are_isolated_between_pools(dsn, pools):
    pool_a = pools(dsn, _schema())
    pool_b = pools(dsn, _schema())
    conn_a = pool_a.acquire()
    conn_b = pool_b.acquire()
    try:
        with conn_a.cursor() as cur:
            cur.execute("SELECT current_schema()")
            schema_a = cur.fetchone()[0]
        with conn_b.cursor() as cur:
            cur.execute("SELECT current_schema()")
            schema_b = cur.fetchone()[0]
        assert schema_a != schema_b
        with conn_a.cursor() as cur:
            cur.execute("CREATE TABLE IF NOT EXISTS pm_pool_probe(i int)")
        with conn_b.cursor() as cur:
            with pytest.raises(psycopg.ProgrammingError):
                cur.execute("SELECT * FROM pm_pool_probe")
    finally:
        pool_a.release(conn_a)
        pool_b.release(conn_b)


def test_existing_schema_pool_without_create(dsn, pools):
    schema = _schema()
    with psycopg.connect(dsn, autocommit=True) as admin:
        admin.execute(f'CREATE SCHEMA IF NOT EXISTS "{schema}"')
    pool = pools(dsn, schema, create_schema=False)
    conn = pool.acquire()
    try:
        with conn.cursor() as cur:
            cur.execute("SELECT current_schema()")
            assert cur.fetchone()[0] == schema
    finally:
        pool.release(conn)


def test_concurrent_acquire_release_roundtrips(dsn, pools):
    pool = pools(dsn, _schema(), max_size=8)
    errors = []

    def worker():
        try:
            for _ in range(20):
                conn = pool.acquire()
                try:
                    with conn.cursor() as cur:
                        cur.execute("SELECT 1")
                        assert cur.fetchone()[0] == 1
                finally:
                    pool.release(conn)
        except Exception as exc:  # noqa: BLE001 - reported below as a test failure
            errors.append(exc)

    threads = [threading.Thread(target=worker) for _ in range(8)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    assert not errors, f"concurrent pool roundtrips failed: {errors!r}"
    # _nconns counts connections that are "in the pool, out, being prepared",
    # so an AddConnection still in flight right after the last release reads as
    # in_use. Wait for the pool to quiesce; a real leak still fails after 2 s.
    deadline = time.monotonic() + 2.0
    stats = pool.stats()
    while stats["in_use"] > 0 and time.monotonic() < deadline:
        time.sleep(0.01)
        stats = pool.stats()
    assert stats["in_use"] == 0, f"phantom checked-out connection: {stats}"
    assert stats["size"] <= 8