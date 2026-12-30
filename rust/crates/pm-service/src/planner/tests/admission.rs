use super::*;
use crate::verifier::{
    AdmissionProbe, ExternalVerifierRuntime, McpDecompositionDispatchInput,
    McpDecompositionOutcome, McpProofDispatchInput,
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
        probe: AdmissionProbe,
        _: std::time::Duration,
    ) -> Result<bool, DomainError> {
        assert_eq!(creator, Some("Ada"));
        assert_eq!(task.owner_planner.as_deref(), creator);
        if let Some(repo) = &self.pause {
            repo.set_setting(PLANNER_CAN_CREATE_TASKS, "false", 1);
        }
        if task.frozen_statement == "slow" {
            return std::future::pending().await;
        }
        Ok(match probe {
            AdmissionProbe::WellFormed => task.frozen_statement != "BAD",
            AdmissionProbe::Automatic => task.frozen_statement == "True",
        })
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
        .with_admission_policy(AdmissionPolicy {
            well_formedness: AdmissionMode::Enforce,
            auto_proof: AdmissionMode::Enforce,
        })
        .with_external_verifier(Arc::new(Admission { pause: None }));
    let mut task = sample_input("gate", None);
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
    let svc = PlannerWriteService::new(repo.clone()).with_admission_policy(AdmissionPolicy {
        well_formedness: AdmissionMode::Enforce,
        auto_proof: AdmissionMode::Off,
    });
    let mut task = sample_input("admission_1", None);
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
async fn admission_names_only_warn_but_reserved_tags_cannot_be_assigned() {
    let repo = InMemoryPlannerRepo::default();
    let svc = PlannerWriteService::new(repo.clone());
    for name in ["Demo.GoalH02Z01", "Demo.GoalZ03_2", "Demo.GoalZ01Z03"] {
        let mut task = sample_input("admission_2", None);
        task.module_name = name.into();
        svc.create_task(&planner(), task).await.unwrap();
    }
    for tag in ["zuochai", "Goldbach-mainline-hole"] {
        let mut task = sample_input("admission_3", None);
        task.tags.push(tag.into());
        assert!(matches!(
            svc.create_task(&planner(), task).await,
            Err(DomainError::BadRequest(_))
        ));
    }
    assert_eq!(repo.created_count(), 3);
    let mut ordinary = sample_input("algebra", None);
    ordinary.module_name = "Demo.Z01".into();
    svc.create_task(&planner(), ordinary).await.unwrap();
    assert_eq!(repo.created_count(), 4);
}

#[tokio::test]
async fn admission_default_and_observation_work_offline_and_no_prelude_is_stored_unchecked() {
    let repo = InMemoryPlannerRepo::default();
    let mut task = sample_input("offline", None);
    PlannerWriteService::new(repo.clone())
        .create_task(&planner(), task.clone())
        .await
        .unwrap();
    let observe = PlannerWriteService::new(repo.clone()).with_admission_policy(AdmissionPolicy {
        well_formedness: AdmissionMode::Observe,
        auto_proof: AdmissionMode::Observe,
    });
    task.task_id = "observe".into();
    observe.create_task(&planner(), task.clone()).await.unwrap();
    task.shared_prelude = "def sample := 2".into();
    assert!(matches!(
        observe.create_task(&planner(), task).await,
        Err(DomainError::ServiceUnavailable(_))
    ));
    assert_eq!(repo.created_count(), 2);
}

#[tokio::test]
async fn admission_policy_matrix_preserves_independent_diagnostics() {
    use AdmissionMode::{Enforce, Observe, Off};
    for well_formedness in [Off, Observe, Enforce] {
        for auto_proof in [Off, Observe, Enforce] {
            let repo = InMemoryPlannerRepo::default();
            let svc = PlannerWriteService::new(repo)
                .with_admission_policy(AdmissionPolicy {
                    well_formedness,
                    auto_proof,
                })
                .with_external_verifier(Arc::new(Admission { pause: None }));
            for (statement, should_block, diagnostic) in [
                (
                    "BAD",
                    well_formedness == Enforce,
                    "ADMISSION_WELL_FORMEDNESS",
                ),
                ("True", auto_proof == Enforce, "ADMISSION_AUTOMATIC_PROOF"),
                ("independent", false, ""),
            ] {
                let mut task = sample_input(statement, None);
                task.frozen_statement = statement.into();
                let result = svc.create_task(&planner(), task).await;
                if should_block {
                    assert!(
                        matches!(result,Err(DomainError::BadRequest(e)) if e.contains(diagnostic))
                    );
                } else {
                    result.unwrap();
                }
            }
        }
    }
}

#[tokio::test]
async fn admission_disabled_or_observed_roots_do_not_wait_for_a_busy_verifier() {
    for mode in [AdmissionMode::Off, AdmissionMode::Observe] {
        let repo = InMemoryPlannerRepo::default();
        let svc = PlannerWriteService::new(repo.clone())
            .with_admission_policy(AdmissionPolicy {
                well_formedness: mode,
                auto_proof: mode,
            })
            .with_external_verifier(Arc::new(Admission { pause: None }));
        let mut task = sample_input("slow", None);
        task.frozen_statement = "slow".into();
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            svc.create_task(&planner(), task),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(repo.created_count(), 1);
    }
}
