//! Non-human deliveries in Claude Code 2.1.330–2.1.332. A turn started from idle has a `user` record;
//! deliveries to a running turn have a `queued_command` attachment. Neither is a typed prompt.

use super::{LineKind, NoticeKind, Value, blocks, notices};

const BANNER: &str = "[SYSTEM NOTIFICATION - NOT USER INPUT]";
const HAND_BACK: &str = "[Subagent hand-back]";
const MAX_REPORT: usize = 64 * 1024;
const REPORT_CUT: &str = "\n… (cut; the full report is in the agent's transcript)";

/// Whether a user record is a delivery and which notice the reader will show.
pub(super) fn delivery(kind: LineKind, value: &Value, task: Option<&str>) -> (bool, Option<(NoticeKind, String)>) {
    let incoming = kind == LineKind::User && (crate::prompt_clean::incoming_origin(value) || task.is_some());
    let notice = if super::flag(value, "queueTranscriptOnly") {
        None
    } else if let Some(payload) = task {
        task_notice(payload)
    } else {
        peer_notice(kind, value)
    };
    (incoming, notice)
}

/// The task payload also supplies background shell, MCP task and agent status. When a delivery
/// accompanies a human prompt, Claude Code can wrap it in a system reminder or keep it in
/// `renderedInHumanTurn`; neither wrapper is part of the notice.
pub(super) fn task_payload(kind: LineKind, value: &Value) -> Option<&str> {
    task_payloads(kind, value).next()
}

pub(super) fn task_payloads(kind: LineKind, value: &Value) -> impl Iterator<Item = &str> {
    let content = match kind {
        LineKind::User | LineKind::System => &value["message"]["content"],
        LineKind::Attachment
            if queued(value, "task-notification")
                || value["attachment"]["type"] == "queued_command"
                    && value["attachment"]["origin"]["kind"] == "task-notification" =>
        {
            &value["attachment"]["prompt"]
        }
        _ => &Value::Null,
    };
    let wrapped = kind == LineKind::Attachment || value["origin"]["kind"] == "task-notification";
    // Without delivery metadata, only the legacy stand-alone notification counts, never a
    // notification quoted in one of several user content blocks.
    let allowed = wrapped || content.as_array().is_none_or(|bs| bs.len() == 1);
    texts(content).filter_map(move |text| {
        if !allowed {
            return None;
        }
        // Claude Code puts this banner before a notification delivered to an agent; one delivered
        // to the session the same way must still end the agent it names (owner, 2026-12-09).
        let text = text.trim_start();
        let text = text.strip_prefix(BANNER).map_or(text, str::trim_start);
        if text.starts_with("<task-notification>") {
            Some(text)
        } else if wrapped && text.starts_with("<system-reminder>") {
            text.find("<task-notification>").map(|at| &text[at..])
        } else {
            None
        }
    })
}

/// One notification of background work, for a copy of the messages word for word.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Notified {
    /// A report, whole, with the task it is of.
    Report { task: Option<String>, text: String },
    /// Only says that the report of `sender` came as a message of its own.
    Pointer { task: Option<String>, sender: String, text: String },
}

const OPEN: &str = "<task-notification>";
const CLOSE: &str = "</task-notification>";

/// The notifications a record delivers, each by itself: a pointer in one text block says nothing
/// of the report in the next. They are taken out of the reminder they may stand in, which is no
/// part of them; other reminders go.
pub(crate) fn notified(value: &Value) -> Option<Vec<Notified>> {
    let kind = match value["type"].as_str()? {
        "user" => LineKind::User,
        "system" => LineKind::System,
        "attachment" => LineKind::Attachment,
        _ => return None,
    };
    task_payload(kind, value)?;
    let attached = kind == LineKind::Attachment;
    let content = if attached { &value["attachment"]["prompt"] } else { &value["message"]["content"] };
    Some(texts(content).flat_map(notified_in).collect())
}

/// [`notified`], of one text.
pub(crate) fn notified_in(text: &str) -> Vec<Notified> {
    let pointer = |payload: &str| {
        let inner = payload.strip_prefix(OPEN)?.strip_suffix(CLOSE)?;
        let sender = handback_reference(result(inner)?)?.to_owned();
        Some(Notified::Pointer { task: field(inner, "task-id").map(str::to_owned), sender, text: payload.to_owned() })
    };
    let (mut found, mut around, mut rest) = (Vec::new(), String::new(), text);
    let mut report = String::new();
    while let Some(from) = rest.find(OPEN) {
        around.push_str(&rest[..from]);
        rest = &rest[from..];
        if let Some(end) = rest.find(CLOSE).map(|n| n + CLOSE.len())
            && let Some(one) = pointer(&rest[..end])
        {
            found.push(one);
            rest = &rest[end..];
            continue;
        }
        // A report can quote such a frame itself: it goes to the last one that closes, less the
        // pointers that follow it.
        let to = rest.rfind(CLOSE).map_or(rest.len(), |n| n + CLOSE.len());
        let mut end = to;
        while let Some(one) =
            rest[..end].rfind(OPEN).filter(|at| *at > 0).and_then(|at| Some((at, pointer(rest[at..end].trim_end())?)))
        {
            end = one.0;
            found.push(one.1);
        }
        report = rest[..end].trim_end().to_owned();
        rest = &rest[to..];
        break;
    }
    around.push_str(rest);
    let task = field(&report, "task-id").map(str::to_owned);
    let around = crate::compact::without_reminders(&around).replace(BANNER, "");
    let text = [report.as_str(), around.trim()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
    if !text.is_empty() {
        found.push(Notified::Report { task, text });
    }
    found
}

/// Compare the actual report inside Claude Code's hand-back envelope.
pub(super) fn handback_body(text: &str) -> Option<&str> {
    let body = if text.starts_with("<agent-message ") {
        text.split_once('>')?.1.strip_suffix("</agent-message>")?
    } else {
        text
    };
    Some(body.strip_prefix(HAND_BACK)?.split_once('\n')?.1.trim())
}

/// What a notification reports, without its frame: to find the same report elsewhere.
pub(crate) fn reported(text: &str) -> &str {
    let inner =
        text.split_once(OPEN).map_or(text, |(_, rest)| rest.rsplit_once(CLOSE).map_or(rest, |(inner, _)| inner));
    result(inner).or_else(|| field(inner, "summary")).unwrap_or(inner).trim()
}
pub(super) fn task_notice(payload: &str) -> Option<(NoticeKind, String)> {
    let inner = payload.strip_prefix("<task-notification>")?.rsplit_once("</task-notification>")?.0;
    let result = result(inner);
    if field(inner, "status") == Some("completed") && result.and_then(handback_reference).is_some() {
        // Claude Code also writes this pointer alongside some hand-backs during a turn. The report
        // is a conversation row; this pointer only supplies status, regardless of record order.
        return None;
    }
    let summary = field(inner, "summary").unwrap_or("");
    let event = field(inner, "event");
    let (kind, summary, separator) = if let Some(name) = summary.strip_prefix("Monitor event:")
        && event.is_some()
    {
        (NoticeKind::MonitorEvent, name.trim().trim_matches('"'), ": ")
    } else {
        (NoticeKind::TaskNotification, summary, "\n")
    };
    let mut text = String::new();
    for (sep, part) in [("", Some(summary)), (separator, event), ("\n", result), ("\n", field(inner, "note"))] {
        let Some(part) = part.filter(|s| !s.is_empty()) else { continue };
        // The summary is first for the folded line. Skip IDs, output paths and usage metadata.
        let sep = if text.is_empty() { "" } else { sep };
        let room = notices::MAX_TEXT.saturating_sub(text.len() + sep.len());
        let end = part.floor_char_boundary(room);
        if end == 0 {
            break;
        }
        text.push_str(sep);
        text.push_str(&part[..end]);
        if end < part.len() {
            break;
        }
    }
    (!text.is_empty()).then_some((kind, text))
}

pub(super) fn peer_notice(kind: LineKind, value: &Value) -> Option<(NoticeKind, String)> {
    let (origin, content) = match kind {
        LineKind::User => (&value["origin"], &value["message"]["content"]),
        LineKind::Attachment if queued(value, "prompt") => {
            (&value["attachment"]["origin"], &value["attachment"]["prompt"])
        }
        _ => return None,
    };
    if origin["kind"] != "peer" {
        return None;
    }
    if !origin["senderTaskId"].is_null() || origin["handback"] == true {
        let body = nonempty(&origin["body"])?;
        if let Some(report) = body.strip_prefix(HAND_BACK) {
            // The generated preamble is one line. Begin the preview with the report itself.
            let report = report.split_once('\n').map_or("", |(_, report)| report.trim());
            let report = if report.is_empty() { "Agent finished." } else { report };
            return Some((NoticeKind::TaskNotification, bounded_report(report)));
        }
        // Only the agent messages that start a turn are shown, not mid-turn chatter.
        return (kind == LineKind::User
            && value["turnOrigin"] == "peer"
            && nonempty(&origin["senderTaskId"]).is_some())
        .then(|| message_from(nonempty(&origin["name"]), "an agent", body));
    }
    let envelope = || texts(content).find_map(peer_envelope);
    let body = peer_text(origin["body"].as_str()).or_else(|| peer_text(envelope().map(|(_, body)| body)))?;
    let name = nonempty(&origin["name"]).or_else(|| {
        let (attrs, _) = envelope()?;
        let (_, attr) = attrs.split_once(" from-name=\"")?;
        Some(attr.split_once('"')?.0)
    });
    Some(message_from(name, "another session", body))
}

fn message_from(name: Option<&str>, fallback: &str, body: &str) -> (NoticeKind, String) {
    let name = name.map(|name| {
        let name: String = name.trim_start_matches('@').chars().take(100).filter(|c| !c.is_control()).collect();
        name.trim().to_owned()
    });
    let sender = match name.filter(|s| !s.is_empty()) {
        Some(name) => format!("@{name}"),
        None => fallback.into(),
    };
    let prefix = format!("{sender}: ");
    let body = &body[..body.floor_char_boundary(notices::MAX_TEXT - prefix.len())];
    (NoticeKind::PeerMessage, prefix + body)
}

fn bounded_report(report: &str) -> String {
    if report.len() <= MAX_REPORT {
        report.into()
    } else {
        let end = report.floor_char_boundary(MAX_REPORT - REPORT_CUT.len());
        report[..end].to_owned() + REPORT_CUT
    }
}

fn peer_envelope(text: &str) -> Option<(&str, &str)> {
    let (_, envelope) = text.split_once("<cross-session-message")?;
    if !envelope.starts_with([' ', '>']) {
        return None;
    }
    let (attrs, rest) = envelope.split_once('>')?;
    Some((attrs, rest.rsplit_once("</cross-session-message>")?.0))
}

fn peer_text(text: Option<&str>) -> Option<&str> {
    const TRAILER: &str = "\n\n<artifact-content-authored-by-others/>";
    let text = text?;
    let text = text.split_once(TRAILER).map_or(text, |(body, _)| body).trim();
    (!text.is_empty()).then_some(text)
}

/// The sender a pointer to a hand-back names.
fn handback_reference(result: &str) -> Option<&str> {
    let rest = result.strip_prefix("This agent's report was delivered to you as a message from \"")?;
    let (sender, tail) = rest.split_once('"')?;
    (!sender.is_empty() && tail.starts_with(" (its SubagentHandback call)")).then_some(sender)
}
fn queued(value: &Value, mode: &str) -> bool {
    value["attachment"]["type"] == "queued_command" && value["attachment"]["commandMode"] == mode
}

fn texts(content: &Value) -> impl Iterator<Item = &str> {
    content
        .as_str()
        .into_iter()
        .chain(blocks(content).filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()))
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

pub(super) fn field<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let (_, content) = xml.split_once(&format!("<{tag}>"))?;
    Some(content.split_once(&format!("</{tag}>"))?.0.trim())
}

/// `<result>` itself may contain XML-looking text, including a closing `</result>`.
pub(super) fn result(xml: &str) -> Option<&str> {
    let (_, rest) = xml.split_once("<result>")?;
    Some(rest.rsplit_once("</result>").map_or(rest, |(inner, _)| inner).trim())
}
