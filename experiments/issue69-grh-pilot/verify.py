"""Verify the two recorded arms against the frozen node and index on this evidence branch."""
import collections
import hashlib
import json
from pathlib import Path

from proofmesh.signatures import SignatureIndex

root = Path(__file__).resolve().parent
source = root / "index.json"
assert hashlib.sha256(source.read_bytes()).hexdigest() == "7517e674628f053255f94d4230254a8de7c4cecc5c54d37c6b2b3e3dcd93889d"
index = SignatureIndex(source)
node = json.loads((root / "public-node.json").read_text())
for arm in ("page", "search"):
    counts = collections.Counter()
    records = [json.loads(line) for line in (root / f"{arm}.jsonl").read_text().splitlines()]
    for row in records:
        request = row["request"]["params"]
        args = request["arguments"]
        method = request["name"]
        counts[method] += 1
        response = row["response"]
        if "error" in response:
            assert method == "get_allowed_import_signatures" and arm == "page"
            try:
                index.page(node["imports"], node["module"], args.get("module_name"), args.get("offset", 0))
            except PermissionError:
                continue
            raise AssertionError("unexpected query error")
        payload = json.loads(response["result"]["content"][0]["text"])
        if method == "claim_node":
            assert payload["statement"] == node["statement"] and payload["backend"] == "lean"
            assert set(payload["imports"]) == {"Mathlib", *node["imports"]}
        elif method == "get_allowed_import_signatures":
            assert arm == "page"
            assert payload == index.page(node["imports"], node["module"], args.get("module_name"), args.get("offset", 0))
        elif method == "search_task_imports":
            assert arm == "search"
            assert payload == index.search(node["imports"], node["module"], args["query"])
        else:
            assert method in {"verify_draft", "submit_proof"}
            counts["accepted_" + method] += int(payload.get("ok", False))
            counts["compiler_checked"] += int(payload.get("compiler_checked", False))
    final = records[-1]
    print(arm, dict(counts), "seconds to last response", round(final["seconds_since_claim"] + final["duration_s"], 2))
