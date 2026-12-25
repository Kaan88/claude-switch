//! Claude Switch: lists the Claude Code sessions of this computer and opens one in the CLI or
//! the desktop app, as the chosen account. `docs/DESIGN.md` says what and why.
//!
//! `--demo` uses made-up data and never writes personal settings; `--theme light|dark` forces
//! the look instead of following Settings. `cli_args` reads the flags and refuses unknown ones;
//! `--help` lists them all.
//!
//! For testing the terminal tabs only (not shown anywhere): `--shell <program>` opens a tab that
//! runs the program at start, also in the demo, and each `--type <text>` writes text to it, the
//! first two seconds after the start and each further one two seconds later (`\r`, `\n`, `\t`,
//! `\e`, `\\` and `\xHH` are read as those characters); `--sessions-tab` then shows the list.

// As in the agent crate: its nested types go deeper than the default when checked for threads.
#![recursion_limit = "256"]
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod account_copy;
mod actions;
mod app;
mod app_draw;
mod archive;
mod archive_report;
mod attention;
mod auto_handover;
mod bridge_folders;
mod cc_update;
mod chatgpt_login;
mod cli_args;
mod codex_open;
mod compact_cli;
mod compact_dialog;
mod compact_open;
mod compact_runner;
mod conversation_demo;
mod conversation_draw;
mod conversation_search;
mod copy_undo;
mod delete;
mod demo;
mod demo_terminal;
mod details;
mod dialogs;
mod duplicates;
mod effort_label;
mod fieldmouse;
mod file_cache;
mod folder_defaults;
mod handed_over_cleanup;
mod handover_in_place;
mod handover_jobs;
mod handover_pipe;
mod handover_progress;
mod helpers_offer;
mod housekeeping;
mod import_dialog;
mod keytrace;
mod launch_profiles;
mod list;
mod list_bar;
mod local_clock;
mod meaning;
mod native_chat;
mod native_chat_tab;
#[cfg(test)]
mod native_parity_tests;
mod opencode_chat;
mod opencode_chat_tab;
mod opencode_status;
mod opencode_tab;
mod panes;
mod pieces;
mod recent_folders;
mod remote;
mod resume_tabs;
mod rollover_hook;
mod run;
mod save_queue;
mod scout_icon;
mod session_marks;
mod session_panel;
mod session_size;
mod shell_open;
mod source;
mod state;
mod stream_tab;
mod switch_update;
mod tab_memory;
mod tabcontrols;
mod tabs;
mod term;
mod termapp;
mod termfind;
mod termkeys;
mod termtheme;
#[cfg(test)]
mod testing;
mod text_hint;
mod topbar;
#[cfg(windows)]
mod tray;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "tray_linux.rs"]
mod tray;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
#[path = "tray_off.rs"]
mod tray;
mod tray_menu;
mod typing;
mod usage;
mod usage_fetch;
mod usage_shape;
mod usage_ui;
mod usage_warnings;
mod view;
mod welcome;
mod windowlook;
mod winfile;
mod worker_calls;
mod workers_page;
mod workers_tab;

use claude_switch_core::Roots;
use mdshared_ui::host::{self, Config};

use crate::source::Source;
use crate::state::AppState;

#[cfg(all(target_os = "macos", not(test)))]
#[global_allocator]
static ALLOCATOR: claude_switch_agent::pdf_worker::WorkerAllocator = claude_switch_agent::pdf_worker::WorkerAllocator;

fn main() {
    claude_switch_agent::panics::hide_words();
    #[cfg(windows)]
    if std::env::args_os().nth(1).is_some_and(|a| a == claude_switch_agent::sandbox::windows::FLAG) {
        std::process::exit(claude_switch_agent::sandbox::windows::entry());
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(claude_switch_agent::pdf_worker::ARG)) {
        std::process::exit(claude_switch_agent::pdf_worker::entry());
    }
    // Before any thread starts: the folders a login shell would have put on the PATH (Finder
    // and desktop-menu launches get a short one), so `claude` from the native installer is found.
    #[cfg(not(windows))]
    if let Some(path) = run::with_install_dirs(std::env::var_os("PATH").as_deref(), std::env::home_dir().as_deref()) {
        // SAFETY: the first statement of `main`; no other thread exists yet to read the environment.
        unsafe { std::env::set_var("PATH", path) };
    }
    let mut args = std::env::args().skip(1).peekable();
    if args.next_if(|a| a == "compact").is_some() {
        std::process::exit(compact_cli::entry(args));
    }
    if args.next_if(|a| a == rollover_hook::COMMAND).is_some() {
        std::process::exit(rollover_hook::entry(args));
    }
    // The terminal flags also in a release build that measures typing (`keytrace`).
    let testing = cfg!(debug_assertions) || std::env::var_os("CLAUDE_SWITCH_KEYTRACE").is_some();
    let options = match cli_args::parse(args, testing) {
        Ok(options) => options,
        Err(stop) => {
            let (text, code) = cli_args::message(&stop);
            cli_args::show(&text, code != 0);
            std::process::exit(code);
        }
    };
    let cli_args::Options {
        demo,
        demo_notifications,
        demo_usage_hover,
        demo_permission,
        demo_working,
        demo_terminal,
        demo_terminal_settings,
        forced_dark,
        usage_shape,
        usage_labels,
        handoff,
        demo_compact,
        demo_compact_long,
        demo_search,
        demo_offscreen,
        demo_workers,
        demo_jobs,
        shell,
        typed,
        demo_stream,
        list_tab,
        restarted,
    } = options;
    let (handoff, handoff_ack) = handoff.map_or((None, None), |(request, ack)| (Some(request), Some(ack)));
    if let Some(account) = usage_shape {
        std::process::exit(usage_shape::run(demo, account.as_deref(), usage_labels));
    }
    let source = if demo {
        Source::Demo
    } else {
        match Roots::from_env() {
            Some(roots) => Source::Real(roots),
            None => {
                if cfg!(windows) {
                    eprintln!("claude-switch: USERPROFILE or APPDATA is not set");
                } else {
                    eprintln!("claude-switch: HOME is not set");
                }
                std::process::exit(1);
            }
        }
    };
    claude_switch_agent::retry::listen();
    if let Source::Real(roots) = &source {
        worker_calls::init(roots.clone());
    }
    // Claim the handover channel before restoring anything: only the window that holds it is the
    // main one. A window started for a handover gives it to the holder instead.
    let mut claim = if demo {
        handover_pipe::Claim::Failed(String::new())
    } else if restarted {
        claim_after_restart()
    } else {
        handover_pipe::claim()
    };
    if matches!(claim, handover_pipe::Claim::Taken)
        && let (Some(request), Some(ack)) = (&handoff, &handoff_ack)
    {
        if compact_cli::forward_to_running(request, ack) {
            std::process::exit(0);
        }
        claim = handover_pipe::claim(); // The holder went away meanwhile.
    }
    if !demo {
        // Background handover jobs a process never read (it died first); off the startup path.
        std::thread::spawn(compact_cli::clean_old_jobs);
    }
    let mut win_file = winfile::load(source.window_file().as_deref());
    if demo && demo_offscreen {
        win_file.place = Some(winfile::demo_offscreen());
    }
    let startup = if let (Source::Real(roots), Some(args)) = (&source, handoff) {
        match compact_cli::handoff(roots, args) {
            Ok(request) => Some(request),
            Err(e) => {
                if let Some(key) = handoff_ack.as_deref() {
                    compact_cli::acknowledge(key, false);
                }
                eprintln!("claude-switch compact: {e}");
                std::process::exit(1);
            }
        }
    } else {
        None
    };
    let mut state = AppState::new(source, forced_dark, win_file.clone());
    state.usage.demo_echo = demo && demo_usage_hover;
    state.session_view.demo_permission = demo && demo_permission;
    state.session_view.demo_working = demo && demo_working && !demo_permission;
    if let Some(preview) = demo_terminal {
        preview.apply(&mut state);
    }
    if demo_terminal_settings {
        demo_terminal::show_settings(&mut state);
    }
    state.restore.restarted = restarted && !demo;
    startup_claim(&mut state, claim, demo);
    if !demo {
        // A pending update can make this window give up an initially successful claim.
        let primary = state.compact.listener.is_some();
        std::thread::spawn(move || view::attach::clean_old_pictures(primary));
    }
    state.restore.after_update = restarted && !demo && !state.restore.second_window;
    state.compact.startup = startup;
    state.compact.startup_ack = handoff_ack;
    state.compact.demo = demo_compact.filter(|_| demo);
    state.compact.demo_long = demo && demo_compact_long;
    if demo && demo_workers {
        state.opencode_settings(true);
    }
    if !demo {
        compact_runner::cleanup_on_start();
    }
    if demo && demo_jobs {
        state.start_demo_workers();
    }
    state.debug_shell = shell;
    state.debug_stream = demo_stream.filter(|_| demo);
    state.notifications.demo = demo && demo_notifications;
    state.debug_list = list_tab || state.compact.demo.is_some();
    let start = std::time::Instant::now();
    if let Some(query) = demo_search.filter(|_| demo) {
        state.debug_list = true;
        state.search.insert(&query);
        state.toggle_conversation_search(start);
    }
    state.debug_type = typed
        .iter()
        .enumerate()
        .map(|(k, t)| (start + std::time::Duration::from_secs(2 * (k as u64 + 1)), termkeys::unescape(t)))
        .collect();
    // Run from an AppImage, the launcher learns of Switch through an entry and icon the toolkit
    // writes under the XDG data folder (nothing outside an AppImage; the demo writes nothing).
    #[cfg(target_os = "linux")]
    if !demo {
        mdshared_ui::desktop_entry::ensure(mdshared_ui::desktop_entry::Spec {
            name: "claude-switch",
            display_name: "Claude Switch",
            comment: "Lists the Claude Code sessions of this computer and opens them",
            icon_png: include_bytes!("../../../assets/logo-256.png"),
            mime_types: &[],
            categories: &["Development", "Utility"],
        });
    }
    let config = Config::new("Claude Switch")
        .size(win_file.w, win_file.h)
        .min_size(760.0, 480.0)
        .app_id("claude-switch")
        .file_drop_points(true)
        .dark(state.pal().dark);
    let result = host::run(config, state);
    // The window is gone; JSON tabs' processes are still being ended (a clean end, then the hang
    // rule): wait for that, bounded, so none is left running unseen (docs/JSON-MODE.md, "Ending").
    claude_switch_stream::child::ending::wait(stream_tab::QUIT_WAIT);
    claude_switch_agent::tools::shells::wait_closing(stream_tab::QUIT_WAIT);
    // The OpenCode server this window started, when the quit armed it; bounded.
    let _ = opencode_chat::link::exit::stop_on_exit();
    if let Err(e) = result {
        eprintln!("claude-switch: {e}");
        std::process::exit(1);
    }
}
fn startup_claim(state: &mut AppState, claim: handover_pipe::Claim, demo: bool) {
    match claim {
        // Another process's update restart is pending: the channel is left for its new process
        // (dropping the listener frees it), and this window waits as a second one.
        handover_pipe::Claim::Mine(_) if state.restart_pending_elsewhere() => state.restore.second_window = true,
        handover_pipe::Claim::Mine(listener) => state.compact.listener = Some(listener),
        handover_pipe::Claim::Taken => state.restore.second_window = true,
        handover_pipe::Claim::Failed(reason) if !demo => {
            state.restore.second_window = true;
            state.compact.listen_failed = Some(reason);
        }
        handover_pipe::Claim::Failed(_) => {}
    }
}

fn claim_after_restart() -> handover_pipe::Claim {
    let until = std::time::Instant::now() + mdshared_app::relaunch::WAIT;
    loop {
        let claim = handover_pipe::claim();
        if !matches!(claim, handover_pipe::Claim::Taken) || std::time::Instant::now() >= until {
            return claim;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn crash_review_failed_channel_claim_does_not_grant_write_ownership() {
    let mut state = AppState::new(Source::Demo, None, Default::default());
    startup_claim(&mut state, handover_pipe::Claim::Failed("unavailable".into()), false);
    assert!(state.restore.second_window);
}
