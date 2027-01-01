//! Independent opt-in policies for signed Lean admission checks.
use crate::verifier::{AdmissionProbe, ExternalVerifierRuntime};
use pm_domain::{CreateTaskDbParams, DomainError, PlannerActor};
use std::{sync::Arc, time::Duration};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AdmissionMode {
    #[default]
    Off,
    Observe,
    Enforce,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdmissionPolicy {
    pub well_formedness: AdmissionMode,
    pub auto_proof: AdmissionMode,
}

impl AdmissionPolicy {
    pub(super) fn for_task(self, actor: &PlannerActor, task: &CreateTaskDbParams) -> Self {
        if task.backend != "lean" {
            return Self::default();
        }
        let mut selected = if actor.role == "planner" && actor.member_id.is_some() {
            self
        } else {
            Self::default()
        };
        // Previously the Host rejected every nonempty prelude without a
        // compiler check. Neither off nor observation authorizes storing one.
        if !task.shared_prelude.is_empty() {
            selected.well_formedness = AdmissionMode::Enforce;
        }
        selected
    }

    fn checks(self) -> [(AdmissionProbe, AdmissionMode); 2] {
        [
            (AdmissionProbe::WellFormed, self.well_formedness),
            (AdmissionProbe::Automatic, self.auto_proof),
        ]
    }

    pub(super) fn requires_verifier(self) -> bool {
        self.checks()
            .iter()
            .any(|(_, mode)| *mode == AdmissionMode::Enforce)
    }

    pub(super) async fn enforce(
        self,
        verifier: Option<&dyn ExternalVerifierRuntime>,
        task: &CreateTaskDbParams,
        creator: Option<&str>,
    ) -> Result<(), DomainError> {
        let verifier = verifier.ok_or_else(|| {
            DomainError::ServiceUnavailable(
                if task.shared_prelude.is_empty() {
                    "ADMISSION_UNAVAILABLE: ask the operator to configure a trusted Lean verifier".into()
                } else {
                    "ADMISSION_UNAVAILABLE: shared_prelude requires a trusted Lean verifier; omit it or ask the operator to configure one".into()
                },
            )
        })?;
        for (probe, mode) in self.checks() {
            if mode != AdmissionMode::Enforce {
                continue;
            }
            // Even with both checks selected the combined transport budget
            // stays below the router deadline. Slow jobs reuse their keys.
            let passed = verifier.verify_task_admission(task, creator, probe, Duration::from_secs(8)).await
                .map_err(|e| match e {
                    DomainError::ServiceUnavailable(_) => DomainError::ServiceUnavailable(format!(
                        "ADMISSION_UNAVAILABLE: {probe:?} pending or unavailable; retry identical arguments. If persistent, check the trusted verifier queue"
                    )),
                    other => other,
                })?;
            match (probe, passed) {
                (AdmissionProbe::WellFormed, false) => return Err(DomainError::BadRequest(
                    "ADMISSION_WELL_FORMEDNESS: Lean could not elaborate the root as Prop; check imports, shared_prelude and unbound names in frozen_statement".into()
                )),
                (AdmissionProbe::Automatic, true) => return Err(DomainError::BadRequest(
                    "ADMISSION_AUTOMATIC_PROOF: the configured Lean tactics solved this goal; inline the proof or ask an operator to review this independent task".into()
                )),
                _ => (),
            }
        }
        Ok(())
    }

    pub(super) fn observe(
        self,
        verifier: Option<Arc<dyn ExternalVerifierRuntime>>,
        task: CreateTaskDbParams,
        creator: Option<String>,
    ) {
        // No queueing of observers: at most two tasks can consume check
        // capacity in this Host process. Only record categorical outcomes.
        static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        if !self
            .checks()
            .iter()
            .any(|(_, mode)| *mode == AdmissionMode::Observe)
        {
            return;
        }
        let Some(verifier) = verifier else {
            tracing::info!(task_id=%task.task_id, "admission observation skipped: unconfigured");
            return;
        };
        let Ok(slot) = SLOTS.try_acquire() else {
            tracing::info!(task_id=%task.task_id, "admission observation skipped: busy");
            return;
        };
        tokio::spawn(async move {
            let _slot = slot;
            for (probe, mode) in self.checks() {
                if mode != AdmissionMode::Observe {
                    continue;
                }
                let result = verifier
                    .verify_task_admission(
                        &task,
                        creator.as_deref(),
                        probe,
                        Duration::from_secs(600),
                    )
                    .await;
                let outcome = match (probe, result) {
                    (AdmissionProbe::WellFormed, Ok(true)) => "well_formed",
                    (AdmissionProbe::WellFormed, Ok(false)) => "elaboration_rejected",
                    (AdmissionProbe::Automatic, Ok(true)) => "automatically_proved",
                    (AdmissionProbe::Automatic, Ok(false)) => "not_automatically_proved",
                    (_, Err(_)) => "unavailable",
                };
                tracing::info!(task_id=%task.task_id, ?probe, outcome, "admission observation");
            }
        });
    }
}
