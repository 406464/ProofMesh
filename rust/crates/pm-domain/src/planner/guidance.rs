//! Planner guidance is shared with remote contributors. Reject obvious
//! machine-local paths on write and mask pre-existing values on read.
use crate::{clean_planner_text, DomainError};
use sha2::{Digest, Sha256};

const HIDDEN: &str = "[private planner guidance withheld: ";

// A component inside a relative path, a scheme such as "profile:" or
// a public URL is not a standalone file reference.
fn path_start(before: &str) -> bool {
    !before.ends_with(|p: char| {
        p.is_ascii_alphanumeric() || matches!(p, '/' | '\\' | '.' | '-' | '_' | '+')
    })
}

fn shared_path(tail: &str) -> bool {
    // A server and a share must occur in the same token. In particular,
    // do not join Lean's "{x // P x}" or a LaTeX line break to a later slash.
    let Some((host, share)) = tail.split_once(['/', '\\']) else {
        return false;
    };
    !host.is_empty()
        && !host.contains(char::is_whitespace)
        && share.starts_with(|c: char| !c.is_whitespace() && !matches!(c, '/' | '\\'))
}

fn local_path(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.char_indices().any(|(i, c)| {
        let before = &lower[..i];
        let rest = &lower[i..];
        if rest.starts_with("file:/") || rest.starts_with("file:\\") || rest.starts_with("~/") {
            return path_start(before);
        }
        if c.is_ascii_alphabetic() && (rest[1..].starts_with(":\\") || rest[1..].starts_with(":/"))
        {
            return path_start(before);
        }
        if let Some(unc) = rest.strip_prefix(r"\\") {
            return path_start(before) && shared_path(unc);
        }
        if let Some(unc) = rest.strip_prefix("//") {
            // Leave the authority in https://host/path and other schemes intact.
            return !before.ends_with(':') && path_start(before) && shared_path(unc);
        }
        if c != '/' || !path_start(before) {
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
            "file:/custom/private/example.env",
            "file://localhost/custom/private/example.env",
            "FiLe://machine.local/share/a b.txt",
            "Open (FILE:/custom/private/path).",
            "见：file:/custom/private/path",
            "fi\u{200b}le:/custom/private/path",
            "//server/share/example",
            "use //example.test/share",
            "//192.0.2.1/archive$/sample",
            r"\\server\share",
            "src=//test-machine/共享/例子",
            "https://example.org/guide, file:/custom/private",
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
            "https://example.org/share/example",
            "https://example.org/repo//server/share/example",
            "https://example.org/repo/file:/custom/path",
            "https://example.org/~/guide",
            "See (HTTPS://example.org/home/guide).",
            "profile:/custom/path and my-file://host/notes",
            "git+file://user.example/demo",
            "./repo/path",
            "../repo/data/example",
            "a//b/c",
            "n // 2 and {x // P x}",
            "x / y = z / w",
            r"\alpha + \beta = \gamma",
            r"first row \\ then \alpha",
            "// comment about a/b",
            "//server/",
            "https://example.org/assets/C:/demo/example.lean",
            "apply Nat.succ using ./kb.py",
        ] {
            assert_eq!(checked_guidance(text).unwrap(), text);
            assert_eq!(visible_guidance(text), text);
        }
    }
}
