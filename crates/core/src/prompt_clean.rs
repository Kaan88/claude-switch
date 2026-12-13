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
    while let Some(open) = text[offset..].find("<system-reminder") {
        let open = offset + open;
        keep(offset, open);
        let Some(close) = text[open..].find("</system-reminder>") else { return result };
        offset = open + close + "</system-reminder>".len();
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
pub(crate) fn prompt_blocks<'a>(blocks: impl IntoIterator<Item = &'a str>) -> impl Iterator<Item = String> {
    let mut cleaned = strip_blocks(blocks);
    for block in &mut cleaned {
        if let std::borrow::Cow::Owned(text) = crate::transcript::unwrap_pastes(block) {
            *block = text;
        }
    }
    if cleaned.iter().any(|block| block.trim_start().starts_with('<')) {
        cleaned.clear();
    }
    cleaned.into_iter().filter(|block| !block.trim().is_empty())
}
