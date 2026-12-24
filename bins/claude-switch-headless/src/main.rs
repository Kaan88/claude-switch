//! `claude-switch-headless`: see the library beside it and docs/NATIVE-AGENT-HEADLESS.md.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::Instant;

use claude_switch_agent::orphans::{self, Parent};
use claude_switch_agent::{Secret, Session, retry, runtime};
use claude_switch_core::Roots;
use claude_switch_headless::args::{self, Args, Parsed};
use claude_switch_headless::job::{Inbox, Job, Mailbox, Msg, inbox};
use claude_switch_headless::output::Out;
use claude_switch_headless::{Stop, exit, input, setup};

#[cfg(target_os = "macos")]
#[global_allocator]
static ALLOCATOR: claude_switch_agent::pdf_worker::WorkerAllocator = claude_switch_agent::pdf_worker::WorkerAllocator;

fn main() {
    claude_switch_agent::panics::hide_words();
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(claude_switch_agent::pdf_worker::ARG)) {
        std::process::exit(claude_switch_agent::pdf_worker::entry());
    }
    #[cfg(windows)]
    if std::env::args_os().nth(1).is_some_and(|a| a == claude_switch_agent::sandbox::windows::FLAG) {
        std::process::exit(claude_switch_agent::sandbox::windows::entry());
    }
    let parent = Parent::capture();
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
        Ok(Parsed::Run(args)) => start(&args, parent),
        Err(why) => {
            let out = Out::start(|| {});
            out.failed_to_start("", &Stop::start(why));
            end(&out, exit::USAGE)
        }
    };
    // Not a return from main: threads may still wait on stdin.
    std::process::exit(code);
}

/// The exit code, once everything is written: whoever did not get all of it is told so.
fn end(out: &Out, code: i32) -> i32 {
    if out.finish() { code } else { exit::STDOUT_CLOSED }
}

fn start(args: &Args, parent: Parent) -> i32 {
    let began = Instant::now();
    hide_from_other_processes();
    // Before any thread: the helper process is forked.
    let orphans = orphans::end_with_this_process();

    let (mail, inbox) = inbox();
    let out = {
        let mail = mail.clone();
        Out::start(move || mail.send(Msg::StdoutClosed))
    };
    let code = match orphans {
        Ok(()) => {
            let run = || run(args, parent, &out, &mail, &inbox, began);
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
                Ok(Ok(code)) => code,
                Ok(Err(stop)) => {
                    out.failed_to_start("", &stop);
                    stop.code
                }
                Err(_) => {
                    let why = "The program failed by a fault of its own; stderr says where.";
                    out.failed_to_start("", &Stop::new("internal", exit::FAILED, why));
                    exit::FAILED
                }
            }
        }
        Err(why) => {
            out.failed_to_start("", &Stop::start(why));
            exit::USAGE
        }
    };
    end(&out, code)
}

fn run(args: &Args, parent: Parent, out: &Out, mail: &Mailbox, inbox: &Inbox, began: Instant) -> Result<i32, Stop> {
    let deadline = args.timeout.map(|t| began + t);
    cancel_on_signals(mail);
    if let Parent::Unknown(why) = &parent {
        out.say(&format!("The program that started this job is not watched: {why}."));
    }
    {
        let mail = mail.clone();
        parent.when_it_ends(move || mail.send(Msg::Cancel("The program that started this job has ended.")));
    }
    retry::listen();

    let roots = Roots::from_env();
    let endpoint = setup::endpoint(args, roots.as_ref())?;
    read_stdin(mail.clone());
    let key = match endpoint.key.clone() {
        Some(key) => key,
        None => key_from_stdin(inbox, deadline)?,
    };
    out.hide(&key);
    let (session, saved, _elsewhere) = open(args, &endpoint, key, roots.as_ref(), mail, out)?;
    let code = Job::new(session, out, args, inbox).run(deadline);
    saved.tidy();
    Ok(code)
}

fn open(
    args: &Args,
    endpoint: &setup::Endpoint,
    key: Secret,
    roots: Option<&Roots>,
    mail: &Mailbox,
    out: &Out,
) -> Result<(Session, setup::Saved, Option<setup::Elsewhere>), Stop> {
    let cwd = std::env::current_dir().map_err(|e| Stop::start(format!("The working folder cannot be read: {e}")))?;
    let config = setup::config(args, endpoint, key, &cwd, roots)?;
    let elsewhere = setup::note_elsewhere(args, &cwd).unwrap_or_else(|why| {
        out.say(&format!("Claude Switch's Housekeeping cannot see this job: {why}."));
        None
    });
    let saved = setup::session(args, &cwd)?;
    let session =
        Session::open_file_with_writer(saved.id.clone(), config, &saved.file, saved.writer.clone(), mail.waker())
            .map_err(|e| Stop::session(format!("Session {} cannot be opened: {e}", saved.id)))?;
    // What was cut, left out or could not be read of the instructions: a tab shows it, here it
    // is said on stderr. The event stream on stdout stays as it is.
    for note in session.take_instruction_notes() {
        out.say(&note.text());
    }
    Ok((session, saved, elsewhere))
}

fn read_stdin(mail: Mailbox) {
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        loop {
            match input::line(&mut stdin) {
                Ok(Some(line)) => mail.line(line),
                Ok(None) => return mail.send(Msg::Eof),
                Err(why) => return mail.send(Msg::BadInput(why)),
            }
        }
    });
}

/// The first line of stdin, for `--api-key-stdin`.
fn key_from_stdin(inbox: &Inbox, deadline: Option<Instant>) -> Result<Secret, Stop> {
    match inbox.next(deadline) {
        Ok(Msg::Line(line)) => {
            inbox.line_done();
            setup::checked_key(&line)
        }
        Ok(Msg::Cancel(why)) => Err(Stop::new("cancelled", exit::CANCELLED, why)),
        Ok(Msg::StdoutClosed) => Err(Stop::new("stdout_closed", exit::STDOUT_CLOSED, "Nobody reads stdout.")),
        Err(RecvTimeoutError::Timeout) => {
            Err(Stop::new("time_limit", exit::LIMIT, "The key did not come on stdin within the time limit."))
        }
        _ => Err(Stop::input("The key did not come on stdin.")),
    }
}

/// The first signal stops the job in order; a second one ends the program at once, and what it
/// started with it.
fn cancel_on_signals(mail: &Mailbox) {
    static ASKED: AtomicBool = AtomicBool::new(false);
    let mail = mail.clone();
    let cancel = Arc::new(move |why: &'static str| {
        if ASKED.swap(true, Ordering::SeqCst) {
            std::process::exit(exit::CANCELLED);
        }
        mail.send(Msg::Cancel(why));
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
