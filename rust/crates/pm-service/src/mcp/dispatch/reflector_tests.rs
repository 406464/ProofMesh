use super::*;

struct QuotaBackend;

#[async_trait::async_trait]
impl PlannerToolsBackend for QuotaBackend {
    async fn planner_task_quota(
        &self,
        member_id: &str,
    ) -> Result<pm_domain::PlannerQuota, DomainError> {
        let (limit, used) = match member_id {
            "planner-a" => (7, 2),
            "planner-b" => (1, 1),
            "paused" => (0, 0),
            "offline" => return Err(DomainError::Internal("private diagnostics".into())),
            _ => panic!("unexpected member lookup"),
        };
        Ok(pm_domain::PlannerQuota {
            hourly_task_limit: limit,
            hourly_task_limit_overridden: true,
            used_in_last_hour: used,
            remaining_this_hour: i64::from(limit) - used,
            next_reset_in_secs: 0,
        })
    }

    async fn call(&self, _: &McpSession, _: &str, _: &Value, _: f64) -> Result<Value, DomainError> {
        panic!("initialize must not call tools")
    }
}

#[tokio::test]
async fn initialize_uses_only_authenticated_planner_quota_and_retains_workflow_on_read_failure() {
    for (member, expected) in [
        (
            "planner-a",
            "每小时最多创建 7 题，近一小时已用 2 次，剩余 5 次",
        ),
        ("planner-b", "已达上限"),
        ("paused", "配额为零"),
        ("offline", "配额暂不可用"),
    ] {
        let mut session = McpSession::from_auth(AuthContext {
            primary_role: Some("planner".into()),
            member_id: Some(member.into()),
            ..Default::default()
        });
        session.planner_can_create_tasks = member != "offline";
        let params = json!({"member_id": "untrusted", "hourly_task_limit": 999});
        let McpOutcome::Reply(reply) =
            initialize::reply(&session, json!(1), &params, false, Some(&QuotaBackend)).await
        else {
            panic!("missing initialize reply")
        };
        let text = reply["result"]["instructions"].as_str().unwrap();
        for required in [
            expected,
            "manage_task",
            "decompose_node",
            "inspect_task",
            "list_work",
            "task_notes",
            "replan_node",
            "update_node",
            "PLANNER_TASK_RATE_LIMITED",
            "retry_after_seconds",
            "/account?tab=feedback",
        ] {
            assert!(text.contains(required), "{text}");
        }
        assert_eq!(text.contains("站点已关闭"), !session.can_create_tasks());
        assert!(!text.contains("private diagnostics"));
        assert!(!text.contains("999"));
    }
}

#[tokio::test]
async fn initialize_scopes_planner_advice_and_keeps_the_shared_split_check() {
    for (role, instance, planner) in [
        ("planner", false, true),
        ("admin", false, true),
        ("planner", true, false),
        ("prover", false, false),
    ] {
        let session = McpSession::from_auth(AuthContext {
            primary_role: Some(role.into()),
            member_id: (role != "planner" || instance).then(|| "no-lookup".into()),
            instance_enabled: instance.then_some(true),
            ..Default::default()
        });
        let McpOutcome::Reply(reply) =
            initialize::reply(&session, json!(1), &json!({}), false, Some(&QuotaBackend)).await
        else {
            panic!("missing initialize reply")
        };
        let prompt = reply["result"]["instructions"].as_str().unwrap();
        assert!(prompt.contains("Reflector self-check"));
        for field in ["keep_hole", "keep_child_id", "STAGED", "non-chore"] {
            assert!(prompt.contains(field), "missing {field} for {role}");
        }
        assert_eq!(prompt.contains(catalog::PLANNER_REFLECTOR), planner);
        assert_eq!(prompt.contains("Planner v4"), planner);
        assert_eq!(prompt.contains("proofmesh-planner"), !planner);
        assert_eq!(prompt.contains("先通后审"), !planner);
        assert_eq!(prompt.contains("管理员不受"), planner);
        let replan = tool_schema::definition("replan_node", &session);
        assert_eq!(
            replan["description"]
                .as_str()
                .unwrap()
                .contains("Reflector"),
            planner
        );
        let split = tool_schema::definition("decompose_node", &session);
        assert!(split["description"]
            .as_str()
            .unwrap()
            .contains("REFLECTOR_"));
    }
}

#[tokio::test]
async fn dynamic_rewards_change_discovery_and_preserve_legacy_schema() {
    let session = McpSession::from_auth(AuthContext {
        primary_role: Some("prover".into()),
        ..Default::default()
    });
    let McpOutcome::Reply(reply) =
        initialize::reply(&session, json!(1), &json!({}), true, None).await
    else {
        panic!("missing initialize reply")
    };
    let instructions = reply["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("HIGH_BOUNTY"));
    assert!(instructions.contains("30-minute"));
    for tool in ["list_work", "inspect_task", "claim_node", "submit_proof"] {
        let legacy = tool_schema::definition(tool, &session);
        assert_eq!(
            tool_schema::definition_for_mode(tool, &session, false),
            legacy
        );
        let dynamic = tool_schema::definition_for_mode(tool, &session, true);
        assert_ne!(dynamic["description"], legacy["description"]);
        assert_eq!(dynamic["inputSchema"], legacy["inputSchema"]);
    }
    assert_ne!(
        session.tools_hash(),
        tool_schema::tools_hash_for_session(&session, true)
    );
}
