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
}

impl Scope {
    pub fn new(cwd: &Path, rules: &Rules, input: &Value) -> Result<Self, String> {
        let command = input["command"].as_str().ok_or("command is required.")?.to_owned();
        let cwd = cwd.canonicalize().map_err(|_| "The working folder is unavailable.")?;
        let sandbox = (rules.auto && !bash::outside(input)).then(|| Sandbox::for_folder(&cwd, rules.auto_network));
        Ok(Self { command, cwd, sandbox })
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

#[derive(Default)]
pub(crate) struct Approvals {
    pub waiting: HashMap<String, Scope>,
    pub ready: HashMap<String, Scope>,
    pub remembered: Vec<Scope>,
}
