//! Native agent tabs (docs/NATIVE-AGENT-PLAN.md, N7): "New native agent tab…" (with
//! `--native-agent`), opening one in a folder on an endpoint of Settings › Native agent, and the
//! row it is saved as. The chat is the OpenCode chat pane over [`crate::native_chat::NativePort`].

use std::path::{Path, PathBuf};
use std::time::Instant;

use claude_switch_core::config::{Endpoint, NativeFormat};

use crate::opencode_chat::types::{Attach, DraftText, ModelRef};
use crate::opencode_chat_tab::ChatPane;
use crate::state::AppState;
use crate::tabs::NewTab;
use crate::term::Term;

/// What a native tab runs on, kept in its saved row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeTab {
    pub session: String,
    /// The endpoint's name in Settings › Native agent.
    pub endpoint: String,
    pub model: String,
}

/// The key an endpoint uses: its variable's value, else the saved one; empty when there is none.
pub(crate) fn key_of(source: &crate::source::Source, e: &Endpoint) -> Result<String, String> {
    if let Some(var) = &e.key_env {
        return std::env::var(var).map_err(|_| format!("{var} is not set."));
    }
    match source {
        crate::source::Source::Real(roots) => match claude_switch_core::secret::read(roots, &e.name) {
            Ok(key) => Ok(key.unwrap_or_default()),
            Err(e) => Err(format!("The saved key could not be read: {e}")),
        },
        crate::source::Source::Demo => Ok(String::new()),
    }
}

/// The agent's settings for `e` and `model`.
pub(crate) fn agent_config(e: &Endpoint, key: String, model: &str) -> claude_switch_agent::Config {
    let format = match e.format {
        NativeFormat::OpenAi => claude_switch_agent::Format::OpenAi,
        NativeFormat::Anthropic => claude_switch_agent::Format::Anthropic,
    };
    let mut c =
        claude_switch_agent::Config::new(format, e.base_url.clone(), claude_switch_agent::Secret::new(key), model);
    c.context_window = e.models.iter().find(|m| m.id == model).and_then(|m| m.context_window);
    c
}

/// The endpoint and model a new tab uses: the first endpoint that has a model read.
fn default_model(st: &AppState) -> Option<(String, String)> {
    st.config.native_agent.endpoints.iter().find_map(|e| Some((e.name.clone(), e.models.first()?.id.clone())))
}

impl AppState {
    /// "New native agent tab…": the folder picker, or Settings › Native agent when no endpoint
    /// has a model yet.
    pub(crate) fn ask_new_native_tab(&mut self) {
        if default_model(self).is_none() {
            self.dialog = Some(crate::dialogs::settings_page(self, Some(crate::dialogs::NATIVE_AGENT)));
            self.note(
                "Set up the native agent first",
                "Add your gateway's endpoint and read its models, then open the tab again.".into(),
            );
            return;
        }
        self.check_folders();
        self.dialog = Some(crate::dialogs::new_native_dialog(self));
    }

    /// Opens a native tab in `folder` and shows it: a new conversation, or `saved`'s again.
    pub(crate) fn open_native_agent_tab(
        &mut self,
        folder: &Path,
        saved: Option<NativeTab>,
        draft: Option<DraftText>,
    ) -> Result<u64, String> {
        if let Some(saved) = &saved
            && let Some(tab) =
                self.tabs.list.iter().find(|t| t.native.as_ref().is_some_and(|n| n.session == saved.session))
        {
            let id = tab.id;
            self.show_tab(id);
            return Ok(id);
        }
        if !self.source.is_demo() && !folder.is_dir() {
            return Err(format!("{} is not an available folder.", folder.display()));
        }
        let native = match saved {
            Some(saved) => saved,
            None => {
                let (endpoint, model) =
                    default_model(self).ok_or("No endpoint of Settings › Native agent has a model read.")?;
                NativeTab { session: crate::opencode_chat::new_session_id(), endpoint, model }
            }
        };
        let endpoint = self
            .config
            .native_agent
            .endpoints
            .iter()
            .find(|e| e.name == native.endpoint)
            .cloned()
            .ok_or_else(|| format!("The endpoint {} is no longer in Settings › Native agent.", native.endpoint))?;
        let key = key_of(&self.source, &endpoint)?;
        let mut config = agent_config(&endpoint, key, &native.model);
        config.cwd = folder.to_path_buf();
        let wake = self.opencode_chat_wake();
        let session_wake: claude_switch_agent::Wake = wake.clone();
        let session = match &self.source {
            crate::source::Source::Real(roots) => {
                let file = claude_switch_core::config::native_history(roots, folder, &native.session);
                claude_switch_agent::Session::open_file(native.session.clone(), config.clone(), &file, session_wake)
            }
            crate::source::Source::Demo => claude_switch_agent::Session::open(
                native.session.clone(),
                config.clone(),
                Default::default(),
                session_wake,
            ),
        }
        .map_err(|e| e.to_string())?;
        let model = ModelRef { provider: endpoint.name.clone(), id: native.model.clone(), variant: None };
        let port = crate::native_chat::NativePort::new(session, model, config.context_window, wake.clone());
        let attach =
            Attach { folder: folder.to_path_buf(), planned_session: Some(native.session.clone()), ..Attach::default() };
        let mut pane =
            crate::view::opencode::OpenCodePane::with_attach(Box::new(port), attach, draft.unwrap_or_default());
        pane.set_picture_wake(wake);
        pane.set_native();
        let mut pane: Box<dyn ChatPane> = Box::new(pane);
        if self.window_focused {
            pane.focus(Instant::now(), true);
        }
        Ok(self.show_native_tab(folder.to_path_buf(), pane, native))
    }

    fn show_native_tab(&mut self, folder: PathBuf, pane: Box<dyn ChatPane>, native: NativeTab) -> u64 {
        let label = crate::opencode_tab::label(&folder);
        let color = self.pal().muted;
        let before = self.tabs.active;
        let new = NewTab { label, color, session: None, account: None };
        let id = self.tabs.open(new, Term::empty(self.grid));
        let tab = self.tabs.get_mut(id).unwrap();
        tab.folder = Some(folder);
        tab.opencode_chat = Some(pane);
        tab.native = Some(native);
        self.report_switch(before);
        self.see_shown();
        id
    }
}

#[cfg(test)]
mod tests;
