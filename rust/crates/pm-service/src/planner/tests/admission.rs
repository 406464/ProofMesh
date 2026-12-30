use super::*;
use crate::verifier::{
    ExternalVerifierRuntime, McpDecompositionDispatchInput, McpDecompositionOutcome,
    McpProofDispatchInput,
};

struct Admission {
    pause: Option<InMemoryPlannerRepo>,
}

#[async_trait::async_trait]
impl ExternalVerifierRuntime for Admission {
    async fn verify_task_admission(
        &self,
        task: &CreateTaskDbParams,
        creator: Option<&str>,
    ) -> Result<(), DomainError> {
        assert_eq!(creator, Some("Ada"));
        assert_eq!(task.owner_planner.as_deref(), creator);
        assert_eq!(task.shared_prelude, "def sample := 2");
        assert_eq!(task.imports, ["Init"]);
        if let Some(repo) = &self.pause {
            repo.set_setting(PLANNER_CAN_CREATE_TASKS, "false", 1);
        }
        if task.frozen_statement == "True" {
            return Err(DomainError::BadRequest("automatic proof".into()));
        }
        Ok(())
    }

    async fn dispatch_mcp_proof(
        &self,
        _: McpProofDispatchInput,
    ) -> Result<PublicVerificationJobRecord, DomainError> {
        unreachable!()
    }
    async fn dispatch_mcp_decomposition(
        &self,
        _: McpDecompositionDispatchInput,
    ) -> Result<McpDecompositionOutcome, DomainError> {
        unreachable!()
    }
    async fn poll_mcp_job(
        &self,
        _: &str,
        _: f64,
    ) -> Result<Option<PublicVerificationJobRecord>, DomainError> {
        unreachable!()
    }
}

#[tokio::test]
async fn admission_commits_only_after_success_and_rechecks_planner_switch() {
    let repo = InMemoryPlannerRepo::default();
    let svc = PlannerWriteService::new(repo.clone())
        .with_external_verifier(Arc::new(Admission { pause: None }));
    let mut task = sample_input("gate", None);
    task.backend = "lean".into();
    task.imports = vec!["Init".into()];
    task.shared_prelude = "def sample := 2".into();
    task.frozen_statement = "True".into();
    assert!(matches!(
        svc.create_task(&planner(), task.clone()).await,
        Err(DomainError::BadRequest(_))
    ));
    assert_eq!(repo.created_count(), 0);
    task.frozen_statement = "∀ m n : Nat, m * n = n * m".into();
    svc.create_task(&planner(), task.clone()).await.unwrap();
    task.task_id = "paused".into();
    let paused = svc.with_external_verifier(Arc::new(Admission {
        pause: Some(repo.clone()),
    }));
    assert!(matches!(
        paused.create_task(&planner(), task).await,
        Err(DomainError::Forbidden(_))
    ));
    assert_eq!(repo.created_count(), 1);
}

fn planner() -> PlannerActor {
    PlannerActor {
        role: "planner".into(),
        member_id: Some("Ada".into()),
    }
}

#[tokio::test]
async fn admission_fails_closed_without_verifier_and_preserves_operator_import() {
    let repo = InMemoryPlannerRepo::default();
    let svc = PlannerWriteService::new(repo.clone());
    let mut task = sample_input("admission_1", None);
    task.backend = "lean".into();
    assert!(matches!(
        svc.create_task(&planner(), task.clone()).await,
        Err(DomainError::ServiceUnavailable(_))
    ));
    let admin = PlannerActor {
        role: "admin".into(),
        member_id: Some("Ops".into()),
    };
    task.shared_prelude = "def sample := 2".into();
    assert!(matches!(
        svc.create_task(&admin, task.clone()).await,
        Err(DomainError::ServiceUnavailable(_))
    ));
    assert_eq!(repo.created_count(), 0);
    task.shared_prelude.clear();
    svc.create_task(&admin, task).await.unwrap();
    assert_eq!(repo.created_count(), 1);
}

#[tokio::test]
async fn reserved_holes_cannot_be_created() {
    let repo = InMemoryPlannerRepo::default();
    let svc = PlannerWriteService::new(repo.clone());
    for name in ["Demo.GoalH02Z01", "Demo.GoalZ03_2", "Demo.GoalZ01Z03"] {
        let mut task = sample_input("admission_2", None);
        task.module_name = name.into();
        assert!(matches!(svc.create_task(&planner(), task).await,
            Err(DomainError::BadRequest(ref reason)) if reason.contains("decompose_node")));
    }
    for tag in ["zuochai", "Goldbach-mainline-hole"] {
        let mut task = sample_input("admission_3", None);
        task.tags.push(tag.into());
        assert!(matches!(
            svc.create_task(&planner(), task).await,
            Err(DomainError::BadRequest(_))
        ));
    }
    assert_eq!(repo.created_count(), 0);
    let mut ordinary = sample_input("algebra", None);
    ordinary.module_name = "Demo.Z01".into();
    svc.create_task(&planner(), ordinary).await.unwrap();
    assert_eq!(repo.created_count(), 1);
}
