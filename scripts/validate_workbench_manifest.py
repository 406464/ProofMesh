#!/usr/bin/env python3
"""Static validator for ProofMesh workbench manifests (bench.json).

Two profiles are supported:

* ``strict`` (default): satisfies both the Host checks in
  ``rust/crates/pm-domain/src/projects.rs`` (``BenchManifest::validate_for``)
  and the cross-repo ``workbench-v1`` offline contract as implemented by
  ``ProofMesh-Bench-Config``. The only extra requirements over the Host are
  the ones the offline component enforces: every ``work_kinds`` entry carries
  a ``label`` and every ``delivery_kinds`` entry carries an
  ``auto_verify_capability``, and the manifest file stays within 64 KiB.
* ``host``: mirrors only the Host-side checks. The Host keeps the kind tables
  extensible, so legacy minimal entries such as ``{}`` (or a delivery kind
  with only ``auto_accept_on_verify_pass: false``) remain bindable even though
  the offline component would reject them.

This script is a static check. It does not contact a Host, does not replace
the Host's own validation (HTTP 400 ``invalid_project_json`` /
``invalid_project_request``), and does not prove that a binding will succeed at
runtime.

Usage:
    python scripts/validate_workbench_manifest.py <bench.json> [<bench.json> ...]
    python scripts/validate_workbench_manifest.py --host-only bench.json
    python scripts/validate_workbench_manifest.py --bench-id config-demo bench.json
"""

from __future__ import annotations

import argparse
import json
import sys
import unicodedata
from pathlib import Path

SCHEMA_VERSION = 1
IDENT_MAX_BYTES = 128
MAX_KINDS = 64
MAX_CAPABILITIES_PER_DELIVERY_KIND = 64
# workbench-v1 / Bench-Config and Host label rule:
# 1..=128 characters, non-blank, no control characters.
TEXT_MAX_CHARS = 128
# Host route body limit is 128 KiB; Bench-Config caps a manifest file at 64 KiB.
HOST_MAX_BODY_BYTES = 128 * 1024
CONTRACT_MAX_MANIFEST_BYTES = 64 * 1024

TOP_LEVEL_FIELDS = (
    "schema_version",
    "bench_id",
    "version",
    "display_name",
    "work_kinds",
    "delivery_kinds",
)
DELIVERY_KIND_FIELDS = (
    "auto_verify_capability",
    "capabilities",
    "auto_accept_on_verify_pass",
)
IDENT_BYTES = frozenset(
    b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_:."
)


class DuplicateKey(ValueError):
    """Raised when a JSON object repeats a key."""


def _no_duplicate_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise DuplicateKey(key)
        result[key] = value
    return result


def is_identifier(value) -> bool:
    """Mirror pm-domain's `id()`: 1..=128 ASCII bytes of [A-Za-z0-9-_:.], not . or .."""
    if not isinstance(value, str):
        return False
    raw = value.encode("utf-8")
    if not (1 <= len(raw) <= IDENT_MAX_BYTES):
        return False
    if value in (".", ".."):
        return False
    return all(byte in IDENT_BYTES for byte in raw)


def is_control(ch: str) -> bool:
    return unicodedata.category(ch) == "Cc"


def contract_text_ok(value) -> bool:
    """Mirror Bench-Config's `text_ok`: 1..=128 chars, non-blank, no control chars."""
    if not isinstance(value, str):
        return False
    if not (1 <= len(value) <= TEXT_MAX_CHARS):
        return False
    if value.strip() == "":
        return False
    return not any(is_control(ch) for ch in value)


def json_ok(value) -> bool:
    """Mirror pm-domain's `json_ok`: no NUL code point in keys or strings."""
    if isinstance(value, str):
        return "\0" not in value
    if isinstance(value, list):
        return all(json_ok(item) for item in value)
    if isinstance(value, dict):
        return all("\0" not in key and json_ok(item) for key, item in value.items())
    return True


def zero_version(value: str) -> bool:
    """Bench-Config: versions such as 0, 0.0, 0.0.0 are not usable."""
    parts = value.split(".")
    return all(part != "" and all(ch == "0" for ch in part) for part in parts)


def add(errors: list[str], message: str) -> None:
    errors.append(message)


def validate_manifest(data, profile: str, expect_bench: str | None = None) -> list[str]:
    errors: list[str] = []
    strict = profile == "strict"

    if not isinstance(data, dict):
        return ["top-level JSON value must be an object"]

    keys = set(data)
    for key in sorted(keys - set(TOP_LEVEL_FIELDS)):
        add(errors, f"unknown top-level field {key!r} (Host rejects it via deny_unknown_fields)")
    for key in TOP_LEVEL_FIELDS:
        if key not in keys:
            add(errors, f"missing required field {key!r}")

    # schema_version
    if "schema_version" in data:
        value = data["schema_version"]
        if isinstance(value, bool) or not isinstance(value, int):
            add(errors, f"schema_version: must be integer {SCHEMA_VERSION} (got {value!r})")
        elif value != SCHEMA_VERSION:
            add(errors, f"schema_version: must be {SCHEMA_VERSION} (got {value!r})")

    # bench_id
    if "bench_id" in data:
        value = data["bench_id"]
        if not isinstance(value, str):
            add(errors, "bench_id: must be a string")
        elif not is_identifier(value):
            add(
                errors,
                "bench_id: must be 1..=128 ASCII letters/digits/-_:. and not '.' or '..' "
                f"(got {value!r})",
            )
        elif expect_bench is not None and value != expect_bench:
            add(
                errors,
                f"bench_id: manifest declares {value!r} but the binding path expects "
                f"{expect_bench!r} (Host returns invalid_project_request)",
            )

    # version
    if "version" in data:
        value = data["version"]
        if not isinstance(value, str):
            add(errors, "version: must be a string")
        elif not is_identifier(value):
            add(
                errors,
                "version: must be 1..=128 ASCII letters/digits/-_:. and not '.' or '..' "
                f"(got {value!r})",
            )
        elif zero_version(value):
            add(errors, f"version: must not be a zero version such as 0/0.0/0.0.0 (got {value!r})")

    # display_name
    if "display_name" in data:
        value = data["display_name"]
        if not isinstance(value, str):
            add(errors, "display_name: must be a string")
        elif not contract_text_ok(value):
            add(
                errors,
                f"display_name: must be 1..={TEXT_MAX_CHARS} characters, non-blank, "
                "without control characters",
            )

    # work_kinds
    work_kinds = data.get("work_kinds")
    if "work_kinds" in data:
        if not isinstance(work_kinds, dict):
            add(errors, "work_kinds: must be an object mapping kind name -> metadata object")
        else:
            if not (1 <= len(work_kinds) <= MAX_KINDS):
                add(
                    errors,
                    f"work_kinds: must contain 1..={MAX_KINDS} kinds (got {len(work_kinds)})",
                )
            for name, meta in work_kinds.items():
                where = f"work_kinds.{name}"
                if not is_identifier(name):
                    add(
                        errors,
                        f"{where}: kind name must be 1..=128 ASCII letters/digits/-_:. "
                        "and not '.' or '..'",
                    )
                if not isinstance(meta, dict):
                    add(errors, f"{where}: metadata must be a JSON object")
                    continue
                if not json_ok(meta):
                    add(errors, f"{where}: must not contain NUL characters in keys or strings")
                for key in sorted(set(meta) - {"label"}):
                    add(
                        errors,
                        f"{where}.{key}: unknown field (only optional 'label' is allowed)",
                    )
                if "label" not in meta:
                    if strict:
                        add(
                            errors,
                            f"{where}.label: missing "
                            "(contract profile / offline component requires it; "
                            "Host alone allows legacy minimal entries such as {})",
                        )
                elif not contract_text_ok(meta["label"]):
                    add(
                        errors,
                        f"{where}.label: must be 1..={TEXT_MAX_CHARS} characters, non-blank, "
                        "without control characters",
                    )

    # delivery_kinds
    delivery_kinds = data.get("delivery_kinds")
    if "delivery_kinds" in data:
        if not isinstance(delivery_kinds, dict):
            add(errors, "delivery_kinds: must be an object mapping kind name -> metadata object")
        else:
            if not (1 <= len(delivery_kinds) <= MAX_KINDS):
                add(
                    errors,
                    f"delivery_kinds: must contain 1..={MAX_KINDS} kinds (got {len(delivery_kinds)})",
                )
            for name, meta in delivery_kinds.items():
                where = f"delivery_kinds.{name}"
                if not is_identifier(name):
                    add(
                        errors,
                        f"{where}: kind name must be 1..=128 ASCII letters/digits/-_:. "
                        "and not '.' or '..'",
                    )
                if not isinstance(meta, dict):
                    add(errors, f"{where}: metadata must be a JSON object")
                    continue
                if not json_ok(meta):
                    add(errors, f"{where}: must not contain NUL characters in keys or strings")

                for key in sorted(set(meta) - set(DELIVERY_KIND_FIELDS)):
                    add(
                        errors,
                        f"{where}.{key}: unknown field (only auto_verify_capability, "
                        "capabilities, auto_accept_on_verify_pass are allowed)",
                    )

                # Host rule (both profiles): auto_accept_on_verify_pass may only
                # be omitted or literally false.
                if "auto_accept_on_verify_pass" in meta:
                    flag = meta["auto_accept_on_verify_pass"]
                    if flag is not False:
                        add(
                            errors,
                            f"{where}.auto_accept_on_verify_pass: must be omitted or false "
                            f"(got {json.dumps(flag, ensure_ascii=False)})",
                        )

                primary = meta.get("auto_verify_capability")
                if "auto_verify_capability" not in meta:
                    if strict:
                        add(
                            errors,
                            f"{where}.auto_verify_capability: missing "
                            "(contract profile / offline component requires a primary "
                            "capability identifier; Host alone allows legacy minimal entries)",
                        )
                elif not is_identifier(primary):
                    add(
                        errors,
                        f"{where}.auto_verify_capability: must be a capability identifier "
                        f"(1..=128 ASCII letters/digits/-_:., got {primary!r})",
                    )

                if "capabilities" in meta:
                    caps = meta["capabilities"]
                    if not isinstance(caps, list):
                        add(errors, f"{where}.capabilities: must be an array of identifiers")
                    else:
                        if len(caps) > MAX_CAPABILITIES_PER_DELIVERY_KIND:
                            add(
                                errors,
                                f"{where}.capabilities: at most "
                                f"{MAX_CAPABILITIES_PER_DELIVERY_KIND} entries (got {len(caps)})",
                            )
                        seen = set()
                        for index, cap in enumerate(caps):
                            item = f"{where}.capabilities[{index}]"
                            if not is_identifier(cap):
                                add(
                                    errors,
                                    f"{item}: must be a capability identifier "
                                    f"(1..=128 ASCII letters/digits/-_:., got {cap!r})",
                                )
                                continue
                            if cap in seen:
                                add(errors, f"{item}: duplicate capability {cap!r}")
                            if isinstance(primary, str) and cap == primary:
                                add(
                                    errors,
                                    f"{item}: repeats auto_verify_capability {cap!r}",
                                )
                            seen.add(cap)

    return errors


def validate_file(path: Path, profile: str, expect_bench: str | None) -> list[str]:
    try:
        raw = path.read_bytes()
    except OSError as exc:
        return [f"cannot read file: {exc}"]

    limit = CONTRACT_MAX_MANIFEST_BYTES if profile == "strict" else HOST_MAX_BODY_BYTES
    if len(raw) > limit:
        which = "manifest" if profile == "strict" else "route body"
        return [f"{which} is {len(raw)} bytes; limit is {limit} bytes"]

    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        return [f"file is not valid UTF-8: {exc}"]
    try:
        data = json.loads(text, object_pairs_hook=_no_duplicate_keys)
    except DuplicateKey as exc:
        return [f"duplicate JSON object key {exc.args[0]!r}"]
    except json.JSONDecodeError as exc:
        return [f"invalid JSON: {exc}"]

    return validate_manifest(data, profile, expect_bench)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Static validator for ProofMesh workbench manifests (bench.json). "
            "Does not contact a Host and does not replace Host validation."
        )
    )
    parser.add_argument("manifests", nargs="+", help="bench.json file(s) to validate")
    parser.add_argument(
        "--profile",
        choices=("strict", "host"),
        default="strict",
        help=(
            "strict (default): Host rules + workbench-v1/Bench-Config contract rules; "
            "host: Host-side rules only"
        ),
    )
    parser.add_argument(
        "--host-only",
        action="store_true",
        help="shortcut for --profile host (Host-side validation only)",
    )
    parser.add_argument(
        "--bench-id",
        metavar="ID",
        help="also require bench_id to equal ID (the {bench} segment of the PUT path)",
    )
    args = parser.parse_args(argv)
    profile = "host" if args.host_only else args.profile

    failed = False
    for name in args.manifests:
        path = Path(name)
        errors = validate_file(path, profile, args.bench_id)
        if errors:
            failed = True
            print(f"FAIL {name}", file=sys.stderr)
            for message in errors:
                print(f"  - {message}", file=sys.stderr)
        else:
            print(f"OK {name}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
