//! A checked Claude Code of Switch's own (docs/DESIGN.md, "Switch's own checked copy"): with
//! Settings › Claude Code › Updates › "Run the tabs on Switch's own copy" on, the start-up update
//! installs a version the compatibility check passed into Switch's settings folder, and every
//! `claude` Switch starts (tabs, JSON mode, handovers, searches) runs that copy. The system's
//! Claude Code (`~/.local/bin`) is neither updated nor changed.
//!
//! The copy is made by Claude Code's own native installer (`claude install <version>`), run with
//! its home moved to [`Own::home`], so it puts its program and kept versions there instead of in
//! the user's home. Until the copy is there (the first start with the setting on, an install
//! skipped or failed, the folder deleted), `claude` is the system's, as with the setting off.
//!
//! The copy never updates itself: Switch starts it with `DISABLE_AUTOUPDATER` (its updater would
//! install into the real home, the system's Claude Code).

use std::path::{Path, PathBuf};

/// The folder in Switch's settings folder that is the installer's home.
pub const FOLDER: &str = "claude-code";

/// What a process of the copy is started with, so that it never updates itself.
pub const NO_SELF_UPDATE: (&str, &str) = ("DISABLE_AUTOUPDATER", "1");

/// Where Switch's copy lives: a home of its own for the installer, `<settings folder>/claude-code`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Own {
    pub home: PathBuf,
}

impl Own {
    pub fn at(roots: &claude_switch_core::Roots) -> Own {
        Own { home: roots.config_file().with_file_name(FOLDER) }
    }

    /// The program the native installer puts in its home's `.local/bin`.
    pub fn program(&self) -> PathBuf {
        self.home.join(".local").join("bin").join(super::install::PROGRAM)
    }

    /// The versions the installer keeps beside it.
    pub fn versions(&self) -> PathBuf {
        self.home.join(".local").join("share").join("claude").join("versions")
    }
}

/// The environment the installer runs with: every home folder a native installer may read
/// (`HOME`, Windows' `USERPROFILE`, and the XDG folders) moved into `home`, so that nothing it
/// writes lands in the user's own. Claude Code's config folder is taken away for the same reason.
pub fn installer_env(home: &Path) -> Vec<(&'static str, PathBuf)> {
    let local = home.join(".local");
    vec![
        ("HOME", home.to_owned()),
        ("USERPROFILE", home.to_owned()),
        ("XDG_DATA_HOME", local.join("share")),
        ("XDG_STATE_HOME", local.join("state")),
        ("XDG_BIN_HOME", local.join("bin")),
        ("XDG_CACHE_HOME", home.join(".cache")),
        ("XDG_CONFIG_HOME", home.join(".config")),
    ]
}

/// Taken out of the installer's environment (Claude Code's config folder would be an account's).
pub const INSTALLER_REMOVALS: [&str; 1] = ["CLAUDE_CONFIG_DIR"];

// The copy in use, when the setting is on: one per process (each window is one), set from the
// settings at the start and whenever they change. Per thread in tests, which run side by side.
#[cfg(not(test))]
static IN_USE: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

#[cfg(test)]
thread_local! {
    static IN_USE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Sets the copy in use: its program, or `None` (the setting off, or the demo).
pub fn follow(program: Option<PathBuf>) {
    #[cfg(not(test))]
    {
        *IN_USE.write().unwrap_or_else(|e| e.into_inner()) = program;
    }
    #[cfg(test)]
    IN_USE.with(|in_use| *in_use.borrow_mut() = program);
}

/// The copy's program when the setting is on, whether it is there or not.
pub fn in_use() -> Option<PathBuf> {
    #[cfg(not(test))]
    return IN_USE.read().unwrap_or_else(|e| e.into_inner()).clone();
    #[cfg(test)]
    IN_USE.with(|in_use| in_use.borrow().clone())
}

/// Whether `program` is Claude Code asked for by name (`claude`, or `claude.exe` on Windows),
/// as every launch names it before it is looked up.
fn is_claude_by_name(program: &Path) -> bool {
    let mut parts = program.components();
    let one = matches!((parts.next(), parts.next()), (Some(std::path::Component::Normal(_)), None));
    let name = program.to_string_lossy();
    one && (name == "claude" || cfg!(windows) && name.eq_ignore_ascii_case("claude.exe"))
}

/// The program to start for `program`: Switch's copy for Claude Code asked for by name while the
/// setting is on and the copy is there; `None` otherwise (the program is looked up as before,
/// so a missing copy runs the system's Claude Code).
pub fn program_for(program: &Path) -> Option<PathBuf> {
    let own = in_use()?;
    (is_claude_by_name(program) && crate::run::executable(&own)).then_some(own)
}

/// Whether `program` (as started) is Switch's copy: its processes get [`NO_SELF_UPDATE`].
pub fn is_own(program: &Path) -> bool {
    in_use().is_some_and(|own| own == program)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_by_name_runs_the_copy_once_it_is_there_and_nothing_else_does() {
        let dir = crate::testing::Scratch::created("cs-cc-own");
        let own = Own { home: dir.join(FOLDER) };
        let program = own.program();
        assert!(own.versions().starts_with(&own.home));
        follow(None);
        assert_eq!(program_for(Path::new("claude")), None, "the setting off");
        follow(Some(program.clone()));
        assert_eq!(program_for(Path::new("claude")), None, "not installed yet: the system's runs");
        assert!(!is_own(Path::new("claude")));
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(program_for(Path::new("claude")), Some(program.clone()));
        assert_eq!(crate::run::native_program(Path::new("claude")).ok(), Some(program.clone()));
        assert_eq!(crate::compact_runner::native_program("claude"), Some(program.clone()));
        assert!(is_own(&program));
        for other in ["node", "bash", "./claude", "bin/claude", "claude-switch"] {
            assert_eq!(program_for(Path::new(other)), None, "{other}");
        }
        assert_eq!(program_for(&dir.join("claude")), None, "a path is started as given");
        // Its processes never update themselves; the system's are left as they were.
        let mut launch = claude_switch_core::launch::shell(&dir);
        launch.args.clear();
        let has = |cmd: &std::process::Command| {
            cmd.get_envs().any(|(k, v)| k == NO_SELF_UPDATE.0 && v == Some(std::ffi::OsStr::new(NO_SELF_UPDATE.1)))
        };
        assert!(has(&crate::run::command_for(&launch, &program)));
        assert!(!has(&crate::run::command_for(&launch, Path::new("/usr/bin/claude"))));
        follow(None);
        assert_eq!(program_for(Path::new("claude")), None);
    }

    #[test]
    fn the_installer_gets_a_home_of_its_own_and_no_account_folder() {
        let home = PathBuf::from("/x/claude-switch/claude-code");
        let env = installer_env(&home);
        for name in ["HOME", "USERPROFILE", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_BIN_HOME", "XDG_CACHE_HOME"] {
            let (_, value) = env.iter().find(|(k, _)| *k == name).unwrap();
            assert!(value.starts_with(&home), "{name}");
        }
        assert_eq!(INSTALLER_REMOVALS, ["CLAUDE_CONFIG_DIR"]);
    }
}
