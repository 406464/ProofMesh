//! A single rolling-hour snapshot used by profile, MCP and task admission.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannerQuota {
    pub hourly_task_limit: i32,
    pub hourly_task_limit_overridden: bool,
    pub used_in_last_hour: i64,
    pub remaining_this_hour: i64,
    /// Seconds to the next available slot when exhausted, otherwise the
    /// nearest expiry. Zero means there is no timed reset (including k=0).
    pub next_reset_in_secs: i64,
}

impl PlannerQuota {
    /// A typed, public error payload. Both transports use the same values.
    pub fn rate_limit_error(&self) -> Value {
        let hint = if self.hourly_task_limit == 0 {
            "当前账号的建题配额为 0。请勿重试，请引导用户通过反馈通道申请恢复配额。".to_owned()
        } else {
            format!(
                "当前账号每小时最多创建 {} 题，已达上限。请勿重试，请告知用户剩余等待时间为 {} 秒，并引导其前往反馈通道提交提额申请。",
                self.hourly_task_limit, self.next_reset_in_secs,
            )
        };
        json!({
            "error": "PLANNER_TASK_RATE_LIMITED",
            "limit_per_hour": self.hourly_task_limit,
            "used_in_last_hour": self.used_in_last_hour,
            "retry_after_seconds": self.next_reset_in_secs,
            "feedback_url": "/account?tab=feedback",
            "ai_hint": hint,
        })
    }
}
