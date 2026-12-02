//! Evidence for the JSON-tab notice. Only a transcript's MCP task records teach us tool
//! names; a live launch on the JSON wire is evidence about that Claude Code version.
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use claude_switch_core::transcript::McpTask;
use claude_switch_stream::caps::Version;

use crate::stream_tab::StreamTab;
use crate::view::Pane;

pub(super) const SESSION: &str =
    "This session uses MCP tasks. They run only in the terminal; here a long MCP call holds the turn until it ends.";
pub(super) const CALL: &str = "MCP tasks run only in the terminal; this call holds the turn until it ends.";

#[derive(Default)]
struct Evidence {
    tools: HashSet<String>,
    supported: HashSet<Version>,
    /// A new version proved support: remove outstanding notices in sibling tabs too.
    changed: bool,
}

/// Shared by this window's pane models, including terminals, on the UI thread.
#[derive(Clone, Default)]
pub(crate) struct Knowledge(Rc<RefCell<Evidence>>);

fn normalized(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') { c } else { '_' }).collect()
}

impl Knowledge {
    pub(in crate::view) fn learn(&self, tasks: &[McpTask]) {
        let mut evidence = self.0.borrow_mut();
        for task in tasks {
            if let Some((server, tool)) = task.name.split_once('/')
                && !server.is_empty()
                && !tool.is_empty()
            {
                evidence.tools.insert(format!("mcp__{}__{}", normalized(server), normalized(tool)));
            }
        }
    }

    fn known_call(&self, name: &str) -> bool {
        let Some((server, tool)) = name.strip_prefix("mcp__").and_then(|s| s.split_once("__")) else { return false };
        !server.is_empty() && !tool.is_empty() && self.0.borrow().tools.contains(&normalized(name))
    }

    pub(super) fn supported(&self, st: &StreamTab) -> bool {
        st.session.version.as_deref().and_then(Version::parse).is_some_and(|v| self.0.borrow().supported.contains(&v))
    }

    pub(super) fn record_support(&self, st: &StreamTab) -> bool {
        let Some(v) = st.session.version.as_deref().and_then(Version::parse) else { return false };
        let mut evidence = self.0.borrow_mut();
        if evidence.supported.insert(v) {
            evidence.changed = true;
        }
        true
    }

    pub(crate) fn clear_supported(&self, tabs: &mut [crate::tabs::Tab]) -> bool {
        if !std::mem::take(&mut self.0.borrow_mut().changed) {
            return false;
        }
        let mut changed = false;
        for tab in tabs {
            if let (Some(st), Some(pane)) = (&tab.stream, &mut tab.pane)
                && self.supported(st)
            {
                changed |= pane.chat.mcp_warning.take().is_some();
            }
        }
        changed
    }
}

pub(in crate::view) fn on_model(pane: &mut Pane, st: &StreamTab, warned: &mut bool) {
    if pane.model.loaded && !pane.model.mcp_tasks.is_empty() {
        show(pane, st, warned, SESSION);
    }
}

pub(super) fn on_call(pane: &mut Pane, st: &StreamTab, warned: &mut bool, name: &str) {
    if !*warned && pane.model.mcp_knowledge.known_call(name) {
        show(pane, st, warned, CALL);
    }
}

fn show(pane: &mut Pane, st: &StreamTab, warned: &mut bool, text: &'static str) {
    if !*warned && pane.chat.enabled && st.session.version.is_some() && !pane.model.mcp_knowledge.supported(st) {
        pane.chat.mcp_warning = Some(text);
        *warned = true;
    }
}
