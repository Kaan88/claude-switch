//! The exact command and restrictions decided before a Bash call runs.
//!
//! **Commit point:** permission for a Bash call becomes final only inside
//! [`crate::tools::Context::bash_execution`] immediately before process launch
//! (covering foreground, background, queued, batched, and subagent calls alike).
//! Every [`Scope`] carries the [`crate::rules::LiveRules::revision`] observed when
//! it was authorized or answered; if settings changed before launch in a way that
//! alters the effective decision, execution is refused and fresh approval is required.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::command_safety::Shell;
use crate::panics::{Held as _, Mutex};
use crate::path_policy::EnvView;
use crate::rules::Rules;
use crate::sandbox::Sandbox;
use crate::tools::bash;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Scope {
    command: String,
    cwd: PathBuf,
    sandbox: Option<Sandbox>,
    was_auto: bool,
    asked_with_network: bool,
    policy_revision: u64,
}

/// Whether a command is one that asks because it needs a service outside: it never runs without the
/// user's approval or a rule for it, so it may then reach the service.
fn needs_services(cwd: &Path, command: &str) -> bool {
    crate::rules::leaves_in_sandbox_mode(Shell::here(), command, cwd, &EnvView::process())
}

impl Scope {
    #[cfg(test)]
    pub fn new(cwd: &Path, rules: &Rules, input: &Value) -> Result<Self, String> {
        Self::new_at(cwd, rules, 0, input)
    }

    pub fn new_at(cwd: &Path, rules: &Rules, policy_revision: u64, input: &Value) -> Result<Self, String> {
        let command = input["command"].as_str().ok_or("command is required.")?.to_owned();
        let cwd = cwd.canonicalize().map_err(|_| "The working folder is unavailable.")?;
        let sandbox = (rules.auto && !bash::outside(input))
            .then(|| Sandbox::for_folder_with_extra(&cwd, rules.auto_network, &rules.auto_writable))
            .map(|sandbox| {
                let guarded = rules.sandbox_mode;
                let sandbox = if guarded { sandbox.with_sites(&rules.auto_extra_sites) } else { sandbox };
                sandbox.guarding(guarded).with_services(guarded && needs_services(&cwd, &command))
            });
        Ok(Self {
            command,
            cwd,
            sandbox,
            was_auto: rules.auto,
            asked_with_network: rules.auto_network,
            policy_revision,
        })
    }

    pub fn with_revision(mut self, policy_revision: u64) -> Self {
        self.policy_revision = policy_revision;
        self
    }

    pub fn tighten(mut self, rules: &Rules) -> Self {
        let network_tightened = self.asked_with_network && !rules.auto_network;
        if self.sandbox.is_some() || (rules.auto && !self.was_auto) || network_tightened {
            // Once guarded it stays so: what waits can only become tighter.
            let guarded = rules.sandbox_mode || self.sandbox.as_ref().is_some_and(|s| s.guarded);
            let network = self.asked_with_network && rules.auto_network;
            let mut sandbox = Sandbox::for_folder_with_extra(&self.cwd, network, &rules.auto_writable);
            if rules.sandbox_mode {
                sandbox = sandbox.with_sites(&rules.auto_extra_sites);
            }
            // A new writable folder needs a fresh approval even with unrestricted network access.
            if let Some(before) = &self.sandbox {
                sandbox.writable.retain(|path| before.writable.contains(path));
            }
            // No site comes on that the sandbox of this approval did not reach.
            if let Some(before) = self.sandbox.as_ref().filter(|s| !s.network) {
                sandbox.sites = match (&before.sites, sandbox.sites) {
                    (Some(had), Some(sites)) => Some(sites.into_iter().filter(|site| had.contains(site)).collect()),
                    _ => None,
                };
            }
            let services = guarded && needs_services(&self.cwd, &self.command);
            self.sandbox = Some(sandbox.guarding(guarded).with_services(services));
        }
        self.was_auto = rules.auto;
        self.asked_with_network &= rules.auto_network;
        self
    }

    pub fn label(&self) -> &'static str {
        match &self.sandbox {
            Some(s) if s.network => "Runs in the sandbox with network access.",
            Some(s) if s.sites.is_some() => "Runs in the sandbox with known package and Git sites only.",
            Some(_) => "Runs in the sandbox with network access off.",
            None => "Runs outside the sandbox with network access.",
        }
    }

    fn same_decision(&self, other: &Self) -> bool {
        self.sandbox == other.sandbox
    }

    /// Launch-time commit point: verifies the command, working folder, sandbox availability,
    /// and that no policy change since authorization altered the effective decision.
    pub fn execution_checked(
        self,
        cwd: &Path,
        input: &Value,
        current: Option<(&Rules, u64)>,
        by_rule: bool,
    ) -> Result<(PathBuf, Option<Sandbox>), String> {
        if input["command"].as_str() != Some(&self.command) || cwd.canonicalize().ok().as_ref() != Some(&self.cwd) {
            return Err("The command or working folder changed after approval.".into());
        }
        if let Some((rules, current_rev)) = current
            && current_rev != self.policy_revision
        {
            if by_rule {
                let still_allowed = rules.allows(&self.cwd, Shell::here(), bash::NAME, input);
                let fresh = Self::new_at(&self.cwd, rules, current_rev, input)?;
                if !still_allowed || !self.same_decision(&fresh) {
                    return Err(
                        "Settings changed before this command started and its effective permissions now differ; \
                         request approval again."
                            .into(),
                    );
                }
            } else {
                let tightened = self.clone().tighten(rules);
                if !self.same_decision(&tightened) {
                    return Err(
                        "Settings changed after this command was approved and its effective permissions now differ; \
                         request approval again."
                            .into(),
                    );
                }
            }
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

    /// The prefixes that "Allow for this session" covers beside the command itself, as the card
    /// names them. Looks at the disk.
    pub fn session_prefixes(&self, rules: &Rules) -> Vec<Vec<String>> {
        if !self.is_outside_in_auto() {
            return Vec::new();
        }
        rules.outside_prefixes(&self.cwd, Shell::here(), &self.command, &EnvView::process())
    }

    pub fn is_outside_in_auto(&self) -> bool {
        self.was_auto && self.sandbox.is_none()
    }

    fn matches_remembered(&self, other: &Self) -> bool {
        self.command == other.command && self.same_context(other)
    }

    fn same_context(&self, other: &Self) -> bool {
        self.cwd == other.cwd
            && self.sandbox == other.sandbox
            && self.was_auto == other.was_auto
            && self.asked_with_network == other.asked_with_network
    }
}

/// The approvals "for this session" of a chat and its subagents, shared both ways and kept over a
/// model switch. Each holds in the working folder and sandbox it was given in.
pub(crate) type SessionApprovals = Arc<Mutex<Remembered>>;

#[derive(Clone, Debug, Default)]
pub(crate) struct Remembered {
    commands: Vec<Scope>,
    /// Prefixes of commands run outside the sandbox, as their card named them.
    outside_prefixes: Vec<(Vec<String>, Scope)>,
}

impl Remembered {
    /// Looks at the disk: call it on a copy, with no lock held that the window needs.
    pub fn covers(&self, scope: &Scope, rules: &Rules) -> bool {
        if self.commands.iter().any(|r| r.matches_remembered(scope)) {
            return true;
        }
        if !scope.is_outside_in_auto() {
            return false;
        }
        let prefixes: Vec<&[String]> = self
            .outside_prefixes
            .iter()
            .filter(|(_, remembered)| remembered.same_context(scope))
            .map(|(prefix, _)| prefix.as_slice())
            .collect();
        !prefixes.is_empty()
            && rules.covers_outside(&scope.cwd, Shell::here(), &scope.command, &prefixes, &EnvView::process())
    }

    /// `prefixes`: [`Scope::session_prefixes`].
    pub fn add(&mut self, scope: Scope, prefixes: Vec<Vec<String>>) {
        for prefix in prefixes {
            if !self.outside_prefixes.iter().any(|(p, s)| *p == prefix && s.same_context(&scope)) {
                self.outside_prefixes.push((prefix, scope.clone()));
            }
        }
        if !self.commands.iter().any(|r| r.matches_remembered(&scope)) {
            self.commands.push(scope);
        }
    }

    fn prune(&mut self, still_valid: impl Fn(&Scope) -> bool) {
        self.commands.retain(&still_valid);
        self.outside_prefixes.retain(|(_, scope)| still_valid(scope));
    }
}

#[derive(Default)]
pub(crate) struct Approvals {
    pub waiting: HashMap<String, Scope>,
    pub ready: HashMap<String, Ready>,
    /// What "Allow for this session" covers: one for the chat and all its subagents.
    pub session: SessionApprovals,
    /// Commands the user already declined to run outside the sandbox in the current turn.
    pub declined_outside: HashSet<(PathBuf, String)>,
    /// Calls nobody answered in the current turn ([`unanswered_key`]): not asked about again.
    pub unanswered: HashSet<(String, String)>,
    /// Sandboxed commands whose refusal was already reported in the current turn.
    pub seen_refusals: HashSet<(PathBuf, String)>,
    /// The folder such a command could not write to, as its output named it.
    pub refused_folders: HashMap<(PathBuf, String), PathBuf>,
    /// Git commands to run outside the sandbox, by call, with the repositories in the writable
    /// folders that the user had not approved when they were looked at. While there are any, only
    /// the user's own answer lets the call run.
    pub git: HashMap<String, crate::sandbox::trust::Unknown>,
}

/// What makes a call the same as one nobody answered: a command's text, whether in or out of the
/// sandbox, else the whole input.
pub(crate) fn unanswered_key(name: &str, input: &Value) -> (String, String) {
    let what = match input["command"].as_str() {
        Some(command) if name == bash::NAME => command.to_owned(),
        _ => input.to_string(),
    };
    (name.to_owned(), what)
}

pub(crate) enum Ready {
    ByRule(Scope),
    ByAnswer(Scope),
}

impl Approvals {
    /// Updates pending UI cards and prunes remembered session approvals when settings change.
    /// Ready entries retain their original `policy_revision` so launch-time revalidation detects
    /// any effective decision change right before process start.
    pub fn on_rules_changed(&mut self, rules: &Rules, revision: u64) {
        for scope in self.waiting.values_mut() {
            *scope = scope.clone().tighten(rules).with_revision(revision);
        }
        let still_valid = |scope: &Scope| {
            let tightened = scope.clone().tighten(rules);
            tightened.same_decision(scope) && rules.auto == scope.was_auto
        };
        self.session.held().prune(still_valid);
    }

    #[cfg(test)]
    pub fn is_remembered(&self, scope: &Scope, rules: &Rules) -> bool {
        self.session.held().covers(scope, rules)
    }

    #[cfg(test)]
    pub fn remember(&mut self, scope: Scope, rules: &Rules) {
        let prefixes = scope.session_prefixes(rules);
        self.session.held().add(scope, prefixes);
    }

    /// Clears per-turn duplicate refusal tracking when a new user turn begins.
    pub fn clear_turn_refusals(&mut self) {
        self.declined_outside.clear();
        self.unanswered.clear();
        self.seen_refusals.clear();
        self.refused_folders.clear();
    }

    pub fn note_refused_folder(&mut self, cwd: &Path, command: &str, folder: &str) {
        let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
        self.refused_folders.insert((cwd, command.to_owned()), folder.into());
    }

    /// Records a sandbox refusal for `(cwd, command)` and returns `true` if it was already seen.
    pub fn record_refusal(&mut self, cwd: &Path, command: &str) -> bool {
        let key = (cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf()), command.to_owned());
        !self.seen_refusals.insert(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::Availability;
    use crate::sandbox::testing::SandboxOverride;
    use crate::tools::Context;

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
    fn pending_sandbox_approval_never_gains_writable_folders() {
        let input = serde_json::json!({"command": "echo sample"});
        let cache = tempfile::tempdir().unwrap();
        let added = tempfile::tempdir().unwrap();
        let cache = cache.path().canonicalize().unwrap();
        let added = added.path().canonicalize().unwrap();
        for network in [false, true] {
            let mut rules = Rules::default();
            rules.auto = true;
            rules.auto_network = network;
            rules.auto_writable = vec![cache.clone()];
            let approved = Scope::new(Path::new("."), &rules, &input).unwrap();
            assert!(approved.sandbox.as_ref().unwrap().writable.contains(&cache));
            rules.auto_writable.push(added.clone());
            let pending = approved.clone().tighten(&rules);
            assert!(approved.same_decision(&pending));
            rules.auto_writable.clear();
            let revoked = pending.tighten(&rules);
            assert!(!revoked.sandbox.as_ref().unwrap().writable.contains(&cache));
            rules.auto_writable.push(cache.clone());
            assert!(revoked.same_decision(&revoked.clone().tighten(&rules)));
        }
    }

    #[test]
    fn only_sandbox_mode_has_sites_and_an_approval_gets_no_new_ones() {
        let input = serde_json::json!({"command": "echo sample"});
        let sites = |scope: &Scope| scope.sandbox.as_ref().and_then(|s| s.sites.clone());
        let rules = |mode: bool, network: bool, extra: &[&str]| {
            let mut rules = Rules::default();
            rules.auto = true;
            rules.sandbox_mode = mode;
            rules.auto_network = network;
            rules.auto_extra_sites = extra.iter().map(|s| (*s).to_owned()).collect();
            rules
        };
        let new = |rules: &Rules| Scope::new(Path::new("."), rules, &input).unwrap();
        let listed =
            |extra: &[&str]| crate::sandbox::SITE_LIST.then(|| extra.iter().map(|s| (*s).to_owned()).collect());

        assert_eq!(sites(&new(&rules(false, false, &["a.example"]))), None, "the headless binary has no network");
        assert_eq!(sites(&new(&rules(true, true, &["a.example"]))), None, "nothing is limited");
        let approved = new(&rules(true, false, &["a.example", "b.example"]));
        assert_eq!(sites(&approved), listed(&["a.example", "b.example"]));
        let later = approved.clone().tighten(&rules(true, false, &["b.example", "c.example"]));
        assert_eq!(sites(&later), listed(&["b.example"]), "c.example was not approved");
        assert!(!approved.same_decision(&later) || !crate::sandbox::SITE_LIST);
        let off = new(&rules(false, false, &[])).tighten(&rules(true, false, &["a.example"]));
        assert_eq!(sites(&off), None, "approved without any network");
        let limited = new(&rules(true, true, &[])).tighten(&rules(true, false, &["a.example"]));
        assert_eq!(sites(&limited), listed(&["a.example"]));
        if crate::sandbox::SITE_LIST {
            assert_eq!(limited.label(), "Runs in the sandbox with known package and Git sites only.");
        }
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

    /// F05 consistency matrix: queued, batched, subagent, and background calls across
    /// settings changes between authorization and launch.
    #[test]
    fn policy_revision_matrix_revalidates_queued_batched_subagent_and_background_calls() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();

        let mut initial = Rules::default();
        initial.auto = true;
        initial.auto_network = true;
        let shared_rules = initial.clone().shared();

        let make_cx = |rules: crate::rules::SharedRules| {
            let mut cx = Context::new(dir.path().to_path_buf()).require_bash_approval();
            cx.bash_rules = Some(rules.clone());
            rules.track(cx.bash_approvals.as_ref().unwrap());
            cx
        };

        // 1. Queued ByRule call: auto_network flipped off before launch -> decision differs -> must re-ask.
        let parent = make_cx(shared_rules.clone());
        let rev1 = shared_rules.revision();
        let queued_input = serde_json::json!({"command": "echo queued"});
        let queued_scope = Scope::new_at(dir.path(), &shared_rules.read().unwrap(), rev1, &queued_input).unwrap();
        parent
            .bash_approvals
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .ready
            .insert("queued-1".into(), Ready::ByRule(queued_scope));

        // 2. Batched calls (b1 answered, b2 answered in same batch) + 3. Subagent sharing SharedRules + 4. Background call.
        let subagent = make_cx(shared_rules.clone());
        let batch_1 = serde_json::json!({"command": "echo batch-1"});
        let batch_2 = serde_json::json!({"command": "echo batch-2"});
        let sub_input = serde_json::json!({"command": "echo subagent"});
        let bg_input = serde_json::json!({"command": "echo bg", "run_in_background": true});

        {
            let rules = shared_rules.read().unwrap();
            let mut p_app = parent.bash_approvals.as_ref().unwrap().lock().unwrap();
            p_app
                .ready
                .insert("batch-1".into(), Ready::ByAnswer(Scope::new_at(dir.path(), &rules, rev1, &batch_1).unwrap()));
            p_app
                .ready
                .insert("batch-2".into(), Ready::ByAnswer(Scope::new_at(dir.path(), &rules, rev1, &batch_2).unwrap()));
            p_app
                .ready
                .insert("bg-1".into(), Ready::ByRule(Scope::new_at(dir.path(), &rules, rev1, &bg_input).unwrap()));
            subagent
                .bash_approvals
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .ready
                .insert("sub-1".into(), Ready::ByRule(Scope::new_at(dir.path(), &rules, rev1, &sub_input).unwrap()));
        }

        // First call in the batch launches BEFORE settings change -> succeeds at rev1.
        let sb1 = parent.bash_execution("batch-1", batch_1.as_object().unwrap()).unwrap().sandbox;
        assert_eq!(sb1.as_ref().map(|s| s.network), Some(true));

        // An unrelated settings change (adding a path rule) bumps revision, does NOT change Bash decision -> still allowed.
        {
            shared_rules.write().unwrap().add_path("docs/**");
        }
        let rev2 = shared_rules.revision();
        assert!(rev2 > rev1);
        let unrelated_input = serde_json::json!({"command": "echo still-ok"});
        let unrelated_scope = Scope::new_at(dir.path(), &shared_rules.read().unwrap(), rev1, &unrelated_input).unwrap();
        parent
            .bash_approvals
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .ready
            .insert("unrelated".into(), Ready::ByRule(unrelated_scope));
        assert!(parent.bash_execution("unrelated", unrelated_input.as_object().unwrap()).is_ok());

        // Now turn off auto_network before queued-1, batch-2, bg-1, and sub-1 launch!
        {
            shared_rules.write().unwrap().auto_network = false;
        }
        assert!(shared_rules.revision() > rev2);

        // Every remaining call (queued, second batched call, background start, subagent) MUST be rejected to re-ask!
        for (label, cx_ref, id, input) in [
            ("queued", &parent, "queued-1", &queued_input),
            ("batched-2", &parent, "batch-2", &batch_2),
            ("background", &parent, "bg-1", &bg_input),
            ("subagent", &subagent, "sub-1", &sub_input),
        ] {
            let err = cx_ref
                .bash_execution(id, input.as_object().unwrap())
                .expect_err(&format!("{label} must require fresh approval after settings change"));
            assert!(err.contains("Settings changed"), "{label}: {err}");
        }

        // 5. Turning auto mode ON after an unsandboxed ByAnswer also forces re-ask!
        let mut off_rules = Rules::default();
        off_rules.auto = false;
        let off_shared = off_rules.shared();
        let cx_off = make_cx(off_shared.clone());
        let plain_cmd = serde_json::json!({"command": "echo plain"});
        let plain_rev = off_shared.revision();
        let plain_scope = Scope::new_at(dir.path(), &off_shared.read().unwrap(), plain_rev, &plain_cmd).unwrap();
        cx_off
            .bash_approvals
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .ready
            .insert("plain-1".into(), Ready::ByAnswer(plain_scope));
        off_shared.write().unwrap().auto = true;
        let err = cx_off.bash_execution("plain-1", plain_cmd.as_object().unwrap()).unwrap_err();
        assert!(err.contains("Settings changed"), "{err}");

        // 6. Remembered session approval is pruned when settings tighten.
        let mut app = Approvals::default();
        let rem_scope = Scope::new_at(dir.path(), &initial, 1, &queued_input).unwrap();
        app.remember(rem_scope.clone(), &initial);
        assert!(app.is_remembered(&rem_scope, &initial));
        let mut tightened_rules = initial.clone();
        tightened_rules.auto_network = false;
        app.on_rules_changed(&tightened_rules, 2);
        assert!(!app.is_remembered(&rem_scope, &initial), "stale remembered approval must be dropped on policy change");
    }

    #[test]
    fn a_session_approval_covers_what_its_card_says() {
        let dir = tempfile::tempdir().unwrap();
        let mut rules = Rules::default();
        rules.auto = true;
        let input = |command: &str| serde_json::json!({"command": command, "outside_sandbox": true});
        let make = |command: &str| Scope::new(dir.path(), &rules, &input(command)).unwrap();
        for (approved, later) in [
            ("cargo test -p core", "cargo test --workspace"),
            ("windows-ci --wait test", "windows-ci status"),
            ("git push origin feat", "git push origin feat --force"),
            ("git push", "git push --force"),
            ("python a.py", "python a.py --x"),
        ] {
            let mut app = Approvals::default();
            app.remember(make(approved), &rules);
            assert!(app.is_remembered(&make(approved), &rules), "{approved}");
            // "Commands starting with <prefix>" on the card, else "this exact command".
            let named = rules.would_save_outside(dir.path(), Shell::here(), &input(approved));
            assert_eq!(app.is_remembered(&make(later), &rules), !named.is_empty(), "{approved} then {later}");
            assert_eq!(app.session.held().outside_prefixes.len(), named.len(), "{approved}");
        }
    }

    #[test]
    fn outside_sandbox_session_approval_covers_same_prefix_and_refuses_blocked_runners() {
        let dir = tempfile::tempdir().unwrap();
        let other_dir = tempfile::tempdir().unwrap();
        let mut rules = Rules::default();
        rules.auto = true;
        rules.auto_network = true;

        let make = |cwd: &Path, cmd: &str| {
            Scope::new(cwd, &rules, &serde_json::json!({"command": cmd, "outside_sandbox": true})).unwrap()
        };

        let mut app = Approvals::default();
        // Safe non-shell tool prefix: "windows-ci" covers new command texts with the same prefix.
        app.remember(make(dir.path(), "windows-ci --wait test -p claude-switch-core"), &rules);
        assert!(app.is_remembered(&make(dir.path(), "windows-ci --wait clippy --workspace"), &rules));
        assert!(app.is_remembered(&make(dir.path(), "windows-ci --wait fmt --check"), &rules));
        // Different command, suffix trick, compound command, or different folder must NOT match.
        assert!(!app.is_remembered(&make(dir.path(), "windows-ci2 --wait test"), &rules));
        assert!(!app.is_remembered(&make(dir.path(), "linux-ci --wait test"), &rules));
        assert!(!app.is_remembered(&make(dir.path(), "windows-ci --wait test && whoami"), &rules));
        assert!(!app.is_remembered(&make(other_dir.path(), "windows-ci --wait clippy"), &rules));

        // Safe subcommand tool prefix: "cargo test" covers other `cargo test ...` calls only.
        app.remember(make(dir.path(), "cargo test -p core"), &rules);
        assert!(app.is_remembered(&make(dir.path(), "cargo test --locked -p agent"), &rules));
        assert!(!app.is_remembered(&make(dir.path(), "cargo build"), &rules));
        assert!(!app.is_remembered(&make(dir.path(), "cargo run -- evil"), &rules));

        // Refused prefixes (bare shells, interpreters with -c/-e, runner subcommands) must NEVER
        // create a prefix session grant; a different command text with the same program asks again.
        for (approved, different) in [
            ("bash -c 'echo one'", "bash -c 'echo two'"),
            ("python -c 'print(1)'", "python -c 'print(2)'"),
            ("python3 -c 'print(1)'", "python3 -c 'print(2)'"),
            ("node -e 'console.log(1)'", "node -e 'console.log(2)'"),
            ("pwsh -Command echo 1", "pwsh -Command echo 2"),
            ("cargo run -- one", "cargo run -- two"),
            ("uv run pytest a", "uv run pytest b"),
            ("docker exec box ls", "docker exec box id"),
        ] {
            app.remember(make(dir.path(), approved), &rules);
            assert!(
                !app.is_remembered(&make(dir.path(), different), &rules),
                "{approved} must not create a prefix session grant matching {different}"
            );
        }

        // Tightening policy drops remembered outside prefix grants too.
        let mut tighter = rules.clone();
        tighter.auto_network = false;
        app.on_rules_changed(&tighter, 2);
        assert!(!app.is_remembered(&make(dir.path(), "windows-ci --wait clippy"), &rules));
    }
}
