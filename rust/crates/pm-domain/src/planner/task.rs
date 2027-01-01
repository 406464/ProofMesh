use super::PlannerActor;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskPolicyMetadata {
    pub task_id: String,
    pub module_name: String,
    pub status: String,
    pub backend: String,
    pub owner_planner: Option<String>,
    pub co_planners: Vec<String>,
    pub priority: i32,
    pub tags: Vec<String>,
    pub dispatch_enabled: bool,
    pub pause_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateTaskInput {
    pub task_id: String,
    pub root_node_id: String,
    pub module_name: String,
    pub frozen_statement: String,
    pub imports: Vec<String>,
    pub backend: String,
    pub allowed_imports: Option<Vec<String>>,
    pub shared_prelude: String,
    pub owner_planner: Option<String>,
    pub co_planners: Vec<String>,
    pub priority: i32,
    pub tags: Vec<String>,
    pub dispatch_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateTaskDbParams {
    /// Authenticated creator charged against the rolling quota. Derived by
    /// the service, never supplied through the create-task request.
    pub planner_charged_to: Option<String>,
    pub task_id: String,
    pub root_node_id: String,
    pub module_name: String,
    pub frozen_statement: String,
    pub imports: Vec<String>,
    pub backend: String,
    pub allowed_imports: Vec<String>,
    pub shared_prelude: String,
    pub owner_planner: Option<String>,
    pub co_planners: Vec<String>,
    pub priority: i32,
    pub tags: Vec<String>,
    pub dispatch_enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateTaskPolicyInput {
    pub task_id: String,
    pub priority: Option<i32>,
    pub tags: Option<Vec<String>>,
    pub expected_tags: Option<Vec<String>>,
    pub co_planners: Option<Vec<String>>,
    pub expected_co_planners: Option<Vec<String>>,
    pub dispatch_enabled: Option<bool>,
    /// `None` = unchanged, `Some(None)` = clear owner, `Some(Some(id))` = set owner.
    pub owner_planner: Option<Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateTaskPolicyDbParams {
    pub actor: PlannerActor,
    pub task_id: String,
    pub priority: Option<i32>,
    pub tags: Option<Vec<String>>,
    pub expected_tags: Option<Vec<String>>,
    pub co_planners: Option<Vec<String>>,
    pub expected_co_planners: Option<Vec<String>>,
    pub dispatch_enabled: Option<bool>,
    pub owner_planner: Option<Option<String>>,
}

/// Authenticated database identity carried only to the root write. Never
/// serialized into task records, verifier payloads or audit events.
#[derive(Clone)]
pub enum TaskCredential {
    MemberToken {
        token_id: String,
    },
    WebSession {
        github_id: i64,
        session_hash: String,
    },
}

impl std::fmt::Debug for TaskCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TaskCredential([redacted])")
    }
}

/// Existing service-only callers may create tasks for static identities.
/// Remote callers obtain the credential reference during authentication.
#[derive(Clone, Copy)]
pub struct TaskCreateAuthority<'a> {
    pub actor: &'a super::PlannerActor,
    pub credential: Option<&'a TaskCredential>,
    pub planner_startup: bool,
}
