//! Planner guidance is shared with remote contributors. Reject obvious
//! machine-local paths on write and mask pre-existing values on read.
use crate::{clean_planner_text, DomainError};
use sha2::{Digest, Sha256};

const HIDDEN: &str = "[private planner guidance withheld: ";

fn local_path(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.char_indices().any(|(i, c)| {
        let rest = &lower[i..];
        if c.is_ascii_alphabetic() && (rest[1..].starts_with(":\\") || rest[1..].starts_with(":/"))
        {
            // A drive is a single letter, not the last letter of an URL scheme.
            return !lower[..i].ends_with(|p: char| p.is_ascii_alphanumeric() || p == '_');
        }
        if let Some(unc) = rest.strip_prefix(r"\\") {
            return unc.contains('\\');
        }
        if c != '/' {
            return false;
        }
        if lower[..i].ends_with('~') || lower[..i].ends_with("file://") {
            return true;
        }
        if lower[..i]
            .ends_with(|p: char| p.is_ascii_alphanumeric() || matches!(p, '/' | '.' | '-' | '_'))
        {
            // Relative references, fractions and URL components are portable.
            return false;
        }
        let Some((root, _)) = rest[1..].split_once('/') else {
            return false;
        };
        matches!(
            root,
            "home"
                | "users"
                | "root"
                | "tmp"
                | "etc"
                | "var"
                | "usr"
                | "opt"
                | "mnt"
                | "media"
                | "srv"
                | "run"
                | "volumes"
                | "workspace"
                | "private"
                | "scratch"
        ) || root
            .strip_prefix("data")
            .is_some_and(|suffix| suffix.bytes().all(|b| b.is_ascii_digit()))
    })
}

pub fn checked_guidance(value: &str) -> Result<String, DomainError> {
    let cleaned = clean_planner_text(value);
    if local_path(&cleaned) || cleaned.contains(HIDDEN) {
        return Err(DomainError::BadRequest(
            "planner guidance must use portable references; remove machine-local paths".into(),
        ));
    }
    Ok(cleaned)
}

pub fn visible_guidance(value: &str) -> String {
    // A stable revision marker lets the browser replace old private guidance
    // without accidentally overwriting a concurrent edit to a different path.
    let cleaned = clean_planner_text(value);
    if local_path(&cleaned) {
        format!("{HIDDEN}{:x}]", Sha256::digest(value.as_bytes()))
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_guidance_is_rejected_and_legacy_values_are_masked() {
        for path in [
            "运行/data07/example/env.sh",
            "source /home/user/a",
            "(/Users/guest/a)",
            "cd ~/work",
            "/mnt/c/dir",
            r"F:\machine\file",
            "C:/temp/file",
            r"\\machine\share\file",
            "file:///custom/path",
            "/da\u{200b}ta1/example",
        ] {
            let msg = checked_guidance(path).unwrap_err().to_string();
            assert!(!msg.contains(path));
            let mask = visible_guidance(path);
            assert!(mask.starts_with(HIDDEN));
            assert!(checked_guidance(&mask).is_err());
        }
        assert_ne!(visible_guidance("/home/a/x"), visible_guidance("/home/b/x"));
    }

    #[test]
    fn portable_guidance_survives() {
        for text in [
            "",
            "A / B",
            "a/b/c",
            "see docs/data/notes",
            "/api/tasks",
            "see:/api/tasks",
            "https://host.example/home/guide",
            "apply Nat.succ using ./kb.py",
        ] {
            assert_eq!(checked_guidance(text).unwrap(), text);
            assert_eq!(visible_guidance(text), text);
        }
    }
}
