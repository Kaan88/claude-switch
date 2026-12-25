use std::time::{SystemTime, UNIX_EPOCH};

use claude_switch_core::transcript::{BackgroundShell, ItemId, McpStatus, McpTask, ShellKind, ShellStatus};

use mdshared_ui::gfx::Painter;

use super::paint::{Frame, Line, Lines, ROW};
use super::*;
use crate::view::outputs::Destination;

impl Details {
    pub(in crate::view) fn clear_shell_snapshots(&mut self) {
        self.frozen.clear();
        self.confirm_shell = None;
    }

    pub(in crate::view) fn retain_shell_snapshots(&mut self, shells: &[BackgroundShell]) {
        self.frozen.retain(|id, _| shells.iter().any(|s| s.tool == *id && s.status == ShellStatus::Running));
        if self.confirm_shell.as_ref().is_some_and(|(tool, id)| {
            !shells.iter().any(|s| s.tool == *tool && &s.id == id && s.status == ShellStatus::Running)
        }) {
            self.confirm_shell = None;
        }
    }

    pub(in crate::view) fn shell_paused(&self, tool: ItemId) -> bool {
        self.frozen.contains_key(&tool)
    }

    pub(in crate::view) fn select_shell(&mut self, id: ItemId, generation: u64) {
        if self.generation != Some(generation) {
            *self = Self { generation: Some(generation), ..Self::default() };
        }
        let key = Key::Shell(id);
        self.expanded.insert(key.clone());
        // Its section of Chat's panel shows it.
        self.folded.remove(&Side::Shells);
        self.reveal = Some(key);
    }

    pub(super) fn extra_action(&self, model: &Model, side: Side, index: usize, part: Part) -> Option<Action> {
        if side == Side::Outputs {
            return (part == Part::Open)
                .then_some(())
                .and_then(|_| Some(Action::Output(model.output_list.get(index)?.to.clone())));
        }
        let shell = model.shells.get(index)?;
        let key = Key::Shell(shell.tool);
        match part {
            Part::Expand => return Some(Action::Expand(key)),
            Part::Open if shell.kind == ShellKind::McpCall => {
                return model.items.contains_key(&shell.tool).then_some(Action::Jump(shell.tool));
            }
            Part::Open => return model.shell_log(shell).is_some().then_some(Action::ShellFull(shell.tool)),
            _ => {}
        }
        if shell.is_monitor() || !self.expanded.contains(&key) {
            return None;
        }
        match part {
            Part::Full if model.shell_log(shell).is_some() => Some(Action::ShellFull(shell.tool)),
            Part::Follow if model.shell_running(shell) => Some(Action::ShellFollow(shell.tool)),
            Part::Stop if model.shell_running(shell) && model.native_children.is_some() => {
                Some(Action::ConfirmStop(shell.tool, shell.id.clone()))
            }
            Part::Stop if model.shell_running(shell) => Some(Action::ShellStop(shell.tool)),
            Part::End
                if model.shell_running(shell)
                    && self.confirm_shell.as_ref().is_some_and(|(tool, id)| *tool == shell.tool && *id == shell.id) =>
            {
                Some(Action::ShellStop(shell.tool))
            }
            Part::Cancel => Some(Action::CancelStop),
            Part::Call if model.items.contains_key(&shell.tool) => Some(Action::Jump(shell.tool)),
            _ => None,
        }
    }

    pub(super) fn mcp_action(&self, task: &McpTask, part: Part) -> Option<Action> {
        let key = Key::Mcp(task.id.clone());
        let result = task.result.is_some();
        match part {
            Part::Expand => Some(Action::Expand(key)),
            // Open the same job page whether or not the bridge has already replied.
            // The disclosure arrow still offers the full result and the launch call.
            Part::Open if worker_job(task) => Some(Action::WorkerJob(task.job.clone())),
            // Other server tasks open the result or their original call.
            Part::Open if result => Some(Action::McpResult(task.id.clone())),
            Part::Open => Some(Action::Jump(task.tool)),
            _ if !self.expanded.contains(&key) => None,
            Part::Full if result => Some(Action::McpResult(task.id.clone())),
            Part::Call => Some(Action::Jump(task.tool)),
            Part::Workers if worker_job(task) => Some(Action::WorkerJob(task.job.clone())),
            _ => None,
        }
    }

    pub(super) fn extra_lines(&self, out: &mut Lines, _p: &mut Painter, f: &Frame<'_>, _width: f32, side: Side) {
        if side == Side::Outputs {
            for (i, output) in f.model.output_list.iter().enumerate() {
                out.push(37.0, Line::Output(i, output.title.clone(), output.meta()));
            }
            return;
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok().and_then(|n| i64::try_from(n.as_millis()).ok());
        let mut finished = false;
        // Running first; a shell an earlier Claude Code started and never ended goes with the
        // finished ones, as "Not reported" (`Model::shell_running`).
        let mut shells: Vec<(usize, &BackgroundShell)> = f.model.shells.iter().enumerate().collect();
        shells.sort_by_key(|(_, shell)| !f.model.shell_running(shell));
        for (index, shell) in shells {
            let running = f.model.shell_running(shell);
            let gone = shell.status == ShellStatus::Running && !running;
            if !running && !finished {
                let unknown = f.model.shells.iter().any(|s| {
                    s.is_monitor()
                        && s.status == ShellStatus::Running
                        && !f.model.shell_running(s)
                        && !f.model.shell_parent_ended(s)
                });
                out.push(22.0, Line::Heading(if unknown { "History" } else { "Finished" }));
                finished = true;
            }
            let key = Key::Shell(shell.tool);
            let expanded = self.expanded.contains(&key);
            let command = shell.command.split_whitespace().collect::<Vec<_>>().join(" ");
            let label = match shell.kind {
                ShellKind::Command => command,
                ShellKind::McpCall => format!("{} · {command}", crate::view::agent_card::MCP_TASK),
                ShellKind::Monitor { .. } => format!("Monitor · {command}"),
            };
            let log = f.model.shell_log(shell).is_some();
            let opens = if shell.kind == ShellKind::McpCall { f.model.items.contains_key(&shell.tool) } else { log };
            out.push(ROW, Line::Header { label, index, expanded, active: running, split: opens, opens });
            let state = if gone && shell.is_monitor() && f.model.shell_parent_ended(shell) {
                "Ended".to_owned()
            } else if gone {
                "Not reported".to_owned()
            } else {
                status(shell, now)
            };
            let meta = if shell.is_monitor()
                && let Some(start) = shell.start_ms
            {
                let start = crate::local_clock::date_time(start.div_euclid(1000));
                format!("{state} · Started {start}")
            } else {
                format!("{} · {state}", shell.id)
            };
            out.push(17.0, Line::ShellMeta(meta));
            if !expanded {
                continue;
            }
            let top = out.height - 17.0;
            let mut actions = Vec::new();
            if shell.is_monitor() {
                out.push(17.0, Line::ShellMeta(format!("Task {}", shell.id)));
            }
            if log {
                actions.push(("Full output", Part::Full));
            }
            let native = f.model.native_children.is_some();
            if (running || native) && !shell.is_monitor() {
                let (follow, snapshot) = self
                    .frozen
                    .get(&shell.tool)
                    .map_or_else(|| (true, f.model.shell_tails.get(&shell.tool)), |frozen| (false, Some(frozen)));
                let lines = match snapshot {
                    None => vec!["Reading output…".into()],
                    Some(None) => vec!["Output file unavailable.".into()],
                    Some(Some(lines)) if lines.is_empty() => vec!["No output yet.".into()],
                    Some(Some(lines)) => lines.clone(),
                };
                // Fixed height keeps the buttons from moving as new lines arrive.
                out.push(8.0 * 15.0 + 8.0, Line::Tail(shell.tool, lines));
                if running {
                    if self.confirm_shell.as_ref().is_some_and(|(tool, id)| *tool == shell.tool && *id == shell.id) {
                        // Keep the destructive action off the original Stop… target.
                        out.push(ROW, Line::Button { label: "Cancel".into(), index, part: Part::Cancel });
                        actions.push(("Stop shell", Part::End));
                    } else {
                        actions.push((if follow { "Following" } else { "Follow" }, Part::Follow));
                        actions.push(("Stop…", Part::Stop));
                    }
                }
            }
            if !actions.is_empty() {
                out.push(ROW, Line::Actions(index, actions));
            }
            if native && f.model.items.contains_key(&shell.tool) {
                out.push(ROW, Line::Button { label: "Show call".into(), index, part: Part::Call });
            }
            self.reveal(out, &key, top);
        }
    }
}

pub(super) fn mcp_text(task: &McpTask, running: bool) -> String {
    let mut text = format!("Server task {}", task.job);
    if let Some(call) = &task.worker_call {
        let effort = crate::effort_label::worker_job(Some(call), None);
        for (label, value) in
            [("Label", &call.label), ("Worker", &call.worker), ("Effort", &effort), ("Directory", &call.directory)]
        {
            if let Some(value) = value {
                text.push_str(&format!("\n{label} · {value}"));
            }
        }
    }
    let status = crate::view::agent_card::mcp_status(task, running);
    text.push_str(&format!("\nStatus · {}", status.word));
    for (label, time) in [("Started", task.start_ms), ("Ended", task.end_ms)] {
        if let Some(ms) = time {
            text.push_str(&format!("\n{label} · {}", crate::local_clock::date_time(ms.div_euclid(1000))));
        }
    }
    if let Some(ms) = task.start_ms.zip(task.end_ms).and_then(|(a, b)| b.checked_sub(a)).filter(|&ms| ms >= 0) {
        text.push_str(&format!("\nDuration · {}", mdshared_app::fmt::duration(ms as u64 / 1000)));
    }
    if running && worker_job(task) {
        text.push_str("\nChoose Output to follow this job.");
    } else if running {
        text.push_str("\nThe last step is not on disk: Claude Code keeps an MCP task's progress in memory.");
    } else if let Some(summary) = &task.summary {
        text.push('\n');
        text.push_str(summary);
    } else if task.status == McpStatus::Stopped {
        text.push_str("\nStopped before it ended; there is no result.");
    }
    if let Some(result) = &task.result {
        let head: Vec<_> =
            result.lines().filter(|l| !l.trim().is_empty()).take(4).map(crate::view::agent_card::last_call).collect();
        if !head.is_empty() {
            text.push_str("\n\n");
            text.push_str(&head.join("\n"));
        }
    }
    text
}

pub(super) fn mcp_actions(task: &McpTask) -> Vec<(&'static str, Part)> {
    let mut actions = Vec::new();
    if task.result.is_some() {
        actions.push(("Full result", Part::Full));
    }
    if worker_job(task) {
        actions.push(("Output", Part::Workers));
    }
    actions.push(("Show call", Part::Call));
    actions
}

/// A job of the worker bridge (its MCP server is registered as `workers`): the Output action reads
/// its output as it runs.
pub(in crate::view) fn worker_job(task: &McpTask) -> bool {
    !task.job.is_empty()
        && (task.worker_launch || task.name.starts_with("workers/") || task.name.starts_with("cliworkers/"))
}

/// Shows an MCP task's result, as the transcript holds it, in the viewer.
pub(super) fn open_result(ui: &mut crate::view::ui::Ui, model: &Model, id: &str) -> bool {
    let Some(task) = model.mcp_tasks.iter().find(|t| t.id == id) else { return false };
    let Some(result) = task.result.clone() else { return false };
    let status = match task.status {
        McpStatus::Failed => "failed",
        McpStatus::Stopped => "stopped",
        McpStatus::Completed => "completed",
        McpStatus::Reported => "reported",
        McpStatus::Running => "running",
    };
    let title = format!("{} · result", task.name);
    let subtitle = format!("MCP task {} · {status} · from the transcript", task.id);
    ui.open_text(title, subtitle, result);
    true
}

pub(super) fn open_full(ui: &mut crate::view::ui::Ui, model: &mut Model, id: ItemId) -> bool {
    let Some(file) = model.shells.iter().find(|s| s.tool == id).and_then(|s| model.shell_log(s)) else {
        return false;
    };
    ui.open_output(Destination::File(file), model);
    true
}

fn status(shell: &BackgroundShell, now: Option<i64>) -> String {
    let status = match shell.status {
        ShellStatus::Running => "Running".into(),
        ShellStatus::Finished(Some(code)) => format!("Finished · exit {code}"),
        ShellStatus::Finished(None) => "Finished".into(),
        ShellStatus::Killed => "Killed".into(),
    };
    let end = if shell.status == ShellStatus::Running { now } else { shell.end_ms };
    match shell.start_ms.zip(end).and_then(|(a, b)| b.checked_sub(a)).filter(|&v| v >= 0) {
        Some(ms) => format!("{status} · {}", mdshared_app::fmt::duration((ms / 1000) as u64)),
        None => status,
    }
}
