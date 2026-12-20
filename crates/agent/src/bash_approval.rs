//! The exact command and restrictions decided before a Bash call runs.

use std::collections::HashMap;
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
}

#[derive(Default)]
pub(crate) struct Approvals {
    pub waiting: HashMap<String, Scope>,
    pub ready: HashMap<String, Ready>,
    pub remembered: Vec<Scope>,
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
}
