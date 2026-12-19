//! The Windows sandbox's parts as a program of their own, for the tests, with three commands to
//! try it by hand:
//!
//! ```text
//! sandbox-helper set-up INSTANCE [FOLDER-TO-READ ...]
//! sandbox-helper exec INSTANCE network|offline FOLDER PROGRAM [ARGUMENT ...]
//! sandbox-helper remove INSTANCE
//! ```

#[cfg(windows)]
fn main() {
    use std::path::PathBuf;

    use claude_switch_agent::sandbox::{self, Sandbox, windows};

    let mut args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == windows::FLAG) {
        args.remove(0);
        std::process::exit(windows::entry(args));
    }
    let text = |i: usize| args.get(i).and_then(|a| a.to_str()).unwrap_or_default();
    windows::use_instance(text(1));
    let done = match text(0) {
        "set-up" => windows::set_up(&args[2..].iter().map(PathBuf::from).collect::<Vec<_>>()).map(|()| 0),
        "remove" => windows::remove().map(|()| 0),
        "exec" if args.len() > 4 => {
            let folder = PathBuf::from(&args[3]);
            let mut cmd = std::process::Command::new(&args[4]);
            cmd.args(&args[5..]).current_dir(&folder);
            sandbox::command(&Sandbox::for_folder(&folder, text(2) == "network"), cmd)
                .and_then(|mut c| c.status().map_err(|e| e.to_string()))
                .map(|s| s.code().unwrap_or(1))
        }
        _ => Err("set-up, exec or remove; see src/bin/sandbox_helper.rs".into()),
    };
    std::process::exit(done.unwrap_or_else(|why| {
        eprintln!("{why}");
        1
    }));
}

#[cfg(not(windows))]
fn main() {}
