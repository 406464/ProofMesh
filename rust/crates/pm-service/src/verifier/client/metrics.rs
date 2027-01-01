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
        // The first lease can be measured before completion, even when the
        // verifier has requeued the job. Ignore any stale execution metrics.
        TrustedJobStatus::Pending { .. } => {
            return VerificationMetrics {
                queue_wait_ms: view["metrics"]["queue_wait_ms"].as_u64(),
                ..Default::default()
            }
        }
    };
    let metrics = &view["metrics"];
    let unsigned = |key: &str| receipt[key].as_u64().or_else(|| metrics[key].as_u64());
    // Old draft_result rounds to two decimals; metrics retains the original
    // KiB precision. Rounding can cross the 95% threshold on a timeout.
    // Formal signed receipts still take precedence over unsigned metrics.
    let reported = extract_peak_rss_mb(receipt).or(draft_peak);
    let observed = extract_peak_rss_mb(metrics);
    let peak_rss_mb = if matches!(status, TrustedJobStatus::DraftCompleted { .. }) {
        observed.or(reported)
    } else {
        reported.or(observed)
    };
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
    fn draft_timeout_uses_the_unrounded_probe_peak_at_the_95_percent_boundary() {
        // Verifier #155 sends both a two-decimal legacy draft peak and the
        // original KiB converted to MiB. Both sides round to 7782.40 MiB.
        for (kb, expected) in [
            (7_969_177, None),
            (7_969_178, Some(MemorySignal::NearLimit)),
        ] {
            let exact = f64::from(kb) / 1024.;
            let view = json!({
                "draft_result":{"peak_rss_mb":7782.40},
                "metrics":{"peak_rss_mb":exact,"memory_limit_mb":8192}
            });
            let read = observations(&draft("timeout"), &view);
            assert_eq!(read.memory_signal, expected);
            assert_eq!(read.peak_rss_mb, Some(exact));
        }
        for missing in [Value::Null, json!(0), json!("unavailable")] {
            let view =
                json!({"draft_result":{"peak_rss_mb":210.12},"metrics":{"peak_rss_mb":missing}});
            assert_eq!(
                observations(&draft("timeout"), &view).peak_rss_mb,
                Some(210.12)
            );
        }
    }

    #[test]
    fn pending_retains_only_a_measured_queue_wait() {
        for state in ["leased", "queued"] {
            let status = TrustedJobStatus::Pending {
                state: state.into(),
            };
            for (raw, expected) in [
                (json!(34), Some(34)),
                (json!(0), Some(0)),
                (json!(-2), None),
                (json!("1"), None),
                (Value::Null, None),
            ] {
                let view = json!({"metrics":{"queue_wait_ms":raw, "compile_ms":120, "peak_rss_mb":9.5,
                    "memory_limit_mb":10,"memory_signal":"OOM_NEAR_LIMIT"}});
                assert_eq!(
                    observations(&status, &view),
                    VerificationMetrics {
                        queue_wait_ms: expected,
                        ..Default::default()
                    }
                );
            }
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
        let view = json!({"metrics":{"queue_wait_ms":0,"compile_ms":10, "peak_rss_mb":128, "memory_signal":"MEMORY_LIMIT"}});
        let observed = observations(&status, &view);
        assert_eq!(observed.queue_wait_ms, Some(0));
        assert_eq!(observed.compile_ms, Some(40));
        assert_eq!(observed.peak_rss_mb, Some(1.));
        assert_eq!(observed.memory_signal, None);
    }
}
