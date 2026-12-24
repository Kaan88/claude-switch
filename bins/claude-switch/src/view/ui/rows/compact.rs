//! OpenCode Compact. Keep the original item identities for selection, search and disclosure.
use super::*;
use crate::opencode_chat::panels::{Child, ChildState};

#[derive(PartialEq)]
enum Class {
    Activity,
    Notice,
    Agent,
    Message,
    /// Not shown: OpenCode reports a finished subagent on its own row.
    Hidden,
}
fn class(item: &Item, show_task_notifications: bool) -> Class {
    match &item.kind {
        ItemKind::Tool { name, .. } if name == "Agent" => Class::Agent,
        ItemKind::Tool { .. }
        | ItemKind::Notice { kind: NoticeKind::Thought, .. }
        | ItemKind::Assistant { thought: true, .. } => Class::Activity,
        ItemKind::Notice { kind: NoticeKind::ApiError | NoticeKind::Interrupted, .. } => Class::Message,
        ItemKind::Notice { kind: NoticeKind::TaskNotification, .. } => {
            if show_task_notifications {
                Class::Message
            } else {
                Class::Hidden
            }
        }
        ItemKind::Notice { .. } => Class::Notice,
        _ => Class::Message,
    }
}
/// Recover the group from the current history, whose offsets may have changed.
pub(in crate::view::ui) fn group_start(m: &Model, id: ItemId) -> Option<ItemId> {
    let show_tasks = m.compact_task_notifications;
    let group = class(m.items.get(&id)?, show_tasks);
    if !matches!(group, Class::Activity | Class::Notice) {
        return None;
    }
    m.items.range(..=id).rev().take_while(|(_, item)| class(item, show_tasks) == group).last().map(|(&key, _)| key)
}

impl Rows<'_> {
    pub(super) fn compact(
        &mut self,
        m: &Model,
        children: &[Child],
        expanded: &BTreeSet<ItemId>,
        tools: &BTreeSet<ItemId>,
    ) {
        let show_tasks = m.compact_task_notifications;
        let mut items = m.items.iter().peekable();
        while let Some((&id, item)) = items.next() {
            let line = Line { step: None, open: tools.contains(&id), background: false };
            let group = class(item, show_tasks);
            match group {
                Class::Message => {
                    let commentary =
                        matches!(item.kind, ItemKind::Assistant { .. }) && !self.actions.answers.contains(&id);
                    let actions = self.actions.on;
                    if commentary {
                        self.actions.on = false;
                    }
                    self.item(id, item, line, m.files.get(&id));
                    self.actions.on = actions;
                    if commentary && let Some(row) = self.list.last_mut() {
                        self.end -= row.footer_room();
                        row.message_time = None;
                    }
                }
                Class::Hidden => continue,
                Class::Agent => {
                    let ItemKind::Tool { subagent, summary, state, .. } = &item.kind else { unreachable!() };
                    let agent = children.iter().find(|c| Some(&c.id) == subagent.as_ref());
                    if agent.is_none() && *state == ToolState::Failed {
                        // No child to open. Preserve the launcher's error card and disclosure.
                        self.item(id, item, line, m.files.get(&id));
                        continue;
                    }
                    let mut row = self.row(Id::Tool(id), Style::Tool);
                    row.head = tool_h(self.chat);
                    row.agent = agent.map(|a| a.id.clone());
                    let status = agent.map_or(
                        if *state == ToolState::Failed { ChildState::Failed } else { ChildState::Unknown },
                        |a| a.state,
                    );
                    row.title = match status {
                        ChildState::Running => "Updated".into(),
                        ChildState::Finished => "Completed".into(),
                        _ => format!("{status:?}"),
                    };
                    row.target = agent.map_or_else(|| one_line(summary, 240), |a| format!("{} · {}", a.name, a.title));
                    row.kind = Kind::Agent;
                    row.tone = if status == ChildState::Failed { Tone::Warning } else { Tone::Accent };
                    self.put(row);
                }
                Class::Activity | Class::Notice => {
                    let mut run = vec![(id, item)];
                    while let Some((&next, value)) = items.next_if(|(_, v)| class(v, show_tasks) == group) {
                        run.push((next, value));
                    }
                    let mut row = self.row(Id::Group(id), Style::Group);
                    row.head = tool_h(self.chat);
                    row.open = expanded.contains(&id);
                    if group == Class::Notice {
                        row.compact.push((count(run.len(), "Notice"), String::new()));
                    } else {
                        (row.compact, row.stamp) = activity(&run);
                    }
                    row.title = row.compact.iter().map(|(v, o)| format!("{v} {o}")).collect::<Vec<_>>().join(" · ");
                    let show = row.open;
                    self.put(row);
                    if show {
                        self.unread.in_run = true;
                        for (key, value) in run {
                            self.item(key, value, Line { open: tools.contains(&key), ..line }, m.files.get(&key));
                        }
                        self.unread.in_run = false;
                    }
                }
            }
        }
    }
}
fn count(n: usize, word: &str) -> String {
    format!(
        "{n} {word}{}",
        if n == 1 {
            ""
        } else if word == "search" {
            "es"
        } else {
            "s"
        }
    )
}
fn remember_path<'a>(path: &'a str, paths: &mut BTreeSet<&'a str>, names: &mut Vec<&'a str>) {
    if paths.insert(path) {
        names.push(path.rsplit(['/', char::from(92)]).next().unwrap_or(path));
    }
}
fn activity(run: &[(ItemId, &Item)]) -> (Vec<(String, String)>, String) {
    let mut counts = [0usize; 6];
    let mut paths = BTreeSet::new();
    let mut names = vec![];
    let mut running = [0usize; 6];
    let mut failed = String::new();
    let mut exits = BTreeSet::new();
    let mut add = |name: &str, n: usize, live: bool| {
        let i = match words(name).kind {
            Kind::Edit => 0,
            Kind::Command => 1,
            Kind::Read => 3,
            Kind::Search => 4,
            Kind::Thought => 5,
            _ => 2,
        };
        if live {
            running[i] += n.min(512);
        } else {
            counts[i] += n.min(512);
        }
    };
    let mut thinking = false;
    for (i, (_, item)) in run.iter().enumerate() {
        let ItemKind::Tool { id, name, state, file_path, summary, card, .. } = &item.kind else {
            thinking = true;
            continue;
        };
        if let ToolState::Exit(code) = state {
            exits.insert(*code);
        }
        if *state == ToolState::Failed && (failed.is_empty() || name == "Script") {
            failed = format!("{} failed", if name == "REPL" { "Code" } else { name });
        }
        // A Code Mode script says nothing beside the calls it made.
        let made = |item: &Item| matches!(&item.kind, ItemKind::Tool { name, .. } if name != "REPL");
        if name == "REPL" && run.iter().any(|(_, item)| made(item)) {
            continue;
        }
        if name == "Script" {
            if let Some(ToolCard::Rollup { edited_paths, other_calls }) = card {
                for path in edited_paths {
                    remember_path(path, &mut paths, &mut names);
                }
                for (kind, n) in other_calls {
                    add(kind, *n, false);
                }
                continue;
            }
            if id.ends_with(":more")
                && let Some((_, rest)) = summary.split_once(" more calls (")
            {
                for part in rest.trim_end_matches(')').split(", ") {
                    let (kind, n) = part.split_once(" ×").map_or((part, 1), |(k, n)| (k, n.parse().unwrap_or(1)));
                    add(kind, n, *state == ToolState::Running);
                }
                continue;
            }
            if let Some((_, next)) = run.get(i + 1)
                && let ItemKind::Tool { id: inner, .. } = &next.kind
                && inner.strip_prefix(id).is_some_and(|s| s.starts_with(':'))
            {
                continue;
            }
        }
        let times = if id.contains(':') {
            summary
                .rsplit_once('×')
                .and_then(|(_, s)| s.trim_end_matches(')').parse::<usize>().ok())
                .filter(|n| *n <= 512)
                .unwrap_or(1)
        } else {
            1
        };
        let live = *state == ToolState::Running;
        if !live
            && words(name).kind == Kind::Edit
            && let Some(path) = file_path.as_deref().or(match card {
                Some(ToolCard::Edit { path, .. }) => Some(path.as_str()),
                _ => None,
            })
        {
            remember_path(path, &mut paths, &mut names);
        } else {
            add(name, times, live);
        }
    }
    let [unknown_edits, commands, other, reads, searches, _] = counts;
    let edits = unknown_edits + names.len();
    let mut parts = vec![];
    if edits > 0 {
        parts.push((
            "Edited".into(),
            if edits <= 2 && names.len() == edits { names.join(", ") } else { count(edits, "file") },
        ));
    }
    if commands > 0 {
        parts.push(("Ran".into(), count(commands, "command")));
    }
    if other > 0 {
        parts.push(("Used".into(), if other == 1 { "tool".into() } else { count(other, "tool") }));
    }
    if reads + searches > 0 {
        let mut details = vec![];
        if reads > 0 {
            details.push(count(reads, "file"));
        }
        if searches > 0 {
            details.push(count(searches, "search"));
        }
        parts.push(("Read".into(), details.join(", ")));
    }
    for (n, (verb, object)) in running.into_iter().zip([
        ("Editing", "file"),
        ("Running", "command"),
        ("Using", "tool"),
        ("Reading", "file"),
        ("Running", "search"),
        ("Thinking", "step"),
    ]) {
        if n > 0 {
            parts.push((verb.into(), count(n, object)));
        }
    }
    if thinking {
        parts.push(("Thinking".into(), String::new()));
    }
    parts.extend(exits.into_iter().map(|code| ("Exit code".into(), code.to_string())));
    (parts, failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_counts_inner_actions_once_and_preserves_failures() {
        let tool = |id: &str, name: &str, summary: &str, state| Item {
            timestamp: None,
            kind: ItemKind::Tool {
                id: id.into(),
                name: name.into(),
                summary: summary.into(),
                file_path: None,
                state,
                duration_ms: None,
                pictures: vec![],
                subagent: None,
                card: None,
                denial: None,
            },
        };
        let items = [
            tool("call", "Script", "Code Mode script", ToolState::Failed),
            tool("call:0", "Read", "sample.txt (×5)", ToolState::Ok),
            tool("call:1", "Grep", "pattern", ToolState::Ok),
            tool("call:more", "Script", "7 more calls (Bash ×2, Write ×5)", ToolState::Ok),
        ];
        let run =
            items.iter().enumerate().map(|(i, item)| (ItemId { offset: i as u64, block: 0 }, item)).collect::<Vec<_>>();
        let (parts, failed) = activity(&run);
        assert_eq!(
            parts,
            vec![
                ("Edited".into(), "5 files".into()),
                ("Ran".into(), "2 commands".into()),
                ("Read".into(), "5 files, 1 search".into())
            ]
        );
        assert_eq!(failed, "Script failed");
        let exit = tool("other", "Bash", "check", ToolState::Exit(7));
        let (parts, failed) = activity(&[(ItemId { offset: 12, block: 0 }, &exit)]);
        assert!(failed.is_empty());
        assert!(parts.contains(&("Exit code".into(), "7".into())));
    }
}
