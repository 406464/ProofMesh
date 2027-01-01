//! Planner applications and feedback. Callers supply authenticated identities,
//! never member IDs taken from untrusted self-service bodies.
use pm_data::{DataError, PlannerFlowRepository};
use pm_domain::{
    contains_proofmesh_secret, planner_flow::*, DomainError, MAX_PLANNER_HOURLY_LIMIT,
};
use serde_json::Value;
use std::sync::Arc;

pub struct PlannerFlow {
    repo: Arc<dyn PlannerFlowRepository>,
}

fn require(valid: bool, reason: &str) -> Result<(), DomainError> {
    valid
        .then_some(())
        .ok_or_else(|| DomainError::BadRequest(reason.into()))
}

fn valid_limit(k: i32) -> bool {
    (0..=MAX_PLANNER_HOURLY_LIMIT).contains(&k)
}

fn valid_page(limit: i64, offset: i64) -> bool {
    (1..=100).contains(&limit) && offset >= 0
}

fn category(s: &str) -> bool {
    matches!(
        s,
        "general" | "quota_increase" | "planner_appeal" | "planner_help"
    )
}

fn clean(s: &str, max: usize) -> bool {
    if s.trim().is_empty() || s.chars().count() > max || contains_proofmesh_secret(s) {
        return false;
    }
    // Compare without silently rewriting the submitted text. Accept CRLF
    // from Windows clients while applying the domain's invisible-char rules.
    let normalized = s.replace("\r\n", "\n");
    pm_domain::clean_planner_text(&normalized) == normalized
}

fn valid_title(s: &str) -> bool {
    !s.contains(['\n', '\r', '\t', '\u{2028}', '\u{2029}']) && clean(s, 160)
}

impl PlannerFlow {
    pub fn new(repo: Arc<dyn PlannerFlowRepository>) -> Self {
        Self { repo }
    }

    pub async fn status(&self, member: &str) -> Result<Value, DomainError> {
        self.repo
            .status(member)
            .await
            .map_err(DataError::into_domain)
    }

    pub async fn apply(&self, member: &str, now: f64) -> Result<Value, DomainError> {
        self.repo
            .apply(member, now)
            .await
            .map_err(DataError::into_domain)
    }

    pub async fn audit(&self, actor: &str, form: &Audit, now: f64) -> Result<Value, DomainError> {
        require(
            matches!(form.action.as_str(), "approve" | "revoke") && clean(&form.member_id, 256),
            "invalid audit",
        )?;
        require(
            (0..=8760).contains(&form.cooldown_hours),
            "invalid cooldown_hours",
        )?;
        require(
            form.review_note
                .as_deref()
                .is_none_or(|text| text.is_empty() || clean(text, 4000)),
            "invalid review note",
        )?;
        self.repo
            .audit(actor, form, now)
            .await
            .map_err(DataError::into_domain)
    }

    pub async fn quota(
        &self,
        actor: &str,
        member: &str,
        limit: &QuotaOverride,
        now: f64,
    ) -> Result<Value, DomainError> {
        require(
            clean(member, 256) && limit.hourly_task_limit.is_none_or(valid_limit),
            "invalid member or hourly_task_limit",
        )?;
        self.repo
            .quota(actor, member, limit, now)
            .await
            .map_err(DataError::into_domain)
    }

    pub async fn submit(
        &self,
        member: &str,
        form: &NewTicket,
        now: f64,
    ) -> Result<Value, DomainError> {
        require(category(&form.category), "invalid feedback category")?;
        require(
            valid_title(&form.title) && clean(&form.body, 4000),
            "invalid feedback title or body",
        )?;
        if let Some(limit) = form.requested_hourly_limit {
            require(
                form.category == "quota_increase"
                    && (1..=MAX_PLANNER_HOURLY_LIMIT).contains(&limit),
                "invalid requested_hourly_limit",
            )?;
        }
        self.repo
            .submit(member, form, now)
            .await
            .map_err(DataError::into_domain)
    }

    pub async fn list(
        &self,
        member: &str,
        query: &MemberTicketsQuery,
    ) -> Result<Value, DomainError> {
        require(valid_page(query.limit, query.offset), "invalid page")?;
        self.repo
            .list(member, query)
            .await
            .map_err(DataError::into_domain)
    }

    pub async fn queue(&self, query: &QueueQuery) -> Result<Value, DomainError> {
        require(
            valid_page(query.limit, query.offset)
                && valid_page(query.planner_limit, query.planner_offset),
            "invalid page",
        )?;
        require(
            query
                .status
                .as_deref()
                .is_none_or(|s| matches!(s, "pending" | "approved" | "rejected" | "resolved"))
                && query.category.as_deref().is_none_or(category)
                && query.member_id.as_deref().is_none_or(|s| clean(s, 256))
                && query.q.as_deref().is_none_or(|s| clean(s, 256)),
            "invalid filter",
        )?;
        self.repo.queue(query).await.map_err(DataError::into_domain)
    }

    pub async fn resolve(
        &self,
        actor: &str,
        id: &str,
        form: &Resolution,
        now: f64,
    ) -> Result<Value, DomainError> {
        require(
            matches!(form.status.as_str(), "approved" | "rejected" | "resolved"),
            "invalid feedback resolution",
        )?;
        require(
            clean(id, 128) && clean(&form.admin_reply, 4000),
            "invalid ticket or reply",
        )?;
        if let Some(limit) = form.grant_hourly_limit {
            require(
                form.status == "approved" && valid_limit(limit),
                "invalid grant_hourly_limit",
            )?;
        }
        self.repo
            .resolve(actor, id, form, now)
            .await
            .map_err(DataError::into_domain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limit_includes_zero_and_max() {
        assert!(!valid_limit(-1));
        assert!(valid_limit(0));
        assert!(valid_limit(MAX_PLANNER_HOURLY_LIMIT));
        assert!(!valid_limit(MAX_PLANNER_HOURLY_LIMIT + 1));
    }
    #[test]
    fn feedback_rejects_blanks_secrets_and_invalid_category() {
        assert!(!clean("   ", 160));
        assert!(!clean(&format!("pmt_{}", "a".repeat(43)), 160));
        assert!(clean("合法\n文本", 5));
        assert!(!clean("合法\n文本", 4));
        assert!(!category("any"));
        assert!(category("planner_help"));
    }

    #[test]
    fn feedback_rejects_invisible_text_and_multiline_titles() {
        assert!(valid_title("请调整配额"));
        assert!(clean("first\r\nsecond\tline", 4000));
        for separator in ["\n", "\r\n", "\r", "\t", "\u{2028}", "\u{2029}"] {
            assert!(!valid_title(&format!("one{separator}two")));
        }
        for ch in ['\u{200b}', '\u{202e}', '\u{2066}', '\u{feff}', '\u{e0061}'] {
            assert!(!clean(&format!("one{ch}two"), 4000));
        }
    }
}
