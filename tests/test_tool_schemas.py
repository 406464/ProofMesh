"""Keep MCP tool schemas inside the OpenAI / Moonshot-compatible subset.

Kimi (api.moonshot.cn / api.kimi.com) validates the whole ``tools`` array before
generation and rejects type arrays or properties without ``type``. One offending
field makes every tool unavailable for that client, so this invariant is checked
for every advertised tool rather than only the currently reported ones.
"""

import pytest

from proofmesh.rpc import DESCRIPTIONS, tool_definition

COMPOSITION_KEYS = ("anyOf", "oneOf", "allOf", "$ref", "const")
ENUM_TYPES = {"string": str, "integer": int, "number": (int, float), "boolean": bool}


def _matches_type(value, expected):
    if expected is int:  # bool is an int subclass but never a valid JSON integer
        return isinstance(value, int) and not isinstance(value, bool)
    return isinstance(value, expected)


def _walk(node, path, problems):
    if not isinstance(node, dict):
        return
    if isinstance(node.get("type"), list):
        problems.append(f"{path}: type must not be an array ({node['type']!r})")
    for name, child in (node.get("properties") or {}).items():
        child_path = f"{path}.properties.{name}"
        if not isinstance(child, dict):
            continue
        if "type" not in child and not any(key in child for key in COMPOSITION_KEYS):
            problems.append(f"{child_path}: missing type")
        declared, enum = child.get("type"), child.get("enum")
        if isinstance(declared, str) and isinstance(enum, list) and declared in ENUM_TYPES:
            wrong = [value for value in enum
                     if value is not None and not _matches_type(value, ENUM_TYPES[declared])]
            if wrong:
                problems.append(f"{child_path}: enum {wrong!r} does not match type {declared!r}")
            if any(value is None for value in enum):
                problems.append(f"{child_path}: null in enum for type {declared!r}")
        _walk(child, child_path, problems)
    if isinstance(node.get("items"), dict):
        _walk(node["items"], path + ".items", problems)
    if isinstance(node.get("additionalProperties"), dict):
        _walk(node["additionalProperties"], path + ".additionalProperties", problems)


@pytest.mark.parametrize("name", sorted(DESCRIPTIONS))
def test_tool_schema_is_provider_safe(name):
    schema = tool_definition(name)["inputSchema"]
    assert schema["type"] == "object"
    problems = []
    _walk(schema, name, problems)
    assert not problems, problems


def test_reported_untyped_and_nullable_fields_are_normalized():
    for name in ("submit_refinement", "propose_replan", "replan_node",
                 "create_task", "submit_exploration_candidate"):
        child = tool_definition(name)["inputSchema"]["properties"]["child_specs"]["items"]["properties"]
        assert child["min_tier"]["type"] == "string" and child["preferred_tier"]["type"] == "string"
        assert None not in child["min_tier"]["enum"] and None not in child["preferred_tier"]["enum"]
        assert child["hypothesis_changes"]["items"]["properties"]["kind"]["type"] == "string"

    skeleton = tool_definition("submit_skeleton")["inputSchema"]["properties"]
    assert skeleton["keep_hole"]["type"] == "string"
    hole_kind = skeleton["hole_hypothesis_changes"]["additionalProperties"]["items"]["properties"]["kind"]
    assert hole_kind["type"] == "string"

    for name in ("create_task", "update_task_policy"):
        assert tool_definition(name)["inputSchema"]["properties"]["owner_planner"]["type"] == "string"

    # set_node_routing keeps its documented empty-string clear semantics.
    routing = tool_definition("set_node_routing")["inputSchema"]["properties"]
    assert routing["min_tier"]["type"] == "string" and "" in routing["min_tier"]["enum"]
    assert routing["preferred_tier"]["type"] == "string" and "" in routing["preferred_tier"]["enum"]

    for name in ("list_open_nodes", "claim_next_node", "claim_node", "get_dispatch_queue"):
        assert tool_definition(name)["inputSchema"]["properties"]["ready_only"]["type"] == "boolean"


def test_presence_schema_uses_authenticated_member_and_actual_model():
    schema = tool_definition("report_presence")["inputSchema"]
    assert schema["required"] == ["model_id"]
    assert schema["additionalProperties"] is False
    assert set(schema["properties"]) == {"model_id", "harness"}
    model = schema["properties"]["model_id"]
    assert model["type"] == "string" and "absent from the Host catalog" in model["description"]
    harness = schema["properties"]["harness"]
    assert harness["type"] == "string" and "codex" in harness["enum"]
