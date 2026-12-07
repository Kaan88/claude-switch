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
/// A JSON tab whose claude.ai connectors (artifacts among them) were still connecting for a turn.
pub(super) const CONNECTORS: &str = "Your claude.ai connectors (such as artifacts) are not connected in this JSON tab yet, so this turn cannot use them. The terminal has them.";
/// A connector that needs signing in again: the terminal does not have it either.
pub(super) const CONNECTORS_SIGN_IN: &str = "A claude.ai connector needs you to sign in again (claude.ai, Settings › Connectors), so this turn cannot use it; the terminal cannot either until then.";
/// A connector that failed to connect.
pub(super) const CONNECTORS_FAILED: &str =
    "A claude.ai connector failed to connect in this JSON tab, so this turn cannot use it.";

fn connectors_text(state: claude_switch_stream::session::ConnectorState) -> Option<&'static str> {
    use claude_switch_stream::session::ConnectorState as S;
    match state {
        S::Fine => None,
        S::Connecting => Some(CONNECTORS),
        S::SignIn => Some(CONNECTORS_SIGN_IN),
        S::Failed => Some(CONNECTORS_FAILED),
    }
}

fn about_connectors(text: &str) -> bool {
    [CONNECTORS, CONNECTORS_SIGN_IN, CONNECTORS_FAILED].contains(&text)
}

/// Whether `text` is one of the MCP task notices, which a version that supports MCP tasks takes away.
fn about_tasks(text: &str) -> bool {
    text == SESSION || text == CALL
}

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

/// Claude Code's `normalizeNameForMCP`: other characters become `_`; a `claude.ai ` name also has
/// repeated underscores collapsed and leading and trailing ones trimmed.
fn normalized(s: &str) -> String {
    let flat: String =
        s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') { c } else { '_' }).collect();
    if !s.starts_with("claude.ai ") {
        return flat;
    }
    let mut out = String::with_capacity(flat.len());
    for c in flat.chars() {
        if c != '_' || !out.ends_with('_') {
            out.push(c);
        }
    }
    out.trim_matches('_').to_string()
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
                changed |= pane.chat.mcp_warning.take_if(|t| about_tasks(t)).is_some();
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

/// The connectors notice: shown once per tab when a turn's `system/init` lists claude.ai
/// connectors that are not connected, and taken away again once they are.
pub(super) fn on_connectors(pane: &mut Pane, warned: &mut bool, state: claude_switch_stream::session::ConnectorState) {
    let shown = pane.chat.mcp_warning.is_some_and(about_connectors);
    match connectors_text(state) {
        // A notice already shown is worded again for the new state.
        Some(text) if shown => pane.chat.mcp_warning = Some(text),
        Some(text) if !*warned && pane.chat.enabled && pane.chat.mcp_warning.is_none() => {
            pane.chat.mcp_warning = Some(text);
            *warned = true;
        }
        Some(_) => {}
        None if shown => pane.chat.mcp_warning = None,
        None => {}
    }
}

pub(super) fn is_task_notice(text: &str) -> bool {
    about_tasks(text)
}

fn show(pane: &mut Pane, st: &StreamTab, warned: &mut bool, text: &'static str) {
    if !*warned && pane.chat.enabled && st.session.version.is_some() && !pane.model.mcp_knowledge.supported(st) {
        pane.chat.mcp_warning = Some(text);
        *warned = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_ai_names_collapse_and_trim_underscores_like_claude_code() {
        assert_eq!(normalized("claude.ai Google Drive (beta)"), "claude_ai_Google_Drive_beta");
        assert_eq!(normalized("claude.ai  A!!B "), "claude_ai_A_B");
        // Other servers keep every underscore.
        assert_eq!(normalized("my server!"), "my_server_");
        assert_eq!(normalized("a__b"), "a__b");
    }
}
