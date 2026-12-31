//! Read optional measurements only after the response has passed request binding.
//! An unsigned scheduling observation is never evidence of proof validity.
use super::{extract_peak_rss_mb, TrustedJobStatus};
use pm_domain::{MemorySignal, VerificationMetrics};
use serde_json::Value;

pub(super) fn observations(status: &TrustedJobStatus, view: &Value) -> VerificationMetrics {
    let (receipt, failure, draft_peak) = match status {
        TrustedJobStatus::Completed {
            receipt_json,
            failure_class,
            ..
        } => (receipt_json, failure_class.as_deref(), None),
        TrustedJobStatus::DraftCompleted {
            failure_class,
            peak_rss_mb,
            ..
        } => (
            &view["draft_result"],
            failure_class.as_deref(),
            *peak_rss_mb,
        ),
        TrustedJobStatus::Exhausted | TrustedJobStatus::ExhaustedWithDetails { .. } => {
            (&Value::Null, None, None)
        }
        TrustedJobStatus::Pending { .. } => return VerificationMetrics::default(),
    };
    let metrics = &view["metrics"];
    let unsigned = |key: &str| receipt[key].as_u64().or_else(|| metrics[key].as_u64());
    let peak_rss_mb = extract_peak_rss_mb(receipt)
        .or(draft_peak)
        .or_else(|| extract_peak_rss_mb(metrics));
    let memory_limit_mb = [receipt, metrics].into_iter().find_map(|source| {
        source["memory_limit_mb"]
            .as_f64()
            .filter(|n| n.is_finite() && *n > 0.)
    });
    let memory_signal = match failure {
        Some("timeout" | "resource_limit") => {
            let signal = receipt["memory_signal"]
                .as_str()
                .or_else(|| metrics["memory_signal"].as_str());
            match signal {
                Some("MEMORY_LIMIT") => Some(MemorySignal::Limit),
                Some("OOM_NEAR_LIMIT") => Some(MemorySignal::NearLimit),
                // Other resource failures can mean thread limits. Only the
                // verifier can tell whether the process was killed.
                _ if failure == Some("timeout")
                    && peak_rss_mb
                        .zip(memory_limit_mb)
                        .is_some_and(|(p, l)| p >= 0.95 * l) =>
                {
                    Some(MemorySignal::NearLimit)
                }
                _ => None,
            }
        }
        _ => None,
    };
    VerificationMetrics {
        queue_wait_ms: unsigned("queue_wait_ms"),
        // Legacy elapsed_ms also covers setup. Do not subtract unlike clocks.
        compile_ms: unsigned("compile_ms"),
        peak_rss_mb,
        memory_limit_mb,
        memory_signal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn draft(failure: &str) -> TrustedJobStatus {
        TrustedJobStatus::DraftCompleted {
            outcome: "infra_fault".into(),
            failure_class: Some(failure.into()),
            detail: None,
            worker_id: None,
            peak_rss_mb: None,
        }
    }

    #[test]
    fn exhaustion_keeps_available_observations_without_inventing_a_failure_class() {
        let view = json!({"metrics":{"queue_wait_ms":1000, "memory_signal":"MEMORY_LIMIT"}});
        let observed = observations(&TrustedJobStatus::Exhausted, &view);
        assert_eq!(
            observed,
            VerificationMetrics {
                queue_wait_ms: Some(1000),
                ..Default::default()
            }
        );
    }

    #[test]
    fn pressure_requires_failure_and_a_limit_or_an_explicit_worker_signal() {
        let mut view = json!({"metrics":{"peak_rss_mb": 950, "memory_limit_mb": 1000}});
        assert_eq!(
            observations(&draft("timeout"), &view).memory_signal,
            Some(MemorySignal::NearLimit)
        );
        assert_eq!(
            observations(&draft("environment"), &view).memory_signal,
            None
        );
        assert_eq!(
            observations(&draft("resource_limit"), &view).memory_signal,
            None
        );
        view["metrics"]["peak_rss_mb"] = json!(949.99);
        assert_eq!(observations(&draft("timeout"), &view).memory_signal, None);
        view["metrics"]["memory_limit_mb"] = Value::Null;
        assert_eq!(
            observations(&draft("resource_limit"), &view).memory_signal,
            None
        );
        view["metrics"]["memory_signal"] = json!("MEMORY_LIMIT");
        assert_eq!(
            observations(&draft("resource_limit"), &view).memory_signal,
            Some(MemorySignal::Limit)
        );
    }

    #[test]
    fn legacy_or_malformed_evidence_never_fabricates_compile_or_queue_time() {
        let view = json!({"draft_result":{"elapsed_ms":500, "peak_rss_kb":4096},
            "metrics":{"queue_wait_ms":-10, "compile_ms":"33", "memory_limit_mb":0,
                       "memory_signal":"unrecognized", "ok":true}});
        let metrics = observations(&draft("timeout"), &view);
        assert_eq!(
            metrics,
            VerificationMetrics {
                peak_rss_mb: Some(4.),
                ..Default::default()
            }
        );
        let mut result = json!({"ok":false});
        metrics.attach(&mut result);
        assert_eq!(result, json!({"ok":false, "peak_rss_mb":4.0}));
    }

    #[test]
    fn signed_observations_take_precedence_and_zero_is_measured() {
        let status = TrustedJobStatus::Completed {
            outcome: "passed".into(),
            trusted: true,
            verified: true,
            failure_class: None,
            receipt_json: json!({"compile_ms":40, "peak_rss_kb":1024}),
        };
        let view =
            json!({"metrics":{"queue_wait_ms":0,"compile_ms":10, "memory_signal":"MEMORY_LIMIT"}});
        let observed = observations(&status, &view);
        assert_eq!(observed.queue_wait_ms, Some(0));
        assert_eq!(observed.compile_ms, Some(40));
        assert_eq!(observed.peak_rss_mb, Some(1.));
        assert_eq!(observed.memory_signal, None);
    }
}
