//! Catalogue presentation is independent from dispatch and scoring.
use crate::TaskSummaryRecord;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CatalogueScope {
    pub topic: Option<TaskTopic>,
    pub include_internal: bool,
    pub include_archived: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskTopic {
    Goldbach,
    Erdos,
    TwinPrimes,
    Collatz,
    BenGreen,
    TrianglePcc,
    OddPerfect,
    #[default]
    Other,
}

impl TaskTopic {
    pub fn parse(key: &str) -> Option<Self> {
        Some(match key {
            "goldbach" => Self::Goldbach,
            "erdos" => Self::Erdos,
            "twin-primes" => Self::TwinPrimes,
            "collatz" => Self::Collatz,
            "ben-green" => Self::BenGreen,
            "triangle-pcc" => Self::TrianglePcc,
            "odd-perfect" => Self::OddPerfect,
            "other" => Self::Other,
            _ => return None,
        })
    }

    fn prefix(raw: &str) -> Option<Self> {
        let normalized = raw
            .trim()
            .to_lowercase()
            .replace(['-', '_', ' ', '.'], "")
            .replace(['ő', 'ö'], "o");
        let key = normalized
            .strip_prefix("conjectures")
            .unwrap_or(&normalized);
        [
            ("erdos", Self::Erdos),
            ("twinprime", Self::TwinPrimes),
            ("collatz", Self::Collatz),
            ("bengreen", Self::BenGreen),
            ("triangle", Self::TrianglePcc),
            ("pcc", Self::TrianglePcc),
            ("oddperfect", Self::OddPerfect),
            ("goldbach", Self::Goldbach),
        ]
        .into_iter()
        .find_map(|(prefix, topic)| key.starts_with(prefix).then_some(topic))
    }
}

impl TaskSummaryRecord {
    /// The source desk takes precedence over generic adapter/module tags.
    pub fn topic(&self) -> TaskTopic {
        if let Some(id) = self.task_id.strip_prefix("L-") {
            return TaskTopic::prefix(id).unwrap_or_default();
        }
        TaskTopic::prefix(&self.module_name)
            .or_else(|| self.tags.iter().find_map(|tag| TaskTopic::prefix(tag)))
            .unwrap_or_default()
    }

    pub fn is_internal(&self) -> bool {
        self.parent_task_id.is_some()
            || self.tags.iter().any(|tag| {
                tag.trim_matches(' ').eq_ignore_ascii_case("zuochai")
                    || tag
                        .trim_matches(' ')
                        .eq_ignore_ascii_case("goldbach-mainline-hole")
            })
    }

    pub fn listed(&self, scope: CatalogueScope) -> bool {
        (scope.include_archived || (!self.catalogue_archived && self.status != "ARCHIVED"))
            && (scope.include_internal || !self.is_internal())
            && scope.topic.is_none_or(|topic| self.topic() == topic)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TaskQuery;

    #[test]
    fn desk_module_tag_precedence_and_stable_wire_vocabulary() {
        for (id, module, tag, key) in [
            ("L-erdos-p411", "Goldbach", "collatz", "erdos"),
            ("L-other", "Goldbach", "goldbach", "other"),
            ("x", "Conjectures.BenGreen.P2", "goldbach", "ben-green"),
            ("x", "Conjectures.Twin_Primes.A", "collatz", "twin-primes"),
            ("x", "Demo", "Erdős", "erdos"),
            ("x", "Demo", "goldbach-mainline-hole", "goldbach"),
            ("L-odd-perfect-p", "", "", "odd-perfect"),
            ("L-triangle-log-saving-a", "", "", "triangle-pcc"),
            ("x", "PCC.Main", "", "triangle-pcc"),
            ("x", "Demo", "collatz", "collatz"),
        ] {
            let task = TaskSummaryRecord {
                task_id: id.into(),
                module_name: module.into(),
                tags: vec![tag.into()],
                ..Default::default()
            };
            let request = TaskQuery::parse([("topic", key), ("include_internal", "true")]).unwrap();
            assert!(task.listed(request.scope));
            assert_eq!(serde_json::json!(task.topic()), key);
        }
        assert!(TaskQuery::parse([("topic", "invalid")]).is_err());
        assert!(TaskQuery::parse([("topic", "other"), ("topic", "erdos")]).is_err());
        assert!(TaskQuery::parse([("include_internal", "maybe")]).is_err());
    }
}
