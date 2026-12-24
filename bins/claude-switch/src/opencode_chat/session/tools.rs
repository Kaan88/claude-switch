//! The unified patch parser of the diff viewer.

use claude_switch_core::transcript::Hunk;

const MAX_LINE_CHARS: usize = 240;

/// Parses a standard unified diff with a caller-chosen line cap (reused by the diff viewer).
pub(crate) fn parse_unified_patch_with_limit(raw: &str, max_lines: usize) -> Vec<Hunk> {
    let mut out: Vec<Hunk> = Vec::new();
    let mut kept = 0usize;
    let mut current: Option<(usize, usize, Vec<String>)> = None;

    let flush = |current: &mut Option<(usize, usize, Vec<String>)>, out: &mut Vec<Hunk>, kept: &mut usize| {
        let Some((old_start, new_start, lines)) = current.take() else { return };
        if lines.is_empty() {
            return;
        }
        let room = max_lines.saturating_sub(*kept);
        if room == 0 {
            if let Some(last) = out.last_mut() {
                last.more = last.more.saturating_add(lines.len());
            }
            return;
        }
        let more = lines.len().saturating_sub(room);
        *kept += lines.len().min(room);
        out.push(Hunk {
            old_start,
            new_start,
            lines: lines.into_iter().take(room).map(|l| short_chars(&l, MAX_LINE_CHARS)).collect(),
            more,
        });
    };

    for raw_line in raw.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some((old_start, new_start)) = parse_hunk_header(line) {
            flush(&mut current, &mut out, &mut kept);
            current = Some((old_start, new_start, Vec::new()));
            continue;
        }
        let Some((_, _, lines)) = current.as_mut() else { continue };
        if line.starts_with("Index:") || line.starts_with("diff --git") || line.starts_with("===") {
            flush(&mut current, &mut out, &mut kept);
            continue;
        }
        if line.starts_with('\\') {
            // "\ No newline at end of file"
            continue;
        }
        if line.starts_with([' ', '-', '+']) {
            lines.push(line.to_owned());
        } else if line.is_empty() {
            // Trailing newline after the last line of the patch ends the split iterator with "".
            continue;
        } else {
            flush(&mut current, &mut out, &mut kept);
        }
    }
    flush(&mut current, &mut out, &mut kept);
    out
}

/// Parses `@@ -<old>[,<n>] +<new>[,<m>] @@...` into `(old_start, new_start)`.
fn parse_hunk_header(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("@@ ")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let mut parts = ranges.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let old_start: usize = old_part.split(',').next()?.parse().ok()?;
    let new_start: usize = new_part.split(',').next()?.parse().ok()?;
    Some((old_start, new_start))
}

fn short_chars(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}
