//! Explicit refutation input and authorized access to the exact signed source.
use super::*;

pub(super) fn check_arguments(args: &Value) -> Result<(), NativeToolError> {
    // Only the Host can supply the statement, dependencies and import policy.
    let allowed = [
        "node_id",
        "agent_id",
        "lease_epoch",
        "submission_id",
        "proof_body",
    ];
    if args.as_object().is_none_or(|obj| {
        obj.iter().any(|(key, value)| {
            !allowed.contains(&key.as_str())
                && !(key == "operation"
                    && value.as_str() == Some(ProofDeliveryOperation::VerifyRefutation.as_str()))
        })
    }) {
        return Err(DomainError::BadRequest(
            "refutation accepts only node_id, agent_id, lease_epoch, submission_id and proof_body"
                .into(),
        )
        .into());
    }
    Ok(())
}

impl<R: NodeWriteRepository + McpProverRepository> McpService<R> {
    /// Called only after job authorization. Never poll the verifier or reconstruct
    /// from live nodes: the original statement and its dependencies can change.
    pub(super) async fn read_refutation_evidence(
        &self,
        job: &PublicVerificationJobRecord,
        now: f64,
    ) -> Result<Value, NativeToolError> {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let mut response = verification_job_payload(job, now);
        let result = &response["result"];
        let unavailable =
            || DomainError::Conflict("no verified refutation source available for this job".into());
        if job.operation != "verify_refutation"
            || job.pending
            || job.status != "DONE"
            || result["ok"] != true
            || result["trusted"] != true
        {
            return Err(unavailable().into());
        }
        let digest = result["refutation"]["content_sha256"]
            .as_str()
            .ok_or_else(unavailable)?;
        let source = self
            .repo
            .get_refutation_source(job)
            .await
            .map_err(DataError::into_domain)?
            .filter(|s| crate::verifier::assembly::matches_frozen_source(s, digest))
            .ok_or_else(unavailable)?;
        // Preserve the signed bytes without injecting raw peer-supplied comments
        // into a reviewing agent's text context.
        response["refutation_source"] = json!({
            "lean_utf8_base64": STANDARD.encode(source.as_bytes()),
            "untrusted": true,
        });
        Ok(response)
    }
}
