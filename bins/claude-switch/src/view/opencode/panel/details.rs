//! Join worker-owned shell identities to the exact call in the displayed
//! transcript. A command string or a position in the rail is not an identity.
use super::{ChildState, Model, PanelRequest, PanelSnapshot, SidePanel};
use claude_switch_core::transcript::{BackgroundShell, ItemId, ItemKind, ShellKind, ShellStatus, timestamp_ms};
use std::time::{Duration, Instant};

/// The call that background work came from: the newest with its ID that is not younger than the
/// work. Some providers use an ID again, so a later call is another one, also when the real one is
/// not loaded.
pub(in crate::view::opencode) fn launch_call(model: &Model, call: &str, started: Option<i64>) -> Option<ItemId> {
    let mut calls = model
        .items
        .iter()
        .rev()
        .filter(|(_, item)| matches!(&item.kind, ItemKind::Tool { id, .. } if id == call))
        .map(|(&at, item)| (at, item.timestamp.as_deref().and_then(timestamp_ms)));
    let Some(started) = started else {
        let only = calls.next()?;
        return calls.next().is_none().then_some(only.0);
    };
    calls.find(|(_, made)| made.is_some_and(|made| made <= started)).map(|(at, _)| at)
}

impl SidePanel {
    pub(in crate::view::opencode) fn sync_shells(&mut self, model: &mut Model, panels: &PanelSnapshot) {
        self.has_outputs = !model.output_list.is_empty();
        if self.mask_revision != panels.work.mask_revision {
            self.mask_revision = panels.work.mask_revision;
            model.shell_tails.clear();
            self.shared.clear_shell_snapshots();
            self.read_at = None;
        }
        let shells: Vec<_> = panels
            .shells
            .iter()
            .filter_map(|s| {
                let call = panels.work.calls.get(&s.id).filter(|c| !c.is_empty())?;
                let tool = launch_call(model, call, s.started)?;
                let status = match s.state {
                    ChildState::Running | ChildState::Waiting => ShellStatus::Running,
                    ChildState::Stopped => ShellStatus::Killed,
                    ChildState::Finished => ShellStatus::Finished(Some(0)),
                    _ => ShellStatus::Finished(None),
                };
                Some(BackgroundShell {
                    kind: if s.is_call { ShellKind::McpCall } else { ShellKind::Command },
                    tool,
                    id: s.id.clone(),
                    command: s.title.clone(),
                    output: String::new(),
                    status,
                    start_ms: s.started,
                    end_ms: s.ended,
                })
            })
            .collect();
        if model.shells != shells {
            self.shared.retain_shell_snapshots(&shells);
            model.shell_tails.retain(|id, _| shells.iter().any(|s| s.tool == *id && model.shells.contains(s)));
            model.shells = shells;
            model.refresh_running_shells();
            model.revision += 1;
            self.read_at = None;
        }
        if let Some((id, call, output)) = &panels.work.output
            && panels.work.calls.get(id) == Some(call)
            && let Some(shell) = model.shells.iter().find(|s| &s.id == id)
        {
            let mut lines: Vec<String> = output.lines().rev().take(8).map(|s| s.chars().take(512).collect()).collect();
            lines.reverse();
            model.shell_tails.insert(shell.tool, Some(lines));
        }
    }
    pub(in crate::view::opencode) fn read_shell(
        &mut self,
        model: &Model,
        panels: &PanelSnapshot,
        now: Instant,
    ) -> Option<PanelRequest> {
        let visible = &self.shared.visible_shells;
        for _ in 0..visible.len() {
            let tool = visible[self.read_index % visible.len()];
            self.read_index = self.read_index.wrapping_add(1);
            let Some(shell) = model.shells.iter().find(|s| s.tool == tool) else { continue };
            if self.shared.shell_paused(tool)
                || model.shell_tails.contains_key(&tool)
                    && (!model.shell_running(shell) || self.read_at.is_some_and(|at| at > now))
            {
                continue;
            }
            let call = panels.work.calls.get(&shell.id)?.clone();
            self.read_at = Some(now + Duration::from_millis(900));
            return Some(PanelRequest::Read { id: shell.id.clone(), call });
        }
        None
    }
    pub(in crate::view::opencode) fn stop_shell(
        &self,
        tool: ItemId,
        model: &Model,
        panels: &PanelSnapshot,
    ) -> Option<PanelRequest> {
        let shell = model.shells.iter().find(|s| s.tool == tool && model.shell_running(s))?;
        let call = panels.work.calls.get(&shell.id)?;
        if !matches!(&model.items.get(&tool)?.kind,ItemKind::Tool{id,..} if id==call) {
            return None;
        }
        Some(PanelRequest::StopShell { id: shell.id.clone(), call: call.clone() })
    }
}
