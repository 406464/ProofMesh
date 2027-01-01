//! Contributor profile wire types. Only the owner can read the selection itself.
//! A public response is assembled separately from currently visible achievements.
use crate::{is_unsafe_invisible_char, redact_checkpoint_text, validate_entity_id, DomainError};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;

pub const MAX_FEATURED: usize = 6;
pub const MAX_DISPLAY_NAME: usize = 40;
pub const MAX_BIO: usize = 160;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FeaturedNode {
    pub task_id: String,
    pub node_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProfileSettings {
    pub member_id: String,
    pub display_name: Option<String>,
    pub bio: Option<String>,
    pub public: bool,
    pub show_rank: bool,
    pub show_trend: bool,
    pub featured_nodes: Vec<FeaturedNode>,
    pub updated_at: Option<f64>,
}

impl ProfileSettings {
    pub fn private(member_id: &str) -> Self {
        Self {
            member_id: member_id.to_owned(),
            display_name: None,
            bio: None,
            public: false,
            show_rank: true,
            show_trend: true,
            featured_nodes: vec![],
            updated_at: None,
        }
    }
}

// Missing optional keys preserve the existing value. Explicit null is legal
// only for the two nullable text fields, where it means "clear".
fn supplied<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileUpdate {
    pub public: bool,
    #[serde(default, deserialize_with = "supplied")]
    pub display_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "supplied")]
    pub bio: Option<Option<String>>,
    #[serde(default, deserialize_with = "supplied")]
    pub show_rank: Option<bool>,
    #[serde(default, deserialize_with = "supplied")]
    pub show_trend: Option<bool>,
    #[serde(default, deserialize_with = "supplied")]
    pub featured_nodes: Option<Vec<FeaturedNode>>,
}

pub fn safe_profile_text(text: &str) -> bool {
    !text.chars().any(|c| {
        c.is_control()
            || is_unsafe_invisible_char(c)
            || matches!(c, '<' | '>' | '\u{2028}' | '\u{2029}')
    }) && !text.split_whitespace().any(|part| {
        part.split_once('@')
            .is_some_and(|(name, host)| !name.is_empty() && host.contains('.'))
    }) && redact_checkpoint_text(text) == text
}

fn clean_text(
    text: &mut Option<Option<String>>,
    field: &str,
    max: usize,
) -> Result<(), DomainError> {
    if let Some(Some(raw)) = text {
        // HTML maxLength and String.slice count UTF-16 code units.
        if raw.encode_utf16().count() > max || !safe_profile_text(raw) {
            return Err(DomainError::BadRequest(format!(
                "invalid {field} (plain text, max {max} UTF-16 units)"
            )));
        }
        let trimmed = raw.trim();
        *text = Some((!trimmed.is_empty()).then(|| trimmed.to_string()));
    }
    Ok(())
}

impl ProfileUpdate {
    pub fn validate(mut self) -> Result<Self, DomainError> {
        clean_text(&mut self.display_name, "display_name", MAX_DISPLAY_NAME)?;
        clean_text(&mut self.bio, "bio", MAX_BIO)?;
        if let Some(nodes) = &self.featured_nodes {
            if nodes.len() > MAX_FEATURED {
                return Err(DomainError::BadRequest(
                    "featured_nodes allows at most 6 achievements".into(),
                ));
            }
            let mut seen = BTreeSet::new();
            for node in nodes {
                // The Web selection key splits at the first "::".
                if node.task_id.contains("::")
                    || node.task_id.ends_with(':')
                    || !seen.insert(node)
                    || [&node.task_id, &node.node_id].iter().any(|s| {
                        validate_entity_id("id", s).is_err()
                            || s.trim() != s.as_str()
                            || !safe_profile_text(s)
                    })
                {
                    return Err(DomainError::BadRequest("invalid featured_nodes".into()));
                }
            }
        }
        Ok(self)
    }

    pub fn apply(self, target: &mut ProfileSettings) {
        target.public = self.public;
        if let Some(value) = self.display_name {
            target.display_name = value;
        }
        if let Some(value) = self.bio {
            target.bio = value;
        }
        if let Some(value) = self.show_rank {
            target.show_rank = value;
        }
        if let Some(value) = self.show_trend {
            target.show_trend = value;
        }
        if let Some(value) = self.featured_nodes {
            target.featured_nodes = value;
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Achievement {
    pub task_id: String,
    pub node_id: String,
    pub task_title: Option<String>,
    pub source: String,
    pub score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<f64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DailyScore {
    pub day: String,
    pub score: f64,
}

#[derive(Default, Debug)]
pub struct ProfileContributions {
    pub completed_proofs: Option<i64>,
    pub active_days: Option<i64>,
    pub daily: Vec<DailyScore>,
    pub featured: Vec<Achievement>,
    pub recent: Vec<Achievement>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn decode(value: Value) -> Result<ProfileUpdate, DomainError> {
        serde_json::from_value::<ProfileUpdate>(value)
            .map_err(|_| DomainError::BadRequest("invalid json".into()))?
            .validate()
    }

    #[test]
    fn selected_keys_are_distinct_bounded_and_preserve_order() {
        let mut keys: Vec<_> = (0..6)
            .rev()
            .map(|n| json!({"task_id":"t:a","node_id":format!("n:{n}")}))
            .collect();
        let got = decode(json!({"public":true,"featured_nodes":keys})).unwrap();
        let nodes = got.featured_nodes.unwrap();
        assert_eq!(nodes.len(), 6);
        assert_eq!(nodes[0].node_id, "n:5");
        keys.push(json!({"task_id":"toy","node_id":"seventh"}));
        assert!(decode(json!({"public":true,"featured_nodes":keys})).is_err());
        for (task, node) in [
            ("t::n", "a"),
            ("t:", "a"),
            ("t", ""),
            ("t", "\u{200b}a"),
            (" t", "a"),
            ("t", "a/b"),
        ] {
            assert!(decode(
                json!({"public":false,"featured_nodes":[{"task_id":task,"node_id":node}]})
            )
            .is_err());
        }
    }

    #[test]
    fn omitted_values_do_not_reset_existing_privacy_or_text() {
        let mut current = ProfileSettings::private("Ada");
        decode(json!({"public":false,"display_name":" Ada ","bio":"proofs","show_trend":false,"show_rank":false})).unwrap().apply(&mut current);
        decode(json!({"public":true,"bio":null}))
            .unwrap()
            .apply(&mut current);
        assert!(current.public);
        assert!(!current.show_trend && !current.show_rank);
        assert!(current.bio.is_none());
        assert_eq!(current.display_name.as_deref(), Some("Ada"));
        for text in [
            "\0",
            "\t",
            "text\u{2066}",
            "<b>label</b>",
            "one\u{2029}two",
            "Bearer hidden",
        ] {
            assert!(decode(json!({"public":false,"bio":text})).is_err());
        }
    }
}
