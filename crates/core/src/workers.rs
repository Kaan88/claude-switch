//! The workers in claude-workers' `workers.json`, read for the Workers page and the Agents panel:
//! what runs each one, whose bill it is, its model and the effort its jobs run at. Read only;
//! Switch never writes that file (`node workers.mjs` and the claude-workers app do).

pub mod advice;

use serde_json::Value;

/// What runs a worker's jobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Runs {
    /// Claude Code itself, on a Claude account (the Claude plan).
    Claude,
    /// OpenAI's Codex CLI, on its own sign-in.
    Codex,
    /// An OpenCode agent, on the provider key OpenCode holds for its model.
    OpenCode,
    /// Antigravity CLI (`agy`).
    Antigravity,
    Other(String),
}

/// One worker of `workers.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worker {
    pub name: String,
    pub runs: Runs,
    pub model: Option<String>,
    pub agent: Option<String>,
    /// The effort its entry names: its jobs' default when a call names none.
    pub effort: Option<String>,
    pub read_only: bool,
    /// A Codex worker with `"network": true`: network and GitHub sign-in in every job.
    pub network: bool,
    pub is_default: bool,
}

/// The effort each engine uses when neither the call nor the worker names one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Defaults {
    /// `effortLevel` in Claude Code's settings.json (Switch keeps it the same on every account).
    pub claude: Option<String>,
    /// `model_reasoning_effort` in Codex's config.toml.
    pub codex: Option<String>,
}

fn text(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(80).collect())
}

/// The enabled workers of a `workers.json`, in the file's order.
pub fn list(file: &Value) -> Vec<Worker> {
    let default = file["default"].as_str();
    file["workers"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, w)| w["disabled"] != true && w.is_object())
        .map(|(name, w)| Worker {
            name: name.chars().take(80).collect(),
            runs: match w["runs"].as_str().unwrap_or("opencode") {
                "claude" => Runs::Claude,
                "codex" => Runs::Codex,
                "opencode" => Runs::OpenCode,
                "antigravity" | "agy" => Runs::Antigravity,
                other => Runs::Other(other.chars().take(40).collect()),
            },
            model: text(w, "model"),
            agent: text(w, "agent"),
            effort: text(w, "effort"),
            read_only: w["readOnly"] == true,
            network: w["network"] == true,
            is_default: default == Some(name.as_str()),
        })
        .collect()
}

/// The worker a call names, or the default one when it names none.
pub fn find<'a>(workers: &'a [Worker], name: Option<&str>) -> Option<&'a Worker> {
    match name {
        Some(n) => workers.iter().find(|w| w.name == n),
        None => workers.iter().find(|w| w.is_default),
    }
}

/// `effortLevel` of a Claude Code settings.json.
pub fn claude_default(settings: &Value) -> Option<String> {
    text(settings, "effortLevel")
}

/// `model_reasoning_effort` of a Codex config.toml (its top-level line only).
pub fn codex_default(toml: &str) -> Option<String> {
    for line in toml.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            break;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "model_reasoning_effort"
        {
            let value = value.split('#').next().unwrap_or("").trim().trim_matches(['"', '\'']);
            return (!value.is_empty() && value.len() <= 16).then(|| value.to_owned());
        }
    }
    None
}

impl Worker {
    /// What runs it, in plain words.
    pub fn engine(&self) -> String {
        let model = self.model.as_deref();
        match &self.runs {
            Runs::Claude => format!("Claude Code, {}", model.unwrap_or("its default model")),
            Runs::Codex => format!("Codex CLI, {}", model.unwrap_or("Codex's default model")),
            Runs::OpenCode => {
                let agent = self.agent.as_deref().unwrap_or("its default agent");
                match model {
                    Some(m) => format!("OpenCode agent {agent}, {m}"),
                    None => format!("OpenCode agent {agent}"),
                }
            }
            Runs::Antigravity => format!("Antigravity CLI, {}", model.unwrap_or("its default model")),
            Runs::Other(kind) => format!("\"{kind}\" (not known to Switch)"),
        }
    }

    /// Whose bill its jobs go on. `claude_account` says which Claude account Claude workers use.
    pub fn bills(&self, claude_account: &str) -> String {
        match &self.runs {
            Runs::Claude => format!("Claude plan: {claude_account}"),
            Runs::Codex => "Codex's own sign-in (ChatGPT plan or OpenAI key), not the Claude plan".into(),
            Runs::OpenCode => "The provider key OpenCode has for its model, not the Claude plan".into(),
            Runs::Antigravity => "Antigravity's own sign-in, not the Claude plan".into(),
            Runs::Other(_) => "Unknown".into(),
        }
    }

    /// The effort its jobs run at when the call names none, and where that comes from.
    pub fn effort_shown(&self, d: &Defaults) -> String {
        if let Some(e) = &self.effort {
            return e.clone();
        }
        match &self.runs {
            Runs::Claude => match &d.claude {
                Some(e) => format!("{e} (Claude Code's setting)"),
                None => "Claude Code's default".into(),
            },
            Runs::Codex => match &d.codex {
                Some(e) => format!("{e} (Codex's setting)"),
                None => "Codex's default".into(),
            },
            Runs::OpenCode => "its agent's default".into(),
            Runs::Antigravity => {
                let model = self.model.as_deref().or(Some(self.name.as_str()));
                format!("{} (default)", antigravity_default_effort(model))
            }
            Runs::Other(_) => "default".into(),
        }
    }

    /// What a job of this worker can reach beyond its folder, when that is more than it seems.
    pub fn warning(&self) -> Option<&'static str> {
        (self.runs == Runs::Codex && self.network)
            .then_some("Network on: can push and post with your GitHub sign-in even in read-only jobs.")
    }
}

/// Known CLI default effort levels for Antigravity models (from agy 1.5.30 logs).
/// First matching model substring (ASCII case-insensitive) wins; `""` is the fallback for
/// other Antigravity models.
const ANTIGRAVITY_DEFAULTS: &[(&str, &str)] = &[("neon", "high"), ("", "medium")];

/// The CLI default effort for an Antigravity model (`"high"` for Neon, `"medium"` for others).
pub fn antigravity_default_effort(model: Option<&str>) -> &'static str {
    let lower = model.unwrap_or("").to_ascii_lowercase();
    for &(pattern, effort) in ANTIGRAVITY_DEFAULTS {
        if pattern.is_empty() || lower.contains(pattern) {
            return effort;
        }
    }
    "medium"
}

fn is_antigravity_job(worker_name: Option<&str>, model: Option<&str>) -> bool {
    let matches_prefix = |s: &str| {
        let lower = s.to_ascii_lowercase();
        lower == "agy"
            || lower == "antigravity"
            || lower.starts_with("agy-")
            || lower.starts_with("agy_")
            || lower.starts_with("agy/")
            || lower.starts_with("antigravity-")
            || lower.starts_with("antigravity_")
            || lower.starts_with("antigravity/")
    };
    model.is_some_and(matches_prefix) || worker_name.is_some_and(matches_prefix)
}

/// The effort a worker job ran at: the call's own, else the worker's, else the engine's default
/// by name. `None` when the worker is not known (no row to read it from).
pub fn job_effort(call: Option<&str>, worker: Option<&Worker>, d: &Defaults) -> Option<String> {
    if let Some(e) = call.filter(|e| !e.is_empty()) {
        return Some(e.to_owned());
    }
    worker.map(|w| w.effort_shown(d))
}

/// The effort shown for a job in the Workers tab:
/// 1. The state file's own `effort` field when present: `"<effort> (default)"` when
///    `effort_default` is true (the bridge resolved it from the runner's default), else
///    `"<effort>"` as is.
/// 2. The worker's `effort` from `workers.json` when set.
/// 3. The runner's known CLI default where known (marked as a default, e.g. `"high (default)"` for
///    Antigravity Neon, `"medium (default)"` for other Antigravity models).
/// 4. `"default"` otherwise. Never `"unknown"`.
pub fn bridge_job_effort(
    effort: Option<&str>,
    effort_default: bool,
    worker_name: Option<&str>,
    model: Option<&str>,
    workers: &[Worker],
) -> String {
    if let Some(e) = effort.map(str::trim).filter(|e| !e.is_empty()) {
        return if effort_default { format!("{e} (default)") } else { e.to_owned() };
    }
    let worker = worker_name.and_then(|name| workers.iter().find(|w| w.name == name));
    if let Some(e) = worker.and_then(|w| w.effort.as_deref()).filter(|e| !e.is_empty()) {
        return e.to_owned();
    }
    let is_agy = worker.is_some_and(|w| w.runs == Runs::Antigravity)
        || (worker.is_none() && is_antigravity_job(worker_name, model));
    if is_agy {
        let model_hint = model.or_else(|| worker.and_then(|w| w.model.as_deref())).or(worker_name);
        return format!("{} (default)", antigravity_default_effort(model_hint));
    }
    "default".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        json!({"default": "deepseek-flash", "workers": {
            "cc-fable": {"runs": "claude", "model": "fable"},
            "cc-reviewer": {"runs": "claude", "model": "opus", "effort": "high", "readOnly": true},
            "cc-off": {"runs": "claude", "model": "haiku", "disabled": true},
            "deepseek-flash": {"runs": "opencode", "agent": "deepseek-flash-worker"},
            "gpt-astra": {"runs": "codex", "model": "gpt-6.2-astra", "network": true},
            "gpt-quiet": {"runs": "codex", "effort": "low"}
        }})
    }

    #[test]
    fn lists_enabled_workers_in_order_with_engine_and_bill() {
        let w = list(&sample());
        let names: Vec<_> = w.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["cc-fable", "cc-reviewer", "deepseek-flash", "gpt-astra", "gpt-quiet"]);
        assert_eq!(w[0].engine(), "Claude Code, fable");
        assert_eq!(w[0].bills("The next account"), "Claude plan: The next account");
        assert_eq!(w[2].engine(), "OpenCode agent deepseek-flash-worker");
        assert!(w[2].is_default && !w[0].is_default);
        assert!(w[2].bills("x").contains("not the Claude plan"));
        assert_eq!(w[4].engine(), "Codex CLI, Codex's default model");
        assert!(w[1].read_only);
        assert!(list(&json!({})).is_empty() && list(&json!({"workers": []})).is_empty());
    }

    #[test]
    fn a_claude_worker_without_effort_shows_the_default_it_runs_at() {
        let w = list(&sample());
        let none = Defaults::default();
        assert_eq!(w[0].effort_shown(&none), "Claude Code's default");
        let set = Defaults { claude: Some("xhigh".into()), codex: Some("medium".into()) };
        assert_eq!(w[0].effort_shown(&set), "xhigh (Claude Code's setting)");
        assert_eq!(w[1].effort_shown(&set), "high", "the worker's own effort wins");
        assert_eq!(w[3].effort_shown(&set), "medium (Codex's setting)");
        assert_eq!(w[4].effort_shown(&set), "low");
        assert_eq!(w[2].effort_shown(&set), "its agent's default");
    }

    #[test]
    fn a_job_shows_the_calls_effort_else_the_workers() {
        let w = list(&sample());
        let d = Defaults::default();
        assert_eq!(job_effort(Some("max"), find(&w, Some("cc-reviewer")), &d).as_deref(), Some("max"));
        assert_eq!(job_effort(None, find(&w, Some("cc-reviewer")), &d).as_deref(), Some("high"));
        assert_eq!(job_effort(None, find(&w, Some("cc-fable")), &d).as_deref(), Some("Claude Code's default"));
        assert_eq!(job_effort(Some(""), find(&w, None), &d).as_deref(), Some("its agent's default"));
        assert_eq!(job_effort(None, find(&w, Some("gone")), &d), None);
    }

    #[test]
    fn only_network_codex_workers_carry_the_warning() {
        let w = list(&sample());
        assert!(w[3].warning().unwrap().contains("even in read-only jobs"));
        assert!(w.iter().filter(|w| w.warning().is_some()).count() == 1);
    }

    #[test]
    fn reads_the_engines_own_default_effort() {
        assert_eq!(claude_default(&json!({"effortLevel": "high"})).as_deref(), Some("high"));
        assert_eq!(claude_default(&json!({})), None);
        let toml = "model = \"gpt-6\"\nmodel_reasoning_effort = \"xhigh\" # mine\n[profiles.x]\nmodel_reasoning_effort = \"low\"\n";
        assert_eq!(codex_default(toml).as_deref(), Some("xhigh"));
        assert_eq!(codex_default("[p]\nmodel_reasoning_effort = \"low\"\n"), None);
    }

    #[test]
    fn antigravity_and_unknown_runners_never_show_unknown_for_effort() {
        let file = json!({"workers": {
            "agy-neon-edit": {"runs": "antigravity", "model": "gemini-4-neon"},
            "agy-flash": {"runs": "agy", "model": "gemini-4-flash"},
            "agy-explicit": {"runs": "antigravity", "model": "gemini-4-neon", "effort": "low"},
            "agy-name-only": {"runs": "antigravity"},
            "future-cli": {"runs": "some-future-runner"}
        }});
        let w = list(&file);
        let d = Defaults::default();
        assert_eq!(w[0].runs, Runs::Antigravity);
        assert_eq!(w[0].effort_shown(&d), "high (default)");
        assert_eq!(w[1].runs, Runs::Antigravity);
        assert_eq!(w[1].effort_shown(&d), "medium (default)");
        assert_eq!(w[2].effort_shown(&d), "low");
        assert_eq!(w[3].effort_shown(&d), "medium (default)");
        assert_eq!(w[4].effort_shown(&d), "default");
        assert!(w.iter().all(|w| w.effort_shown(&d) != "unknown"));
    }

    #[test]
    fn bridge_job_effort_covers_explicit_runner_defaults_workers_json_and_fallback() {
        let file = json!({"workers": {
            "agy-neon-edit": {"runs": "antigravity", "model": "gemini-4-neon"},
            "agy-flash": {"runs": "agy", "model": "gemini-4-flash"},
            "agy-low": {"runs": "antigravity", "model": "gemini-4-neon", "effort": "low"},
            "cc-fable": {"runs": "claude", "model": "fable"},
            "cc-reviewer": {"runs": "claude", "model": "opus", "effort": "high"},
            "gpt-astra": {"runs": "codex", "model": "gpt-6.2-astra"},
            "gpt-quiet": {"runs": "codex", "effort": "low"},
            "oc-flash": {"runs": "opencode", "agent": "deepseek-flash"},
            "oc-max": {"runs": "opencode", "agent": "deepseek-pro", "effort": "max"}
        }});
        let w = list(&file);
        // 1. State file has an effort: marked "(default)" when effortDefault is true, as-is otherwise.
        assert_eq!(bridge_job_effort(Some("xhigh"), false, Some("agy-neon-edit"), Some("gemini-4-neon"), &w), "xhigh");
        assert_eq!(bridge_job_effort(Some("low"), false, Some("cc-reviewer"), None, &w), "low");
        assert_eq!(
            bridge_job_effort(Some("high"), true, Some("agy-neon-edit"), Some("gemini-4-neon"), &w),
            "high (default)"
        );
        assert_eq!(
            bridge_job_effort(Some("medium"), true, Some("gpt-astra"), Some("gpt-6.2-astra"), &w),
            "medium (default)"
        );
        // 2. Missing state effort: Antigravity Neon -> "high (default)", other Antigravity -> "medium (default)".
        assert_eq!(bridge_job_effort(None, false, Some("agy-neon-edit"), Some("gemini-4-neon"), &w), "high (default)");
        assert_eq!(bridge_job_effort(None, false, Some("agy-neon-edit"), None, &w), "high (default)");
        assert_eq!(bridge_job_effort(None, false, Some("agy-flash"), Some("gemini-4-flash"), &w), "medium (default)");
        assert_eq!(bridge_job_effort(None, false, Some("agy-low"), Some("gemini-4-neon"), &w), "low");
        // Antigravity job whose worker is not in workers.json (older/renamed worker).
        assert_eq!(
            bridge_job_effort(None, false, Some("agy-neon-old"), Some("antigravity/neon"), &w),
            "high (default)"
        );
        assert_eq!(bridge_job_effort(None, false, Some("agy-neon-old"), None, &w), "high (default)");
        assert_eq!(bridge_job_effort(None, false, Some("agy-other"), Some("gemini-4-flash"), &w), "medium (default)");
        // 3. Codex, Claude Code, OpenCode: use worker's effort from workers.json if set, else "default".
        assert_eq!(bridge_job_effort(None, false, Some("cc-reviewer"), Some("claude-code/opus"), &w), "high");
        assert_eq!(bridge_job_effort(None, false, Some("cc-fable"), Some("claude-code/fable"), &w), "default");
        assert_eq!(bridge_job_effort(None, false, Some("gpt-quiet"), Some("gpt-6"), &w), "low");
        assert_eq!(bridge_job_effort(None, false, Some("gpt-astra"), Some("gpt-6.2-astra"), &w), "default");
        assert_eq!(bridge_job_effort(None, false, Some("oc-max"), Some("deepseek/pro"), &w), "max");
        assert_eq!(bridge_job_effort(None, false, Some("oc-flash"), Some("deepseek/flash"), &w), "default");
        // 4. Unknown worker or empty fields -> "default", never "unknown".
        assert_eq!(bridge_job_effort(None, false, Some("gone"), Some("other/model"), &w), "default");
        assert_eq!(bridge_job_effort(Some(""), false, None, None, &w), "default");
        assert_eq!(bridge_job_effort(None, true, Some("cc-fable"), Some("claude-code/fable"), &w), "default");
    }
}
