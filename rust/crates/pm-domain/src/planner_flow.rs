//! #1471 Member planner applications and feedback.
use serde::{Deserialize, Deserializer};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTicket {
    pub category: String,
    pub title: String,
    pub body: String,
    pub requested_hourly_limit: Option<i32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resolution {
    #[serde(default, deserialize_with = "profile_version")]
    pub expected_profile_version: Option<i64>,
    pub status: String,
    pub admin_reply: String,
    pub grant_hourly_limit: Option<i32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Audit {
    #[serde(default, deserialize_with = "profile_version")]
    pub expected_profile_version: Option<i64>,
    pub member_id: String,
    pub action: String,
    #[serde(alias = "note")]
    pub review_note: Option<String>,
    #[serde(default = "default_cooldown")]
    pub cooldown_hours: i32,
}

pub fn default_cooldown() -> i32 {
    72
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaOverride {
    #[serde(default, deserialize_with = "profile_version")]
    pub expected_profile_version: Option<i64>,
    // Reject omitted values. An explicit JSON null intentionally clears the override.
    #[serde(deserialize_with = "required_limit")]
    pub hourly_task_limit: Option<i32>,
}

// A missing version keeps the API compatible with non-interactive clients.
// Reject explicit null rather than silently switching to an unconditional write.
fn profile_version<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let version = i64::deserialize(d)?;
    if version < 0 {
        return Err(serde::de::Error::custom("negative profile version"));
    }
    Ok(Some(version))
}

fn required_limit<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i32>, D::Error> {
    Option::<i32>::deserialize(d)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberTicketsQuery {
    #[serde(default = "page_size")]
    pub limit: i64,
    #[serde(default)]
    pub offset: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueQuery {
    pub status: Option<String>,
    pub category: Option<String>,
    pub member_id: Option<String>,
    pub q: Option<String>,
    #[serde(default = "page_size")]
    pub limit: i64,
    #[serde(default)]
    pub offset: i64,
    #[serde(default = "page_size")]
    pub planner_limit: i64,
    #[serde(default)]
    pub planner_offset: i64,
}

fn page_size() -> i64 {
    50
}
