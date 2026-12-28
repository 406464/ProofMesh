//! Fail-safe Lean / sandbox compilation failure classification and
//! error-prioritizing diagnostic snippet extraction for `pm-lake-merge`.

use std::path::Path;

const MAX_DIAGNOSTIC_SNIPPET_CHARS: usize = 1600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeanDiagSeverity {
    Error,
    Warning,
    Info,
}

fn parse_lean_diag_severity(line: &str) -> Option<LeanDiagSeverity> {
    let trimmed = line.trim_start();
    for (marker, sev) in [
        (": error", LeanDiagSeverity::Error),
        (": warning", LeanDiagSeverity::Warning),
        (": info", LeanDiagSeverity::Info),
    ] {
        let mut search_from = 0;
        while let Some(rel) = trimmed[search_from..].find(marker) {
            let idx = search_from + rel;
            let tail = &trimmed[idx + marker.len()..];
            let valid_tail =
                tail.is_empty() || matches!(tail.as_bytes().first(), Some(b':' | b'(' | b' '));
            if valid_tail {
                let prefix = &trimmed[..idx];
                if let Some((before_col, col_str)) = prefix.rsplit_once(':') {
                    if let Some((file_part, line_str)) = before_col.rsplit_once(':') {
                        if !file_part.is_empty()
                            && !line_str.is_empty()
                            && !col_str.is_empty()
                            && line_str.bytes().all(|b| b.is_ascii_digit())
                            && col_str.bytes().all(|b| b.is_ascii_digit())
                        {
                            return Some(sev);
                        }
                    }
                }
            }
            search_from = idx + marker.len();
        }
    }
    None
}

fn is_runtime_abort_line(line: &str) -> bool {
    let low = line.trim_start().to_lowercase();
    low.starts_with("bwrap:")
        || low.contains("error while loading shared libraries")
        || low.contains("cannot open shared object file")
        || low.contains("out of memory")
        || low.contains("std::bad_alloc")
        || low.contains("memory_exception")
        || low.contains("terminate called")
}

fn truncate_chars_with_ellipsis(text: &str, max_chars: usize) -> String {
    let mut iter = text.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_none() {
        head
    } else if max_chars > 3 {
        let mut cut: String = head.chars().take(max_chars - 3).collect();
        cut.push_str("...");
        cut
    } else {
        head
    }
}

/// Builds a bounded diagnostic snippet that prioritizes Lean `error:` blocks
/// (and runtime/sandbox abort lines) ahead of deprecation/linter warnings so
/// lengthy warning preambles never truncate the actual failure reason.
pub fn extract_diagnostic_snippet(stdout_buf: &str, stderr_buf: &str, max_chars: usize) -> String {
    let mut blocks: Vec<(Option<LeanDiagSeverity>, Vec<&str>)> = Vec::new();
    for stream in [stderr_buf, stdout_buf] {
        let mut current: Option<(Option<LeanDiagSeverity>, Vec<&str>)> = None;
        for line in stream.lines() {
            if let Some(sev) = parse_lean_diag_severity(line) {
                if let Some(prev) = current.take() {
                    blocks.push(prev);
                }
                current = Some((Some(sev), vec![line]));
            } else if matches!(
                current.as_ref().and_then(|(s, _)| *s),
                Some(LeanDiagSeverity::Warning | LeanDiagSeverity::Info)
            ) && is_runtime_abort_line(line)
            {
                if let Some(prev) = current.take() {
                    blocks.push(prev);
                }
                current = Some((None, vec![line]));
            } else if let Some((_, ref mut lines)) = current {
                lines.push(line);
            } else if !line.trim().is_empty() {
                current = Some((None, vec![line]));
            }
        }
        if let Some(prev) = current.take() {
            blocks.push(prev);
        }
    }

    let mut error_blocks: Vec<String> = Vec::new();
    let mut raw_blocks: Vec<String> = Vec::new();
    let mut warning_count = 0usize;
    let mut info_count = 0usize;

    for (sev, lines) in blocks {
        let text = lines.join("\n");
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        match sev {
            Some(LeanDiagSeverity::Error) => error_blocks.push(trimmed.to_owned()),
            Some(LeanDiagSeverity::Warning) => warning_count += 1,
            Some(LeanDiagSeverity::Info) => info_count += 1,
            None => raw_blocks.push(trimmed.to_owned()),
        }
    }

    let omitted_trailer = match (warning_count, info_count) {
        (0, 0) => String::new(),
        (w, 0) => format!("\n[... {w} warning(s) omitted]"),
        (0, i) => format!("\n[... {i} info message(s) omitted]"),
        (w, i) => format!("\n[... {w} warning(s) and {i} info message(s) omitted]"),
    };

    let prioritized = if !error_blocks.is_empty() {
        let mut parts = error_blocks;
        parts.extend(raw_blocks);
        Some(parts.join("\n"))
    } else if !raw_blocks.is_empty() {
        Some(raw_blocks.join("\n"))
    } else {
        None
    };

    if let Some(body) = prioritized {
        if omitted_trailer.is_empty() {
            return truncate_chars_with_ellipsis(&body, max_chars);
        }
        let trailer_len = omitted_trailer.chars().count();
        if max_chars > trailer_len + 16 {
            let mut out = truncate_chars_with_ellipsis(&body, max_chars - trailer_len);
            out.push_str(&omitted_trailer);
            return out;
        }
        return truncate_chars_with_ellipsis(&body, max_chars);
    }

    let fallback = format!("{stderr_buf}\n{stdout_buf}");
    truncate_chars_with_ellipsis(fallback.trim(), max_chars)
}

/// Fail-safe classification of a non-zero Lean / sandbox exit status.
///
/// Mirrors `ProofMesh-Verifier` (`pm-executor/src/probe.rs`): ONLY exits with
/// positive Lean source-error diagnostics (`<file>:<line>:<col>: error`) and
/// zero sandbox/loader/environment failure signatures may return
/// `("failed", "proof_rejected")`. Any `bwrap:` failure, missing executable,
/// broken `LEAN_PATH` / `.olean`, dynamic loader error, signal kill, OOM, or
/// unclassified non-zero exit fails safe as `infra_fault` so deployment issues
/// NEVER terminate valid tasks into `MERGE_FAILED`.
pub fn classify_compile_failure(
    status: std::process::ExitStatus,
    module_name: &str,
    src_path: &Path,
    rel_path: &str,
    stdout_buf: &str,
    stderr_buf: &str,
) -> (String, String, String) {
    let combined = format!("{stderr_buf}\n{stdout_buf}");
    let low = combined.to_lowercase();
    let snippet = extract_diagnostic_snippet(stdout_buf, stderr_buf, MAX_DIAGNOSTIC_SNIPPET_CHARS);

    // 1. Signal kill / OOM / memory abort -> infra_fault/resource_limit.
    if status.code().is_none()
        || matches!(status.code(), Some(137))
        || (matches!(status.code(), Some(134))
            && (low.contains("memory_exception") || low.contains("std::bad_alloc")))
        || low.contains("out of memory")
        || low.contains("std::bad_alloc")
        || low.contains("excessive memory consumption")
        || low.contains("resource temporarily unavailable")
    {
        return (
            "infra_fault".to_owned(),
            "resource_limit".to_owned(),
            format!("module {module_name} hit resource limit ({status}): {snippet}"),
        );
    }

    // 2. Sandbox / launcher / dynamic loader / LEAN_PATH environment failure -> infra_fault/environment.
    let is_env_failure = matches!(status.code(), Some(126 | 127))
        || stderr_buf
            .lines()
            .any(|line| line.trim_start().starts_with("bwrap:"))
        || low.contains("error while loading shared libraries")
        || low.contains("cannot open shared object file")
        || low.contains("unknown module prefix")
        || low.contains("not found in the lean_path")
        || low.contains("incompatible header")
        || (low.contains("object file '") && low.contains("does not exist"));
    if is_env_failure {
        return (
            "infra_fault".to_owned(),
            "environment".to_owned(),
            format!("module {module_name} hit sandbox/environment failure ({status}): {snippet}"),
        );
    }

    // 3. Require explicit Lean 4 source/kernel error diagnostic on this module
    //    before emitting terminal `failed/proof_rejected`.
    if has_lean_source_error(src_path, rel_path, stdout_buf, stderr_buf) {
        return (
            "failed".to_owned(),
            "proof_rejected".to_owned(),
            format!("module {module_name} failed ({status}): {snippet}"),
        );
    }

    // 4. Unclassified non-zero exit (e.g. sandbox wrapper error without `bwrap:`
    //    prefix) fails safe to `infra_fault/environment`.
    (
        "infra_fault".to_owned(),
        "environment".to_owned(),
        format!(
            "module {module_name} exited non-zero without Lean source diagnostic ({status}): {snippet}"
        ),
    )
}

/// Checks whether Lean emitted a structured `<file>:<line>:<col>: error`
/// diagnostic referencing `src_path` / `rel_path` (matching
/// `pm-executor/src/probe.rs::has_source_error`).
fn has_lean_source_error(
    src_path: &Path,
    rel_path: &str,
    stdout_buf: &str,
    stderr_buf: &str,
) -> bool {
    let src_str = src_path.to_string_lossy();
    let file_name = src_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned());
    stdout_buf.lines().chain(stderr_buf.lines()).any(|line| {
        let trimmed = line.trim_start();
        let rest = if let Some(r) = trimmed.strip_prefix(src_str.as_ref()) {
            r
        } else if let Some(r) = trimmed.strip_prefix(rel_path) {
            r
        } else if let Some(ref fname) = file_name {
            if let Some(pos) = trimmed.find(fname.as_str()) {
                &trimmed[pos + fname.len()..]
            } else {
                return false;
            }
        } else {
            return false;
        };
        let Some(after_colon) = rest.strip_prefix(':') else {
            return false;
        };
        let mut fields = after_colon.splitn(3, ':');
        let line_no = fields.next().unwrap_or("");
        let col_no = fields.next().unwrap_or("");
        let message = fields.next().unwrap_or("");
        [line_no, col_no]
            .iter()
            .all(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
            && message.strip_prefix(" error").is_some_and(|tail| {
                tail.is_empty()
                    || matches!(
                        tail.as_bytes().first(),
                        Some(b':') | Some(b'(') | Some(b' ')
                    )
            })
    })
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn exit_status(code: i32) -> std::process::ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(code << 8)
    }

    #[cfg(windows)]
    fn exit_status(code: u32) -> std::process::ExitStatus {
        use std::os::windows::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(code)
    }

    #[test]
    fn classify_failure_fails_safe_on_sandbox_or_env_errors_and_detects_real_lean_errors() {
        let src = Path::new("/tmp/proj/ProofMeshTask/Node_n1.lean");
        let rel = "ProofMeshTask/Node_n1.lean";

        // 1. bwrap mount/exec error -> infra_fault/environment (NEVER proof_rejected).
        let (out, fc, _) = classify_compile_failure(
            exit_status(1),
            "ProofMeshTask.Node_n1",
            src,
            rel,
            "",
            "bwrap: Can't bind /tmp/work/build: Permission denied\n",
        );
        assert_eq!((out.as_str(), fc.as_str()), ("infra_fault", "environment"));

        // 2. Exit 127 / 126 -> infra_fault/environment.
        for code in [126, 127] {
            let (out, fc, _) = classify_compile_failure(
                exit_status(code),
                "ProofMeshTask.Node_n1",
                src,
                rel,
                "",
                "exec failed",
            );
            assert_eq!((out.as_str(), fc.as_str()), ("infra_fault", "environment"));
        }

        // 3. Empty/unclassified non-zero exit -> infra_fault/environment.
        let (out, fc, _) =
            classify_compile_failure(exit_status(1), "ProofMeshTask.Node_n1", src, rel, "", "");
        assert_eq!((out.as_str(), fc.as_str()), ("infra_fault", "environment"));

        // 4. Missing Mathlib / broken LEAN_PATH -> infra_fault/environment.
        let (out, fc, _) = classify_compile_failure(
            exit_status(1),
            "ProofMeshTask.Node_n1",
            src,
            rel,
            "/tmp/proj/ProofMeshTask/Node_n1.lean:1:0: error: unknown module prefix 'Mathlib'\n",
            "",
        );
        assert_eq!((out.as_str(), fc.as_str()), ("infra_fault", "environment"));

        // 5. Genuine Lean 4 proof error -> failed/proof_rejected.
        let (out, fc, _) = classify_compile_failure(
            exit_status(1),
            "ProofMeshTask.Node_n1",
            src,
            rel,
            "/tmp/proj/ProofMeshTask/Node_n1.lean:12:4: error: type mismatch\n",
            "",
        );
        assert_eq!((out.as_str(), fc.as_str()), ("failed", "proof_rejected"));

        // 6. Lean 4.36 error(tag) format -> failed/proof_rejected.
        let (out, fc, _) = classify_compile_failure(
            exit_status(1),
            "ProofMeshTask.Node_n1",
            src,
            rel,
            "/tmp/proj/ProofMeshTask/Node_n1.lean:12:4: error(lean.unknownIdentifier): unknown identifier 'x'\n",
            "",
        );
        assert_eq!((out.as_str(), fc.as_str()), ("failed", "proof_rejected"));

        // 7. Audit.lean non-standard axiom throwError -> failed/proof_rejected.
        let audit_src = Path::new("/tmp/proj/ProofMeshTask/Audit.lean");
        let (out, fc, _) = classify_compile_failure(
            exit_status(1),
            "ProofMeshTask.Audit",
            audit_src,
            "ProofMeshTask/Audit.lean",
            "/tmp/proj/ProofMeshTask/Audit.lean:14:2: error: non-standard axiom sorryAx\n",
            "",
        );
        assert_eq!((out.as_str(), fc.as_str()), ("failed", "proof_rejected"));

        // 8. Long deprecation warning preamble must NOT crowd out the actual error block.
        let mut noisy = String::new();
        for idx in 1..=25 {
            noisy.push_str(&format!(
                "/tmp/proj/ProofMeshTask/Node_n1.lean:{idx}:2: warning: `push_neg` has been deprecated. Prefer using `push Not` instead.\n\
                 Hint: Replace the deprecated name with a very long multiline explanation block ({idx}).\n"
            ));
        }
        noisy.push_str(
            "/tmp/proj/ProofMeshTask/Node_n1.lean:999:4: error: type mismatch\n  expected Nat\n  got Int\n",
        );
        let (out, fc, detail) = classify_compile_failure(
            exit_status(1),
            "ProofMeshTask.Node_n1",
            src,
            rel,
            &noisy,
            "",
        );
        assert_eq!((out.as_str(), fc.as_str()), ("failed", "proof_rejected"));
        assert!(
            detail.contains("Node_n1.lean:999:4: error: type mismatch"),
            "expected error header preserved ahead of warnings, got:\n{detail}"
        );
        assert!(detail.contains("expected Nat") && detail.contains("got Int"));
        assert!(detail.contains("25 warning(s) omitted"));
        assert!(!detail.contains("push_neg"));

        // 9. Resource-limit error following warnings stays prioritized.
        let (out, fc, detail) = classify_compile_failure(
            exit_status(1),
            "ProofMeshTask.Node_n1",
            src,
            rel,
            "/tmp/proj/ProofMeshTask/Node_n1.lean:10:2: warning: unused simp arg\n\
             /tmp/proj/ProofMeshTask/Node_n1.lean:50:4: error: (kernel) excessive memory consumption detected\n",
            "",
        );
        assert_eq!(
            (out.as_str(), fc.as_str()),
            ("infra_fault", "resource_limit")
        );
        assert!(detail.contains("excessive memory consumption detected"));
        assert!(detail.contains("1 warning(s) omitted"));

        // 10. Runtime abort line (std::bad_alloc / bwrap:) following a warning on same stream.
        let (out, fc, detail) = classify_compile_failure(
            exit_status(1),
            "ProofMeshTask.Node_n1",
            src,
            rel,
            "/tmp/proj/ProofMeshTask/Node_n1.lean:10:2: warning: unused simp arg\n\
             terminate called after throwing an instance of 'std::bad_alloc'\n",
            "",
        );
        assert_eq!(
            (out.as_str(), fc.as_str()),
            ("infra_fault", "resource_limit")
        );
        assert!(detail.contains("std::bad_alloc"));
        assert!(detail.contains("1 warning(s) omitted"));

        // 11. Warning-only non-zero exit falls back cleanly to combined warning text.
        let (out, fc, detail) = classify_compile_failure(
            exit_status(1),
            "ProofMeshTask.Node_n1",
            src,
            rel,
            "/tmp/proj/ProofMeshTask/Node_n1.lean:10:2: warning: unused variable\n",
            "",
        );
        assert_eq!((out.as_str(), fc.as_str()), ("infra_fault", "environment"));
        assert!(detail.contains("unused variable"));
    }
}
