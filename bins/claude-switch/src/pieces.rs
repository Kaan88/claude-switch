//! Settings › Workers' "What Switch needs": every outside piece Switch leans on, found or not and
//! its version (`claude_switch_core::pieces`). The looking (files, PATH, `--version`) runs off the
//! window's thread when the page opens; Claude Code's version and the usage endpoint's answer are
//! what the window already knows.

use std::cell::RefCell;
use std::path::Path;
use std::time::Duration;

use claude_switch_core::pieces::{self, Detected, Endpoint, Found};
use mdshared_app::job::Job;
use mdshared_ui::settings::Row;

use crate::state::AppState;

/// How long a program may take to say its version.
const VERSION_LIMIT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Seen {
    detected: Option<Detected>,
    job: Option<Job<Detected>>,
}

thread_local! {
    static SEEN: RefCell<Seen> = RefCell::new(Seen::default());
}

/// Starts a look, unless one runs.
pub(crate) fn load(st: &AppState) {
    if st.source.is_demo() {
        SEEN.with(|s| s.borrow_mut().detected = Some(demo()));
        return;
    }
    let Some(roots) = st.source.roots().cloned() else { return };
    let account = st.current().cli_dir.clone();
    SEEN.with(|s| {
        let mut s = s.borrow_mut();
        if s.job.is_some() || cfg!(test) {
            return;
        }
        s.job = Job::start(st.wake_fn(), move |_, _| look(&roots, &account)).ok();
    });
}

/// Takes a finished look. True when there was one (the page's rows are then shown again).
pub(crate) fn take_job(st: &mut AppState) -> bool {
    let done = SEEN.with(|s| {
        let mut s = s.borrow_mut();
        if !s.job.as_ref().is_some_and(|j| !j.running()) {
            return false;
        }
        if let Some(d) = s.job.take().and_then(|j| j.take()) {
            s.detected = Some(d);
        }
        true
    });
    if done {
        crate::dialogs::refresh_helper_rows(st);
    }
    done
}

/// What the app saw, with what the window knows put in.
pub(crate) fn detected(st: &AppState) -> Detected {
    let mut d = SEEN.with(|s| s.borrow().detected.clone()).unwrap_or_default();
    if !st.source.is_demo() {
        d.cli = match &st.cc_update.installed {
            Some(v) => Found::Present(Some(v.to_string())),
            None => Found::Unknown,
        };
        d.usage = usage(st);
    }
    d
}

fn usage(st: &AppState) -> Endpoint {
    if !st.config.show_usage {
        return Endpoint::Off;
    }
    let slug = &st.current().slug;
    match st.usage.attempt(slug).and_then(|a| a.error()) {
        Some(e) => Endpoint::Failed(e.to_string()),
        None if st.usage.reading(slug).is_some() => Endpoint::Answered,
        None => Endpoint::NotAsked,
    }
}

/// The rows, as plain values numbered from `first`.
pub(crate) fn rows(st: &AppState, first: u32) -> Vec<Row> {
    let mut rows = vec![Row::header("What Switch needs")];
    for (i, p) in pieces::list(&detected(st)).into_iter().enumerate() {
        rows.push(Row::text(first + i as u32, p.name, p.state).help(p.help));
    }
    rows
}

fn version_of(program: &Path) -> Option<String> {
    let out = opencode_cli::run(std::process::Command::new(program), &["--version"], VERSION_LIMIT).ok()?;
    pieces::version_line(&out)
}

fn read_json(path: &Path) -> serde_json::Value {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Looks for every piece (off the window's thread).
fn look(roots: &claude_switch_core::Roots, account: &Path) -> Detected {
    let desktop = if claude_switch_core::launch::detect_desktop() {
        Found::Present(claude_switch_core::launch::desktop_exe().as_deref().and_then(pieces::desktop_version))
    } else {
        Found::Missing
    };
    let opencode = match crate::compact_runner::opencode() {
        Ok(path) => Found::Present(version_of(&path)),
        Err(_) => Found::Missing,
    };
    let folder = roots.primary_cli_dir().join("mcp-servers").join("workers");
    let workers = Found::of(folder.is_dir(), pieces::package_version(&read_json(&folder.join("package.json"))));
    let node = crate::compact_runner::native_program("node");
    let codex = crate::codex_open::codex_program();
    Detected {
        cli: Found::Unknown,
        desktop,
        opencode,
        workers,
        node: Found::of(node.is_some(), node.as_deref().and_then(version_of)),
        codex: Found::of(codex.is_some(), codex.as_deref().and_then(version_of)),
        plugin: pieces::plugin_found(&read_json(&account.join("plugins").join("installed_plugins.json"))),
        plugin_off: pieces::plugin_switched_off(&read_json(&account.join("settings.json"))),
        usage: Endpoint::NotAsked,
    }
}

fn demo() -> Detected {
    Detected {
        cli: Found::Present(Some("2.1.333".into())),
        desktop: Found::Present(Some("1.10.0".into())),
        opencode: Found::Missing,
        workers: Found::Present(Some("3.6.0".into())),
        node: Found::Present(Some("22.11.0".into())),
        codex: Found::Present(Some("0.46.0".into())),
        plugin: Found::Present(Some("0.1.10".into())),
        plugin_off: false,
        usage: Endpoint::Answered,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;
    use crate::winfile::WindowFile;

    #[test]
    fn the_demo_lists_every_piece_with_its_version_and_says_what_is_off() {
        let st = AppState::new(Source::Demo, Some(false), WindowFile::default());
        load(&st);
        let rows = rows(&st, 9200);
        let ids: Vec<_> = rows.iter().filter_map(Row::id).collect();
        assert_eq!(ids, (9200..9208).collect::<Vec<_>>());
        let d = detected(&st);
        assert_eq!(d.cli, Found::Present(Some("2.1.333".into())));
        let list = pieces::list(&d);
        let opencode = list.iter().find(|p| p.name == "OpenCode").unwrap();
        assert_eq!(opencode.state, "Not found");
        assert!(opencode.help.contains("no OpenCode tabs"));
    }
}
