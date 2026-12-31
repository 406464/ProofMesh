use super::*;

impl<R> RepositoryPlannerTools<R> {
    pub fn with_planner_startup(mut self, allowed: bool) -> Self {
        self.planner_startup = Some(allowed);
        self
    }

    pub fn with_admission_policy(mut self, policy: crate::planner::AdmissionPolicy) -> Self {
        self.admission = policy;
        self
    }
}

pub(super) fn input(args: &Value, backend: &str) -> Result<CreateTaskInput, DomainError> {
    if [
        "parent_task_id",
        "parent_node_id",
        "child_specs",
        "glue_proof",
        "shared_child_ids",
    ]
    .iter()
    .any(|key| args.get(*key).is_some_and(|v| !v.is_null()))
    {
        return Err(DomainError::BadRequest(
            "create_task only creates independent roots; use decompose_node for subgoals".into(),
        ));
    }
    // An isolated mock Host may exercise the real Lean queue for one
    // task. The inverse would let a Planner skip configured Lean checks.
    let backend = match args.get("backend") {
        None | Some(Value::Null) => backend,
        Some(Value::String(b)) if b == "lean" => "lean",
        Some(Value::String(b)) if b == "mock" && backend == "mock" => "mock",
        _ => {
            return Err(DomainError::BadRequest(
                "backend must be lean; mock is only available on a mock Host".into(),
            ))
        }
    };
    Ok(CreateTaskInput {
        task_id: args
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or(crate::planner::generate_entity_id("task")?),
        root_node_id: args
            .get("root_node_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or(crate::planner::generate_entity_id("root")?),
        module_name: required(args, "module_name")?.into(),
        frozen_statement: required(args, "frozen_statement")?.into(),
        imports: optional_string_list(args, "imports")?,
        backend: backend.to_owned(),
        allowed_imports: args
            .get("allowed_imports")
            .map(|_| optional_string_list(args, "allowed_imports"))
            .transpose()?,
        shared_prelude: optional_string(args, "shared_prelude")?.unwrap_or_default(),
        owner_planner: optional_string(args, "owner_planner")?,
        co_planners: optional_string_list(args, "co_planners")?,
        priority: optional_i32(args, "priority")?.unwrap_or(10),
        tags: optional_string_list(args, "tags")?,
        dispatch_enabled: optional_bool(args, "dispatch_enabled")?.unwrap_or(true),
    })
}

#[test]
fn admission_refuses_cross_task_parameters_and_backend_override() {
    let root = json!({"module_name":"Demo.Top","frozen_statement":"∀ m n : Nat, m * n = n * m"});
    for field in [
        "parent_task_id",
        "parent_node_id",
        "child_specs",
        "shared_child_ids",
        "glue_proof",
        "backend",
    ] {
        let mut args = root.clone();
        args[field] = json!("mock");
        assert!(matches!(
            input(&args, "lean"),
            Err(DomainError::BadRequest(_))
        ));
    }
    assert_eq!(input(&root, "lean").unwrap().backend, "lean");
    assert_eq!(input(&root, "mock").unwrap().backend, "mock");
}

#[test]
fn admission_backend_defaults_to_host_and_can_only_upgrade_to_lean() {
    let mut args = json!({"module_name":"Demo.Top","frozen_statement":"True"});
    for default in ["mock", "lean"] {
        args["backend"] = Value::Null;
        assert_eq!(input(&args, default).unwrap().backend, default);
        args["backend"] = json!("lean");
        assert_eq!(input(&args, default).unwrap().backend, "lean");
        args["backend"] = json!("mock");
        assert_eq!(input(&args, default).is_ok(), default == "mock");
        for bad in [json!(""), json!("other"), json!(false)] {
            args["backend"] = bad;
            assert!(input(&args, default).is_err());
        }
    }
}
