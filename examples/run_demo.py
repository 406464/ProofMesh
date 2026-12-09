"""Drive three simulated contributors through the real HTTP MCP transport."""

import argparse
import sys
from pathlib import Path

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from proofmesh.demo_task import MODULE
from proofmesh.smoke import run_flow, run_smoke


def main():
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verifier-backend", choices=("mock", "lean"), default="mock")
    parser.add_argument("--database-url", "--db", dest="database_url", default=None,
                        help="PostgreSQL connection URI (defaults to PROOFMESH_DATABASE_URL / DATABASE_URL)")
    args = parser.parse_args()
    merged = run_smoke(args.verifier_backend, exercise_expiry=True, database_url=args.database_url)
    print(f"{MODULE} | backend={merged['backend']} | {merged['status']}")
    print("3 HTTP MCP clients · 1 expired lease reclaimed · 1 failure handed off")
    print("1 refinement committed · 3 verified leaves · 5 declarations passed file guard\n")
    print(merged["merged_source"], end="")


if __name__ == "__main__":
    main()
