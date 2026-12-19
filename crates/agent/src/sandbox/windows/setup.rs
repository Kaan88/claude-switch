//! Setting the sandbox up and taking it away again: the user's half, which asks Windows for an
//! administrator's right once, and the elevated half, which makes or removes the accounts, the
//! network block and the folder under ProgramData. The two talk over a pipe, so that no password
//! is on a command line or in a file that is not encrypted.

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use windows_sys::Win32::Foundation::{ERROR_CANCELLED, ERROR_PIPE_CONNECTED, GetLastError, HANDLE};
use windows_sys::Win32::Security::{TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    GetProcessId, INFINITE, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    TerminateProcess, WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{SEE_MASK_NO_CONSOLE, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use super::acl::{self, READ};
use super::state::{Changes, Open, Place, Setup, helper_in, instance, lock, save_passwords};
use super::sys::{Descriptor, Handle, Res, Sid, account_sid, last, own_sid, own_token, random, token_info, token_user, wide};
use super::{FLAG, accounts, launch, wfp};

fn elevated() -> Res<bool> {
    let buf = token_info(own_token(TOKEN_QUERY)?.0, TokenElevation)?;
    // SAFETY: the system filled a TOKEN_ELEVATION.
    Ok(unsafe { (*buf.as_ptr().cast::<TOKEN_ELEVATION>()).TokenIsElevated != 0 })
}

/// Sets the sandbox up, letting its accounts read `reads`. When a step fails, what was made is
/// taken away again.
pub fn set_up(reads: &[PathBuf]) -> Res<()> {
    let place = Place::own()?;
    // An earlier setup's changes to the user's folders name accounts that are about to change.
    undo_changes(&place)?;
    let (offline, online) = (accounts::new_password()?, accounts::new_password()?);
    ask(&json!({"do": "set up", "user": place.user, "instance": instance(), "offline": offline, "online": online}))?;
    let done = finish(&place, reads, &offline, &online);
    if let Err(why) = done {
        let undone = remove();
        return Err(match undone {
            Ok(()) => format!("{why}. What was set up has been removed again"),
            Err(e) => format!("{why}. Removing what was set up failed too: {e}"),
        });
    }
    Ok(())
}

fn finish(place: &Place, reads: &[PathBuf], offline: &str, online: &str) -> Res<()> {
    let setup = Setup::load(place)?;
    save_passwords(&setup.root, offline, online)?;
    {
        let _held = lock(&setup.root)?;
        let group = Sid::parse(&setup.group)?;
        let mut changes = Changes { group: setup.group.clone(), ..Changes::load(&setup.root)? };
        for path in reads.iter().filter(|p| p.exists()) {
            changes.reads.push(path.clone());
            changes.save(&setup.root)?;
            acl::grant(path, &[(&group, READ)])?;
            launch::let_pass(&setup, &mut changes, path, &group)?;
        }
    }
    super::try_out()
}

/// Takes everything the setup made away, and every change to the permissions of the user's files.
pub fn remove() -> Res<()> {
    let place = Place::own()?;
    undo_changes(&place)?;
    ask(&json!({"do": "remove", "user": place.user, "instance": instance()}))
}

fn undo_changes(place: &Place) -> Res<()> {
    let root = place.root()?;
    if !root.join("user").exists() {
        return Ok(());
    }
    let _held = lock(&root)?;
    let mut changes = Changes::load(&root)?;
    if changes.group.is_empty() {
        return Ok(());
    }
    let group = Sid::parse(&changes.group)?;
    let mut left = Vec::new();
    let mut undo = |path: &Path, r: Res<()>| -> bool {
        let done = r.is_ok() || !path.exists();
        if let Err(why) = r
            && !done
        {
            left.push(why);
        }
        !done
    };
    changes.folders.retain(|Open { path: p, sid, .. }| {
        undo(p, Sid::parse(sid).and_then(|sid| if p.exists() { acl::revoke(p, &[&group, &sid]) } else { Ok(()) }))
    });
    changes.reads.retain(|p| undo(p, if p.exists() { acl::revoke(p, &[&group]) } else { Ok(()) }));
    changes.passes.retain(|p| undo(p, if p.exists() { acl::set_alone(p, &group, None) } else { Ok(()) }));
    changes.save(&root)?;
    if left.is_empty() { Ok(()) } else { Err(format!("some permissions could not be taken back: {}", left.join("; "))) }
}

/// Has the elevated half do `request`: in this process when it is elevated already, else in one
/// started for it.
fn ask(request: &Value) -> Res<()> {
    if elevated()? {
        return work(request);
    }
    let name = format!(r"\\.\pipe\claude-switch-sandbox-{:032x}", u128::from_le_bytes(random()?));
    let user = own_sid()?;
    let sd = Descriptor::parse(&format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{user})"))?;
    // SAFETY: the name and the descriptor outlive the call; the pipe is owned below.
    let pipe = unsafe {
        CreateNamedPipeW(
            wide(&name).as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65536,
            65536,
            0,
            &sd.attributes(),
        )
    };
    let Some(pipe) = Handle::new(pipe) else { return Err(last("The setup cannot be started")) };
    let helper = super::helper()?;
    let (file, args, verb) = (wide(&helper), wide(format!("{FLAG} elevated {name}")), wide("runas"));
    // SAFETY: an all-zero structure is valid; its strings outlive the call.
    let process = unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NO_CONSOLE;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = args.as_ptr();
        info.nShow = SW_HIDE;
        if ShellExecuteExW(&mut info) == 0 {
            if GetLastError() == ERROR_CANCELLED {
                return Err("Windows was not given permission to make the change".into());
            }
            return Err(last("The setup cannot be started as administrator"));
        }
        Handle::new(info.hProcess).ok_or("The setup did not start.")?
    };
    connect(&pipe, &process, &name)?;
    let raw = pipe.0;
    std::mem::forget(pipe);
    // SAFETY: the handle is given over to the file, which closes it.
    let mut pipe = unsafe { File::from_raw_handle(raw) };
    let lost = |e| format!("The setup stopped before it was done: {e}");
    send(&mut pipe, request.to_string().as_bytes()).map_err(lost)?;
    let answer = receive(&mut pipe).map_err(lost)?;
    // SAFETY: an open process handle.
    unsafe { WaitForSingleObject(process.0, 30_000) };
    match serde_json::from_slice::<Value>(&answer) {
        Ok(v) if v["ok"] == true => Ok(()),
        Ok(v) => Err(v["why"].as_str().unwrap_or("The setup failed.").to_owned()),
        Err(_) => Err("The setup gave no answer.".into()),
    }
}

/// Waits until the program just started is on the pipe, and it alone.
fn connect(pipe: &Handle, process: &Handle, name: &str) -> Res<()> {
    struct Raw(HANDLE);
    // SAFETY: only used for one call on another thread, while this function holds the handle.
    unsafe impl Send for Raw {}
    let raw = Raw(pipe.0);
    let waiter = std::thread::spawn(move || {
        let raw = raw;
        // SAFETY: an open pipe handle; the caller joins this thread before closing it.
        unsafe { ConnectNamedPipe(raw.0, std::ptr::null_mut()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED }
    });
    let both = [waiter.as_raw_handle() as HANDLE, process.0];
    // SAFETY: two open handles.
    let first = unsafe { WaitForMultipleObjects(2, both.as_ptr(), 0, INFINITE) };
    if first != 0 {
        // It ended without a word: this connection lets the waiting thread go.
        let _ = File::options().read(true).write(true).open(name);
        let _ = waiter.join();
        return Err("The setup ended before it began".into());
    }
    if !waiter.join().unwrap_or(false) {
        return Err("The setup could not be reached".into());
    }
    let mut pid = 0;
    // SAFETY: open handles, and a place for the result.
    let known = unsafe { GetNamedPipeClientProcessId(pipe.0, &mut pid) != 0 && pid == GetProcessId(process.0) };
    if known { Ok(()) } else { Err("Another program answered in the setup's place".into()) }
}

fn send(to: &mut File, text: &[u8]) -> std::io::Result<()> {
    to.write_all(&(text.len() as u32).to_le_bytes())?;
    to.write_all(text)
}

fn receive(from: &mut File) -> std::io::Result<Vec<u8>> {
    let mut len = [0; 4];
    from.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > 65536 {
        return Err(std::io::Error::other("too long"));
    }
    let mut text = vec![0; len];
    from.read_exact(&mut text)?;
    Ok(text)
}

/// The elevated process: one request from the pipe, done, and answered.
pub fn serve(name: &str) -> Res<()> {
    use std::os::windows::fs::OpenOptionsExt as _;
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
    if !name.starts_with(r"\\.\pipe\claude-switch-sandbox-") {
        return Err("Not a setup pipe.".into());
    }
    // The other side may know who this is, but not act as it.
    let mut pipe = File::options()
        .read(true)
        .write(true)
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(name)
        .map_err(|e| format!("The setup's pipe cannot be opened: {e}"))?;
    let text = receive(&mut pipe).map_err(|e| format!("The setup's request cannot be read: {e}"))?;
    let done = serde_json::from_slice::<Value>(&text).map_err(|_| "The setup's request is broken.".to_owned());
    let answer = match done.and_then(|r| work(&r)) {
        Ok(()) => json!({"ok": true}),
        Err(why) => json!({"ok": false, "why": why}),
    };
    send(&mut pipe, answer.to_string().as_bytes()).map_err(|e| format!("The setup's answer cannot be sent: {e}"))
}

fn work(request: &Value) -> Res<()> {
    let text = |k: &str| request[k].as_str().ok_or_else(|| "The setup's request is broken.".to_owned());
    let user = text("user")?;
    Sid::parse(user)?;
    let place = Place::of(user, text("instance")?);
    match text("do")? {
        "set up" => {
            let made = make(&place, text("offline")?, text("online")?);
            if made.is_err() {
                let _ = unmake(&place);
            }
            made
        }
        "remove" => unmake(&place),
        _ => Err("The setup's request is broken.".into()),
    }
}

fn make(place: &Place, offline: &str, online: &str) -> Res<()> {
    let root = place.root()?;
    // Whatever was there is replaced, so nothing another program left in it counts.
    clear(&root)?;
    let parent = Place::parent()?;
    folder(&parent, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x1200a9;;;BU)")?;
    folder(&root, &format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x1200a9;;;{0})", place.user))?;

    let group_name = place.group();
    accounts::add_group(&group_name, "Claude Switch runs sandboxed commands as this group's accounts")?;
    let group = account_sid(&group_name).ok_or("The sandbox's group was made but cannot be found.")?;
    let about = "Claude Switch runs sandboxed commands as this account";
    let off = accounts::add_user(&place.account(false), about, offline, &group_name)?;
    let on = accounts::add_user(&place.account(true), about, online, &group_name)?;
    wfp::install(&place.id, &off)?;

    let admins = "(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
    let user = &place.user;
    folder(&root, &format!("D:P{admins}(A;;0x1200a9;;;{user})(A;;0x1200a9;;;{group})(A;OI;0x120089;;;{user})"))?;
    folder(&root.join("bin"), &format!("D:P{admins}(A;OICI;0x1200a9;;;{user})(A;OICI;0x1200a9;;;{group})"))?;
    folder(&root.join("tmp"), &format!("D:P{admins}(A;OICI;FA;;;{user})(A;OICI;0x1301bf;;;{group})"))?;
    folder(&root.join("user"), &format!("D:P{admins}(A;OICI;FA;;;{user})"))?;
    let me = std::env::current_exe().map_err(|e| format!("The sandbox's helper cannot be found: {e}"))?;
    std::fs::copy(&me, helper_in(&root)).map_err(|e| format!("The sandbox's helper cannot be copied: {e}"))?;
    // Last: without this file there is no setup.
    std::fs::write(root.join("setup.json"), Setup::text(place, &group, &off, &on))
        .map_err(|e| format!("The setup cannot be written down: {e}"))
}

fn unmake(place: &Place) -> Res<()> {
    let root = place.root()?;
    let _ = std::fs::remove_file(root.join("setup.json"));
    let names = [place.account(false), place.account(true)];
    let sids: Vec<String> = names.iter().filter_map(|n| account_sid(n)).collect();
    end_processes(&sids);
    let mut left = Vec::new();
    for n in &names {
        left.extend(accounts::delete_user(n).err());
    }
    left.extend(accounts::delete_group(&place.group()).err());
    // The accounts first: while one is there, its network block is too.
    if left.is_empty() {
        left.extend(wfp::remove(&place.id).err());
    }
    left.extend(clear(&root).err());
    // Only when no other user's sandbox is in it.
    let _ = std::fs::remove_dir(Place::parent()?);
    if left.is_empty() { Ok(()) } else { Err(left.join("; ")) }
}

/// A folder with exactly these permissions, owned by the administrators.
fn folder(path: &Path, sddl: &str) -> Res<()> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| !m.is_dir() || m.file_type().is_symlink()) {
        return Err(format!("{} is in the way.", path.display()));
    }
    if !path.exists() {
        std::fs::create_dir(path).map_err(|e| format!("{} cannot be made: {e}", path.display()))?;
    }
    acl::set_whole(path, &Descriptor::parse(&format!("O:BA{sddl}"))?)
}

fn clear(root: &Path) -> Res<()> {
    // A program that just ended can hold its file for a moment.
    for _ in 0..20 {
        match std::fs::remove_dir_all(root) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(250)),
        }
    }
    std::fs::remove_dir_all(root).map_err(|e| format!("{} cannot be removed: {e}", root.display()))
}

/// Ends every process that runs as one of the accounts.
fn end_processes(sids: &[String]) {
    // SAFETY: plain calls on handles owned here, and a structure of the size it says.
    unsafe {
        let Some(list) = Handle::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)) else { return };
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(list.0, &mut e) != 0;
        while more {
            if let Some(p) = Handle::new(OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
                0,
                e.th32ProcessID,
            )) {
                let mut t: HANDLE = std::ptr::null_mut();
                if OpenProcessToken(p.0, TOKEN_QUERY, &mut t) != 0 {
                    let t = Handle(t);
                    if token_user(t.0).is_ok_and(|u| sids.contains(&u)) {
                        TerminateProcess(p.0, 1);
                    }
                }
            }
            more = Process32NextW(list.0, &mut e) != 0;
        }
    }
}

