//! Lean plain-text diagnostics for receipt presentation and pm-lake-merge.
//! Never use the display parser to infer a compiler verdict or retry policy.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

fn severity(line: &str) -> Option<Severity> {
    // Accept Lean 4.36's error(lean.tag) as well as ordinary error:.
    // Only inspect the first header, not quoted markers in a warning message.
    let located = line
        .trim_start()
        .split_once(": ")
        .and_then(|(prefix, rest)| {
            let mut fields = prefix.rsplitn(3, ':');
            let number =
                |field: &str| !field.is_empty() && field.bytes().all(|b| b.is_ascii_digit());
            (fields.next().is_some_and(number)
                && fields.next().is_some_and(number)
                && fields.next().is_some_and(|file| !file.is_empty()))
            .then_some(rest)
        });
    let label = located.unwrap_or(line);
    for (name, kind) in [
        ("error", Severity::Error),
        ("warning", Severity::Warning),
        ("info", Severity::Info),
    ] {
        let Some(tail) = label.strip_prefix(name) else {
            continue;
        };
        if tail.starts_with([':', '('])
            || (located.is_some() && (tail.is_empty() || tail.starts_with(' ')))
        {
            return Some(kind);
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

/// Visit borrowed multiline blocks in order. A missing severity denotes
/// unclassified output (e.g. a sandbox failure), never a Lean source error.
pub fn visit_blocks(stream: &str, mut visit: impl FnMut(Option<Severity>, &str)) {
    let mut kind = None;
    let mut start = 0;
    let mut offset = 0;
    for part in stream.split_inclusive('\n') {
        let line = part.trim_end_matches(['\r', '\n']);
        let next = severity(line);
        if next.is_some()
            || (matches!(kind, Some(Severity::Warning | Severity::Info))
                && is_runtime_abort_line(line))
        {
            let block = stream[start..offset].trim();
            if !block.is_empty() {
                visit(kind, block);
            }
            kind = next;
            start = offset;
        }
        offset += part.len();
    }
    let block = stream[start..].trim();
    if !block.is_empty() {
        visit(kind, block);
    }
}
