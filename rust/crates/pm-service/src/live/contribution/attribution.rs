use std::collections::{BTreeMap, BTreeSet};

/// Public leaderboard keys (`leaderboards.models` / `leaderboards.harnesses`)
/// must stay bounded. Historical rows may predate claim-time validation, so
/// abnormal keys fold into `"other"` instead of inflating the shared snapshot (#803).
pub(super) const MAX_PUBLIC_MODEL_BYTES: usize = 96;
pub(super) const MAX_PUBLIC_HARNESS_BYTES: usize = 64;

fn valid_public_attribution(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ._:/+-".contains(&b))
}

pub(super) fn public_attribution_key(value: &str, max_bytes: usize) -> &str {
    if valid_public_attribution(value, max_bytes) {
        value
    } else {
        "other"
    }
}

/// Normalize both member lists and the global board at projection time so
/// historical sessions, proofs and research events share one spelling. For
/// custom tools keep an original display string (also for exact redaction).
/// The first spelling is a temporary grouping key only. The smallest spelling
/// is the display name regardless of raw or compact session iteration order.
#[derive(Default)]
pub(super) struct HarnessNames<'a>(BTreeMap<String, (&'a str, &'a str)>);

impl<'a> HarnessNames<'a> {
    pub(super) fn canonical(&mut self, value: &'a str) -> &'a str {
        if value.len() > MAX_PUBLIC_HARNESS_BYTES {
            return "other";
        }
        let name = public_attribution_key(value.trim_matches(' '), MAX_PUBLIC_HARNESS_BYTES);
        let folded = name.to_ascii_lowercase();
        match folded.as_str() {
            "unknown" => "unknown",
            "other" => "other",
            "antigravity" | "anti-gravity" | "google antigravity" => "Antigravity",
            "codex" | "codex-cli" | "codex cli" | "codex_cli" => "codex",
            "claude-code" | "claude code" | "claude_code" => "claude-code",
            _ => {
                let (key, display) = self.0.entry(folded).or_insert((name, name));
                *display = (*display).min(name);
                key
            }
        }
    }

    pub(super) fn display(&self, key: &'a str) -> &'a str {
        self.0
            .get(&key.to_ascii_lowercase())
            .map_or(key, |&(_, name)| name)
    }
}

pub(super) fn known_names(names: BTreeSet<&str>) -> Vec<&str> {
    let mut known: Vec<_> = names
        .into_iter()
        .filter(|name| *name != "unknown")
        .collect();
    if known.is_empty() {
        known.push("unknown");
    }
    known
}
