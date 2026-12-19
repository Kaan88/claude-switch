//! `claude-switch-headless`: see the library beside it and docs/NATIVE-AGENT-HEADLESS.md.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Instant;

use claude_switch_agent::{Secret, Session, orphans, retry, runtime};
use claude_switch_core::Roots;
use claude_switch_headless::args::{self, Args, Parsed};
use claude_switch_headless::job::{Job, Msg};
use claude_switch_headless::output::Out;
use claude_switch_headless::{Stop, exit, input, setup};

fn main() {
    let given: Result<Vec<String>, _> = std::env::args_os().skip(1).map(|a| a.into_string()).collect();
    let parsed = given.map_err(|_| "An argument is not valid text.".to_owned()).and_then(args::parse);
    let code = match parsed {
        Ok(Parsed::Help) => {
            eprint!("{}", args::HELP);
            exit::OK
        }
        Ok(Parsed::Version) => {
            eprintln!("claude-switch-headless {}", env!("CARGO_PKG_VERSION"));
            exit::OK
        }
        Ok(Parsed::Run(args)) => start(&args),
        Err(why) => {
            let out = Out::start(|| {});
            out.failed_to_start("", &Stop::start(why));
            out.finish();
            exit::USAGE
        }
    };
    // Not a return from main: threads may still wait on stdin.
    std::process::exit(code);
}

fn start(args: &Args) -> i32 {
    let began = Instant::now();
    // Before any thread: the helper process is forked, and the key's variable is removed.
    hide_from_other_processes();
    let orphans = orphans::end_with_this_process();
    let roots = Roots::from_env();
    let endpoint = setup::endpoint(args, roots.as_ref());

    let (tx, inbox) = mpsc::channel();
    let out = {
        let tx = tx.clone();
        Out::start(move || {
            let _ = tx.send(Msg::StdoutClosed);
        })
    };
    if let Ok(setup::Endpoint { key: Some(key), .. }) = &endpoint {
        out.hide(key.expose());
    }
    let code = match orphans.map_err(Stop::start).and(endpoint) {
        Ok(endpoint) => {
            let run = || run(args, endpoint, roots.as_ref(), &out, tx, &inbox, began);
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
                Ok(code) => code,
                Err(_) => {
                    let why = "The program failed by a fault of its own; stderr says where.";
                    out.failed_to_start("", &Stop::new("internal", exit::FAILED, why));
                    exit::FAILED
                }
            }
        }
        Err(stop) => {
            out.failed_to_start("", &stop);
            stop.code
        }
    };
    out.finish();
    code
}

fn run(
    args: &Args,
    endpoint: setup::Endpoint,
    roots: Option<&Roots>,
    out: &Out,
    tx: Sender<Msg>,
    inbox: &Receiver<Msg>,
    began: Instant,
) -> i32 {
    let deadline = args.timeout.map(|t| began + t);
    cancel_on_signals(&tx);
    {
        let tx = tx.clone();
        orphans::when_parent_ends(move || {
            let _ = tx.send(Msg::Cancel("The program that started this job has ended."));
        });
    }
    {
        let tx = tx.clone();
        retry::watch(move |r| {
            let _ = tx.send(Msg::Retry(r));
        });
    }
    read_stdin(tx.clone());

    let opened = match endpoint.key.clone() {
        Some(key) => Ok(key),
        None => key_from_stdin(inbox, deadline),
    }
    .and_then(|key| {
        out.hide(key.expose());
        open(args, &endpoint, key, roots, tx)
    });
    let (session, saved) = match opened {
        Ok(opened) => opened,
        Err(stop) => {
            out.failed_to_start("", &stop);
            return stop.code;
        }
    };
    let code = Job::new(session, out, args).run(inbox, deadline);
    // A new session nothing was said in is no session to resume.
    if saved.new && std::fs::metadata(&saved.file).is_ok_and(|m| m.len() == 0) {
        let _ = std::fs::remove_file(&saved.file);
    }
    code
}

fn open(
    args: &Args,
    endpoint: &setup::Endpoint,
    key: Secret,
    roots: Option<&Roots>,
    tx: Sender<Msg>,
) -> Result<(Session, setup::Saved), Stop> {
    let cwd = std::env::current_dir().map_err(|e| Stop::start(format!("The working folder cannot be read: {e}")))?;
    let config = setup::config(args, endpoint, key, &cwd, roots)?;
    let saved = setup::session(args, &cwd)?;
    let wake = Arc::new(move || {
        let _ = tx.send(Msg::Wake);
    });
    let session = Session::open_file(saved.id.clone(), config, &saved.file, wake)
        .map_err(|e| Stop::session(format!("Session {} cannot be opened: {e}", saved.id)))?;
    Ok((session, saved))
}

fn read_stdin(tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        loop {
            let msg = match input::line(&mut stdin) {
                Ok(Some(line)) => Msg::Line(line),
                Ok(None) => Msg::Eof,
                Err(why) => Msg::BadInput(why),
            };
            let more = matches!(msg, Msg::Line(_));
            if tx.send(msg).is_err() || !more {
                return;
            }
        }
    });
}

/// The first line of stdin, for `--api-key-stdin`.
fn key_from_stdin(inbox: &Receiver<Msg>, deadline: Option<Instant>) -> Result<Secret, Stop> {
    let msg = match deadline {
        Some(d) => inbox.recv_timeout(d.saturating_duration_since(Instant::now())),
        None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
    };
    match msg {
        Ok(Msg::Line(line)) => setup::checked_key(&line),
        Ok(Msg::Cancel(why)) => Err(Stop::new("cancelled", exit::CANCELLED, why)),
        Err(RecvTimeoutError::Timeout) => {
            Err(Stop::new("time_limit", exit::LIMIT, "The key did not come on stdin within the time limit."))
        }
        _ => Err(Stop::input("The key did not come on stdin.")),
    }
}

/// The first signal stops the job in order; a second one ends the program at once, and what it
/// started with it.
fn cancel_on_signals(tx: &Sender<Msg>) {
    static ASKED: AtomicBool = AtomicBool::new(false);
    let tx = tx.clone();
    let cancel = Arc::new(move |why: &'static str| {
        if ASKED.swap(true, Ordering::SeqCst) {
            std::process::exit(exit::CANCELLED);
        }
        let _ = tx.send(Msg::Cancel(why));
    });
    macro_rules! on {
        ($signal:expr, $why:literal) => {{
            let cancel = cancel.clone();
            if let Ok(mut signal) = $signal {
                tokio::spawn(async move {
                    while signal.recv().await.is_some() {
                        cancel($why);
                    }
                });
            }
        }};
    }
    let runtime = runtime::get();
    let _inside = runtime.enter();
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        on!(signal(SignalKind::terminate()), "The job was cancelled (SIGTERM).");
        // A shell that starts a program in the background, or nohup, has these ignored: they stay so.
        if !ignored(libc::SIGINT) {
            on!(signal(SignalKind::interrupt()), "The job was cancelled (Ctrl+C).");
        }
        if !ignored(libc::SIGHUP) {
            on!(signal(SignalKind::hangup()), "The job was cancelled: its terminal closed.");
        }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows;
        on!(windows::ctrl_c(), "The job was cancelled (Ctrl+C).");
        on!(windows::ctrl_break(), "The job was cancelled (Ctrl+Break).");
        on!(windows::ctrl_close(), "The job was cancelled: its console closed.");
        on!(windows::ctrl_shutdown(), "The job was cancelled: the computer shuts down.");
    }
}

#[cfg(unix)]
fn ignored(signal: i32) -> bool {
    // SAFETY: only reads the signal's current handling into a local value.
    unsafe {
        let mut now: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &mut now) == 0 && now.sa_sigaction == libc::SIG_IGN
    }
}

/// Linux lets a program of the same user read another's environment as it was at its start,
/// where the key's variable still is; a process that cannot be dumped is not readable so.
fn hide_from_other_processes() {
    #[cfg(target_os = "linux")]
    // SAFETY: sets one flag of this process.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    }
}
