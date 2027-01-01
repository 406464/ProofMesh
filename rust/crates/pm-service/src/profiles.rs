//! Privacy boundary for the contributor page. The owner DTO never doubles
//! as a visitor response, even for an owner preview.
use crate::auth::{AuthContext, ReadRoute};
use pm_data::{
    profiles::{ProfileRecord, ProfileRepository},
    DataError,
};
use pm_domain::{
    profiles::{safe_profile_text, Achievement, ProfileSettings, ProfileUpdate},
    validate_member_id, DomainError,
};
use serde_json::{json, Value};
use std::{collections::BTreeSet, future::Future, sync::Arc, time::Duration};

pub struct ProfileService {
    repo: Arc<dyn ProfileRepository>,
}

fn hidden() -> DomainError {
    DomainError::NotFound("profile not public".into())
}

fn valid_id(member: &str) -> bool {
    validate_member_id(member).is_ok() && member.trim() == member && safe_profile_text(member)
}

fn may_read_work(auth: &AuthContext, enabled: bool) -> bool {
    enabled && auth.authorize(ReadRoute::Tasks).is_ok()
}

fn owner(auth: &AuthContext) -> Result<&str, DomainError> {
    auth.authorize(ReadRoute::Leaderboard)?;
    auth.member_id
        .as_deref()
        .filter(|id| valid_id(id))
        .ok_or_else(|| DomainError::Forbidden("named_member_required".into()))
}

impl ProfileService {
    pub fn new(repo: Arc<dyn ProfileRepository>) -> Self {
        Self { repo }
    }

    pub async fn mine(
        &self,
        auth: &AuthContext,
        tasks_enabled: bool,
    ) -> Result<ProfileSettings, DomainError> {
        let id = owner(auth)?;
        let mut settings = self
            .repo
            .read_profile(id, Some(id), false)
            .await
            .map_err(DataError::into_domain)?
            .filter(|record| record.settings.member_id == id)
            .map(|record| record.settings)
            .ok_or_else(hidden)?;
        if !may_read_work(auth, tasks_enabled) {
            settings.featured_nodes.clear();
        }
        Ok(settings)
    }

    pub async fn save(
        &self,
        auth: &AuthContext,
        update: ProfileUpdate,
        tasks_enabled: bool,
    ) -> Result<ProfileSettings, DomainError> {
        let member = owner(auth)?;
        let update = update.validate()?;
        let tasks = may_read_work(auth, tasks_enabled);
        if !tasks
            && update
                .featured_nodes
                .as_ref()
                .is_some_and(|nodes| !nodes.is_empty())
        {
            return Err(DomainError::Forbidden("task access required".into()));
        }
        let mut settings = self
            .repo
            .save_profile(member, update)
            .await
            .map_err(DataError::into_domain)?;
        if !tasks {
            settings.featured_nodes.clear();
        }
        Ok(settings)
    }

    /// Run after combining the season and historical boards, outside the
    /// scoreboard cache. A privacy change must also change the HTTP validator.
    pub async fn mark_public(&self, board: &mut Value) {
        let rows = board["members"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(board.get("member_summary"));
        let keys: Vec<_> = rows
            .filter_map(|row| row["member"].as_str())
            .filter(|member| !member.is_empty() && member.len() <= 32)
            .map(str::to_ascii_lowercase)
            .collect();
        let visible =
            match tokio::time::timeout(Duration::from_secs(1), self.repo.public_profiles(&keys))
                .await
            {
                Ok(Ok(keys)) => keys,
                Ok(Err(_)) | Err(_) => {
                    // Do not lose an otherwise available leaderboard on a
                    // secondary lookup failure, or trust upstream visibility.
                    tracing::warn!("profile visibility unavailable, hiding profile links");
                    BTreeSet::new()
                }
            };
        let mark = |row: &mut Value| {
            if let Some(member) = row.get("member").and_then(Value::as_str) {
                row["profile_public"] = json!(visible.contains(&member.to_ascii_lowercase()));
            }
        };
        if let Some(rows) = board.get_mut("members").and_then(Value::as_array_mut) {
            rows.iter_mut().for_each(mark);
        }
        if let Some(summary) = board.get_mut("member_summary") {
            mark(summary);
        }
    }

    pub async fn visitor(
        &self,
        auth: &AuthContext,
        requested: &str,
        tasks_enabled: bool,
        snapshot_at: f64,
        leaderboard: impl Future<Output = Result<Value, DomainError>>,
    ) -> Result<Value, DomainError> {
        auth.authorize(ReadRoute::Leaderboard)?;
        if !valid_id(requested) {
            return Err(hidden());
        }
        let viewer = auth.member_id.as_deref();
        let target = viewer
            .filter(|v| v.eq_ignore_ascii_case(requested))
            .unwrap_or(requested);
        // Don't start an expensive score request for private/missing members.
        // Recheck visibility in the work snapshot AFTER the external await.
        if viewer != Some(target) {
            let key = target.to_ascii_lowercase();
            let allowed = self
                .repo
                .public_profiles(std::slice::from_ref(&key))
                .await
                .map_err(DataError::into_domain)?;
            if !allowed.contains(&key) {
                return Err(hidden());
            }
        }
        let board = leaderboard.await.unwrap_or(Value::Null);
        let tasks = may_read_work(auth, tasks_enabled);
        let record = self
            .repo
            .read_profile(target, viewer, tasks)
            .await
            .map_err(DataError::into_domain)?
            .ok_or_else(hidden)?;
        if !record.settings.member_id.eq_ignore_ascii_case(target)
            || (!record.settings.public && viewer != Some(record.settings.member_id.as_str()))
        {
            return Err(hidden());
        }
        Ok(visitor_payload(record, &board, tasks, snapshot_at))
    }
}

fn visible_achievements(items: Vec<Achievement>, trend: bool) -> Vec<Achievement> {
    items
        .into_iter()
        .filter_map(|mut item| {
            if !safe_profile_text(&item.task_id) || !safe_profile_text(&item.node_id) {
                return None;
            }
            item.task_title = item.task_title.filter(|t| safe_profile_text(t));
            // Web reconstructs a missing daily series from recent completion
            // times. Suppress those on BOTH lists when the owner opts out.
            if !trend {
                item.completed_at = None;
            }
            Some(item)
        })
        .collect()
}

fn visitor_payload(record: ProfileRecord, board: &Value, tasks: bool, snapshot_at: f64) -> Value {
    let ProfileRecord {
        settings: p,
        github_login,
        roles,
        work,
    } = record;
    let ranked = board["members"].as_array().and_then(|members| {
        members.iter().enumerate().find(|(_, row)| {
            row["member"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(&p.member_id))
        })
    });
    let row = ranked.map_or(&Value::Null, |(_, row)| row);
    let roles: Vec<_> = pm_domain::normalize_role_set(&roles)
        .into_iter()
        .filter(|role| {
            matches!(
                role.as_str(),
                "prover" | "planner" | "admin" | "draft_verifier" | "trusted_verifier"
            )
        })
        .collect();
    let login = github_login.filter(|v| {
        !v.is_empty()
            && v.len() <= 39
            && safe_profile_text(v)
            && v.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    });
    let mut metrics = json!({
        "total_score": row["total_score"].as_f64(),
        "completed_proofs": work.completed_proofs,
    });
    if p.show_rank {
        if let Some((index, _)) = ranked {
            metrics["rank"] = json!(index + 1);
            metrics["share_pct"] = json!(row["share_pct"].as_f64());
            metrics["board_label"] = json!(if board["historical_available"] == true
                || board["scoring_source"] == "proofmesh-points"
            {
                "S1 动态积分榜"
            } else {
                "全站贡献榜"
            });
        }
    }
    let trend = tasks && p.show_trend;
    if trend {
        metrics["active_days"] = json!(work.active_days);
    }
    // ProfileView anchors the 7/30 day window to this snapshot. The date
    // of the last settings edit belongs to the owner endpoint only.
    let mut payload = json!({
        "member_id": p.member_id,
        "display_name": p.display_name.filter(|s| safe_profile_text(s)),
        "bio": p.bio.filter(|s| safe_profile_text(s)),
        "public": p.public, "updated_at": snapshot_at,
        "github_login": login, "roles": roles, "metrics": metrics,
    });
    if let Some(online) = row["online"].as_bool() {
        payload["online"] = json!(online);
    }
    if trend {
        payload["daily"] = json!(work.daily);
    }
    if tasks {
        payload["featured"] = json!(visible_achievements(work.featured, trend));
        payload["recent_achievements"] = json!(visible_achievements(work.recent, trend));
    }
    payload
}

#[cfg(test)]
mod tests;
