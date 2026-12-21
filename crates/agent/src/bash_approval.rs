//! The exact command and restrictions decided before a Bash call runs.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::rules::Rules;
use crate::sandbox::Sandbox;
use crate::tools::bash;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Scope {
    command: String,
    cwd: PathBuf,
    sandbox: Option<Sandbox>,
    was_auto: bool,
    asked_with_network: bool,
}

impl Scope {
    pub fn new(cwd: &Path, rules: &Rules, input: &Value) -> Result<Self, String> {
        let command = input["command"].as_str().ok_or("command is required.")?.to_owned();
        let cwd = cwd.canonicalize().map_err(|_| "The working folder is unavailable.")?;
        let sandbox = (rules.auto && !bash::outside(input)).then(|| Sandbox::for_folder(&cwd, rules.auto_network));
        Ok(Self { command, cwd, sandbox, was_auto: rules.auto, asked_with_network: rules.auto_network })
    }

    pub fn tighten(mut self, rules: &Rules) -> Self {
        let network_tightened = self.asked_with_network && !rules.auto_network;
        if self.sandbox.is_some() || (rules.auto && !self.was_auto) || network_tightened {
            self.sandbox = Some(Sandbox::for_folder(&self.cwd, self.asked_with_network && rules.auto_network));
        }
        self.was_auto = rules.auto;
        self.asked_with_network &= rules.auto_network;
        self
    }

    pub fn label(&self) -> &'static str {
        match &self.sandbox {
            Some(s) if s.network => "Runs in the sandbox with network access.",
            Some(_) => "Runs in the sandbox with network access off.",
            None => "Runs outside the sandbox with network access.",
        }
    }

    pub fn execution(self, cwd: &Path, input: &Value) -> Result<(PathBuf, Option<Sandbox>), String> {
        if input["command"].as_str() != Some(&self.command) || cwd.canonicalize().ok().as_ref() != Some(&self.cwd) {
            return Err("The command or working folder changed after approval.".into());
        }
        if self.sandbox.is_some() {
            crate::sandbox::available()
                .map_err(|why| format!("This command was approved for the sandbox only: {why}"))?;
        }
        Ok((self.cwd, self.sandbox))
    }

    pub fn key(&self) -> (PathBuf, String) {
        (self.cwd.clone(), self.command.clone())
    }

    pub fn is_outside_in_auto(&self) -> bool {
        self.was_auto && self.sandbox.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_can_tighten_but_never_expand() {
        let input = serde_json::json!({"command": "echo sample"});
        let mut wide = Rules::default();
        wide.auto_network = true;
        let mut narrow = wide.clone();
        narrow.auto = true;
        narrow.auto_network = false;
        let approved = Scope::new(Path::new("."), &wide, &input).unwrap().tighten(&narrow);
        assert!(approved.sandbox.as_ref().is_some_and(|s| !s.network));
        assert!(approved.tighten(&wide).sandbox.is_some_and(|s| !s.network));
    }

    #[test]
    fn switching_network_off_tightens_an_outside_sandbox_card() {
        let input = serde_json::json!({"command": "echo sample", "outside_sandbox": true});
        let mut wide = Rules::default();
        wide.auto = true;
        wide.auto_network = true;
        let mut narrow = wide.clone();
        narrow.auto_network = false;
        let pending = Scope::new(Path::new("."), &wide, &input).unwrap();
        assert!(pending.sandbox.is_none());
        let updated = pending.tighten(&narrow).tighten(&wide);
        assert_eq!(updated.label(), "Runs in the sandbox with network access off.");
    }

    #[test]
    fn duplicate_refusal_is_offered_once_per_turn_and_cleared_on_new_turn() {
        let dir = tempfile::tempdir().unwrap();
        let mut rules = Rules::default();
        rules.auto = true;
        let outside = serde_json::json!({"command": "git commit -m hi", "outside_sandbox": true});
        let scope = Scope::new(dir.path(), &rules, &outside).unwrap();
        assert!(scope.is_outside_in_auto());

        let mut approvals = Approvals::default();
        assert!(!approvals.record_refusal(dir.path(), "git commit -m hi"));
        assert!(approvals.record_refusal(dir.path(), "git commit -m hi"));
        approvals.declined_outside.insert(scope.key());
        assert!(approvals.declined_outside.contains(&scope.key()));

        approvals.clear_turn_refusals();
        assert!(!approvals.declined_outside.contains(&scope.key()));
        assert!(!approvals.record_refusal(dir.path(), "git commit -m hi"));
    }
}

#[derive(Default)]
pub(crate) struct Approvals {
    pub waiting: HashMap<String, Scope>,
    pub ready: HashMap<String, Ready>,
    pub remembered: Vec<Scope>,
    /// Commands the user already declined to run outside the sandbox in the current turn.
    pub declined_outside: HashSet<(PathBuf, String)>,
    /// Sandboxed commands whose refusal was already reported in the current turn.
    pub seen_refusals: HashSet<(PathBuf, String)>,
}

pub(crate) enum Ready {
    ByRule(Scope),
    ByAnswer(Scope),
}

impl Approvals {
    pub fn tighten(&mut self, rules: &Rules) {
        for scope in self.waiting.values_mut() {
            *scope = scope.clone().tighten(rules);
        }
        for ready in self.ready.values_mut() {
            if let Ready::ByRule(scope) = ready {
                *scope = scope.clone().tighten(rules);
            }
        }
    }

    /// Clears per-turn duplicate refusal tracking when a new user turn begins.
    pub fn clear_turn_refusals(&mut self) {
        self.declined_outside.clear();
        self.seen_refusals.clear();
    }

    /// Records a sandbox refusal for `(cwd, command)` and returns `true` if it was already seen.
    pub fn record_refusal(&mut self, cwd: &Path, command: &str) -> bool {
        let key = (cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf()), command.to_owned());
        !self.seen_refusals.insert(key)
    }
}
