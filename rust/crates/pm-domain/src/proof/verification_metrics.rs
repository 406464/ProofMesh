//! Optional observations from a worker. These must never authorize a verdict.
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VerificationMetrics {
    pub queue_wait_ms: Option<u64>,
    pub compile_ms: Option<u64>,
    pub peak_rss_mb: Option<f64>,
    pub memory_limit_mb: Option<f64>,
    pub memory_signal: Option<MemorySignal>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemorySignal {
    Limit,
    NearLimit,
}

impl VerificationMetrics {
    /// Attach only the typed metric allowlist, never arbitrary verifier JSON.
    pub fn attach(&self, result: &mut Value) {
        if let Some(ms) = self.queue_wait_ms {
            result["queue_wait_ms"] = json!(ms);
        }
        if let Some(ms) = self.compile_ms {
            result["compile_ms"] = json!(ms);
        }
        if let Some(peak) = self.peak_rss_mb {
            result["peak_rss_mb"] = json!(peak);
        }
        if let Some(limit) = self.memory_limit_mb {
            result["memory_limit_mb"] = json!(limit);
        }
        if let Some(signal) = self.memory_signal {
            result["memory_signal"] = json!(match signal {
                MemorySignal::Limit => "MEMORY_LIMIT",
                MemorySignal::NearLimit => "OOM_NEAR_LIMIT",
            });
        }
    }

    pub fn attach_json(&self, result: String) -> String {
        if *self == Self::default() {
            return result;
        }
        match serde_json::from_str(&result) {
            Ok(mut record @ Value::Object(_)) => {
                self.attach(&mut record);
                record.to_string()
            }
            _ => result,
        }
    }
}
