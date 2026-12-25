use super::*;

impl Compact {
    pub(super) fn reset_agents(&mut self) {
        self.agents.clear();
        self.agents_loaded = false;
        self.agent = usize::from(self.preset_agent().is_some());
        self.agent_focus = self.agent;
        // Preselected until the account's list is read; kept only if that list has it.
        if let Some(name) = &self.session_agent {
            self.agents
                .push(agents::Agent { name: name.clone(), description: "The session's agent; checking…".into() });
        } else if let Some(name) = &self.default_agent {
            self.agents.push(agents::Agent { name: name.clone(), description: "From Settings; checking…".into() });
        }
    }

    /// What a new tab starts as unless the user picks another: the session's own agent, else the
    /// Settings default.
    fn preset_agent(&self) -> Option<&str> {
        self.session_agent.as_deref().or(self.default_agent.as_deref())
    }

    /// The line under the choices about the agent: kept, dropped, or not kept where it cannot be.
    pub(super) fn agent_note(&self) -> String {
        const CLI_ONLY: &str = "Agent choice (Alt+A) is CLI-only. There is no supported Desktop launch option.";
        let Some(own) = self.session_agent.as_deref() else { return CLI_ONLY.into() };
        if self.in_place {
            return format!("Continues in this tab, which keeps its process and the agent “{own}”.");
        }
        let account = self.accounts.get(self.account).map_or("this account", |a| a.1.as_str());
        let opencode = "In OpenCode starts without it (OpenCode does not run Claude Code agents).";
        match self.agent_name() {
            Some(name) if name == own => format!("Keeps the session's agent “{own}”. {opencode}"),
            _ if self.agents_loaded && !self.agents.iter().any(|a| a.name == own) => format!(
                "The session ran as “{own}”, which was not found for {account} in its folder, so the new chat starts as {}. {opencode}",
                self.agent_label()
            ),
            _ => format!("The session ran as “{own}”; the new chat starts as {} as chosen.", self.agent_label()),
        }
    }

    pub(super) fn apply_agents(&mut self, agents: Vec<agents::Agent>) {
        let name_at = |i: usize| self.agents.get(i.checked_sub(1)?).map(|a| a.name.clone());
        let (chosen, focus) = (name_at(self.agent), name_at(self.agent_focus));
        self.agents = agents;
        let account = self.accounts.get(self.account).map_or("this account", |a| a.1.as_str());
        if let Some(own) = &self.session_agent
            && chosen.as_deref() == Some(own.as_str())
            && let Err(notice) = agents::checked_session_agent(own, &self.agents, account)
        {
            self.message = Some((notice, false));
        } else if let Some(default) = &self.default_agent
            && self.session_agent.is_none()
            && chosen.as_deref() == Some(default.as_str())
            && let Err(notice) = agents::checked_default(default, &self.agents, account)
        {
            self.message = Some((notice, false));
        }
        let index = |name: Option<String>| {
            name.and_then(|name| self.agents.iter().position(|agent| agent.name == name)).map_or(0, |i| i + 1)
        };
        self.agent = index(chosen);
        self.agent_focus = index(focus);
        self.agents_loaded = true;
        if self.choice == Some(Choice::Agent) {
            self.scroll = self.agent_focus.min(self.count().saturating_sub(PAGE));
        }
    }

    /// Reads the account's list now if it is not read yet, so a launch never passes an
    /// unchecked Settings default. The notice, if the default was dropped.
    pub(super) fn check_agents_now(&mut self, st: &AppState) -> Option<String> {
        if self.agents_loaded || self.agent_name().is_none() {
            return None;
        }
        let (slug, _) = self.accounts.get(self.account)?.clone();
        let found = match &st.source {
            Source::Real(roots) => {
                let target = claude_switch_core::account(&st.config, &slug).ok()?;
                agents::discover(roots, target, &self.session.cwd, || false)
            }
            Source::Demo => demo_agents(&slug),
        };
        let before = self.message.clone();
        self.apply_agents(found);
        self.message.clone().filter(|m| Some(m) != before.as_ref()).map(|(text, _)| text)
    }

    pub(super) fn agent_name(&self) -> Option<&str> {
        self.agent.checked_sub(1).and_then(|i| self.agents.get(i)).map(|a| a.name.as_str())
    }

    pub(super) fn agent_label(&self) -> &str {
        self.agent_name().unwrap_or(agents::DEFAULT)
    }

    pub(super) fn count(&self) -> usize {
        match self.choice {
            Some(Choice::Model) => self.models.len(),
            Some(Choice::Account) => self.accounts.len(),
            Some(Choice::Agent) => 1 + self.agents.len(),
            Some(Choice::NativeTarget) => self.native_targets.len(),
            None => self.history.len(),
        }
    }

    pub(super) fn pick(&mut self, choice: Choice, st: &AppState) {
        if self.choice == Some(choice) {
            self.choice = None;
            return;
        }
        self.choice = Some(choice);
        if choice == Choice::Account {
            self.refresh_paid(st);
        }
        if choice == Choice::Agent {
            self.agent_focus = self.agent;
            self.load_agents(st);
        }
        if choice == Choice::NativeTarget {
            self.native_target_focus = 0;
            if !self.session.is_native() {
                self.delete_original = false;
            }
        }
        self.scroll = match choice {
            Choice::Model => self.model,
            Choice::Account if self.account < self.accounts.len() => self.account,
            Choice::Account => 0,
            Choice::Agent => self.agent,
            Choice::NativeTarget => 0,
        }
        .min(self.count().saturating_sub(PAGE));
    }

    fn load_agents(&mut self, st: &AppState) {
        if self.agents_loaded || self.job.is_some() {
            return;
        }
        let Some((slug, _)) = self.accounts.get(self.account) else { return };
        let Source::Real(roots) = &st.source else {
            let found = demo_agents(slug);
            self.apply_agents(found);
            return;
        };
        let Ok(target) = claude_switch_core::account(&st.config, slug).cloned() else { return };
        let roots = roots.clone();
        let cwd = self.session.cwd.clone();
        self.job = Job::start(st.wake_fn(), move |cancel, _| {
            let agents = agents::discover(&roots, &target, &cwd, || cancel.cancelled());
            if cancel.cancelled() {
                return Err("Agent discovery canceled.".into());
            }
            Ok(Update::Agents(target.slug, agents))
        })
        .map_err(|_| self.error("Could not start the agent reader.".into()))
        .ok();
    }

    /// No account: the user picks one before anything runs on it.
    pub(crate) fn choose_no_account(&mut self, st: &AppState) {
        self.set_account(st, self.accounts.len());
    }

    fn set_account(&mut self, st: &AppState, i: usize) {
        self.account = i;
        self.reset_agents();
        self.check_in_place(st);
        self.refresh_note(st);
        if !self.compact_in_place && self.data.is_none() && self.phase == Phase::Setup && !st.source.is_demo() {
            self.load(st, false);
        }
    }

    pub(super) fn choose(&mut self, st: &mut AppState, i: usize) -> bool {
        match self.choice.take() {
            Some(Choice::Model) if i < self.models.len() => {
                self.model = i;
                let model = self.models[i].clone();
                self.refresh_note(st);
                self.claude_chosen = model == super::CLAUDE_ENTRY;
                if self.claude_chosen {
                    // Claude for this handover; the saved OpenCode model stays for the next.
                    return true;
                }
                // A model chosen or changed is tested before automatic handovers rely on it.
                if st.config.helpers.handover && st.config.compact.model != model {
                    st.opencode_model_chosen(&model);
                }
                if let Source::Real(roots) = &st.source {
                    match claude_switch_core::config::update_compact(roots, |prefs| {
                        prefs.model = model;
                        Ok(())
                    }) {
                        Ok(prefs) => st.config.compact = prefs,
                        Err(e) => self.error(format!("Could not remember the model: {e}")),
                    }
                } else {
                    st.config.compact.model = model;
                }
            }
            Some(Choice::Account) if i < self.accounts.len() && self.account != i => {
                self.set_account(st, i);
            }
            Some(Choice::Agent) if i <= self.agents.len() => self.agent = i,
            Some(Choice::NativeTarget) if i < self.native_targets.len() => {
                let target = self.native_targets[i].clone();
                match self.open_in_native(st, Some(target)) {
                    Ok(()) => {
                        self.acted = true;
                        self.opened(st);
                        return false;
                    }
                    Err(e) => self.error(e),
                }
            }
            _ => {}
        }
        true
    }

    pub(super) fn native_target_key(&mut self, key: &KeyName) -> Option<u32> {
        let count = self.count();
        if count == 0 {
            return None;
        }
        let last = count - 1;
        self.native_target_focus = match key {
            KeyName::Home => 0,
            KeyName::End => last,
            KeyName::Up => self.native_target_focus.saturating_sub(1),
            KeyName::Down => (self.native_target_focus + 1).min(last),
            KeyName::PageUp => self.native_target_focus.saturating_sub(PAGE),
            KeyName::PageDown => (self.native_target_focus + PAGE).min(last),
            KeyName::Enter | KeyName::Space => return Some(OPTION + self.native_target_focus as u32),
            _ => return None,
        };
        self.scroll =
            self.scroll.min(self.native_target_focus).max((self.native_target_focus + 1).saturating_sub(PAGE));
        None
    }

    pub(super) fn agent_key(&mut self, key: &KeyName) -> Option<u32> {
        let last = self.count() - 1;
        self.agent_focus = match key {
            KeyName::Home => 0,
            KeyName::End => last,
            KeyName::Up => self.agent_focus.saturating_sub(1),
            KeyName::Down => (self.agent_focus + 1).min(last),
            KeyName::PageUp => self.agent_focus.saturating_sub(PAGE),
            KeyName::PageDown => (self.agent_focus + PAGE).min(last),
            KeyName::Enter | KeyName::Space => return Some(OPTION + self.agent_focus as u32),
            _ => return None,
        };
        self.scroll = self.scroll.min(self.agent_focus).max((self.agent_focus + 1).saturating_sub(PAGE));
        None
    }
}

pub(crate) fn demo_agents(slug: &str) -> Vec<agents::Agent> {
    vec![agents::Agent {
        name: format!("{slug}-reviewer"),
        description: "Synthetic demo agent that reviews changes.".into(),
    }]
}
