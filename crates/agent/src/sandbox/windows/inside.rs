//! The part that runs as the sandbox's account: it checks that the network block holds, gives
//! itself a window station and a restricted token, and starts the command with them.
//!
//! The restricted token follows OpenAI Codex's `windows-sandbox-rs/src/token.rs` at
//! 8aedba0c4f5e0f52abb8e49388d9cc8b1f84ec1e (Apache-2.0), changed as docs/NATIVE-WINDOWS-SANDBOX.md says.

use std::ffi::c_void;
use std::io::Read as _;
use std::net::{TcpStream, UdpSocket};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, GENERIC_READ, HANDLE, SetHandleInformation, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{SE_KERNEL_OBJECT, SetSecurityInfo};
use windows_sys::Win32::Security::{
    ACL, CreateRestrictedToken, DACL_SECURITY_INFORMATION, DISABLE_MAX_PRIVILEGE, GetSecurityDescriptorDacl, LUA_TOKEN,
    PROTECTED_DACL_SECURITY_INFORMATION, SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DEFAULT_DACL, TOKEN_DUPLICATE,
    TOKEN_GROUPS, TOKEN_QUERY, TokenDefaultDacl, TokenGroups, WRITE_RESTRICTED,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::StationsAndDesktops::{
    CreateDesktopW, CreateWindowStationW, GetUserObjectInformationW, SetProcessWindowStation, UOI_NAME,
};
use windows_sys::Win32::System::SystemServices::SE_GROUP_LOGON_ID;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

use super::job::Job;
use super::sys::{Descriptor, Handle, Res, Sid, last, own_token, sid_text, token_info, token_user, wide};

/// What the launcher asks for, as JSON on standard input.
pub struct Request {
    /// The program's full path, and the whole command line.
    pub program: Vec<u16>,
    pub line: Vec<u16>,
    pub env: Vec<u16>,
    pub cwd: Vec<u16>,
    /// The SIDs whose folders this command may write in.
    pub may: Vec<String>,
    /// Where the launcher listens, when the network must be off: connecting there must fail.
    pub probe: Option<u16>,
    pub restrict: Vec<String>,
    pub disable: Vec<String>,
}

impl Request {
    pub fn write(&self) -> Vec<u8> {
        serde_json::json!({
            "program": self.program, "line": self.line, "env": self.env, "cwd": self.cwd,
            "may": self.may, "probe": self.probe, "restrict": self.restrict, "disable": self.disable,
        })
        .to_string()
        .into_bytes()
    }

    fn read() -> Res<Request> {
        let mut text = Vec::new();
        std::io::stdin().read_to_end(&mut text).map_err(|e| format!("The request cannot be read: {e}"))?;
        let v: serde_json::Value = serde_json::from_slice(&text).map_err(|e| format!("The request is broken: {e}"))?;
        let wide = |k: &str| -> Res<Vec<u16>> {
            v[k].as_array()
                .and_then(|a| a.iter().map(|n| n.as_u64().and_then(|n| u16::try_from(n).ok())).collect())
                .ok_or_else(|| format!("The request has no {k}."))
        };
        let texts = |k: &str| -> Vec<String> {
            v[k].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default()
        };
        // Null is said, not left out: a request that does not say leaves the check on.
        let probe = match &v["probe"] {
            serde_json::Value::Null if v.get("probe").is_some() => None,
            p => Some(p.as_u64().and_then(|p| u16::try_from(p).ok()).ok_or("The request has no probe.")?),
        };
        Ok(Request {
            program: wide("program")?,
            line: wide("line")?,
            env: wide("env")?,
            cwd: wide("cwd")?,
            may: texts("may"),
            probe,
            restrict: texts("restrict"),
            disable: texts("disable"),
        })
    }
}

pub fn run() -> Res<i32> {
    let request = Request::read()?;
    if request.may.is_empty() {
        return Err("The request names no folder.".into());
    }
    if let Some(port) = request.probe {
        no_network(port)?;
    }
    let base = own_token(
        TOKEN_DUPLICATE
            | TOKEN_QUERY
            | TOKEN_ASSIGN_PRIMARY
            | TOKEN_ADJUST_DEFAULT
            | TOKEN_ADJUST_SESSIONID
            | TOKEN_ADJUST_PRIVILEGES,
    )?;
    let logon = logon_sid(base.0)?;
    let user = token_user(base.0)?;
    close_to_others(&user)?;
    let token = restricted(&base, &request, &logon, &user)?;
    let station = Station::new(&logon)?;
    start(&request, &token, &station)
}

/// The network block is there and works: this account's sockets are refused by Windows itself. A
/// connection that gets through, or fails for another reason, stops the command from running.
fn no_network(port: u16) -> Res<()> {
    const WSAEACCES: i32 = 10013;
    let refused = |r: std::io::Result<()>, what: &str| match r {
        Err(e) if e.raw_os_error() == Some(WSAEACCES) => Ok(()),
        Err(e) => Err(format!("the network block cannot be checked ({what}: {e}); set the sandbox up again in Settings")),
        Ok(()) => Err(format!("the network block is not in force ({what} worked); set the sandbox up again in Settings")),
    };
    let at = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    refused(TcpStream::connect_timeout(&at, Duration::from_secs(5)).map(drop), "a TCP connection")?;
    refused(UdpSocket::bind("127.0.0.1:0").and_then(|s| s.send_to(b"x", at)).map(drop), "a UDP packet")
}

fn logon_sid(token: HANDLE) -> Res<String> {
    let buf = token_info(token, TokenGroups)?;
    // SAFETY: the system filled a TOKEN_GROUPS whose SIDs point into `buf`.
    unsafe {
        let groups = buf.as_ptr().cast::<TOKEN_GROUPS>();
        let first = std::ptr::addr_of!((*groups).Groups).cast::<SID_AND_ATTRIBUTES>();
        for i in 0..(*groups).GroupCount as usize {
            let g = &*first.add(i);
            if g.Attributes & SE_GROUP_LOGON_ID as u32 == SE_GROUP_LOGON_ID as u32 {
                return sid_text(g.Sid);
            }
        }
    }
    Err("The sandbox's sign-in has no identity.".into())
}

/// This process runs with the account's whole token, so no sandboxed command may touch it.
fn close_to_others(_user: &str) -> Res<()> {
    let sd = Descriptor::parse("D:P(A;;GA;;;SY)(A;;0x1000;;;OW)")?;
    let (mut present, mut default, mut dacl) = (0, 0, std::ptr::null_mut::<ACL>());
    // SAFETY: the list points into `sd`, which outlives the call that sets it.
    unsafe {
        if GetSecurityDescriptorDacl(sd.ptr(), &mut present, &mut dacl, &mut default) == 0 {
            return Err(last("A security descriptor cannot be read"));
        }
        let what = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
        let r = SetSecurityInfo(
            GetCurrentProcess(),
            SE_KERNEL_OBJECT,
            what,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null_mut(),
        );
        if r != 0 {
            return Err(super::sys::code("The sandbox's helper cannot protect itself", r));
        }
    }
    Ok(())
}

fn attributes(sids: &[Sid]) -> Vec<SID_AND_ATTRIBUTES> {
    sids.iter().map(|s| SID_AND_ATTRIBUTES { Sid: s.ptr(), Attributes: 0 }).collect()
}

fn restricted(base: &Handle, request: &Request, logon: &str, user: &str) -> Res<Handle> {
    let name = |s: &String| match s.as_str() {
        "logon" => logon.to_owned(),
        "user" => user.to_owned(),
        _ => s.clone(),
    };
    let restrict =
        request.may.iter().chain(&request.restrict).map(|s| Sid::parse(&name(s))).collect::<Res<Vec<_>>>()?;
    let disable = request.disable.iter().map(|s| Sid::parse(&name(s))).collect::<Res<Vec<_>>>()?;
    let (restrict_a, disable_a) = (attributes(&restrict), attributes(&disable));
    let mut h: HANDLE = std::ptr::null_mut();
    // SAFETY: the lists and the SIDs they point at outlive the call.
    let ok = unsafe {
        CreateRestrictedToken(
            base.0,
            DISABLE_MAX_PRIVILEGE | LUA_TOKEN | WRITE_RESTRICTED,
            disable_a.len() as u32,
            disable_a.as_ptr(),
            0,
            std::ptr::null(),
            restrict_a.len() as u32,
            restrict_a.as_ptr(),
            &mut h,
        )
    };
    if ok == 0 {
        return Err(last("The restricted token cannot be made"));
    }
    let token = Handle::new(h).ok_or("The restricted token cannot be made.")?;
    // What the command makes without saying who may use it (its processes, pipes, shared memory)
    // is open to this one sign-in only, and its owner cannot open it further.
    let sd = Descriptor::parse(&format!("D:(A;;GA;;;{logon})(A;;GA;;;SY)(A;;RC;;;OW)"))?;
    let (mut present, mut default, mut dacl) = (0, 0, std::ptr::null_mut::<ACL>());
    // SAFETY: the list points into `sd`, which outlives the call that copies it.
    unsafe {
        if GetSecurityDescriptorDacl(sd.ptr(), &mut present, &mut dacl, &mut default) == 0 {
            return Err(last("A security descriptor cannot be read"));
        }
        let info = TOKEN_DEFAULT_DACL { DefaultDacl: dacl };
        let size = std::mem::size_of::<TOKEN_DEFAULT_DACL>() as u32;
        if SetTokenInformation(token.0, TokenDefaultDacl, std::ptr::from_ref(&info).cast(), size) == 0 {
            return Err(last("The restricted token cannot be set up"));
        }
    }
    Ok(token)
}

/// A window station and desktop of the command's own: not the user's, so there is no clipboard,
/// no window and no keyboard to reach. Kept until the command ends.
struct Station {
    name: Vec<u16>,
}

impl Station {
    fn new(logon: &str) -> Res<Station> {
        let sd = Descriptor::parse(&format!("D:P(A;;GA;;;{logon})"))?;
        let sa = sd.attributes();
        // SAFETY: plain calls; the handles live as long as this process, as they must.
        unsafe {
            let station = CreateWindowStationW(std::ptr::null(), 0, 0x000F_037F, &sa);
            if station.is_null() {
                return Err(last("A window station for the command cannot be made"));
            }
            if SetProcessWindowStation(station) == 0 {
                return Err(last("The command's window station cannot be used"));
            }
            let desktop = CreateDesktopW(
                wide("command").as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0x000F_01FF,
                &sa,
            );
            if desktop.is_null() {
                return Err(last("A desktop for the command cannot be made"));
            }
            let mut buf = [0u16; 256];
            let size = std::mem::size_of_val(&buf) as u32;
            if GetUserObjectInformationW(station, UOI_NAME, buf.as_mut_ptr().cast(), size, std::ptr::null_mut()) == 0 {
                return Err(last("The command's window station has no name"));
            }
            let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
            let mut name = buf[..len].to_vec();
            name.extend(wide(r"\command"));
            Ok(Station { name })
        }
    }
}

/// The only handles the command gets: nothing to read, and where its output goes.
fn std_handles() -> Res<[Handle; 3]> {
    let copy = |which| {
        let mut h: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicates one of this process's own handles, inheritable.
        let ok = unsafe {
            let me = GetCurrentProcess();
            DuplicateHandle(me, GetStdHandle(which), me, &mut h, 0, 1, DUPLICATE_SAME_ACCESS)
        };
        if ok == 0 { Err(last("The command's output cannot be set up")) } else { Ok(Handle(h)) }
    };
    // SAFETY: opens the null device; made inheritable below.
    let nul = unsafe {
        CreateFileW(
            wide(r"\\.\NUL").as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    let nul = Handle::new(nul).ok_or_else(|| last("The null device cannot be opened"))?;
    // SAFETY: an open handle; 1 is HANDLE_FLAG_INHERIT.
    if unsafe { SetHandleInformation(nul.0, 1, 1) } == 0 {
        return Err(last("The null device cannot be handed on"));
    }
    Ok([nul, copy(STD_OUTPUT_HANDLE)?, copy(STD_ERROR_HANDLE)?])
}

fn start(request: &Request, token: &Handle, station: &Station) -> Res<i32> {
    let handles = std_handles()?;
    let list = [handles[0].0, handles[1].0, handles[2].0];
    let job = Job::new(true)?;
    let (mut line, mut desktop) = (request.line.clone(), station.name.clone());
    // SAFETY: the attribute list is sized by the system, filled and deleted here; every buffer
    // outlives the call that starts the process.
    unsafe {
        let mut size = 0usize;
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
        let mut attrs = vec![0u64; size.div_ceil(8)];
        let attrs = attrs.as_mut_ptr().cast::<c_void>();
        if InitializeProcThreadAttributeList(attrs, 1, 0, &mut size) == 0 {
            return Err(last("The command cannot be prepared"));
        }
        let set = UpdateProcThreadAttribute(
            attrs,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            list.as_ptr().cast(),
            std::mem::size_of_val(&list),
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        if set == 0 {
            return Err(last("The command's handles cannot be limited"));
        }
        let mut si: STARTUPINFOEXW = std::mem::zeroed();
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.lpDesktop = desktop.as_mut_ptr();
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = list[0];
        si.StartupInfo.hStdOutput = list[1];
        si.StartupInfo.hStdError = list[2];
        si.lpAttributeList = attrs;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let ok = CreateProcessAsUserW(
            token.0,
            request.program.as_ptr(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            request.env.as_ptr().cast(),
            request.cwd.as_ptr(),
            &si.StartupInfo,
            &mut pi,
        );
        let failed = (ok == 0).then(|| last(&String::from_utf16_lossy(&request.program[..request.program.len() - 1])));
        DeleteProcThreadAttributeList(attrs);
        if let Some(why) = failed {
            return Err(why);
        }
        let (process, thread) = (Handle(pi.hProcess), Handle(pi.hThread));
        if let Err(why) = job.take(process.0) {
            TerminateProcess(process.0, 1);
            return Err(why);
        }
        drop(handles);
        ResumeThread(thread.0);
        if WaitForSingleObject(process.0, INFINITE) != WAIT_OBJECT_0 {
            return Err(last("The command cannot be waited for"));
        }
        let mut code = 1u32;
        GetExitCodeProcess(process.0, &mut code);
        // Whatever it left running ends with the job, when this process ends.
        Ok(code as i32)
    }
}
