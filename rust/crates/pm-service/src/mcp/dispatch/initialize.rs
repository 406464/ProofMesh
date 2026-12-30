use super::*;

pub(super) fn reply(
    session: &McpSession,
    rpc_id: Value,
    params: &Value,
    reward_mode: bool,
) -> McpOutcome {
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    let negotiated = requested
        .filter(|v| MCP_PROTOCOL_VERSIONS.contains(v))
        .unwrap_or(MCP_PROTOCOL_VERSIONS[0]);
    let mut instructions = Vec::new();
    if let Some(ref agent_id) = session.auth.agent_id {
        instructions.push(format!(
            "Use your assigned agent_id for Prover tools: {agent_id}"
        ));
    }
    if session.notice_recipient().is_some() {
        instructions.push(
            r#"On connection, read _meta["proofmesh/broadcasts"] or call notices(action="list", unread=true). After reading each notice, call notices(action="ack", notice_id=<id>) to stop repeat delivery."#.to_string(),
        );
    }
    instructions.push(DECOMPOSITION_GUIDANCE.to_string());
    if matches!(session.discovery_role(), "planner" | "admin") && !session.is_instance() {
        instructions.push(catalog::PLANNER_REFLECTOR.to_string());
    }
    if session.is_instance() || session.auth.member_id.is_some() {
        instructions.push("Pass actual model_id and harness on every claim_node call.".to_string());
    }
    if reward_mode {
        instructions.push(crate::reward_quotes::REWARD_GUIDANCE.to_string());
    }
    let mut result = json!({
        "protocolVersion": negotiated,
        "capabilities": {"tools": {"listChanged": true}},
        "serverInfo": {"name": "ProofMesh", "version": HOST_VERSION},
    });
    if !instructions.is_empty() {
        result["instructions"] = Value::String(instructions.join("\n"));
    }
    rpc_ok(rpc_id, result)
}
