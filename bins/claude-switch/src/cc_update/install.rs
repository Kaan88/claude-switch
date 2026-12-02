//! Installing exactly one version with Claude Code's native installer (`claude install
//! <version>`), on a job, and whether Claude Code runs anywhere first.

use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mdshared_app::job::{Cancel, Progress};
use mdshared_app::update::Version;

use super::lookup::{self, no_window};

/// The Claude Code processes running now, each named for the notice (empty: none). Injected for
/// tests.
pub type Running = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Installed(Version),
    /// "Skip this time": the installer was ended.
    Skipped,
    Failed(String),
}

/// Runs `program install <version>`, keeping its last line of output in `line`, until it ends or
/// `cancel` is set (the installer is then ended); then checks `program --version`.
pub fn run(program: &Path, version: &Version, cancel: &Cancel, progress: &Progress, line: &Mutex<String>) -> Outcome {
    let mut command = Command::new(program);
    command.arg("install").arg(version.to_string()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    no_window(&mut command);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return Outcome::Failed(format!("the installer could not start ({e})")),
    };
    let lines = Arc::new(AtomicUsize::new(0));
    let shared = Arc::new(Mutex::new(String::new()));
    let readers: Vec<_> = [child.stdout.take().map(|o| Box::new(o) as Box<dyn std::io::Read + Send>)]
        .into_iter()
        .chain([child.stderr.take().map(|e| Box::new(e) as Box<dyn std::io::Read + Send>)])
        .flatten()
        .map(|pipe| {
            let (lines, shared) = (lines.clone(), shared.clone());
            std::thread::spawn(move || {
                for text in BufReader::new(pipe).lines().map_while(Result::ok) {
                    let text = clean(&text);
                    if !text.is_empty() {
                        *shared.lock().unwrap_or_else(|e| e.into_inner()) = text;
                        lines.fetch_add(1, Ordering::Relaxed);
                    }
                }
            })
        })
        .collect();
    let status = loop {
        let n = lines.load(Ordering::Relaxed);
        if n > 0 {
            line.lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone_from(&shared.lock().unwrap_or_else(|e| e.into_inner()));
            progress.report(n, n);
        }
        if cancel.cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Outcome::Skipped;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Outcome::Failed(format!("the installer could not be followed ({e})")),
        }
    };
    for reader in readers {
        let _ = reader.join();
    }
    let last = shared.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if !status.success() {
        let said = if last.is_empty() { String::new() } else { format!(": {last}") };
        return Outcome::Failed(format!("claude install {version} ended with {status}{said}"));
    }
    match lookup::read_version(program, lookup::VERSION_LIMIT) {
        Ok(now) if now == *version => Outcome::Installed(now),
        Ok(now) => Outcome::Failed(format!("after claude install {version}, claude --version says {now}")),
        Err(why) => Outcome::Failed(format!("after the install, {why}")),
    }
}

/// A line of output as shown: escape sequences and control characters taken out, at most 160
/// characters.
fn clean(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // CSI: ESC [ … final byte in @..~.
            if chars.peek() == Some(&'[') {
                chars.next();
                for f in chars.by_ref() {
                    if ('@'..='~').contains(&f) {
                        break;
                    }
                }
            }
            continue;
        }
        if c == '\r' {
            out.clear();
            continue;
        }
        if !c.is_control() {
            out.push(c);
        }
    }
    out.trim().chars().take(160).collect()
}

/// The processes of the native install that run now: a `claude.exe` whose file is the program
/// the tabs start or one of `~/.local/share/claude/versions`. The desktop app's own copy (and the
/// desktop app, also `claude.exe`) runs from elsewhere and does not count. A `claude.exe` whose
/// file cannot be read (another user's, an elevated one) counts: it may hold the file.
pub fn native_running(program: Option<PathBuf>, home: PathBuf) -> Vec<String> {
    let versions = home.join(".local").join("share").join("claude").join("versions");
    let ours = |image: &Path| {
        let lower = |p: &Path| p.to_string_lossy().to_lowercase();
        program.as_deref().is_some_and(|p| lower(p) == lower(image)) || lower(image).starts_with(&lower(&versions))
    };
    processes("claude.exe")
        .into_iter()
        .filter(|(_, image)| image.as_deref().is_none_or(ours))
        .map(|(pid, image)| match image {
            Some(_) => format!("process {pid}"),
            None => format!("process {pid}, whose file could not be read"),
        })
        .collect()
}

/// Every process with this file name, with its image file when it can be read.
#[cfg(windows)]
fn processes(name: &str) -> Vec<(u32, Option<PathBuf>)> {
    use std::os::windows::ffi::OsStringExt as _;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    let mut out = Vec::new();
    // SAFETY: TH32CS_SNAPPROCESS ignores the second argument; the handle is checked and closed.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
        return out;
    }
    let mut p = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    // SAFETY: the snapshot is open and `p` has its size set.
    let mut ok = unsafe { Process32FirstW(snapshot, &mut p) };
    while ok != 0 {
        let end = p.szExeFile.iter().position(|&c| c == 0).unwrap_or(p.szExeFile.len());
        if String::from_utf16_lossy(&p.szExeFile[..end]).eq_ignore_ascii_case(name) {
            let pid = p.th32ProcessID;
            // SAFETY: a query-only handle, closed below; the buffer holds `len` u16s.
            let image = unsafe {
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if h.is_null() {
                    None
                } else {
                    let mut buf = vec![0u16; 32_768];
                    let mut len = buf.len() as u32;
                    let got = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
                    CloseHandle(h);
                    (got != 0).then(|| PathBuf::from(std::ffi::OsString::from_wide(&buf[..len as usize])))
                }
            };
            out.push((pid, image));
        }
        // SAFETY: as above.
        ok = unsafe { Process32NextW(snapshot, &mut p) };
    }
    // SAFETY: the snapshot handle is ours, closed once.
    unsafe { CloseHandle(snapshot) };
    out
}

#[cfg(not(windows))]
fn processes(_name: &str) -> Vec<(u32, Option<PathBuf>)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_output_line_is_shown_without_its_escapes_and_only_as_far_as_its_last_return() {
        assert_eq!(clean("\u{1b}[32m✔\u{1b}[0m Installed 2.1.335"), "✔ Installed 2.1.335");
        assert_eq!(clean("Downloading 10%\rDownloading 55%"), "Downloading 55%");
        assert_eq!(clean(&"x".repeat(400)).len(), 160);
    }
}
