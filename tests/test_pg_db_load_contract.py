"""Contract tests for the `benchmark db-load` workload baseline (issue #285 P0.3).

Drives the concurrent claim/submit/heartbeat/cluster workload at a small
budget against real PostgreSQL and pins the output shape, the schema
lifecycle, and the CLI wiring.
"""

import argparse

import psycopg
import pytest

from pg_test_helpers import test_database_url
from proofmesh import benchmark


def _args(**overrides):
    values = dict(dsn=None, schema=None, workers=2, ops=6, seconds=None, only=None, keep=False)
    values.update(overrides)
    return argparse.Namespace(**values)


def test_db_load_runs_every_workload_and_reports_shape():
    result = benchmark.db_load(_args())
    assert result["status"] == "OK"
    assert result["workers"] == 2
    assert set(result["workloads"]) == {"claim", "submit", "heartbeat", "cluster"}
    for workload in result["workloads"].values():
        assert workload["ops"] > 0
        assert workload["seconds"] > 0
        assert workload["p50_ms"] is not None
        assert workload["qps"] is not None
        assert isinstance(workload["errors"], dict)
        assert isinstance(workload["error_samples"], dict)
    assert result["pool"]["max"] >= 2


def test_db_load_drops_its_schema_after_the_run():
    result = benchmark.db_load(_args(only="heartbeat"))
    schema = result["schema"]
    assert schema.startswith("pm_bench_")
    with psycopg.connect(test_database_url(), autocommit=True) as raw:
        with raw.cursor() as cur:
            cur.execute("SELECT 1 FROM information_schema.schemata WHERE schema_name=%s", (schema,))
            assert cur.fetchone() is None


def test_db_load_only_filter_runs_one_workload():
    result = benchmark.db_load(_args(only="cluster,heartbeat"))
    assert set(result["workloads"]) == {"cluster", "heartbeat"}


def test_db_load_rejects_unknown_workloads():
    with pytest.raises(ValueError, match="unknown db-load workloads"):
        benchmark.db_load(_args(only="bogus"))


def test_db_load_rejects_foreign_schema_names():
    # The cleanup drops the schema with CASCADE, so anything outside the
    # benchmark namespace must be refused before any connection is used
    # (reviewer: PR #339 — `--schema public` used to pass validation).
    for name in ("public", "mybench", "proofmesh_test"):
        with pytest.raises(ValueError, match="pm_bench_"):
            benchmark.db_load(_args(schema=name))


def test_db_load_refuses_preexisting_schema_and_leaves_it_intact():
    dsn = test_database_url()
    schema = "pm_bench_preexisting"
    with psycopg.connect(dsn, autocommit=True) as raw:
        with raw.cursor() as cur:
            cur.execute(f'DROP SCHEMA IF EXISTS "{schema}" CASCADE')
            cur.execute(f'CREATE SCHEMA "{schema}"')
            cur.execute(f'CREATE TABLE "{schema}".precious(id int primary key, note text)')
            cur.execute(f'INSERT INTO "{schema}".precious VALUES (1, %s)', ("do-not-lose",))
    try:
        with pytest.raises(ValueError, match="already exists"):
            benchmark.db_load(_args(schema=schema))
        with psycopg.connect(dsn, autocommit=True) as raw:
            with raw.cursor() as cur:
                cur.execute(f'SELECT note FROM "{schema}".precious WHERE id=1')
                assert cur.fetchone()[0] == "do-not-lose"
    finally:
        with psycopg.connect(dsn, autocommit=True) as raw:
            with raw.cursor() as cur:
                cur.execute(f'DROP SCHEMA IF EXISTS "{schema}" CASCADE')


def test_db_load_cli_wiring():
    with pytest.raises(SystemExit) as excinfo:
        benchmark.main(["db-load", "--help"])
    assert excinfo.value.code == 0