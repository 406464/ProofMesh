//! Signed root admission probe. It is deliberately not a proof of the
//! submitted proposition and must never be reconciled into the proof tree.
use super::*;
use crate::verifier::assembly::{
    assemble_leaf_obligation, glue_child_proposition_type, AssembledLeanLeaf,
};
use crate::verifier::AdmissionProbe;
use pm_domain::{CreateTaskDbParams, LeafVerificationContext};

pub(super) fn assemble(
    task: &CreateTaskDbParams,
    probe: AdmissionProbe,
) -> Result<AssembledLeanLeaf, DomainError> {
    crate::mcp::skeleton::check_scoped_fragment(&task.frozen_statement, "frozen_statement", false)?;
    crate::mcp::skeleton::check_child_statement_attributes(
        &task.frozen_statement,
        "frozen_statement",
    )?;
    let proposition = glue_child_proposition_type(&task.frozen_statement)?;
    if proposition.len() > 64 * 1024 || task.allowed_imports.len() > 256 {
        return Err(DomainError::BadRequest(
            "root exceeds Lean signature or module limits".into(),
        ));
    }
    // Let-bound RHSs do not get theorem autoImplicit binders. This elaboration
    // is independent of tactic execution and uses its own signed receipt.
    // Keep the generated theorem's signature constant, and scope declarations
    // and imports exactly as for ordinary verification of the root leaf.
    let ctx = LeafVerificationContext {
        node_id: "Admission".into(),
        statement: "True".into(),
        task_imports: task.imports.clone(),
        allowed_imports: task.allowed_imports.clone(),
        shared_prelude: task.shared_prelude.clone(),
        ..Default::default()
    };
    let arithmetic = if task.imports.iter().any(|m| m == "Mathlib") {
        " | norm_num"
    } else {
        ""
    };
    let prop = proposition.replace('\n', "\n    ");
    let body = match probe {
        AdmissionProbe::WellFormed => format!(
            "by
  let pmTarget : Prop := (
    {prop}
  )
  exact True.intro"
        ),
        AdmissionProbe::Automatic => format!(
            "by
  let pmTarget : Prop := (
    {prop}
  )
  set_option maxHeartbeats 50000 in
    have : pmTarget := by
      unfold pmTarget
      first | trivial | rfl | decide{arithmetic} | simp
  exact True.intro"
        ),
    };
    assemble_leaf_obligation(&ctx, &body, "", None)
}

fn unavailable() -> DomainError {
    DomainError::ServiceUnavailable(
        "Lean task admission pending or unavailable; retry with identical arguments".into(),
    )
}

pub(super) async fn verify(
    api: &dyn ExternalVerifierApi,
    task: &CreateTaskDbParams,
    creator: Option<&str>,
    probe: AdmissionProbe,
    budget: Duration,
) -> Result<bool, DomainError> {
    let (capability, environment_id) = api
        .trusted_scope()
        .filter(|(cap, _)| is_lean_l1_capability(cap))
        .ok_or_else(unavailable)?;
    let assembled = assemble(task, probe)?;
    let mut payload = VerifierLeanPayload {
        request: VerifierRequestEnvelope {
            schema_version: 1,
            request_id: String::new(),
            project_id: "pm-task-admission".into(),
            bench_id: crate::verifier::LEAN4_BENCH_ID.into(),
            manifest_version: "1".into(),
            work_id: contract_identifier("module", &task.module_name),
            work_version: 1,
            delivery_id: String::new(),
            capability: capability.to_owned(),
            environment_id: environment_id.to_owned(),
            content_sha256: assembled.content_sha256,
        },
        source: assembled.source,
        signatures: vec![assembled.signature],
        allowed_imports: assembled.allowed_imports,
        target_module: None,
        allow_sorry: false,
        submitter_member_id: creator.map(str::to_owned),
    };
    // Random task/node IDs are assigned by each retry. Only the compiler
    // input and its authenticated execution context identify this check.
    let key = serde_json::to_vec(&("admission-v2", api.lean_replay_scope(), &payload))
        .map_err(|_| DomainError::Internal("serialize admission context".into()))?;
    let key = hex::encode(Sha256::digest(key));
    tokio::time::timeout(budget, async {
        // Never enqueue a second job while the first is pending. Retry only
        // terminal infrastructure failures, at most one new attempt per RPC.
        for attempt in 0..8 {
            let id = format!("pmadmit-{key}-{attempt}");
            payload.request.request_id = id.clone();
            payload.request.delivery_id = id;
            api.preflight_replan_payload(&payload)?;
            let mut status = match api.probe_trusted_status(&payload.request).await {
                Err(DomainError::NotFound(_)) => {
                    api.enqueue_trusted_lean(&payload).await?;
                    TrustedJobStatus::Pending {
                        state: "queued".into(),
                    }
                }
                Ok(status) if replan::retryable_terminal(&status) => continue,
                other => other?,
            };
            let mut delay_ms = 250;
            while matches!(status, TrustedJobStatus::Pending { .. }) {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                delay_ms = (delay_ms * 2).min(2_000);
                status = match api.poll_trusted_status(&payload.request).await {
                    Err(DomainError::NotFound(_)) => return Err(unavailable()),
                    status => status?,
                };
            }
            return match status {
                TrustedJobStatus::Completed {
                    verified: true,
                    trusted: true,
                    outcome,
                    failure_class: None,
                    ..
                } if outcome == "passed" => Ok(true),
                TrustedJobStatus::Completed {
                    verified: false,
                    trusted: true,
                    outcome,
                    failure_class: Some(class),
                    ..
                } if outcome == "failed" && class == "proof_rejected" => Ok(false),
                _ => Err(unavailable()),
            };
        }
        Err(unavailable())
    })
    .await
    .map_err(|_| unavailable())?
}
