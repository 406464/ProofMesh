use super::super::*;

impl<R: NodeWriteRepository + McpProverRepository> McpService<R> {
    pub(super) async fn touch_mcp_presence(
        &self,
        session: &McpSession,
        action: &str,
        args: Option<&Value>,
        now: f64,
    ) {
        let Some(member_key) = session.auth.member_id.clone() else {
            return;
        };
        let role = if session.is_instance() {
            "prover".to_string()
        } else {
            session
                .auth
                .primary_role
                .clone()
                .unwrap_or_else(|| "prover".into())
        };
        let roles: Vec<String> = if session.auth.roles.is_empty() {
            vec![role.clone()]
        } else {
            session.auth.roles.iter().cloned().collect()
        };
        let harness: String = args
            .and_then(|a| a.get("harness"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
            .chars()
            .take(64)
            .collect();
        let model_id: String = args
            .and_then(|a| a.get("model_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
            .chars()
            .take(128)
            .collect();
        let _ = self
            .repo
            .report_presence(&ReportPresenceRequest {
                member_key,
                role,
                roles,
                harness,
                model_id,
                last_action: action.to_string(),
                now,
            })
            .await;
    }
}
