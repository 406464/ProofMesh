use super::*;

// The legacy batch scripts use trailing Z01, Z03_2, H02Z01_2Z04 chains.
// Restrict this check to full generated suffixes, not arbitrary Z in a name.
fn generated_hole(module: &str) -> bool {
    let name = module.rsplit('.').next().unwrap_or_default();
    let Some((stem, suffix)) = name.rsplit_once('Z') else {
        return false;
    };
    let (digits, index) = suffix.split_once('_').unwrap_or((suffix, "0"));
    !stem.is_empty()
        && digits.len() == 2
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !index.is_empty()
        && index.bytes().all(|b| b.is_ascii_digit())
        && (stem
            .as_bytes()
            .windows(3)
            .any(|s| matches!(s[0], b'H' | b'Z') && s[1].is_ascii_digit() && s[2].is_ascii_digit())
            || suffix.contains('_'))
}

fn normalize_co_planners(list: &[String]) -> Result<Vec<String>, DomainError> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in list {
        let id = validate_planner_member_id(raw)?;
        if seen.insert(id.clone()) {
            out.push(id);
        }
    }
    if out.len() > 32 {
        return Err(DomainError::BadRequest(
            "at most 32 co_planners allowed".into(),
        ));
    }
    Ok(out)
}

impl<R: PlannerWriteRepository> PlannerWriteService<R> {
    pub async fn create_task(
        &self,
        actor: &PlannerActor,
        input: CreateTaskInput,
    ) -> Result<TaskPolicyMetadata, DomainError>
    where
        R: RuntimeSettingsRepository,
    {
        if !matches!(actor.role.as_str(), "planner" | "admin") {
            return Err(DomainError::Forbidden("planner role required".into()));
        }
        if actor.role == "planner"
            && actor.member_id.is_some()
            && !planner_permission(&self.repo, self.planner_can_create_tasks)
                .await?
                .value
        {
            return Err(DomainError::Forbidden(
                "planner task creation disabled by host".into(),
            ));
        }
        let owner_planner = if actor.role == "planner" {
            if let Some(member) = actor.member_id.as_deref() {
                let canonical_member = validate_planner_member_id(member)?;
                if let Some(requested) = input.owner_planner.as_deref() {
                    let validated = validate_planner_member_id(requested)?;
                    if !validated.eq_ignore_ascii_case(&canonical_member) {
                        return Err(DomainError::Forbidden(
                            "named planner cannot assign owner_planner to another member".into(),
                        ));
                    }
                }
                Some(canonical_member)
            } else {
                input
                    .owner_planner
                    .as_deref()
                    .map(validate_planner_member_id)
                    .transpose()?
            }
        } else {
            input
                .owner_planner
                .as_deref()
                .map(validate_planner_member_id)
                .transpose()?
        };
        let co_planners = normalize_co_planners(&input.co_planners)?;

        let task_id = validate_entity_id("task_id", &input.task_id)?;
        let root_node_id = validate_entity_id("root_node_id", &input.root_node_id)?;
        let module_name = validate_module_name(&input.module_name)?;
        let backend = validate_task_backend(&input.backend)?;
        let priority = validate_task_priority(input.priority)?;
        if input.frozen_statement.trim().is_empty() {
            return Err(DomainError::BadRequest(
                "frozen_statement must not be empty".into(),
            ));
        }
        let shared_prelude = if input.shared_prelude.trim().is_empty() {
            String::new()
        } else if backend == "lean" {
            input.shared_prelude
        } else {
            return Err(DomainError::BadRequest(
                "shared_prelude requires a trusted Lean verifier".into(),
            ));
        };
        let tags = compute_updated_task_tags(&[], Some(&input.tags))?;
        if generated_hole(&module_name) {
            return Err(DomainError::BadRequest(
                "generated cross-task hole: use decompose_node in the parent task".into(),
            ));
        }
        let mut validated_imports = Vec::with_capacity(input.imports.len());
        let mut permitted = BTreeSet::new();
        for raw in &input.imports {
            let m = validate_import_module(raw)?;
            permitted.insert(m.clone());
            validated_imports.push(m);
        }
        if let Some(extra) = &input.allowed_imports {
            for raw in extra {
                let m = validate_import_module(raw)?;
                permitted.insert(m);
            }
        }

        let params = CreateTaskDbParams {
            task_id,
            root_node_id,
            module_name,
            frozen_statement: input.frozen_statement,
            imports: validated_imports,
            backend,
            allowed_imports: permitted.into_iter().collect(),
            shared_prelude,
            owner_planner,
            co_planners,
            priority,
            tags,
            dispatch_enabled: input.dispatch_enabled,
        };
        // Existing operators import curated roots. A nonempty shared prelude
        // always needs compiler validation, even for an operator.
        if params.backend == "lean"
            && ((actor.role == "planner" && actor.member_id.is_some())
                || !params.shared_prelude.is_empty())
        {
            self.external_verifier
                .as_ref()
                .ok_or_else(|| {
                    DomainError::ServiceUnavailable(
                        "new Lean tasks require a trusted admission verifier".into(),
                    )
                })?
                .verify_task_admission(&params, actor.member_id.as_deref())
                .await?;
            // The operator can pause creation while the remote check runs.
            if actor.role == "planner"
                && actor.member_id.is_some()
                && !planner_permission(&self.repo, self.planner_can_create_tasks)
                    .await?
                    .value
            {
                return Err(DomainError::Forbidden(
                    "planner task creation disabled by host".into(),
                ));
            }
        }
        self.repo.create_root_task(&params).await
    }

    pub async fn update_task_policy(
        &self,
        actor: &PlannerActor,
        input: UpdateTaskPolicyInput,
    ) -> Result<TaskPolicyMetadata, DomainError> {
        if input.expected_tags.is_some() && input.tags.is_none() {
            return Err(DomainError::BadRequest(
                "expected_tags requires a tag update".into(),
            ));
        }
        if input.expected_co_planners.is_some() && input.co_planners.is_none() {
            return Err(DomainError::BadRequest(
                "expected_co_planners requires a co_planners update".into(),
            ));
        }
        let priority = match input.priority {
            Some(p) => Some(validate_task_priority(p)?),
            None => None,
        };
        let co_planners = input
            .co_planners
            .as_deref()
            .map(normalize_co_planners)
            .transpose()?;
        let expected_co_planners = input
            .expected_co_planners
            .as_deref()
            .map(normalize_co_planners)
            .transpose()?;
        let owner_planner = match &input.owner_planner {
            None => None,
            Some(None) => Some(None),
            Some(Some(o)) => Some(Some(validate_planner_member_id(o)?)),
        };

        let params = UpdateTaskPolicyDbParams {
            actor: actor.clone(),
            task_id: input.task_id,
            priority,
            tags: input.tags,
            expected_tags: input.expected_tags,
            co_planners,
            expected_co_planners,
            dispatch_enabled: input.dispatch_enabled,
            owner_planner,
        };
        self.repo.update_task_policy(&params).await
    }
}
