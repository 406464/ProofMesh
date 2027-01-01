use super::*;

async fn planner_guidance(
    session: &McpSession,
    backend: Option<&dyn PlannerToolsBackend>,
) -> String {
    // Only a named Planner needs a quota read. Never take identity from
    // initialize.params or put a failed repository lookup into instructions.
    let quota = if session.auth.is_host_admin() {
        "管理员不受每小时建题配额限制。".to_owned()
    } else {
        let snapshot = match (backend, session.auth.member_id.as_deref()) {
            (Some(backend), Some(member)) => backend.planner_task_quota(member).await.ok(),
            _ => None,
        };
        match snapshot {
            Some(q) => format!(
                "当前账号每小时最多创建 {} 题，近一小时已用 {} 次，剩余 {} 次。{}",
                q.hourly_task_limit,
                q.used_in_last_hour,
                q.remaining_this_hour,
                if q.hourly_task_limit == 0 {
                    "配额为零，暂停建题，请引导用户申请恢复配额。"
                } else if q.remaining_this_hour == 0 {
                    "已达上限，暂勿建题。"
                } else {
                    ""
                }
            ),
            None => "当前配额暂不可用，请在个人中心核对。".to_owned(),
        }
    };
    let first_step = if session.can_create_tasks() {
        "建题前核对权限与配额，用 manage_task(action=\"create\") 创建课题，记录任务 ID，用 inspect_task(view=\"summary\", task_id=...) 从 nodes 中读取根节点 ID"
    } else {
        "站点已关闭 Planner 建题，请在现有课题上工作，不要调用 manage_task 的创建操作"
    };
    format!(
        "Planner v4 工作流\n1. {first_step}。2. 认领后优先直接证明，确需拆分时用 decompose_node。\
         3. 用 inspect_task、list_work、task_notes 巡检进度、开放节点和协作记录。\
         4. 用 update_node 更新指引，必要时复核后用 replan_node 重规划。\n\
         {quota}遇到 PLANNER_TASK_RATE_LIMITED 请勿自动重试，告知用户 retry_after_seconds 指定的等待秒数，\
         引导用户前往 /account?tab=feedback 申请提额。"
    )
}

pub(super) async fn reply(
    session: &McpSession,
    rpc_id: Value,
    params: &Value,
    reward_mode: bool,
    backend: Option<&dyn PlannerToolsBackend>,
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
        instructions.push(planner_guidance(session, backend).await);
    } else if session.discovery_role() == "prover" || session.is_instance() {
        instructions.push(
            "如需创建新课题，请引导用户到个人中心自助开通 Planner（先通后审），并单独配置 proofmesh-planner MCP。"
                .to_owned(),
        );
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
