use pm_domain::lean_diagnostics::{visit_blocks, Severity};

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
    let mut error_blocks: Vec<String> = Vec::new();
    let mut raw_blocks: Vec<String> = Vec::new();
    let mut warning_count = 0usize;
    let mut info_count = 0usize;

    for stream in [stderr_buf, stdout_buf] {
        visit_blocks(stream, |severity, block| match severity {
            Some(Severity::Error) => error_blocks.push(block.to_owned()),
            Some(Severity::Warning) => warning_count += 1,
            Some(Severity::Info) => info_count += 1,
            None => raw_blocks.push(block.to_owned()),
        });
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
