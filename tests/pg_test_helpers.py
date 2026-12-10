"""PostgreSQL schema isolation harness for the ProofMesh test suite.

Maps legacy filesystem DB path arguments (such as ``tmp_path / "board.sqlite3"``
or ``":memory:"``) passed by unit tests to isolated, deterministic per-test
PostgreSQL schemas, while keeping production ``proofmesh.pg`` strictly PostgreSQL-only.
"""

from __future__ import annotations

from contextlib import contextmanager
import hashlib
import os
from pathlib import Path
import secrets
import threading
from urllib.parse import urlsplit

import psycopg

from proofmesh.db import ProofMeshDB
from proofmesh.pg import DBOperationalError, PGConnection, resolve_database_url, translate_sql, validate_schema_name

_RUN_TAG = secrets.token_hex(4)
_LOCK = threading.Lock()
_PATH_TO_SCHEMA: dict[str, str] = {}
_ACTIVE_SCHEMAS: set[str] = set()
_ACTIVE_DBS: list[ProofMeshDB] = []
_ORIGINAL_INIT = ProofMeshDB.__init__
_ORIGINAL_TRANSACTION = ProofMeshDB.transaction
_ORIGINAL_PG_EXECUTE = PGConnection.execute
_ORIGINAL_PG_EXECUTEMANY = PGConnection.executemany
_ORIGINAL_PG_EXECUTESCRIPT = PGConnection.executescript
_INSTALLED = False


def is_pg_dsn(value) -> bool:
    if value is None:
        return False
    return urlsplit(str(value).strip()).scheme.lower() in ("postgresql", "postgres")


def test_database_url() -> str:
    return resolve_database_url(os.getenv("PROOFMESH_DATABASE_URL") or os.getenv("DATABASE_URL"))


def schema_for_path(path, *, create: bool = True) -> str:
    """Return the deterministic isolated PostgreSQL schema for a test DB path."""
    raw = "" if path is None else str(path).strip()
    if raw in ("", ":memory:"):
        schema = validate_schema_name(f"pmt_{_RUN_TAG}_{secrets.token_hex(6)}")
        with _LOCK:
            _ACTIVE_SCHEMAS.add(schema)
        return schema
    key = str(Path(raw).expanduser().resolve())
    with _LOCK:
        schema = _PATH_TO_SCHEMA.get(key)
        if schema is None:
            digest = hashlib.sha256(key.encode("utf-8")).hexdigest()[:12]
            schema = validate_schema_name(f"pmt_{_RUN_TAG}_{digest}")
            if create:
                _PATH_TO_SCHEMA[key] = schema
                _ACTIVE_SCHEMAS.add(schema)
        elif create:
            _ACTIVE_SCHEMAS.add(schema)
    return schema


def pg_subprocess_env(path, base_env: dict[str, str] | None = None, *, create: bool = True) -> tuple[str, dict[str, str]]:
    """Return (dsn, env) so CLI subprocesses target the same isolated test schema."""
    dsn = test_database_url()
    schema = schema_for_path(path, create=create)
    env = dict(os.environ if base_env is None else base_env)
    env["PROOFMESH_DATABASE_URL"] = dsn
    env["PROOFMESH_DB_SCHEMA"] = schema
    return dsn, env


@contextmanager
def open_test_pg(path):
    """Open a raw PGConnection scoped to the isolated schema for ``path``."""
    dsn = test_database_url()
    schema = schema_for_path(path, create=True)
    with psycopg.connect(dsn, autocommit=False) as raw:
        with raw.cursor() as cur:
            cur.execute(f'CREATE SCHEMA IF NOT EXISTS "{schema}"')
            cur.execute(f'SET search_path TO "{schema}", public')
        conn = PGConnection(raw)
        try:
            yield conn
            raw.commit()
        except BaseException:
            raw.rollback()
            raise


def _schema_exists(dsn: str, schema: str) -> bool:
    with psycopg.connect(dsn, autocommit=True) as admin:
        with admin.cursor() as cur:
            cur.execute(
                "SELECT 1 FROM information_schema.schemata WHERE schema_name = %s",
                (schema,),
            )
            return cur.fetchone() is not None


def _patched_db_init(self, dsn=None, lease_ttl=None, *, initial_activity_ttl=None, read_only=False,
                     recover_submissions=False, schema=None, state_path=None, must_exist=False):
    if is_pg_dsn(dsn):
        _ORIGINAL_INIT(
            self,
            dsn,
            lease_ttl=lease_ttl,
            initial_activity_ttl=initial_activity_ttl,
            read_only=read_only,
            recover_submissions=recover_submissions,
            schema=schema,
            state_path=state_path,
            must_exist=must_exist,
        )
        with _LOCK:
            _ACTIVE_DBS.append(self)
        return

    base_dsn = test_database_url()
    raw = "" if dsn is None else str(dsn).strip()
    if schema is not None:
        resolved_schema = validate_schema_name(schema)
        if not (read_only or must_exist):
            with _LOCK:
                _ACTIVE_SCHEMAS.add(resolved_schema)
        resolved_state = state_path or (None if raw in ("", ":memory:") else raw)
    elif raw in ("", ":memory:"):
        resolved_schema = schema_for_path(":memory:", create=not (read_only or must_exist))
        resolved_state = state_path
    else:
        resolved_schema = schema_for_path(raw, create=not (read_only or must_exist))
        if (read_only or must_exist) and not _schema_exists(base_dsn, resolved_schema):
            if must_exist:
                raise ValueError(f"database does not exist: {raw}")
            raise DBOperationalError(f"database does not exist: {raw}")
        resolved_state = state_path or str(Path(raw).expanduser().resolve())
        if not (read_only or must_exist):
            with _LOCK:
                _ACTIVE_SCHEMAS.add(resolved_schema)

    _ORIGINAL_INIT(
        self,
        base_dsn,
        lease_ttl=lease_ttl,
        initial_activity_ttl=initial_activity_ttl,
        read_only=read_only,
        recover_submissions=recover_submissions,
        schema=resolved_schema,
        state_path=resolved_state,
        must_exist=must_exist,
    )
    with _LOCK:
        _ACTIVE_DBS.append(self)


def _format_traced_sql(pg_conn: PGConnection, sql: str, params=None) -> str:
    translated, bound = translate_sql(sql, params)
    if bound is None:
        return translated
    try:
        return psycopg.ClientCursor(pg_conn._raw).mogrify(translated, bound)
    except Exception:
        return translated


def _is_dml_sql(sql: str) -> bool:
    head = sql.lstrip().split(None, 1)
    return bool(head and head[0].upper() in ("INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE"))


def _patched_pg_execute(self: PGConnection, sql: str, params=None):
    owner = getattr(self, "_test_db", None)
    cb = getattr(owner, "_test_trace_callback", None) if owner is not None else None
    if cb is not None:
        cb(_format_traced_sql(self, sql, params))
    cur = _ORIGINAL_PG_EXECUTE(self, sql, params)
    if owner is not None and _is_dml_sql(sql) and cur.rowcount and cur.rowcount > 0:
        owner._test_total_changes = getattr(owner, "_test_total_changes", 0) + cur.rowcount
    return cur


def _patched_pg_executemany(self: PGConnection, sql: str, seq_of_params):
    owner = getattr(self, "_test_db", None)
    cb = getattr(owner, "_test_trace_callback", None) if owner is not None else None
    params_list = list(seq_of_params)
    if cb is not None:
        for item in params_list:
            cb(_format_traced_sql(self, sql, item))
    cur = _ORIGINAL_PG_EXECUTEMANY(self, sql, params_list)
    if owner is not None and _is_dml_sql(sql) and cur.rowcount and cur.rowcount > 0:
        owner._test_total_changes = getattr(owner, "_test_total_changes", 0) + cur.rowcount
    return cur


def _patched_pg_executescript(self: PGConnection, sql: str):
    owner = getattr(self, "_test_db", None)
    cb = getattr(owner, "_test_trace_callback", None) if owner is not None else None
    if cb is not None:
        cb(sql)
    return _ORIGINAL_PG_EXECUTESCRIPT(self, sql)


@contextmanager
def _patched_transaction(self: ProofMeshDB, write: bool = True, lock: str = "schema", lock_key: str | None = None):
    is_outer = getattr(self._local, "active", None) is None
    if write and is_outer and not self.read_only:
        cb = getattr(self, "_test_trace_callback", None)
        if cb is not None:
            cb("BEGIN IMMEDIATE")
    with _ORIGINAL_TRANSACTION(self, write=write, lock=lock, lock_key=lock_key) as pg_conn:
        pg_conn._test_db = self
        yield pg_conn


class _TestConnProxy:
    """Test-only adapter for historical unit tests that call ``db.conn.execute(...)``."""

    def __init__(self, db: ProofMeshDB):
        self._db = db

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        return False

    @property
    def in_transaction(self) -> bool:
        return getattr(self._db._local, "active", None) is not None

    @property
    def total_changes(self) -> int:
        return getattr(self._db, "_test_total_changes", 0)

    def set_trace_callback(self, callback):
        self._db._test_trace_callback = callback

    def _is_read_only_sql(self, sql: str) -> bool:
        head = sql.lstrip().split(None, 1)
        return bool(head and head[0].upper() in ("SELECT", "SHOW", "EXPLAIN"))

    def execute(self, sql: str, params=None):
        write = not self._db.read_only and not self._is_read_only_sql(sql)
        with self._db.transaction(write=write) as conn:
            return conn.execute(sql, params)

    def executemany(self, sql: str, seq_of_params):
        with self._db.transaction(write=True) as conn:
            return conn.executemany(sql, seq_of_params)

    def executescript(self, sql: str):
        with self._db.transaction(write=True) as conn:
            return conn.executescript(sql)

    def commit(self):
        pass

    def rollback(self):
        pass

    def iterdump(self):
        with self._db.transaction(write=False) as conn:
            tables = [
                row[0]
                for row in conn.execute(
                    "SELECT table_name FROM information_schema.tables "
                    "WHERE table_schema = current_schema() ORDER BY table_name"
                )
            ]
            for table in tables:
                for row in conn.execute(f'SELECT * FROM "{table}"'):
                    yield f"{table}: " + " | ".join(repr(v) for v in row)


def _get_test_conn(self: ProofMeshDB) -> _TestConnProxy:
    proxy = getattr(self, "_test_conn_proxy", None)
    if proxy is None:
        proxy = _TestConnProxy(self)
        self._test_conn_proxy = proxy
    return proxy


def install_harness() -> None:
    global _INSTALLED
    if not _INSTALLED:
        ProofMeshDB.__init__ = _patched_db_init
        ProofMeshDB.transaction = _patched_transaction
        ProofMeshDB.conn = property(_get_test_conn)
        PGConnection.execute = _patched_pg_execute
        PGConnection.executemany = _patched_pg_executemany
        PGConnection.executescript = _patched_pg_executescript
        _INSTALLED = True


def cleanup_active() -> None:
    with _LOCK:
        dbs = list(_ACTIVE_DBS)
        _ACTIVE_DBS.clear()
        schemas = list(_ACTIVE_SCHEMAS)
        _ACTIVE_SCHEMAS.clear()
        _PATH_TO_SCHEMA.clear()
    for db in dbs:
        try:
            if not getattr(db, "closed", True):
                db.close()
        except Exception:
            pass
    if not schemas:
        return
    try:
        dsn = test_database_url()
    except ValueError:
        return
    with psycopg.connect(dsn, autocommit=True) as admin:
        with admin.cursor() as cur:
            for schema in schemas:
                cur.execute(f'DROP SCHEMA IF EXISTS "{schema}" CASCADE')
