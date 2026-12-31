//! Receipt presentation. Never change a verdict based on diagnostic text.
use pm_domain::lean_diagnostics::{visit_blocks, Severity};

const MAX_DIAGNOSTIC_CHARS: usize = 4096;
const MAX_DIGEST_CHARS: usize = 300;

#[derive(Default)]
pub(super) struct Diagnostics {
    pub(super) diagnostic: String,
    pub(super) digest: String,
    pub(super) errors: Vec<String>,
    pub(super) warning_count: usize,
}

impl Diagnostics {
    pub(super) fn from_detail(ok: bool, detail: Option<&str>) -> Self {
        let raw = detail.unwrap_or_default().trim();
        let mut fields = Self::default();
        let mut remaining = MAX_DIAGNOSTIC_CHARS;
        let mut unclassified = String::new();
        let mut raw_remaining = MAX_DIAGNOSTIC_CHARS;
        // Scan before truncating. Bound the entire list including separators,
        // not just each block. Keep counting warnings past the output limit.
        visit_blocks(raw, |severity, block| match severity {
            Some(Severity::Error) if !ok && remaining > 0 => {
                let part: String = block.chars().take(remaining).collect();
                remaining = remaining.saturating_sub(part.chars().count() + 1);
                fields.errors.push(part);
            }
            Some(Severity::Warning) => fields.warning_count += 1,
            None if raw_remaining > 0 => {
                if !unclassified.is_empty() {
                    unclassified.push('\n');
                    raw_remaining -= 1;
                }
                for ch in block.chars().take(raw_remaining) {
                    unclassified.push(ch);
                    raw_remaining -= 1;
                }
            }
            _ => {}
        });
        fields.diagnostic = if !fields.errors.is_empty() {
            fields.errors.join("\n")
        } else if !unclassified.is_empty() {
            unclassified
        } else {
            // Warning-only or info-only details stay readable without
            // mislabelling a warning as a Lean source error.
            raw.chars().take(MAX_DIAGNOSTIC_CHARS).collect()
        };
        fields.digest = fields
            .diagnostic
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(MAX_DIGEST_CHARS)
            .collect();
        fields
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_warning_preamble_cannot_displace_source_errors() {
        let mut detail =
            "Proof.lean:1:0: warning: obsolete if_pos\n  Hint: i\u{336}f\u{336}\n".repeat(200);
        let first =
            "Proof.lean:2600:2: error(lean.unknownIdentifier): unknown identifier\n  expected Nat";
        let second = "<stdin>:2711:8: error: unsolved goals\n⊢ 1 = 2";
        detail.push_str(first);
        detail.push_str("\nProof.lean:2601:1: info: hint\nProof.lean:2602:1: warning: more\n");
        detail.push_str(second);
        let result = Diagnostics::from_detail(false, Some(&detail));
        assert_eq!(result.errors, [first, second]);
        assert_eq!(result.warning_count, 201);
        assert_eq!(result.diagnostic, format!("{first}\n{second}"));
        assert!(result
            .digest
            .starts_with("Proof.lean:2600:2: error(lean.unknownIdentifier):"));
        assert!(!result.digest.contains("warning"));
    }

    #[test]
    fn unlocated_and_windows_headers_keep_their_own_continuations() {
        let raw = "warning: refers to M.lean:1:2: error: quoted\r\n  error: also quoted\r\n\
            C:\\dir\\M.lean:2:3: error: type mismatch\r\n  expected α\r\n\
            warning(lean.foo): irrelevant\r\nerror: bad option\r\ninfo: note";
        let result = Diagnostics::from_detail(false, Some(raw));
        assert_eq!(result.warning_count, 2);
        assert_eq!(
            result.errors,
            [
                "C:\\dir\\M.lean:2:3: error: type mismatch\r\n  expected α",
                "error: bad option"
            ]
        );
    }

    #[test]
    fn warnings_and_untyped_failures_never_become_source_errors() {
        for detail in [
            None,
            Some(""),
            Some("out of memory"),
            Some("error loading a shared library"),
            Some("Target:1:4: warning: deprecated"),
            Some("Target:1:4: errors: not a severity"),
        ] {
            let result = Diagnostics::from_detail(false, detail);
            assert!(result.errors.is_empty());
            assert_eq!(result.diagnostic, detail.unwrap_or_default());
        }
        let result = Diagnostics::from_detail(false, Some("warning: unused\nbwrap: failed"));
        assert_eq!(result.warning_count, 1);
        assert_eq!(result.diagnostic, "bwrap: failed");
        assert!(result.errors.is_empty());
        let result = Diagnostics::from_detail(
            false,
            Some("Lean failed\nTarget.lean:1:1: warning: deprecated\nbwrap: missing lib"),
        );
        assert_eq!(result.diagnostic, "Lean failed\nbwrap: missing lib");
        assert!(result.errors.is_empty());
        let result = Diagnostics::from_detail(true, Some("error: emitted during a successful run"));
        assert!(result.errors.is_empty());
    }

    #[test]
    fn character_limits_apply_to_total_output_with_multibyte_text() {
        for input in [
            format!("error: {}\nwarning: end", "測".repeat(6000)),
            format!("{}warning: end", "error: αβγ\n".repeat(2000)),
        ] {
            let result = Diagnostics::from_detail(false, Some(&input));
            assert!(result.errors.join("\n").chars().count() <= MAX_DIAGNOSTIC_CHARS);
            assert!(result.diagnostic.chars().count() <= MAX_DIAGNOSTIC_CHARS);
            assert_eq!(result.digest.chars().count(), MAX_DIGEST_CHARS);
            assert_eq!(result.warning_count, 1);
        }
    }
}
