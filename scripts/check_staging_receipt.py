"""Check evidence from one Host staging upload. Never invoke a receiver or print the input log."""
import argparse
import hashlib
from pathlib import Path
import re
import sys

RECEIVER = Path(__file__).resolve().parents[1] / "deploy" / "proofmesh-host-deploy.sh"
# gh run view --log prefixes lines with the job, step and UTC timestamp.
PREFIX = re.compile(r"^[^\t]*\t[^\t]*\t\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z ")
START = re.compile(r"STAGING_RECEIVER sha256=([0-9a-f]{64}) release=([0-9a-f]{7,40})")
BACKUP = re.compile(r"==> Verified pre-migration archive catalog: .*/([0-9a-f]{7,40})-[A-Za-z0-9]+\.dump")
FINISH = re.compile(r"DEPLOY_OK sha=([0-9a-f]{7,40}) binary=\S+ worker=.+")
MODES = ("check-only", "approved")


class InvalidReceipt(ValueError):
    """Constant diagnostics only. The upload log may contain private data."""


def check(lines, release, digest, mode="check-only"):
    if not re.fullmatch(r"[0-9a-f]{7,40}", release) or not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise InvalidReceipt("invalid expected release or receiver digest")
    if mode not in MODES:
        raise InvalidReceipt("unknown expected migration mode")
    expected = ["receiver", *(["backup"] if mode == "approved" else []), "mode", "completion"]
    for raw in lines:
        line = PREFIX.sub("", raw.rstrip("\r\n"), count=1)
        if line.startswith("STAGING_RECEIVER"):
            match = START.fullmatch(line)
            if not match or match.groups() != (digest, release):
                raise InvalidReceipt("receiver digest or release mismatch")
            event = "receiver"
        elif line.startswith("==> Verified pre-migration archive catalog"):
            match = BACKUP.fullmatch(line)
            if not match or match[1] != release:
                raise InvalidReceipt("backup receipt does not match this release")
            event = "backup"
        elif line.startswith("STAGING_MIGRATION"):
            if line != f"STAGING_MIGRATION mode={mode}":
                raise InvalidReceipt("unexpected migration mode")
            event = "mode"
        elif line.startswith("DEPLOY_OK"):
            match = FINISH.fullmatch(line)
            if not match or match[1] != release:
                raise InvalidReceipt("deployment did not confirm this release")
            event = "completion"
        elif line.startswith("compose-v1 host "):
            raise InvalidReceipt("Compose health alone cannot verify migration approval")
        elif ("Pre-switch check: PostgreSQL 16 schema/migrations (pm-host --migrate)" in line
              or line.startswith("schema migrations: applied versions ")):
            if mode != "approved" or expected != ["completion"]:
                raise InvalidReceipt("unexpected migration execution")
            continue
        else:
            continue
        if not expected or event != expected.pop(0):
            raise InvalidReceipt("duplicate or out-of-order evidence; check one upload at a time")
    if expected:
        raise InvalidReceipt(f"missing {expected[0]} receipt")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release", required=True, help="exact SHA sent to the receiver")
    parser.add_argument("--receiver", type=Path, default=RECEIVER,
                        help="trusted copy of the installed receiver from the intended revision")
    parser.add_argument("--mode", choices=MODES, default="check-only",
                        help="expected mode from the independent operator record")
    args = parser.parse_args(argv)
    try:
        digest = hashlib.sha256(args.receiver.read_bytes()).hexdigest()
        check(sys.stdin, args.release, digest, args.mode)
    except InvalidReceipt as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        return 1
    except (OSError, UnicodeError):
        print("FAIL cannot read receiver or upload log", file=sys.stderr)
        return 1
    print(f"OK staging receipts release={args.release} receiver={digest} mode={args.mode}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
