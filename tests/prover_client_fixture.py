"""Headless client double: hold one public toy proof, then submit through the real MCP endpoint."""

import json
import os
import sys
import time
from pathlib import Path
from urllib.request import Request, urlopen


def main():
    trace = Path(sys.argv[1])
    args = sys.argv[2:]
    if args[0] == "exec":
        url = json.loads(next(a.split("=", 1)[1] for a in args if a.startswith("mcp_servers.proofmesh.url=")))
        assert 'mcp_servers.proofmesh.default_tools_approval_mode="approve"' in args
        allowed = json.loads(next(a.split("=", 1)[1] for a in args if a.startswith("mcp_servers.proofmesh.enabled_tools=")))
        assert "submit_proof" in allowed and "create_task" not in allowed
    else:
        config = json.loads(args[args.index("--mcp-config") + 1])
        url = config["mcpServers"]["proofmesh"]["url"]
        assert "mcp__proofmesh__submit_proof" in args and "mcp__proofmesh__create_task" not in args
    prompt = sys.stdin.buffer.read().decode()
    claim = json.loads(prompt.split("\n", 1)[1])
    node = claim["node_id"]
    # Publish the marker atomically so the test can count ready processes.
    marker = trace / (node + ".pending")
    marker.write_text(json.dumps(dict(pid=os.getpid(), worker=os.getppid(), cwd=os.getcwd())), encoding="utf-8")
    marker.replace(trace / (node + ".ready"))
    until = time.monotonic() + 45
    while not (trace / "finish").exists():
        if time.monotonic() >= until:
            return 1
        time.sleep(0.03)
    token = os.environ["PROOFMESH_TOKEN"]
    assert token.startswith("pm_agent_") and token not in repr(args) and token not in prompt
    data = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "submit_proof", "arguments": {"node_id": node, "proof_body": "by trivial"}}}
    request = Request(url, data=json.dumps(data).encode(),
                      headers={"Content-Type": "application/json", "Authorization": "Bearer " + token})
    with urlopen(request, timeout=10) as response:
        result = json.load(response)["result"]
    assert not result["isError"] and json.loads(result["content"][0]["text"])["ok"]
    return 0


if __name__ == "__main__":
    sys.exit(main())
