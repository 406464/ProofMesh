//! Host reservations for proposals and structured planner executions. A
//! completed job is evidence about a glue obligation, never a graph write.

mod dispatch;
mod reconcile;

use super::super::{extract_peak_rss_mb, infra_execution_class, DISPATCH_TIMEOUT_SECS};
use super::*;
use crate::verifier::client::is_confirmed_unsent;
use serde_json::Value;

// Allow one dispatch grace period for the initial POST and one for an
// authorized replay. A resend near the deadline gets its own RPC grace.
const REPLAN_RECOVERY_SECS: f64 = 2.0 * DISPATCH_TIMEOUT_SECS;

fn unsent_replan_fault(request_id: &str) -> Value {
    replan_fault(
        request_id,
        "dispatch",
        "VERIFIER_DISPATCH_UNSENT",
        "verifier confirmed the replan request was not sent",
        true,
    )
}

fn replan_fault(
    request_id: &str,
    stage: &str,
    code: &str,
    message: &str,
    retryable: bool,
) -> Value {
    // Keep the audit execution class (and guard_ok=false) used by pm-data.
    // The public error_code and stage distinguish non-worker failures.
    json!({
        "ok": false, "verified": false, "trusted": false,
        "compiler_checked": false, "draft_only": false, "verification_only": true,
        "execution_class": "ENV_FAULT", "error_code": code, "error": message,
        "stage": stage, "request_id": request_id, "retryable": retryable,
    })
}

pub(super) fn infra_fault(request_id: &str, class: Option<&str>, receipt: &Value) -> Value {
    // Only copy typed measurements and known classifications. Even a signed
    // detail may contain source, credentials, host paths or raw stderr.
    let (class, message) = match class {
        Some("resource_limit") => ("resource_limit", "replan verifier reached a resource limit"),
        Some("timeout") => ("timeout", "replan verification timed out"),
        Some("invalid_input") => ("invalid_input", "invalid replan verifier input"),
        _ => ("environment", "replan verifier environment fault"),
    };
    let execution = infra_execution_class(Some(class));
    let code = if class == "invalid_input" {
        "INVALID_INPUT"
    } else {
        crate::verifier::verification_error_code(Some(execution))
    };
    let mut result = replan_fault(
        request_id,
        "worker",
        code,
        message,
        class != "invalid_input",
    );
    result["execution_class"] = json!(execution);
    result["outcome"] = json!("infra_fault");
    result["failure_class"] = json!(class);
    if class == "environment" {
        result["next_action"] = json!(
            "No Lean verdict. If the fault recurs, give the operator the request_id and attempt to check the worker logs."
        );
    }
    if let Some(detail) = receipt["detail"].as_str() {
        if let Some(action) = worker_fault_action(class, detail) {
            result["reason"] = json!(detail);
            result["next_action"] = json!(action);
        }
    }
    for field in ["attempt", "elapsed_ms"] {
        if let Some(number) = receipt[field].as_u64() {
            result[field] = json!(number);
        }
    }
    if let Some(rss) = extract_peak_rss_mb(receipt) {
        result["peak_rss_mb"] = json!(rss);
    }
    result
}

/// Match complete executor messages only. A quoted message inside source or
/// a diagnostic followed by stderr is not safe to reflect or classify.
fn worker_fault_action(class: &str, detail: &str) -> Option<&'static str> {
    Some(match (class, detail) {
        (_, "invalid frozen declaration set" | "invalid frozen signature") =>
            "Check the assembled parent and child declarations and the selected worker's signature limits before retrying.",
        ("environment", "workspace lock unavailable")
        | ("timeout", "workspace lock deadline exceeded") =>
            "The worker could not acquire the workspace lock. Retry later or report the request_id to the operator.",
        ("timeout", "probe exceeded its time budget" | "compiler process exceeded its sandbox time budget" | "the job exceeded its time limit") =>
            "The verification process timed out. Check compile_ms and memory_signal before retrying or splitting the proposal.",
        (_, "deadline exceeded") | ("timeout", "verification deadline exceeded") =>
            "The worker deadline expired. Report the request_id if this recurs.",
        (_, "out of memory")
        | ("resource_limit", "Lean reached its configured memory limit (-M)"
            | "compiler aborted with std::bad_alloc (out of memory)"
            | "compiler reported out of memory") =>
            "Reduce the glue and imports or split the proposal before retrying.",
        ("resource_limit", "compiler process killed by sandbox OOM or SIGKILL (exit 137)") =>
            "Check the worker exit and memory logs. SIGKILL alone does not establish an out-of-memory failure.",
        ("resource_limit", "probe exceeded its diagnostic budget"
            | "preflight diagnostic budget exhausted" | "compiler output exceeded the limit") =>
            "Reduce compiler output before retrying the proposal.",
        _ => return None,
    })
}

#[cfg(test)]
#[test]
fn worker_reasons_must_match_the_entire_message() {
    for (class, detail) in [
        ("environment", "invalid frozen declaration set"),
        ("timeout", "workspace lock deadline exceeded"),
        ("timeout", "the job exceeded its time limit"),
        (
            "resource_limit",
            "Lean reached its configured memory limit (-M)",
        ),
        (
            "resource_limit",
            "compiler process killed by sandbox OOM or SIGKILL (exit 137)",
        ),
        ("resource_limit", "compiler output exceeded the limit"),
    ] {
        let make = |text: &str| infra_fault("test", Some(class), &json!({"detail": text}));
        let fault = make(detail);
        assert_eq!(fault["reason"], detail);
        assert!(fault["next_action"].is_string());
        for tainted in [
            format!("{detail}\nsensitive"),
            format!("sensitive: {detail}"),
        ] {
            let result = make(&tainted);
            assert!(result.get("reason").is_none());
            assert!(!result.to_string().contains("sensitive"));
        }
    }
    assert!(worker_fault_action("environment", "probe exceeded its time budget").is_none());
}

impl ReplanGlueVerifyInput {
    /// The application receipt binds only the submitted plan and optional
    /// version. Actor identity scopes the receipt separately. The clock,
    /// current graph and verifier scope must never enter this digest.
    pub(crate) fn replan_operation(
        &self,
        id: &str,
    ) -> Result<pm_domain::ReplanOperation, DomainError> {
        let operation_id = pm_domain::validate_entity_id("operation_id", id)?;
        let bytes = serde_json::to_vec(&(
            "pm-replan-execute-v1",
            &self.target_node_id,
            self.expected_version,
            &self.keep_children,
            &self.shared_child_ids,
            &self.children,
            &self.glue_proof,
            &self.glue_helpers,
        ))
        .map_err(|e| DomainError::Internal(format!("encode replan operation: {e}")))?;
        Ok(pm_domain::ReplanOperation {
            operation_id,
            request_digest: hex::encode(Sha256::digest(bytes)),
        })
    }
}

impl<R: ExternalVerifierRepository> ExternalVerifierBridge<R> {
    fn replan_scope_digest(&self) -> String {
        hex::encode(Sha256::digest(self.api.lean_replay_scope().to_string()))
    }
}
