"""Deterministic, offline search over an operator-built toolkit snapshot."""

import json
import re
from pathlib import Path, PurePosixPath

from .signatures import (MAX_QUERY_BYTES, MAX_RESULTS, MODULE_NAME, PAGE_BYTES, contains_local_path,
                         in_scope, json_bytes)


SCHEMA_VERSION = 1
MAX_ENTRIES = 2048
MAX_STRING_BYTES = 4096
MAX_ID_BYTES = 128
MAX_TAGS = 32
ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}")
REVISION = re.compile(r"[a-f0-9]{40}")
TOOLCHAIN = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:/+ -]{0,127}")
SOURCE_REPO = re.compile(r"https://[A-Za-z0-9][A-Za-z0-9._:/-]{0,255}")
KINDS = ("kit", "barrier")
CATALOG_POLICY = (
    "This offline snapshot is reference material. Lean compilation remains the correctness authority. "
    "Import a module only when importable_in_task=true; direct_import also requires observed verifier_ready=true."
)

KIT_REQUIRED = {"id", "kind", "stage", "summary"}
KIT_OPTIONAL = {"source_kind", "layer", "domain", "pure_mathlib", "symbols", "import", "imports",
                "axioms_ok", "doc_path", "path", "references"}
BARRIER_REQUIRED = {"id", "kind", "category", "status", "title", "summary"}
BARRIER_OPTIONAL = {"quantitative_barrier", "tags", "toolkit_symbols"}


def _text(value, field, *, required=True, maximum=MAX_STRING_BYTES, allow_local_path=False):
    if value is None and not required:
        return None
    if not isinstance(value, str) or not value.strip() or len(value.encode("utf-8")) > maximum:
        raise ValueError(f"invalid toolkit catalog {field}")
    if not allow_local_path and contains_local_path(value):
        raise ValueError(f"toolkit catalog {field} contains a local path")
    return value.strip()


def _optional_text(entry, field):
    if field not in entry:
        return
    value = entry[field]
    if contains_local_path(value):
        entry.pop(field)
        return
    entry[field] = _text(value, field)


def _relative_path(value, field):
    value = _text(value, field, maximum=1024)
    normalized = value.replace("\\", "/")
    path = PurePosixPath(normalized)
    if path.is_absolute() or ".." in path.parts or normalized.startswith(("/", "\\")):
        raise ValueError(f"invalid toolkit catalog {field}")
    return normalized


def _string_list(value, field, *, maximum_items=MAX_TAGS, item_bytes=1024):
    if (not isinstance(value, list) or len(value) > maximum_items or
            any(not isinstance(item, str) or not item.strip() or len(item.encode("utf-8")) > item_bytes
                or contains_local_path(item) for item in value)):
        raise ValueError(f"invalid toolkit catalog {field}")
    result = [item.strip() for item in value]
    if len(set(result)) != len(result):
        raise ValueError(f"duplicate toolkit catalog {field}")
    return result


def _validate_entry(raw):
    if not isinstance(raw, dict):
        raise ValueError("toolkit catalog entry must be an object")
    kind = raw.get("kind")
    if kind not in KINDS:
        raise ValueError("toolkit catalog kind must be kit or barrier")
    required = KIT_REQUIRED if kind == "kit" else BARRIER_REQUIRED
    allowed = required | (KIT_OPTIONAL if kind == "kit" else BARRIER_OPTIONAL)
    if not required <= raw.keys() or raw.keys() - allowed:
        raise ValueError(f"invalid {kind} fields")
    entry = dict(raw)
    if not isinstance(entry["id"], str) or not ID.fullmatch(entry["id"]):
        raise ValueError("invalid toolkit catalog id")
    for field in ("summary",):
        entry[field] = _text(entry[field], field)
    if kind == "kit":
        for field in ("source_kind", "layer", "domain"):
            _optional_text(entry, field)
        for field in ("doc_path", "path"):
            if field in entry:
                entry[field] = _relative_path(entry[field], field)
        entry["stage"] = _text(entry["stage"], "stage", maximum=128)
        if "symbols" in entry:
            entry["symbols"] = _string_list(entry["symbols"], "symbols", maximum_items=128)
        if "references" in entry:
            entry["references"] = _string_list(entry["references"], "references", maximum_items=32)
        if "import" in entry and (not isinstance(entry["import"], str) or not MODULE_NAME.fullmatch(entry["import"])):
            raise ValueError("invalid toolkit catalog import")
        if "imports" in entry:
            imports = _string_list(entry["imports"], "imports", maximum_items=64, item_bytes=256)
            if any(not MODULE_NAME.fullmatch(name) for name in imports):
                raise ValueError("invalid toolkit catalog imports")
            entry["imports"] = imports
        for field in ("pure_mathlib", "axioms_ok"):
            if field in entry and type(entry[field]) is not bool:
                raise ValueError(f"toolkit catalog {field} must be boolean")
    else:
        for field in ("category", "status"):
            entry[field] = _text(entry[field], field, maximum=128)
        entry["title"] = _text(entry["title"], "title", maximum=512)
        _optional_text(entry, "quantitative_barrier")
        for field in ("tags", "toolkit_symbols"):
            if field in entry:
                entry[field] = _string_list(entry[field], field, maximum_items=32)
    return entry


def _rank(entry, needle, tokens):
    entry_id = entry["id"].lower()
    symbols = [item.lower() for item in entry.get("symbols", entry.get("toolkit_symbols", []))]
    if entry_id == needle:
        return (0, entry_id)
    if any(symbol == needle or symbol.endswith("." + needle) for symbol in symbols):
        return (1, entry_id)
    modules = [entry.get("import", "")] + entry.get("imports", [])
    if any(module.lower() == needle or module.lower().endswith("." + needle) for module in modules if module):
        return (2, entry_id)
    labels = [entry.get("stage", ""), entry.get("category", ""), entry.get("status", ""),
              entry.get("layer", ""), entry.get("domain", ""), *entry.get("tags", []), *modules]
    if any(needle in str(label).lower() for label in labels if label):
        return (3, entry_id)
    if needle in entry_id or any(needle in symbol for symbol in symbols):
        return (4, entry_id)
    descriptions = [entry.get("title", ""), entry.get("summary", ""), entry.get("quantitative_barrier", "")]
    if any(needle in str(value).lower() for value in descriptions if value):
        return (5, entry_id)
    haystack = " ".join([entry_id, *symbols, *(str(value) for value in descriptions if value)]).lower()
    if tokens and all(token in haystack for token in tokens):
        return (6, entry_id)
    return None


def _minimal_entry(entry):
    summary = " ".join(entry["summary"].split())[:512]
    result = dict(id=entry["id"], kind=entry["kind"], summary=summary, compacted=True)
    if entry.get("import"):
        result["import"] = entry["import"]
    for field in ("category", "status", "stage"):
        if entry.get(field):
            result[field] = entry[field]
    for field in ("importable_in_task", "signature_index_ready", "verifier_ready_observed",
                  "verifier_ready", "reuse_mode"):
        if field in entry:
            result[field] = entry[field]
    return result


def validate_catalog_payload(payload):
    """Validate and normalize a complete catalogue payload for both builder and Host."""
    required = {"schema_version", "revision", "source_repo", "lean_toolchain", "mathlib_rev", "entries"}
    if not isinstance(payload, dict) or payload.keys() != required or payload["schema_version"] != SCHEMA_VERSION:
        raise ValueError("expected a toolkit catalog schema version 1 object")
    revision = payload["revision"]
    if not isinstance(revision, str) or not REVISION.fullmatch(revision):
        raise ValueError("invalid toolkit catalog revision")
    repo = payload["source_repo"]
    if not isinstance(repo, str) or not SOURCE_REPO.fullmatch(repo):
        raise ValueError("invalid toolkit catalog source_repo")
    toolchain = payload["lean_toolchain"]
    if not isinstance(toolchain, str) or not TOOLCHAIN.fullmatch(toolchain):
        raise ValueError("invalid toolkit catalog lean_toolchain")
    mathlib_rev = payload["mathlib_rev"]
    if mathlib_rev is not None and (not isinstance(mathlib_rev, str) or not REVISION.fullmatch(mathlib_rev)):
        raise ValueError("invalid toolkit catalog mathlib_rev")
    if not isinstance(payload["entries"], list) or not 0 < len(payload["entries"]) <= MAX_ENTRIES:
        raise ValueError("invalid toolkit catalog entries")
    entries = [_validate_entry(entry) for entry in payload["entries"]]
    if len({entry["id"] for entry in entries}) != len(entries):
        raise ValueError("duplicate toolkit catalog id")
    return dict(schema_version=SCHEMA_VERSION, revision=revision, source_repo=repo,
                lean_toolchain=toolchain, mathlib_rev=mathlib_rev, entries=entries)


def load_task_scope(conn, task_id):
    """Load one task's frozen import scope for catalogue annotations."""
    if task_id is None:
        return None
    row = conn.execute("""SELECT module_name,allowed_imports,overlay_pins FROM tasks WHERE task_id=?""",
                       (task_id,)).fetchone()
    if row is None:
        raise KeyError(task_id)
    task = dict(row)
    task["allowed_imports"] = json.loads(task["allowed_imports"])
    task["overlay_pins"] = json.loads(task["overlay_pins"] or "{}")
    return task


def annotate_entry(entry, task, *, signature_index_ready, verifier_ready=None):
    """Apply the shared task reuse annotation without inventing verifier coverage."""
    value = dict(entry)
    if entry["kind"] == "barrier":
        value["reuse_mode"] = "barrier_warning"
        return value
    module = entry.get("import")
    if module is None:
        value["reuse_mode"] = "reference_or_request_import"
        return value
    value["importable_in_task"] = bool(task and in_scope(
        module, task["allowed_imports"], task["module_name"]))
    value["signature_index_ready"] = bool(signature_index_ready(module))
    value["verifier_ready_observed"] = verifier_ready is not None
    value["verifier_ready"] = bool(verifier_ready(module)) if verifier_ready is not None else False
    value["reuse_mode"] = ("direct_import" if value["importable_in_task"] and value["verifier_ready_observed"]
                           and value["verifier_ready"] else "reference_or_request_import")
    return value


class ToolkitCatalog:
    def __init__(self, path=None):
        self.available = path is not None
        self.revision = None
        self.source_repo = None
        self.lean_toolchain = None
        self.mathlib_rev = None
        self.entries = []
        if path is None:
            return
        payload = json.loads(Path(path).read_text(encoding="utf-8"))
        payload = validate_catalog_payload(payload)
        self.revision = payload["revision"]
        self.source_repo = payload["source_repo"]
        self.lean_toolchain = payload["lean_toolchain"]
        self.mathlib_rev = payload["mathlib_rev"]
        self.entries = payload["entries"]

    def unavailable(self, task_id=None):
        return dict(available=False, task_id=task_id, entries=[], next_offset=None,
                    hint="No toolkit catalog is configured. Ask the Host operator to build one with "
                         "scripts/build_toolkit_catalog.py and restart with --toolkit-catalog.")

    def search(self, query, *, task_id=None, kind=None, stage=None, only_importable=False,
               limit=5, offset=0, annotate=None):
        if not isinstance(query, str) or not query.strip() or len(query.encode("utf-8")) > MAX_QUERY_BYTES:
            raise ValueError(f"query must be 1 to {MAX_QUERY_BYTES} UTF-8 bytes")
        if kind is not None and kind not in KINDS:
            raise ValueError("kind must be kit or barrier")
        if stage is not None and (not isinstance(stage, str) or not stage.strip() or len(stage.encode()) > 128):
            raise ValueError("invalid toolkit stage")
        if type(limit) is not int or not 1 <= limit <= MAX_RESULTS:
            raise ValueError(f"limit must be an integer from 1 to {MAX_RESULTS}")
        if type(offset) is not int or not 0 <= offset <= 2**63 - 1:
            raise ValueError("offset must be a nonnegative 63-bit integer")
        if type(only_importable) is not bool:
            raise ValueError("only_importable must be boolean")
        needle = " ".join(query.lower().split())
        tokens = re.findall(r"\w+|[^\w\s]+", needle)
        matches = []
        for entry in self.entries:
            if kind is not None and entry["kind"] != kind:
                continue
            if stage is not None and entry.get("stage") != stage:
                continue
            rank = _rank(entry, needle, tokens)
            if rank is not None:
                matches.append((rank, entry))
        matches.sort(key=lambda item: item[0])
        annotated = []
        for _, entry in matches:
            value = annotate(entry) if annotate is not None else dict(entry)
            if only_importable and (not value.get("import") or
                                    (task_id is not None and not value.get("importable_in_task", False))):
                continue
            annotated.append(value)
        result = dict(available=True, schema_version=SCHEMA_VERSION, revision=self.revision,
                      source_repo=self.source_repo, lean_toolchain=self.lean_toolchain,
                      mathlib_rev=self.mathlib_rev, task_id=task_id, catalog_policy=CATALOG_POLICY,
                      entries=[], next_offset=None)
        if offset >= len(annotated):
            return result
        for index, entry in enumerate(annotated[offset:offset + limit], start=offset):
            candidate = dict(result, entries=[*result["entries"], entry],
                             next_offset=index + 1 if index + 1 < len(annotated) else None)
            if json_bytes(candidate) > PAGE_BYTES:
                if result["entries"]:
                    break
                compact = _minimal_entry(entry)
                candidate = dict(result, entries=[compact],
                                 next_offset=index + 1 if index + 1 < len(annotated) else None)
            if json_bytes(candidate) > PAGE_BYTES:
                break
            result = candidate
        return result
