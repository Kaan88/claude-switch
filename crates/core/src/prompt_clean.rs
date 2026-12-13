//! Shared classification of main user records and removal of runtime reminder spans.
use serde_json::Value;

pub(crate) fn main_user(record: &Value) -> bool {
    record["type"] == "user"
        && !incoming_origin(record)
        && record["message"]["role"].as_str().is_none_or(|role| role == "user")
        && ["isMeta", "isSidechain", "isCompactSummary", "isApiErrorMessage"].iter().all(|key| record[*key] != true)
        && record["parent_tool_use_id"].is_null()
        && record["parentToolUseId"].is_null()
}

pub(crate) fn incoming_origin(record: &Value) -> bool {
    matches!(record["origin"]["kind"].as_str(), Some("peer" | "task-notification"))
}

pub(crate) fn queued_human(record: &Value) -> Option<&Value> {
    (record["type"] == "attachment"
        && !incoming_origin(record)
        && ["isMeta", "isSidechain", "isCompactSummary", "isApiErrorMessage"].iter().all(|k| record[*k] != true)
        && record["parent_tool_use_id"].is_null()
        && record["parentToolUseId"].is_null())
    .then_some(())?;
    crate::transcript::queued_prompt(&record["attachment"], false)
}

pub(crate) fn strip_blocks<'a>(blocks: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut text = String::new();
    let ends: Vec<_> = blocks
        .into_iter()
        .map(|block| {
            text.push_str(block);
            text.len()
        })
        .collect();
    let mut result = vec![String::new(); ends.len()];
    let mut offset = 0;
    let mut block = 0;
    let mut keep = |mut start: usize, end: usize| {
        while start < end {
            while ends[block] <= start {
                block += 1;
            }
            let stop = end.min(ends[block]);
            result[block].push_str(&text[start..stop]);
            start = stop;
        }
    };
    // Reminders can span text blocks. Paste tags only protect text within their own block.
    let blocks = std::iter::once(0).chain(ends.iter().copied()).zip(ends.iter().copied());
    let mut wrappers = blocks
        .clone()
        .flat_map(|(start, end)| {
            crate::transcript::paste_wrappers(&text[start..end])
                .map(move |(span, _)| start + span.start..start + span.end)
        })
        .peekable();
    let mut literals = blocks
        .flat_map(|(start, end)| {
            crate::transcript::literal_paste_tags(&text[start..end])
                .map(move |span| start + span.start..start + span.end)
        })
        .peekable();
    let mut protected = |at| {
        while wrappers.peek().is_some_and(|span| span.end <= at) {
            wrappers.next();
        }
        while literals.peek().is_some_and(|span| span.end <= at) {
            literals.next();
        }
        wrappers.peek().is_some_and(|span| span.contains(&at)) || literals.peek().is_some_and(|span| span.contains(&at))
    };
    const TAG: &str = "system-reminder";
    let mut depth = 0;
    for (at, _) in text.match_indices(TAG) {
        let tail = &text[at + TAG.len()..];
        if text[..at].ends_with('<') && reminder_opens(tail) && !protected(at - 1) {
            if depth == 0 {
                keep(offset, at - 1);
            }
            depth += 1;
        } else if depth > 0
            && text[..at].ends_with("</")
            && let Some(rest) = tail.trim_ascii_start().strip_prefix('>')
            && !protected(at - 2)
        {
            depth -= 1;
            if depth == 0 {
                offset = text.len() - rest.len();
            }
        }
    }
    if depth != 0 {
        return result;
    }
    keep(offset, text.len());
    for block in &mut result {
        // Switch's own notice in front of a message is not the user's text.
        let own = crate::goal::without_over_notice(block).len();
        if own != block.len() {
            block.drain(..block.len() - own);
        }
    }
    result
}

/// The text after the tag name must finish an opening tag. Quotes can enclose a greater-than sign.
fn reminder_opens(tail: &str) -> bool {
    match tail.as_bytes().first() {
        Some(b'>') => return true,
        Some(byte) if byte.is_ascii_whitespace() => {}
        _ => return false,
    }
    let mut quote = None;
    for (at, byte) in tail.bytes().enumerate() {
        match (quote, byte) {
            // Stop at another tag even if this one has an unterminated quote.
            (_, b'<') => return false,
            (Some(open), byte) if open == byte => quote = None,
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'>') => return !tail[..at].trim_ascii_end().ends_with('/'),
            _ => {}
        }
    }
    false
}

pub(crate) fn user_blocks<'a>(blocks: impl IntoIterator<Item = &'a str>) -> impl Iterator<Item = String> {
    strip_blocks(blocks).into_iter().filter(|text| {
        let text = text.trim_start();
        !text.is_empty() && !internal_prefix(text)
    })
}

/// Tags that introduce Claude Code’s own records.
pub(crate) fn internal_prefix(text: &str) -> bool {
    [
        "<local-command-",
        "<command/>",
        "<command>",
        "<command-name>",
        "<command-message>",
        "<command-args>",
        "<task-notification>",
        "<teammate-message",
        "<tool-result",
        "<tool_result",
        "<ide_opened_file",
        "<ide_selection",
        "<system-reminder",
        "<bash-input>",
        "<bash-stdout>",
        "<bash-stderr>",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

/// Index, naming, search and stats do not treat other blocks of an internal record as prompts.
pub(crate) fn prompt_blocks<'a>(
    blocks: impl IntoIterator<Item = &'a str>,
    envelope: crate::transcript::PasteEnvelope,
) -> impl Iterator<Item = String> {
    let mut cleaned = strip_blocks(blocks);
    for block in &mut cleaned {
        let leading = block.trim_start();
        if internal_prefix(leading) {
            cleaned.clear();
            break;
        }
        match crate::transcript::unwrap_pastes(block, envelope) {
            std::borrow::Cow::Owned(text) => *block = text,
            std::borrow::Cow::Borrowed(_)
                if leading.starts_with('<') && crate::transcript::prompt_text(block).is_none() =>
            {
                cleaned.clear();
                break;
            }
            std::borrow::Cow::Borrowed(_) => {}
        }
    }
    cleaned.into_iter().filter(|block| !block.trim().is_empty())
}
