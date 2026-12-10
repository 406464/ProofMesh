"""PostgreSQL connection management, row adapter, and native JSONB helpers."""

from __future__ import annotations

from contextlib import contextmanager
from decimal import Decimal
import os
import re
import secrets
import threading
from typing import Any
from urllib.parse import urlsplit

import psycopg
import psycopg_pool
from psycopg import ClientCursor

DBError = psycopg.Error
DBIntegrityError = psycopg.IntegrityError
DBOperationalError = psycopg.OperationalError
DBProgrammingError = psycopg.ProgrammingError

DEFAULT_DATABASE_ENV = "PROOFMESH_DATABASE_URL"
SCHEMA_NAME_RE = re.compile(r"^[a-zA-Z_][a-zA-Z0-9_]{0,62}$")


def resolve_database_url(value=None) -> str:
    """Resolve and validate a PostgreSQL DSN from CLI/argument or environment."""
    raw = value
    if raw is None or str(raw).strip() == "":
        raw = os.getenv(DEFAULT_DATABASE_ENV) or os.getenv("DATABASE_URL") or ""
    dsn = str(raw).strip()
    if not dsn:
        raise ValueError(
            "PostgreSQL connection URL required: pass --database-url (or --db) "
            "or set PROOFMESH_DATABASE_URL / DATABASE_URL"
        )
    scheme = urlsplit(dsn).scheme.lower()
    if scheme not in ("postgresql", "postgres"):
        raise ValueError(
            f"ProofMesh requires PostgreSQL (postgresql://...); unsupported database target: {dsn!r}"
        )
    return dsn


def validate_schema_name(schema: str) -> str:
    if not isinstance(schema, str) or not SCHEMA_NAME_RE.fullmatch(schema):
        raise ValueError(f"invalid PostgreSQL schema name: {schema!r}")
    return schema


def _normalize_value(value: Any) -> Any:
    if isinstance(value, Decimal):
        if value == value.to_integral_value():
            return int(value)
        return float(value)
    if isinstance(value, memoryview):
        return value.tobytes()
    return value


class PGRow:
    """Row object supporting both column-name lookup and sequence unpacking."""

    __slots__ = ("_columns", "_values", "_index")

    def __init__(self, columns: tuple[str, ...], values: tuple[Any, ...], index: dict[str, int]):
        self._columns = columns
        self._values = values
        self._index = index

    def keys(self) -> tuple[str, ...]:
        return self._columns

    def __len__(self) -> int:
        return len(self._values)

    def __iter__(self):
        return iter(self._values)

    def __getitem__(self, key):
        if isinstance(key, str):
            try:
                return self._values[self._index[key]]
            except KeyError:
                raise KeyError(key) from None
        return self._values[key]

    def __contains__(self, item) -> bool:
        return item in self._values

    def __eq__(self, other) -> bool:
        if isinstance(other, PGRow):
            return self._values == other._values
        if isinstance(other, tuple):
            return self._values == other
        return NotImplemented

    def __repr__(self) -> str:
        return f"PGRow({dict(zip(self._columns, self._values))!r})"


def _pg_row_factory(cursor):
    if cursor.description is None:
        return lambda values: values
    columns = tuple(col.name for col in cursor.description)
    index = {name: i for i, name in enumerate(columns)}

    def make_row(values):
        normalized = tuple(_normalize_value(v) for v in values)
        return PGRow(columns, normalized, index)

    return make_row


def _adapt_param(value):
    # ProofMesh stores boolean flags in INTEGER (0/1) columns across the schema.
    return int(value) if isinstance(value, bool) else value


def translate_sql(sql: str, params=None) -> tuple[str, Any]:
    """Translate DB-API qmark (?) and named (:name) placeholders to psycopg format.

    Respects single-quoted string literals, double-quoted identifiers, dollar-quoted
    blocks ($$...$$), line comments (-- ...), and block comments (/* ... */).
    Also preserves PostgreSQL type casts (::type) and already-native %s / %(name)s.
    """
    if params is None:
        return sql, None

    is_mapping = isinstance(params, dict)
    if is_mapping:
        if not params:
            return sql, None
        adapted_params = {k: _adapt_param(v) for k, v in params.items()}
        seq_params = None
    else:
        seq_params = tuple(_adapt_param(v) for v in params)
        if not seq_params:
            return sql, None
        adapted_params = seq_params
    out: list[str] = []
    indexed_args: list[Any] | None = None
    i = 0
    n = len(sql)
    while i < n:
        ch = sql[i]
        # Single-quoted string literal
        if ch == "'":
            start = i
            i += 1
            while i < n:
                if sql[i] == "'":
                    if i + 1 < n and sql[i + 1] == "'":
                        i += 2
                        continue
                    i += 1
                    break
                i += 1
            seg = sql[start:i]
            out.append(seg.replace("%", "%%"))
            continue
        # Double-quoted identifier
        if ch == '"':
            start = i
            i += 1
            while i < n:
                if sql[i] == '"':
                    if i + 1 < n and sql[i + 1] == '"':
                        i += 2
                        continue
                    i += 1
                    break
                i += 1
            out.append(sql[start:i].replace("%", "%%"))
            continue
        # Line comment
        if ch == "-" and i + 1 < n and sql[i + 1] == "-":
            start = i
            nl = sql.find("\n", i)
            i = n if nl == -1 else nl + 1
            out.append(sql[start:i].replace("%", "%%"))
            continue
        # Block comment
        if ch == "/" and i + 1 < n and sql[i + 1] == "*":
            start = i
            end = sql.find("*/", i + 2)
            i = n if end == -1 else end + 2
            out.append(sql[start:i].replace("%", "%%"))
            continue
        # Dollar-quoted string ($tag$...$tag$)
        if ch == "$":
            m = re.match(r"\$[A-Za-z_0-9]*\$", sql[i:])
            if m:
                tag = m.group(0)
                end = sql.find(tag, i + len(tag))
                stop = n if end == -1 else end + len(tag)
                out.append(sql[i:stop].replace("%", "%%"))
                i = stop
                continue
        # Native psycopg placeholders (%s or %(name)s) vs literal %
        if ch == "%":
            if i + 1 < n and sql[i + 1] == "s":
                out.append("%s")
                i += 2
                continue
            if i + 1 < n and sql[i + 1] == "(":
                m = re.match(r"%\([A-Za-z_][A-Za-z0-9_]*\)s", sql[i:])
                if m:
                    out.append(m.group(0))
                    i += len(m.group(0))
                    continue
            if i + 1 < n and sql[i + 1] == "%":
                out.append("%%")
                i += 2
                continue
            out.append("%%")
            i += 1
            continue
        # Positional qmark placeholder (? or ?1)
        if ch == "?":
            m = re.match(r"\?([1-9][0-9]*)", sql[i:])
            if m and not is_mapping:
                idx = int(m.group(1)) - 1
                if indexed_args is None:
                    indexed_args = []
                indexed_args.append(seq_params[idx])
                out.append("%s")
                i += len(m.group(0))
                continue
            out.append("%s")
            i += 1
            continue
        # Named placeholder (:name), ignoring PostgreSQL casts (::type)
        if ch == ":":
            if i + 1 < n and sql[i + 1] == ":":
                out.append("::")
                i += 2
                continue
            prev = sql[i - 1] if i > 0 else ""
            m = re.match(r":([A-Za-z_][A-Za-z0-9_]*)", sql[i:])
            if m and prev != ":" and not prev.isalnum():
                out.append(f"%({m.group(1)})s")
                i += len(m.group(0))
                continue
        out.append(ch)
        i += 1

    final_sql = "".join(out)
    if indexed_args is not None:
        return final_sql, tuple(indexed_args)
    return final_sql, adapted_params


class PGCursor:
    """Thin cursor wrapper exposing fetchone/fetchall/rowcount/lastrowid/iteration."""

    __slots__ = ("_rows", "_pos", "rowcount", "lastrowid", "description")

    def __init__(self, rows: list[Any], rowcount: int, description, lastrowid=None):
        self._rows = rows
        self._pos = 0
        self.rowcount = rowcount
        self.description = description
        self.lastrowid = lastrowid

    def fetchone(self):
        if self._pos >= len(self._rows):
            return None
        row = self._rows[self._pos]
        self._pos += 1
        return row

    def fetchall(self):
        if self._pos == 0:
            self._pos = len(self._rows)
            return list(self._rows)
        rest = self._rows[self._pos:]
        self._pos = len(self._rows)
        return rest

    def __iter__(self):
        while self._pos < len(self._rows):
            row = self._rows[self._pos]
            self._pos += 1
            yield row


class PGConnection:
    """Per-transaction PostgreSQL connection wrapper."""

    def __init__(self, raw_conn: psycopg.Connection):
        self._raw = raw_conn

    def execute(self, sql: str, params=None) -> PGCursor:
        translated, bound = translate_sql(sql, params)
        with ClientCursor(self._raw, row_factory=_pg_row_factory) as cur:
            if bound is None:
                cur.execute(translated)
            else:
                cur.execute(translated, bound)
            rows = cur.fetchall() if cur.description is not None else []
            lastrowid = rows[0][0] if (len(rows) == 1 and len(rows[0]) >= 1) else None
            return PGCursor(rows, cur.rowcount, cur.description, lastrowid=lastrowid)

    def executemany(self, sql: str, seq_of_params) -> PGCursor:
        total = 0
        params_list = list(seq_of_params)
        if not params_list:
            return PGCursor([], 0, None)
        with ClientCursor(self._raw, row_factory=_pg_row_factory) as cur:
            for item in params_list:
                translated, bound = translate_sql(sql, item)
                cur.execute(translated, bound)
                if cur.rowcount and cur.rowcount > 0:
                    total += cur.rowcount
        return PGCursor([], total, None)

    def executescript(self, sql: str) -> None:
        with self._raw.cursor() as cur:
            cur.execute(sql)


class PGConnectionPool:
    """Thread-safe PostgreSQL connection pool with schema support.

    Backed by :class:`psycopg_pool.ConnectionPool`: connections are health-checked
    on checkout, broken or closed connections are replaced automatically, the pool
    is bounded by ``max_size`` with observable wait timeouts, and idle connections
    are reaped once unused for ``max_idle`` seconds. Pooled connections run in
    autocommit mode; callers own transaction boundaries.
    """

    def __init__(self, dsn: str, *, schema: str | None = None, max_size: int = 16, create_schema: bool = True):
        self.dsn = dsn
        self.schema = validate_schema_name(schema) if schema else None
        self.max_size = max(2, int(max_size))
        self.create_schema = bool(create_schema)
        self._closed = False
        self._counter_lock = threading.Lock()
        self._get_timeouts = 0
        self._release_discards = 0
        self._pool = psycopg_pool.ConnectionPool(
            conninfo=self.dsn,
            min_size=0,
            max_size=self.max_size,
            kwargs={"autocommit": True},
            configure=self._configure_connection,
            check=self._check_connection,
            name="proofmesh",
            open=True,
        )

    def _apply_schema(self, conn: psycopg.Connection, *, create: bool) -> None:
        if not self.schema:
            return
        with conn.cursor() as cur:
            if create and self.create_schema:
                cur.execute(f'CREATE SCHEMA IF NOT EXISTS "{self.schema}"')
            cur.execute(f'SET search_path TO "{self.schema}", public')

    def _configure_connection(self, conn: psycopg.Connection) -> None:
        self._apply_schema(conn, create=True)

    def _check_connection(self, conn: psycopg.Connection) -> None:
        # Re-arm search_path on every checkout (the previous pool did the same on
        # acquire) and act as the health check: a broken connection fails here and
        # the pool discards and replaces it.
        self._apply_schema(conn, create=False)

    def acquire(self) -> psycopg.Connection:
        if self._closed:
            raise DBOperationalError("database pool is closed")
        try:
            return self._pool.getconn()
        except psycopg_pool.PoolClosed as exc:
            raise DBOperationalError("database pool is closed") from exc
        except psycopg_pool.PoolTimeout:
            with self._counter_lock:
                self._get_timeouts += 1
            raise

    def release(self, conn: psycopg.Connection, *, discard: bool = False) -> None:
        if self._closed:
            self._close_quietly(conn)
            return
        if conn.closed or conn.broken:
            with self._counter_lock:
                self._release_discards += 1
        try:
            # The pool inspects transaction state and liveness on return: a broken
            # or closed connection is discarded and replaced, keeping its internal
            # counters correct. `discard` therefore only asks that the caller not
            # trust the connection for reuse; the next checkout health-checks it.
            self._pool.putconn(conn)
        except Exception:
            self._close_quietly(conn)

    @staticmethod
    def _close_quietly(conn) -> None:
        try:
            conn.close()
        except Exception:
            pass

    def close(self) -> None:
        self._closed = True
        self._pool.close()

    def stats(self) -> dict[str, int]:
        """Live pool occupancy and observability counters (metrics gauge source).

        Note: ``in_use`` derives from psycopg-pool's ``_nconns``, which also
        counts connections whose ``AddConnection`` task is still in flight, so
        it can read one higher than the number of checked-out connections for
        a few milliseconds while the pool is growing.
        """
        try:
            live = self._pool.get_stats()
        except Exception:
            return {}
        size = live.get("pool_size", 0)
        idle = live.get("pool_available", 0)
        return {
            "size": size,
            "idle": idle,
            "in_use": max(0, size - idle),
            "max": live.get("pool_max", self.max_size),
            "waiting": live.get("requests_waiting", 0),
            "requests": live.get("requests_num", 0),
            "queued": live.get("requests_queued", 0),
            "wait_ms": live.get("requests_wait_ms", 0),
            "connections_created": live.get("connections_num", 0),
            "connect_ms": live.get("connections_ms", 0),
            "get_timeouts": self._get_timeouts,
            "release_discards": self._release_discards,
        }

    def __del__(self):
        try:
            self.close()
        except Exception:
            pass


@contextmanager
def temporary_schema(dsn: str | None = None, *, prefix: str = "pm_tmp"):
    """Create an isolated PostgreSQL schema and drop it cleanly on exit."""
    resolved = resolve_database_url(dsn)
    name = validate_schema_name(f"{prefix}_{secrets.token_hex(6)}")
    with psycopg.connect(resolved, autocommit=True) as admin:
        admin.execute(f'CREATE SCHEMA "{name}"')
    try:
        yield resolved, name
    finally:
        with psycopg.connect(resolved, autocommit=True) as admin:
            admin.execute(f'DROP SCHEMA IF EXISTS "{name}" CASCADE')


PG_HELPER_FUNCTIONS = """
CREATE OR REPLACE FUNCTION add_tokens(a NUMERIC, b NUMERIC) RETURNS NUMERIC
LANGUAGE SQL IMMUTABLE AS $$
    SELECT COALESCE(a, 0) + COALESCE(b, 0);
$$;

CREATE OR REPLACE FUNCTION pm_json_valid(doc TEXT) RETURNS BOOLEAN
LANGUAGE plpgsql IMMUTABLE AS $$
BEGIN
    IF doc IS NULL THEN
        RETURN FALSE;
    END IF;
    PERFORM doc::jsonb;
    RETURN TRUE;
EXCEPTION WHEN invalid_text_representation THEN
    RETURN FALSE;
END;
$$;

CREATE OR REPLACE FUNCTION pm_json_extract_jsonb(doc TEXT, path TEXT) RETURNS JSONB
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    root JSONB;
    parts TEXT[];
BEGIN
    IF doc IS NULL OR path IS NULL THEN
        RETURN NULL;
    END IF;
    BEGIN
        root := doc::jsonb;
    EXCEPTION WHEN invalid_text_representation THEN
        RETURN NULL;
    END;
    IF path = '$' THEN
        RETURN root;
    END IF;
    IF left(path, 2) = '$.' THEN
        parts := string_to_array(substring(path FROM 3), '.');
    ELSE
        parts := string_to_array(path, '.');
    END IF;
    RETURN jsonb_extract_path(root, VARIADIC parts);
END;
$$;

CREATE OR REPLACE FUNCTION pm_json_text(doc TEXT, path TEXT) RETURNS TEXT
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    val JSONB;
    t TEXT;
BEGIN
    val := pm_json_extract_jsonb(doc, path);
    IF val IS NULL THEN
        RETURN NULL;
    END IF;
    t := jsonb_typeof(val);
    IF t = 'null' THEN
        RETURN NULL;
    ELSIF t = 'string' THEN
        RETURN val #>> '{}';
    ELSIF t = 'boolean' THEN
        RETURN CASE WHEN val = 'true'::jsonb THEN 'true' ELSE 'false' END;
    ELSE
        RETURN val::text;
    END IF;
END;
$$;

CREATE OR REPLACE FUNCTION pm_json_num(doc TEXT, path TEXT) RETURNS DOUBLE PRECISION
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    val JSONB;
    t TEXT;
BEGIN
    val := pm_json_extract_jsonb(doc, path);
    IF val IS NULL THEN
        RETURN NULL;
    END IF;
    t := jsonb_typeof(val);
    IF t = 'number' THEN
        RETURN (val::text)::double precision;
    ELSIF t = 'boolean' THEN
        RETURN CASE WHEN val = 'true'::jsonb THEN 1.0 ELSE 0.0 END;
    ELSIF t = 'string' THEN
        BEGIN
            RETURN (val #>> '{}')::double precision;
        EXCEPTION WHEN invalid_text_representation THEN
            RETURN NULL;
        END;
    END IF;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE FUNCTION pm_json_bool_int(doc TEXT, path TEXT) RETURNS INTEGER
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    val JSONB;
    t TEXT;
BEGIN
    val := pm_json_extract_jsonb(doc, path);
    IF val IS NULL THEN
        RETURN NULL;
    END IF;
    t := jsonb_typeof(val);
    IF t = 'boolean' THEN
        RETURN CASE WHEN val = 'true'::jsonb THEN 1 ELSE 0 END;
    ELSIF t = 'number' THEN
        RETURN CASE WHEN (val::text)::double precision <> 0 THEN 1 ELSE 0 END;
    END IF;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE FUNCTION pm_json_type(doc TEXT, path TEXT DEFAULT '$') RETURNS TEXT
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    val JSONB;
    t TEXT;
BEGIN
    val := pm_json_extract_jsonb(doc, path);
    IF val IS NULL THEN
        RETURN NULL;
    END IF;
    t := jsonb_typeof(val);
    IF t = 'boolean' THEN
        RETURN CASE WHEN val = 'true'::jsonb THEN 'true' ELSE 'false' END;
    ELSIF t = 'string' THEN
        RETURN 'text';
    ELSIF t = 'number' THEN
        RETURN CASE WHEN position('.' IN val::text) > 0 OR position('e' IN lower(val::text)) > 0 THEN 'real' ELSE 'integer' END;
    END IF;
    RETURN t;
END;
$$;

CREATE OR REPLACE FUNCTION pm_json_array_length(doc TEXT) RETURNS INTEGER
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    val JSONB;
BEGIN
    IF doc IS NULL THEN
        RETURN 0;
    END IF;
    BEGIN
        val := doc::jsonb;
    EXCEPTION WHEN invalid_text_representation THEN
        RETURN 0;
    END;
    IF jsonb_typeof(val) = 'array' THEN
        RETURN jsonb_array_length(val);
    END IF;
    RETURN 0;
END;
$$;

CREATE OR REPLACE FUNCTION pm_json_each(doc TEXT, path TEXT DEFAULT NULL)
RETURNS TABLE(key TEXT, value TEXT, type TEXT)
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    target JSONB;
    t TEXT;
BEGIN
    target := CASE WHEN path IS NULL THEN pm_json_extract_jsonb(doc, '$')
                   ELSE pm_json_extract_jsonb(doc, path) END;
    IF target IS NULL THEN
        RETURN;
    END IF;
    t := jsonb_typeof(target);
    IF t = 'array' THEN
        RETURN QUERY
        SELECT (elem.ord - 1)::text AS key,
               CASE
                   WHEN jsonb_typeof(elem.val) = 'null' THEN NULL
                   WHEN jsonb_typeof(elem.val) = 'string' THEN elem.val #>> '{}'
                   ELSE elem.val::text
               END AS value,
               CASE
                   WHEN jsonb_typeof(elem.val) = 'boolean' THEN CASE WHEN elem.val = 'true'::jsonb THEN 'true' ELSE 'false' END
                   WHEN jsonb_typeof(elem.val) = 'string' THEN 'text'
                   WHEN jsonb_typeof(elem.val) = 'number' THEN 'integer'
                   ELSE jsonb_typeof(elem.val)
               END AS type
        FROM jsonb_array_elements(target) WITH ORDINALITY AS elem(val, ord);
    ELSIF t = 'object' THEN
        RETURN QUERY
        SELECT kv.k AS key,
               CASE
                   WHEN jsonb_typeof(kv.v) = 'null' THEN NULL
                   WHEN jsonb_typeof(kv.v) = 'string' THEN kv.v #>> '{}'
                   ELSE kv.v::text
               END AS value,
               CASE
                   WHEN jsonb_typeof(kv.v) = 'boolean' THEN CASE WHEN kv.v = 'true'::jsonb THEN 'true' ELSE 'false' END
                   WHEN jsonb_typeof(kv.v) = 'string' THEN 'text'
                   WHEN jsonb_typeof(kv.v) = 'number' THEN 'integer'
                   ELSE jsonb_typeof(kv.v)
               END AS type
        FROM jsonb_each(target) AS kv(k, v);
    END IF;
END;
$$;
"""
