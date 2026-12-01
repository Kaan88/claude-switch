//! What rich paste (`rich_paste.rs`) does around the conversion so that ordinary text stays what
//! it was copied as (review of 2026-12-01, F12 and F13): HTML that is too big or too deep is left
//! alone, wrappers that only look like structure (Google Docs' "bold", a one-cell table) are
//! undone before the conversion, htmd's backslashes are taken out of the text afterwards, and a
//! paste that is only one code span is not wrapped.

/// The most HTML read before the plain text is used instead (the toolkit allows 16 MiB; the
/// conversion walks the tree by recursion on the window thread).
pub const MAX_HTML: usize = 1 << 20;
/// The deepest nesting converted; a deeper fragment (generated or hostile) pastes as plain text.
const MAX_DEPTH: usize = 200;

/// Names of tags that never hold content, so they never nest.
const VOID: [&str; 14] =
    ["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr"];

/// The next tag at or after `from`: (start, end after `>`, lowercase name, is a closing tag).
fn next_tag(html: &str, from: usize) -> Option<(usize, usize, String, bool)> {
    let bytes = html.as_bytes();
    let mut at = from;
    while let Some(off) = html[at..].find('<') {
        let start = at + off;
        let close = bytes.get(start + 1) == Some(&b'/');
        let name_at = start + 1 + usize::from(close);
        let name: String = html[name_at..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == ':')
            .map(|c| c.to_ascii_lowercase())
            .collect();
        at = start + 1;
        if name.is_empty() {
            continue;
        }
        let end = html[start..].find('>').map_or(html.len(), |e| start + e + 1);
        return Some((start, end, name, close));
    }
    None
}

/// Whether the tags nest deeper than [`MAX_DEPTH`] (counted crudely: unclosed `<p>`s add up).
pub fn too_deep(html: &str) -> bool {
    // A stack of the open names: a closing tag that matches nothing open is ignored, as the parser
    // ignores it, so `<div></x>` repeated cannot read as shallow while it nests deep (2026-12-01).
    let (mut open, mut at): (Vec<String>, usize) = (Vec::new(), 0);
    while let Some((_, end, name, close)) = next_tag(html, at) {
        at = end;
        if close {
            if let Some(i) = open.iter().rposition(|n| *n == name) {
                open.truncate(i);
            }
        } else if !VOID.contains(&name.as_str()) && !html[..end].ends_with("/>") {
            open.push(name);
            if open.len() > MAX_DEPTH {
                return true;
            }
        }
    }
    false
}

/// Rewrites every tag named in `names` (opening and closing) to `to`, keeping the attributes.
fn rename_tags(html: &str, names: &[&str], to: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut at = 0;
    while let Some((start, end, name, close)) = next_tag(html, at) {
        out.push_str(&html[at..start]);
        if names.contains(&name.as_str()) {
            let skip = 1 + usize::from(close) + name.len();
            out.push_str(if close { "</" } else { "<" });
            out.push_str(to);
            out.push_str(&html[start + skip..end]);
        } else {
            out.push_str(&html[start..end]);
        }
        at = end;
    }
    out.push_str(&html[at..]);
    out
}

/// Google Docs wraps every copy, plain words too, in `<b style="font-weight:normal" id="docs-
/// internal-guid-...">`: that wrapper is not bold, so it becomes a `span` (with its closing tag).
pub fn unwrap_docs_bold(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    if !lower.contains("font-weight:normal") && !lower.contains("font-weight: normal") {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len());
    let (mut at, mut depth) = (0, 0usize);
    // `depth` is the nesting of `<b>` inside a wrapper being unwrapped; 0 means none is open.
    while let Some((start, end, name, close)) = next_tag(html, at) {
        out.push_str(&html[at..start]);
        at = end;
        let tag = &html[start..end];
        if name != "b" {
            out.push_str(tag);
        } else if close {
            out.push_str(if depth == 1 { "</span>" } else { tag });
            depth = depth.saturating_sub(1);
        } else {
            let tag_lower = tag.to_ascii_lowercase();
            let plain = tag_lower.contains("font-weight:normal") || tag_lower.contains("font-weight: normal");
            if depth > 0 {
                depth += 1;
                out.push_str(tag);
            } else if plain {
                depth = 1;
                out.push_str("<span>");
            } else {
                out.push_str(tag);
            }
        }
    }
    out.push_str(&html[at..]);
    out
}

/// One copied spreadsheet cell comes as a one-cell `<table>`: it is the cell's text, not a table.
pub fn unwrap_one_cell_table(html: &str) -> String {
    let (mut cells, mut at) = (0, 0);
    while let Some((_, end, name, close)) = next_tag(html, at) {
        at = end;
        cells += usize::from(!close && (name == "td" || name == "th"));
    }
    if cells != 1 {
        return html.to_string();
    }
    let html = rename_tags(html, &["table", "thead", "tbody", "tfoot", "tr", "caption"], "div");
    rename_tags(&html, &["td", "th"], "span")
}

/// Whether the whole text is one inline code span or one fenced block with a single line.
pub fn only_code(text: &str) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() == 1 {
        let ticks = text.chars().take_while(|c| *c == '`').count();
        return ticks > 0
            && text.len() > 2 * ticks
            && text.ends_with(&"`".repeat(ticks))
            && !text[ticks..text.len() - ticks].contains('`');
    }
    lines.len() == 3
        && lines[0].starts_with("```")
        && !lines[0][3..].contains('`')
        && lines[2] == "```"
        && !lines[1].starts_with("```")
}

/// Takes htmd's backslashes out of the text outside code: it escapes `\`, `_`, `$`, `&` and the
/// like, which the message box would send as typed (`C:\\Users\\my\_notes`). Code spans and
/// fences are copied as they are; a backslash before a character that is not on the list stays.
pub fn unescape(text: &str) -> String {
    const LOOSE: &str = "\\&*_$~`#-+>=.!<";
    let mut out = String::with_capacity(text.len());
    let mut fenced = false;
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            out.push_str(line);
            continue;
        }
        if fenced {
            out.push_str(line);
            continue;
        }
        // `[` and `]` stay escaped on a line with a link, where unbalanced ones would break it.
        let keep_brackets = line.contains("](");
        let chars: Vec<char> = line.chars().collect();
        let mut at = 0;
        while at < chars.len() {
            let c = chars[at];
            if c == '\\' && at + 1 < chars.len() {
                let next = chars[at + 1];
                if LOOSE.contains(next) || (matches!(next, '[' | ']') && !keep_brackets) {
                    out.push(next);
                } else {
                    out.push(c);
                    out.push(next);
                }
                at += 2;
            } else if c == '`' {
                // A code span is copied through its closing run of the same length.
                let n = chars[at..].iter().take_while(|c| **c == '`').count();
                let mut end = None;
                let mut j = at + n;
                while j < chars.len() {
                    if chars[j] == '`' {
                        let m = chars[j..].iter().take_while(|c| **c == '`').count();
                        if m == n {
                            end = Some(j + m);
                            break;
                        }
                        j += m;
                    } else {
                        j += 1;
                    }
                }
                let stop = end.unwrap_or(at + n);
                out.extend(&chars[at..stop]);
                at = stop;
            } else {
                out.push(c);
                at += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn htmds_backslashes_leave_text_but_not_code() {
        assert_eq!(
            unescape(r"C:\\Users\\me\\my\_notes.txt, costs \$5, R\&D"),
            r"C:\Users\me\my_notes.txt, costs $5, R&D"
        );
        assert_eq!(unescape(r"run `a\\b` and a\_b"), r"run `a\\b` and a_b");
        assert_eq!(unescape("```\nx\\\\y\n```\n1\\. one"), "```\nx\\\\y\n```\n1. one");
        // Brackets stay escaped beside a link; a backslash before a letter is not touched.
        assert_eq!(unescape(r"[a\[1\]](u) \d"), r"[a\[1\]](u) \d");
    }

    #[test]
    fn only_a_whole_span_or_one_line_fence_counts_as_code() {
        assert!(only_code("`git status`"));
        assert!(only_code("```\ngit status\n```"));
        assert!(!only_code("run `git status` now"));
        assert!(!only_code("```\na\nb\n```"));
    }

    #[test]
    fn a_stray_closing_tag_does_not_hide_the_depth() {
        // The parser ignores `</x>`, so these nest 100000 deep; counting the close as a step up
        // would read depth 1.
        assert!(too_deep(&"<div></x>".repeat(100_000)));
        assert!(!too_deep(&"<div></div></x>".repeat(1000)));
    }

    #[test]
    fn depth_and_wrappers() {
        assert!(too_deep(&"<div>".repeat(300)));
        assert!(!too_deep("<div><p>a<br>b</p></div>"));
        let docs = r#"<b style="font-weight:normal;" id="docs-internal-guid-1"><b>x</b> y</b>"#;
        assert_eq!(unwrap_docs_bold(docs), r#"<span><b>x</b> y</span>"#);
        let cell = "<table><tbody><tr><td>42</td></tr></tbody></table>";
        assert_eq!(unwrap_one_cell_table(cell), "<div><div><div><span>42</span></div></div></div>");
        let two = "<table><tr><td>1</td><td>2</td></tr></table>";
        assert_eq!(unwrap_one_cell_table(two), two);
    }
}
