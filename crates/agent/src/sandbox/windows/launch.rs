//! The part between Switch and the sandbox's account: it opens the folder to the sandbox, signs the
//! account in and waits. It runs as the user, in a process of its own, so that ending it ends
//! everything the command started.

use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{HANDLE, SetHandleInformation, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessWithLogonW, GetExitCodeProcess,
    INFINITE, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOW, TerminateProcess,
    WaitForSingleObject,
};

use super::acl::{self, PASS, SEEN, WRITE};
use super::inside::Request;
use super::job::Job;
use super::state::{Changes, Place, Setup, lock, password};
use super::sys::{Handle, Res, Sid, last, plain, wide};

/// Runs `command` in the sandbox, writing in `folder` and the sandbox's temporary folder.
/// `trial`: a first command, run to finish the setup.
pub fn run(folder: &Path, network: bool, command: &[OsString], trial: bool) -> Res<i32> {
    let place = Place::own()?;
    let setup = Setup::load(&place)?;
    if !trial {
        setup.is_ready()?;
    }
    let program = command.first().ok_or("No command was given.")?;
    let cwd = std::env::current_dir().map_err(|e| format!("the working folder cannot be found: {e}"))?;
    let cwd = plain(&cwd).ok_or("the working folder is on a network share, which the sandbox does not cover")?;
    let program = find(program, &cwd).ok_or_else(|| format!("{} was not found", program.to_string_lossy()))?;
    let may = vec![open_folder(&setup, folder)?, open_folder(&setup, &setup.temp())?];
    // Hold both endpoints until the helper exits.
    let probe = (!network).then(super::probe::listen).transpose()?;
    let knob = |k: &str, d: &str| -> Vec<String> {
        std::env::var(k).unwrap_or(d.into()).split(',').filter(|s| !s.is_empty()).map(str::to_owned).collect()
    };
    let request = Request {
        line: line(&program, &command[1..]),
        program: wide(&program),
        env: environment(&setup),
        cwd: wide(&cwd),
        may,
        probe: probe.as_ref().map(|(port, ..)| *port),
        restrict: knob("CS_RESTRICT", "logon,S-1-5-12"),
        disable: knob("CS_DISABLE", "user,S-1-5-4,S-1-2-1"),
    };
    let name = place.account(network);
    let child = sign_in(&setup, &place, &name, &password(&setup.root, network)?, &request)?;
    // SAFETY: an open process handle.
    unsafe {
        if WaitForSingleObject(child.0.0, INFINITE) != WAIT_OBJECT_0 {
            return Err(last("the sandbox cannot be waited for"));
        }
        let mut code = 1;
        GetExitCodeProcess(child.0.0, &mut code);
        Ok(code as i32)
    }
}

/// Starts the sandbox's helper as the account, hands it the request, and lets it run. The job ends
/// it, and with it the command, when this process ends.
fn sign_in(setup: &Setup, place: &Place, account: &str, password: &str, request: &Request) -> Res<(Handle, Job)> {
    let helper = setup.helper();
    let mut start = wide(format!("\"{}\" {} inside", helper.display(), super::FLAG));
    let (reader, mut writer) = std::io::pipe().map_err(|e| format!("the sandbox cannot be started: {e}"))?;
    // Only what Windows itself needs: the command's own variables travel in the request.
    let system = std::env::var("SystemRoot").map_err(|_| "Windows' folder is not known")?;
    // The helper checks the machine independently, even after switching accounts.
    let mut vars = String::new();
    for key in [super::guard::VARIABLE, "GITHUB_ACTIONS", "RUNNER_ENVIRONMENT"] {
        if let Ok(value) = std::env::var(key) {
            vars.push_str(&format!("{key}={value}\0"));
        }
    }
    let env = wide(format!("{vars}SystemDrive={}\0SystemRoot={system}\0windir={system}\0", &system[..2]));
    let mut secret = wide(password);
    let mut desktop = wide("");
    // SAFETY: every buffer outlives the call; the handles it returns are owned below.
    let (process, thread) = unsafe {
        for h in [reader.as_raw_handle() as HANDLE, GetStdHandle(STD_OUTPUT_HANDLE), GetStdHandle(STD_ERROR_HANDLE)] {
            SetHandleInformation(h, 1, 1);
        }
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desktop.as_mut_ptr();
        si.dwFlags = STARTF_USESTDHANDLES;
        si.hStdInput = reader.as_raw_handle() as HANDLE;
        si.hStdOutput = GetStdHandle(STD_OUTPUT_HANDLE);
        si.hStdError = GetStdHandle(STD_ERROR_HANDLE);
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let ok = CreateProcessWithLogonW(
            wide(account).as_ptr(),
            wide(".").as_ptr(),
            secret.as_ptr(),
            0,
            wide(&helper).as_ptr(),
            start.as_mut_ptr(),
            CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
            env.as_ptr().cast(),
            wide(&setup.root).as_ptr(),
            &si,
            &mut pi,
        );
        let why = last("the sandbox's account cannot sign in");
        secret.fill(0);
        if ok == 0 {
            return Err(why);
        }
        (Handle(pi.hProcess), Handle(pi.hThread))
    };
    drop(reader);
    let job = Job::new(false).and_then(|j| j.take(process.0).map(|()| j));
    let job = match job {
        Ok(j) => j,
        Err(why) => {
            // SAFETY: an open process handle.
            unsafe { TerminateProcess(process.0, 1) };
            return Err(why);
        }
    };
    // SAFETY: an open thread handle.
    if unsafe { ResumeThread(thread.0) } == u32::MAX {
        return Err(last("The sandbox helper cannot start"));
    }
    let since = std::time::SystemTime::now();
    writer.write_all(&request.probe.unwrap_or_default().to_le_bytes()).map_err(|e| e.to_string())?;
    if let Some(port) = request.probe {
        let id = place.id.clone();
        super::probe::bounded(move || super::wfp::confirm_udp(&id, port, since))?;
    }
    writer.write_all(&request.write()).map_err(|e| format!("the sandbox's helper did not start: {e}"))?;
    drop(writer);
    Ok((process, job))
}

/// Lets the sandbox write in `folder`, once, and gives the SID that does it. What is changed is
/// noted first, so that removal finds it whatever happens after.
pub fn open_folder(setup: &Setup, folder: &Path) -> Res<String> {
    let real = std::fs::canonicalize(folder).map_err(|e| format!("{} cannot be opened: {e}", folder.display()))?;
    let folder =
        plain(&real).ok_or("the folder is on a network share, which the sandbox does not cover")?;
    may_open(&folder, &setup.root)?;
    let _held = lock(&setup.root)?;
    let mut changes = Changes::load(&setup.root)?;
    changes.group.clone_from(&setup.group);
    let i = changes.open(&folder)?;
    let text = changes.folders[i].sid.clone();
    let (sid, group) = (Sid::parse(&text)?, Sid::parse(&setup.group)?);
    let whole = changes.folders[i].whole && acl::has(&folder, &sid, WRITE)? && acl::has(&folder, &group, WRITE)?;
    if !whole {
        changes.folders[i].whole = false;
        changes.save(&setup.root)?;
        acl::grant(&folder, &[(&group, WRITE), (&sid, WRITE)])?;
        changes.folders[i].whole = true;
        changes.save(&setup.root)?;
    }
    let_pass(setup, &mut changes, &folder, &group)?;
    Ok(text)
}

/// Programs look at each folder on the way to a file; the account may not see into the user's
/// profile, so those folders say that they are there, and nothing more.
pub fn let_pass(setup: &Setup, changes: &mut Changes, path: &Path, group: &Sid) -> Res<()> {
    for above in path.ancestors().skip(1).filter(|p| p.parent().is_some()) {
        if acl::public(above)? || acl::has(above, group, SEEN)? {
            continue;
        }
        if !changes.passes.iter().any(|p| p == above) {
            changes.passes.push(above.to_path_buf());
            changes.save(&setup.root)?;
        }
        // A folder the user may not change stays as it is: some programs then fail, none gets out.
        if acl::set_alone(above, group, Some(PASS)).is_err() {
            changes.passes.retain(|p| p != above);
            changes.save(&setup.root)?;
        }
    }
    Ok(())
}

/// A folder that holds Windows, programs, the whole profile or the sandbox itself is not opened.
fn may_open(folder: &Path, root: &Path) -> Res<()> {
    let temp = root.join("tmp");
    let inside = |p: &Path, of: &Path| {
        let mut parts = p.components().map(|c| c.as_os_str().to_ascii_lowercase());
        of.components().all(|c| parts.next() == Some(c.as_os_str().to_ascii_lowercase()))
    };
    if inside(folder, &temp) {
        return Ok(());
    }
    let holds = ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData", "USERPROFILE"];
    let keep: Vec<PathBuf> = holds.iter().filter_map(std::env::var_os).map(PathBuf::from).collect();
    let part_of = ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)"];
    let closed: Vec<PathBuf> = part_of.iter().filter_map(std::env::var_os).map(PathBuf::from).collect();
    if folder.parent().is_none()
        || keep.iter().any(|k| inside(k, folder))
        || closed.iter().any(|c| inside(folder, c))
        || inside(folder, root)
        || inside(root, folder)
    {
        return Err(format!(
            "{} holds more than a project (Windows, programs or your whole profile), so the sandbox does not make \
             it writable; open the tab in a folder inside it",
            folder.display()
        ));
    }
    Ok(())
}

/// A program's full path, looked up in PATH only: never in the working folder.
fn find(program: &OsStr, cwd: &Path) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.components().count() > 1 {
        let full = cwd.join(p);
        return full.is_file().then_some(full);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).filter(|d| d.is_absolute()).map(|d| d.join(p)).find(|f| f.is_file())
}

/// A command line that Windows' usual rules split into the same words again.
fn line(program: &Path, args: &[OsString]) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::new();
    let mut add = |word: &OsStr| {
        if !out.is_empty() {
            out.push(u16::from(b' '));
        }
        out.push(u16::from(b'"'));
        let mut slashes = 0;
        for c in word.encode_wide() {
            if c == u16::from(b'\\') {
                slashes += 1;
            } else {
                if c == u16::from(b'"') {
                    out.extend(std::iter::repeat_n(u16::from(b'\\'), slashes + 1));
                }
                slashes = 0;
            }
            out.push(c);
        }
        out.extend(std::iter::repeat_n(u16::from(b'\\'), slashes));
        out.push(u16::from(b'"'));
    };
    add(program.as_os_str());
    for a in args {
        add(a);
    }
    out.push(0);
    out
}

/// The command's variables: this process's, with the sandbox's temporary folder, and with git told
/// that the folder may belong to another account than the one it runs as.
fn environment(setup: &Setup) -> Vec<u16> {
    let temp = setup.temp();
    let mut vars: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(k, _)| !["TEMP", "TMP", "TMPDIR"].iter().any(|t| k.eq_ignore_ascii_case(t)))
        .collect();
    for k in ["TEMP", "TMP", "TMPDIR"] {
        vars.push((k.into(), temp.clone().into()));
    }
    let count = |v: &(OsString, OsString)| v.0.eq_ignore_ascii_case("GIT_CONFIG_COUNT");
    let n: usize = vars.iter().find(|v| count(v)).and_then(|v| v.1.to_str()?.parse().ok()).unwrap_or(0);
    vars.retain(|v| !count(v));
    vars.push(("GIT_CONFIG_COUNT".into(), (n + 1).to_string().into()));
    vars.push((format!("GIT_CONFIG_KEY_{n}").into(), "safe.directory".into()));
    vars.push((format!("GIT_CONFIG_VALUE_{n}").into(), "*".into()));
    vars.sort_by_key(|(k, _)| k.to_ascii_uppercase());
    let mut out = Vec::new();
    for (k, v) in vars {
        out.extend(k.encode_wide().chain(Some(u16::from(b'='))).chain(v.encode_wide()).chain(Some(0)));
    }
    out.push(0);
    out
}

