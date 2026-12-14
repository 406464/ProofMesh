#!/usr/bin/env python3
"""Reproducible finite parity controls for Goldbach research candidates.

The output is an experiment record, never a proof artifact. No third-party
packages, network access, or ProofMesh credentials are required.
"""

import argparse
from array import array
import hashlib
import json
import math
import re
import time
from pathlib import Path


SCHEMA = 1
MAX_N = 10_000_000
PROBES = ("reflection_mobius", "bilinear_type2", "short_interval_entropy")
DEFAULT_ROUGHNESS = (0.15, 0.25)
OPTION_FIELDS = {
    "reflection_mobius": {"shift", "statistic", "small_prime_cutoff"},
    "bilinear_type2": {"alpha", "beta", "m_exp"},
    "short_interval_entropy": {"window", "offset"},
}
REFERENCE_KIT_ID = "short2-finite-variance-transfer"


def _contains_local_path(value):
    if "file://" in value:
        return True
    # Mirror `pm_service::mcp::signatures::contains_local_path` byte for byte so a
    # candidate accepted here can never be rejected later by Rust `ToolkitCatalog`.
    data = value.encode("utf-8")
    length = len(data)
    ascii_ws = b" \t\n\x0c\r"

    def is_boundary(index):
        if index == 0:
            return True
        previous = data[index - 1]
        return previous in ascii_ws or previous in b"(\"'="

    for index in range(length):
        if not is_boundary(index):
            continue
        byte = data[index]
        if (index + 2 < length
                and ((65 <= byte <= 90) or (97 <= byte <= 122))
                and data[index + 1] == 58
                and data[index + 2] in (92, 47)
                and index + 3 < length
                and data[index + 3] not in ascii_ws):
            return True
        if (index + 2 < length and byte == 92 and data[index + 1] == 92
                and data[index + 2] not in ascii_ws):
            rest = data[index + 2:].decode("utf-8")
            token = rest.split(maxsplit=1)[0] if rest.split() else ""
            if "\\" in token:
                return True
        if (byte == 47 and index + 1 < length and data[index + 1] not in ascii_ws
                and data[index + 1] != 47):
            rest = data[index + 1:].decode("utf-8")
            token = rest.split(maxsplit=1)[0] if rest.split() else ""
            first_segment, separator, _ = token.partition("/")
            if separator and first_segment:
                return True
            if any(token.endswith(extension) for extension in (
                    ".lean", ".json", ".md", ".toml", ".txt", ".yaml", ".yml")):
                return True
    return False


def _catalog_text(value, field, limit=4096):
    if (not isinstance(value, str) or not value.strip() or
            len(value.encode("utf-8")) > limit or _contains_local_path(value)):
        raise ValueError(f"invalid catalog {field}")


def _validate_candidate_catalog_fields(spec):
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}", spec["id"]):
        raise ValueError("invalid catalog id")
    for field in ("statement", "target_task", "target_node", "deduction", "required_saving"):
        _catalog_text(spec[field], field)
    missing = spec["missing_inputs"]
    if not 1 <= len(missing) <= 32:
        raise ValueError("invalid catalog missing_inputs")
    for item in missing:
        _catalog_text(item, "missing_inputs", 1024)
    if len({item.strip() for item in missing}) != len(missing):
        raise ValueError("duplicate catalog missing_inputs")


def _reject_json_constant(value):
    raise ValueError(f"non-finite JSON constant: {value}")


def load_candidate(path):
    # Git's Windows checkout may use CRLF even when the committed JSON uses LF.
    if Path(path).stat().st_size > 1_000_000:
        raise ValueError("candidate JSON exceeds 1 MB")
    raw = Path(path).read_bytes().replace(b"\r\n", b"\n")
    spec = json.loads(raw, parse_constant=_reject_json_constant)
    required = {
        "schema_version", "id", "statement", "target_task", "target_node",
        "node_version", "mode", "even_n", "deduction", "required_saving",
        "missing_inputs", "proof_status",
    }
    if not isinstance(spec, dict) or not required <= spec.keys():
        raise ValueError("candidate lacks route or statement fields")
    legacy = (
        type(spec["schema_version"]) is int
        and spec["schema_version"] == SCHEMA
        and spec["mode"] == "prime_liouville_shift"
    )
    probe = (
        type(spec["schema_version"]) is int
        and spec["schema_version"] == 2
        and spec["mode"] == "probe"
    )
    if not (legacy or probe):
        raise ValueError("unsupported candidate schema or mode")
    if probe and "probe_type" not in spec:
        raise ValueError("probe_type is required for schema 2")
    if legacy and "probe_type" in spec:
        raise ValueError("probe_type requires schema 2")
    if spec["proof_status"] != "numerical":
        raise ValueError("finite experiments must have numerical proof_status")
    for key in ("id", "statement", "target_task", "target_node", "deduction",
                "required_saving"):
        if not isinstance(spec[key], str) or not spec[key].strip():
            raise ValueError(f"invalid {key}")
    if type(spec["node_version"]) is not int or spec["node_version"] < 1:
        raise ValueError("invalid node_version")
    if not isinstance(spec["missing_inputs"], list) or not spec["missing_inputs"]:
        raise ValueError("missing_inputs must be a nonempty list")
    _validate_candidate_catalog_fields(spec)
    values = spec["even_n"]
    if (not isinstance(values, list) or not values
            or any(type(n) is not int or n < 8 or n > MAX_N or n % 2 for n in values)
            or values != sorted(set(values))):
        raise ValueError(f"even_n must be sorted distinct even integers in [8, {MAX_N}]")
    return spec, hashlib.sha256(raw).hexdigest()


def arithmetic_tables(limit, *, deadline=None):
    """Smallest-prime-factor sieve and exact Liouville signs through limit."""
    spf = array("I", [0]) * (limit + 1)
    primes = []
    for n in range(2, limit + 1):
        if deadline is not None and n % 16384 == 0 and time.monotonic() > deadline:
            raise TimeoutError("research time limit exceeded during sieve")
        if spf[n] == 0:
            spf[n] = n
            primes.append(n)
        for p in primes:
            product = p * n
            if product > limit or p > spf[n]:
                break
            spf[product] = p
    lam = array("b", [0]) * (limit + 1)
    lam[1] = 1
    for n in range(2, limit + 1):
        if deadline is not None and n % 16384 == 0 and time.monotonic() > deadline:
            raise TimeoutError("research time limit exceeded during Liouville table")
        lam[n] = -lam[n // spf[n]]
    return spf, lam


def row(n, spf, lam, *, deadline=None):
    # Restrict both samples to odd candidates 3 <= p < N. The parity control
    # is nu_+(p)=1+lambda(p), and its mass is matched to the prime mass.
    prime_mass = prime_signed = control_mass = control_signed = 0.0
    prime_count = control_count = 0
    for p in range(3, n, 2):
        if deadline is not None and p % 16384 == 3 and time.monotonic() > deadline:
            raise TimeoutError("research time limit exceeded")
        sign = lam[n - p]
        if spf[p] == p:
            weight = math.log(p)
            prime_mass += weight
            prime_signed += weight * sign
            prime_count += 1
        control = 1 + lam[p]
        control_mass += control
        control_signed += control * sign
        if control:
            control_count += 1
    if prime_mass <= 0 or control_mass <= 0:
        raise ValueError("sample has zero prime or control mass")
    prime_mean = prime_signed / prime_mass
    control_mean = control_signed / control_mass
    return {
        "N": n, "prime_count": prime_count, "control_support_count": control_count,
        "prime_log_mass": prime_mass, "nu_plus_mass": control_mass,
        "nu_plus_scale_to_prime_mass": prime_mass / control_mass,
        "prime_signed_mean": prime_mean, "nu_plus_signed_mean": control_mean,
        "separation": prime_mean - control_mean,
        "normalization": "both signed sums divided by their own total weight on odd 3<=p<N",
    }


def run(path, *, deadline=None):
    spec, sha = load_candidate(path)
    if spec["schema_version"] == 2:
        return run_probe(spec, sha, deadline=deadline)
    spf, lam = arithmetic_tables(max(spec["even_n"]), deadline=deadline)
    rows = [row(n, spf, lam, deadline=deadline) for n in spec["even_n"]]
    return {
        "schema_version": SCHEMA, "candidate_id": spec["id"],
        "candidate_sha256": sha, "statement": spec["statement"],
        "target_task": spec["target_task"], "target_node": spec["target_node"],
        "node_version": spec["node_version"], "deduction": spec["deduction"],
        "required_saving": spec["required_saving"],
        "missing_inputs": spec["missing_inputs"], "proof_status": "numerical",
        "method": "exact integer Liouville sieve; log-weighted primes; matched-mass 1+lambda control",
        "quantifiers_tested": "only listed finite even N; no uniform or asymptotic inference",
        "rows": rows,
    }


def _normalize_thresholds(thresholds):
    if isinstance(thresholds, int):
        return [thresholds]
    return list(thresholds)


def _mean_mass(total, mass):
    return (total / mass if mass else None, mass)


def _reflection(n, spf, lam, thresholds, spec, deadline):
    zs = _normalize_thresholds(thresholds)
    prime_mass = prime_signed = global_mass = global_signed = 0.0
    rough_masses = [0.0] * len(zs)
    rough_signed = [0.0] * len(zs)
    shift = spec.get("shift", 0)
    small_factor = spec.get("statistic") == "small_factor"
    cutoff = spec.get("small_prime_cutoff", 3)
    lam_max = len(lam) - 1
    for k in range(3, n, 2):
        if k % 16384 == 3 and time.monotonic() > deadline:
            raise TimeoutError("research time limit exceeded")
        reflected = n + shift - k
        if reflected < 1 or reflected > lam_max:
            continue
        sign = (1 if spf[k] <= cutoff else -1) if small_factor else lam[reflected]
        p_fac = spf[k]
        if p_fac == k:
            weight = math.log(k)
            prime_mass += weight
            prime_signed += weight * sign
        elif lam[k] == 1:
            global_mass += 2.0
            global_signed += 2.0 * sign
            for idx, z in enumerate(zs):
                if p_fac > max(2, z):
                    rough_masses[idx] += 2.0
                    rough_signed[idx] += 2.0 * sign
    prime_pair = _mean_mass(prime_signed, prime_mass)
    global_pair = _mean_mass(global_signed, global_mass)
    rough_pairs = [_mean_mass(s, m) for s, m in zip(rough_signed, rough_masses)]
    detail = {
        "residue_mod_6": n % 6,
        "shift": shift,
        "prime_variance": 1 - prime_pair[0] ** 2 if prime_pair[0] is not None else None,
    }
    return (prime_pair, global_pair, rough_pairs), detail


def _bilinear(n, spf, lam, thresholds, spec, deadline):
    """Shifted Type II bilinear diagnostic on r = N - m*k against parity controls."""
    zs = _normalize_thresholds(thresholds)
    lo = max(2, int(n ** spec.get("m_exp", 0.35)))
    hi = min(n // 2, 2 * lo)
    alpha_mode = spec.get("alpha", "mod3")
    beta_mode = spec.get("beta", "liouville")
    prime_mass = prime_signed = global_mass = global_signed = 0.0
    rough_masses = [0.0] * len(zs)
    rough_signed = [0.0] * len(zs)
    for m in range(lo, hi):
        if time.monotonic() > deadline:
            raise TimeoutError("research time limit exceeded")
        if alpha_mode == "liouville":
            alpha = lam[m]
        elif alpha_mode == "mod3":
            rem = m % 3
            alpha = 1 if rem == 1 else (-1 if rem == 2 else 0)
        else:
            alpha = 1
        if alpha == 0:
            continue
        k_lo = max(2, n // (2 * m))
        k_hi = min((n - 3) // m, n)
        for k in range(k_lo, k_hi + 1):
            shifted = n - m * k
            if shifted % 2 == 0:
                continue
            beta = lam[k] if beta_mode == "liouville" else 1
            sign = alpha * beta
            p_fac = spf[shifted]
            if p_fac == shifted:
                weight = math.log(shifted)
                prime_mass += weight
                prime_signed += weight * sign
            elif lam[shifted] == 1:
                global_mass += 2.0
                global_signed += 2.0 * sign
                for idx, z in enumerate(zs):
                    if p_fac > max(2, z):
                        rough_masses[idx] += 2.0
                        rough_signed[idx] += 2.0 * sign
    prime_pair = _mean_mass(prime_signed, prime_mass)
    global_pair = _mean_mass(global_signed, global_mass)
    rough_pairs = [_mean_mass(s, m) for s, m in zip(rough_signed, rough_masses)]
    detail = {
        "m_range": [lo, hi],
        "n_window": "N/(2m)<=k<=(N-3)/m",
        "target": "shifted r = N - m*k >= 3",
    }
    return (prime_pair, global_pair, rough_pairs), detail


def _mutual_information(counts):
    total = sum(counts)
    if not total:
        return None, 0.0
    probabilities = [c / total for c in counts]
    px = [probabilities[0] + probabilities[1], probabilities[2] + probabilities[3]]
    py = [probabilities[0] + probabilities[2], probabilities[1] + probabilities[3]]
    info = sum(
        p * math.log2(p / (px[i // 2] * py[i % 2]))
        for i, p in enumerate(probabilities)
        if p
    )
    return info, total


def _entropy(n, spf, lam, thresholds, spec, deadline):
    zs = _normalize_thresholds(thresholds)
    h = spec.get("window", max(16, int(math.log(n) ** 2)))
    offset = spec.get("offset", 2)
    starts = [n // 4, n // 2, max(3, n - h - offset - 1)]
    prime_counts = [0.0] * 4
    global_counts = [0.0] * 4
    rough_counts = [[0.0] * 4 for _ in zs]
    effective_windows = []
    last_end = 0
    for start in sorted(starts):
        begin = max(3, start, last_end)
        end = min(n - offset, start + h)
        if begin >= end:
            continue
        effective_windows.append([begin, end])
        last_end = end
        for k in range(begin, end):
            if k % 2 == 0:
                continue
            if k % 16384 == 0 and time.monotonic() > deadline:
                raise TimeoutError("research time limit exceeded")
            pattern = (lam[k + 1] == 1) * 2 + (lam[k + offset] == 1)
            p_fac = spf[k]
            if p_fac == k:
                prime_counts[pattern] += math.log(k)
            elif lam[k] == 1:
                global_counts[pattern] += 2.0
                for idx, z in enumerate(zs):
                    if p_fac > max(2, z):
                        rough_counts[idx][pattern] += 2.0
    prime_pair = _mutual_information(prime_counts)
    global_pair = _mutual_information(global_counts)
    rough_pairs = [_mutual_information(counts) for counts in rough_counts]
    detail = {
        "window": h,
        "offset": offset,
        "window_starts": starts,
        "effective_windows": effective_windows,
        "metric": "empirical mutual information in bits of lambda(k+1),lambda(k+offset)",
    }
    return (prime_pair, global_pair, rough_pairs), detail


def _trend(rows, delta):
    points = [
        (math.log(math.log(row["N"])),
         math.log(abs(row["rough_controls"][str(delta)]["difference"])))
        for row in rows
        if row["rough_controls"][str(delta)]["difference"] not in (None, 0)
    ]
    if len(points) < 2:
        return None
    xbar = sum(x for x, _ in points) / len(points)
    ybar = sum(y for _, y in points) / len(points)
    denominator = sum((x - xbar) ** 2 for x, _ in points)
    return (
        sum((x - xbar) * (y - ybar) for x, y in points) / denominator
        if denominator
        else None
    )


def _validate_probe_even_n(values):
    if (not isinstance(values, list)
            or not 4 <= len(values) <= 32
            or any(type(n) is not int or n < 100 or n > MAX_N or n % 2 for n in values)
            or values != sorted(set(values))):
        raise ValueError("probe requires four sorted distinct even N within bounds")
    return values


def _validate_roughness_exp(deltas):
    if (not isinstance(deltas, list)
            or not 1 <= len(deltas) <= 8
            or any(type(d) is not float or not math.isfinite(d) or not 0 < d < 0.5 for d in deltas)
            or len({str(d) for d in deltas}) != len(deltas)):
        raise ValueError("roughness_exp must contain 1..8 distinct finite exponents in (0,0.5)")
    return deltas


def _validate_probe_options(probe, spec):
    for other, fields in OPTION_FIELDS.items():
        if other != probe and any(key in spec for key in fields):
            raise ValueError("probe-specific option used for another probe_type")
    if probe == "bilinear_type2":
        exponent = spec.get("m_exp", 0.35)
        if spec.get("alpha", "mod3") not in ("liouville", "one", "mod3"):
            raise ValueError("unsupported bilinear weights or range")
        if spec.get("beta", "liouville") not in ("liouville", "one"):
            raise ValueError("unsupported bilinear weights or range")
        if (type(exponent) is not float or not math.isfinite(exponent)
                or not 0.25 <= exponent <= 0.5):
            raise ValueError("unsupported bilinear weights or range")
    elif probe == "short_interval_entropy":
        offset, window = spec.get("offset", 2), spec.get("window", 64)
        if type(offset) is not int or not 2 <= offset <= 64:
            raise ValueError("invalid entropy window or offset")
        if type(window) is not int or not 16 <= window <= 100000:
            raise ValueError("invalid entropy window or offset")
    else:
        shift = spec.get("shift", 0)
        cutoff = spec.get("small_prime_cutoff", 3)
        if type(shift) is not int or not -64 <= shift <= 64:
            raise ValueError("invalid reflection shift or statistic")
        if spec.get("statistic", "liouville") not in ("liouville", "small_factor"):
            raise ValueError("invalid reflection shift or statistic")
        if type(cutoff) is not int or not 2 <= cutoff <= 100:
            raise ValueError("invalid reflection shift or statistic")


def _triage_verdict(rows, deltas, trends):
    # A deliberately conservative finite-data triage, never a proof claim.
    if not {0.15, 0.25}.issubset(set(deltas)):
        return "negative_finding"
    by_decade = {int(math.log10(row["N"])): row for row in rows}
    if len(by_decade) < 3:
        return "negative_finding"
    selected = [by_decade[key] for key in sorted(by_decade)[-3:]]
    for delta in deltas:
        key = str(delta)
        slope = trends[key]
        if slope is None or slope <= -0.1:
            return "negative_finding"
        tail = [row["rough_controls"][key] for row in selected]
        for row, item in zip(selected, tail):
            prime_count_floor = row["prime_mass"] / math.log(row["N"])
            rough_count = item["mass"] / 2
            if (prime_count_floor < 100 or rough_count < 100 or
                    item["difference"] is None or
                    abs(item["difference"]) <=
                    5 * math.sqrt(1 / prime_count_floor + 1 / rough_count)):
                return "negative_finding"
        if len({item["difference"] > 0 for item in tail}) != 1:
            return "negative_finding"
    return "candidate_positive"


def run_probe(spec, sha, *, deadline=None):
    if spec.get("schema_version") != 2 or spec.get("mode") != "probe":
        raise ValueError("probe requires schema 2 and probe mode")
    probe = spec.get("probe_type")
    if probe not in PROBES:
        raise ValueError("unknown probe_type")
    if spec["proof_status"] != "numerical":
        raise ValueError("finite experiments must have numerical proof_status")
    values = _validate_probe_even_n(spec["even_n"])
    deltas = _validate_roughness_exp(spec.get("roughness_exp", list(DEFAULT_ROUGHNESS)))
    _validate_probe_options(probe, spec)
    if deadline is None:
        deadline = time.monotonic() + 120
    sieve_limit = (
        max(values) + max(0, spec.get("shift", 0))
        if probe == "reflection_mobius"
        else max(values)
    )
    if sieve_limit > MAX_N:
        raise ValueError("shift would exceed the sieve N bound")
    spf, lam = arithmetic_tables(sieve_limit, deadline=deadline)
    engine = {
        "reflection_mobius": _reflection,
        "bilinear_type2": _bilinear,
        "short_interval_entropy": _entropy,
    }[probe]
    rows = []
    for n in values:
        zs = [int(n ** delta) for delta in deltas]
        (prime_pair, global_pair, rough_pairs), detail = engine(
            n, spf, lam, zs, spec, deadline
        )
        prime, prime_mass = prime_pair
        global_mean, global_mass = global_pair
        rough = {}
        for delta, threshold, (control, rough_mass) in zip(deltas, zs, rough_pairs):
            rough[str(delta)] = {
                "z": threshold,
                "mean": control,
                "mass": rough_mass,
                "difference": (
                    prime - control
                    if prime is not None and control is not None
                    else None
                ),
            }
        rows.append({
            "N": n,
            "prime_mean": prime,
            "prime_mass": prime_mass,
            "global_nu_plus_mean": global_mean,
            "global_nu_plus_mass": global_mass,
            "rough_controls": rough,
            "detail": detail,
        })
    trends = {str(delta): _trend(rows, delta) for delta in deltas}
    groups = {}
    if probe == "reflection_mobius":
        for residue in (0, 2, 4):
            samples = [
                r["prime_mean"]
                for r in rows
                if r["N"] % 6 == residue and r["prime_mean"] is not None
            ]
            if samples:
                mean = sum(samples) / len(samples)
                groups[str(residue)] = {
                    "count": len(samples),
                    "mean": mean,
                    "variance": sum((x - mean) ** 2 for x in samples) / len(samples),
                }
    verdict = _triage_verdict(rows, deltas, trends)
    return {
        "schema_version": 2,
        "candidate_id": spec["id"],
        "candidate_sha256": sha,
        "probe_type": probe,
        "rough_control_verdict": verdict,
        "proof_status": "numerical",
        "target_task": spec["target_task"],
        "target_node": spec["target_node"],
        "statement": spec["statement"],
        "deduction": spec["deduction"],
        "required_saving": spec["required_saving"],
        "missing_inputs": spec["missing_inputs"],
        "roughness_exp": deltas,
        "trend_loglog_slope": trends,
        "rows": rows,
        "residue_mod_6_groups": groups,
        "scoring_rule": "requires roughness 0.15 and 0.25; last three decade bins have same-sign difference >5*sqrt(1/prime_count_floor+1/rough_count), counts>=100, loglog slope>-0.1; finite triage only",
    }


def _build_research_entry(report, *, report_path=None):
    canonical = json.dumps(
        report, ensure_ascii=False, sort_keys=True, separators=(",", ":")
    ).encode("utf-8")
    digest = hashlib.sha256(canonical).hexdigest()
    research_entry = {
        "kind": "research",
        "id": report["candidate_id"],
        "title": "Prime vs Liouville parity-control diagnostic for Goldbach",
        "summary": report["statement"],
        "status": "numerical",
        "target_task": report["target_task"],
        "target_node": report["target_node"],
        "deduction": report["deduction"],
        "required_saving": report["required_saving"],
        "missing_inputs": report["missing_inputs"],
        "report_sha256": digest,
        "tags": ["goldbach", "parity", "blue-linnik", "signed-correlation"],
    }
    if "probe_type" in report:
        research_entry.update(
            probe_type=report["probe_type"],
            rough_control_verdict=report["rough_control_verdict"],
            config_sha256=report["candidate_sha256"],
        )
    if report_path is not None:
        path = Path(report_path)
        if path.is_absolute() or ".." in path.parts:
            raise ValueError("report_path must be relative to the repository")
        research_entry["report_path"] = path.as_posix()
    return research_entry


def _validate_catalog_pins(revision, lean_toolchain, mathlib_rev):
    if not isinstance(revision, str) or len(revision) != 40 or any(c not in "0123456789abcdef" for c in revision):
        raise ValueError("revision must be a lowercase 40-character Git SHA")
    if mathlib_rev is not None and (
        not isinstance(mathlib_rev, str)
        or
        len(mathlib_rev) != 40
        or any(c not in "0123456789abcdef" for c in mathlib_rev)
    ):
        raise ValueError("mathlib_rev must be a lowercase 40-character Git SHA")
    if (not isinstance(lean_toolchain, str) or not re.fullmatch(
            r"[A-Za-z0-9][A-Za-z0-9._:/+ -]{0,127}", lean_toolchain)):
        raise ValueError("lean_toolchain is required")


def _reference_kit_entry():
    signature = (
        Path(__file__).resolve().parents[1]
        / "docs"
        / "research"
        / "short2_finite_variance_transfer.signature"
    ).read_text(encoding="utf-8").strip()
    return {
        "kind": "kit",
        "id": REFERENCE_KIT_ID,
        "stage": "finite_variance",
        "source_kind": "lean_checked_snapshot",
        "summary": "Lean-checked finite variance reduction recorded in the Blue Linnik node snapshot; reference-only until its source module is indexed and importable.",
        "symbols": ["short2_finite_variance_transfer"],
        "checked_signature": signature,
        "references": [
            "L-goldbach-blue-linnik-short-two-power-variance / short2_finite_variance_transfer / node version 1"
        ],
    }


def catalog_payload(report, *, revision, lean_toolchain, mathlib_rev=None, report_path=None):
    """Export a Host-searchable snapshot; experimental entries never import."""
    return batch_catalog_payload(
        [(report, report_path)],
        revision=revision,
        lean_toolchain=lean_toolchain,
        mathlib_rev=mathlib_rev,
    )


def batch_catalog_payload(reports_with_paths, *, revision, lean_toolchain, mathlib_rev=None):
    """Export a Host-searchable multi-report snapshot; research entries never import."""
    _validate_catalog_pins(revision, lean_toolchain, mathlib_rev)
    entries = []
    seen_ids = {REFERENCE_KIT_ID}
    for report, report_path in reports_with_paths:
        entry = _build_research_entry(report, report_path=report_path)
        if entry["id"] in seen_ids:
            raise ValueError(f"duplicate candidate_id in batch catalog: {entry['id']}")
        seen_ids.add(entry["id"])
        entries.append(entry)
    entries.append(_reference_kit_entry())
    return {
        "schema_version": 1,
        "revision": revision,
        "source_repo": "https://github.com/ProofMesh-org/ProofMesh",
        "lean_toolchain": lean_toolchain,
        "mathlib_rev": mathlib_rev,
        "entries": entries,
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", type=Path, nargs="?")
    parser.add_argument("--batch-dir", type=Path, help="run up to 32 JSON candidates from this directory")
    parser.add_argument("--out-dir", type=Path, help="write batch reports and compact index")
    parser.add_argument("--timeout", type=int, default=120, help="seconds per candidate, 1..600")
    parser.add_argument("--out", type=Path, help="write deterministic JSON report")
    parser.add_argument("--catalog-out", type=Path, help="write Host toolkit catalog JSON")
    parser.add_argument("--revision", help="pinned ProofMesh Git revision for the catalog")
    parser.add_argument("--lean-toolchain", help="pinned Lean toolchain for the catalog")
    parser.add_argument("--mathlib-rev", help="pinned Mathlib Git revision, if known")
    args = parser.parse_args(argv)
    if not 1 <= args.timeout <= 600:
        parser.error("timeout must be 1..600 seconds")
    if args.catalog_out:
        _validate_catalog_pins(args.revision, args.lean_toolchain, args.mathlib_rev)
    elif args.revision or args.lean_toolchain or args.mathlib_rev:
        parser.error("catalog pins require --catalog-out")
    if args.batch_dir:
        if args.candidate or not args.out_dir or args.out:
            parser.error("batch mode requires --batch-dir and --out-dir (and forbids candidate/--out)")
        candidates = sorted(
            path
            for path in args.batch_dir.glob("*.json")
            if not path.name.endswith(".report.json") and path.name != "index.json"
            and (not args.catalog_out or path.resolve() != args.catalog_out.resolve())
        )
        if not candidates or len(candidates) > 32:
            parser.error("batch must contain 1..32 JSON candidates")
        args.out_dir.mkdir(parents=True, exist_ok=True)
        index = []
        batch_reports = []
        seen_ids = {REFERENCE_KIT_ID}
        for path in candidates:
            try:
                spec, sha = load_candidate(path)
                if spec["schema_version"] == 1:
                    continue
                if spec["id"] in seen_ids:
                    raise ValueError("duplicate candidate_id in batch catalog")
                report = run_probe(spec, sha, deadline=time.monotonic() + args.timeout)
                verdict = report["rough_control_verdict"]
                report_file = args.out_dir / (path.stem + ".report.json")
                report_file.write_text(
                    json.dumps(report, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
                    encoding="utf-8",
                )
                rel_path = (
                    report_file
                    if not report_file.is_absolute() and ".." not in report_file.parts
                    else None
                )
                batch_reports.append((report, rel_path))
                seen_ids.add(spec["id"])
                index.append({
                    "id": spec["id"],
                    "probe_type": spec["probe_type"],
                    "rough_control_verdict": verdict,
                    "config_sha256": sha,
                    "report": path.stem + ".report.json",
                })
            except (ValueError, TimeoutError, OSError) as error:
                index.append({"file": path.name, "error": str(error)})
        (args.out_dir / "index.json").write_text(
            json.dumps(index, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )
        if args.catalog_out:
            catalog = batch_catalog_payload(
                batch_reports,
                revision=args.revision or "",
                lean_toolchain=args.lean_toolchain,
                mathlib_rev=args.mathlib_rev,
            )
            args.catalog_out.parent.mkdir(parents=True, exist_ok=True)
            args.catalog_out.write_text(
                json.dumps(catalog, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
                encoding="utf-8",
            )
        print(json.dumps(index, ensure_ascii=False, indent=2))
        return
    if args.candidate is None:
        parser.error("candidate JSON required")
    report = run(args.candidate, deadline=time.monotonic() + args.timeout)
    rendered = json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(rendered, encoding="utf-8")
    else:
        print(rendered, end="")
    if args.catalog_out:
        catalog = catalog_payload(
            report,
            revision=args.revision or "",
            lean_toolchain=args.lean_toolchain,
            mathlib_rev=args.mathlib_rev,
            report_path=(
                args.out
                if args.out and not args.out.is_absolute() and ".." not in args.out.parts
                else None
            ),
        )
        args.catalog_out.parent.mkdir(parents=True, exist_ok=True)
        args.catalog_out.write_text(
            json.dumps(catalog, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )


if __name__ == "__main__":
    main()
