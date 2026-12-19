//! Small pieces of Win32 the sandbox's parts share: handles, SIDs, wide strings, errors.

use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, LookupAccountNameW, PSECURITY_DESCRIPTOR, PSID, SID_NAME_USE, TOKEN_INFORMATION_CLASS,
    TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub type Res<T> = Result<T, String>;

pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// What Windows says about the last call that failed, with the call's name.
pub fn last(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

pub fn code(what: &str, code: u32) -> String {
    format!("{what}: {} (0x{code:08X})", std::io::Error::from_raw_os_error(code as i32))
}

pub struct Handle(pub HANDLE);

impl Handle {
    /// Takes over a handle a call returned; `None` when the call failed.
    pub fn new(h: HANDLE) -> Option<Handle> {
        (!h.is_null() && h != INVALID_HANDLE_VALUE).then_some(Handle(h))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: owned, and closed once.
        unsafe { CloseHandle(self.0) };
    }
}

// SAFETY: a handle may be used and closed from any thread.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

/// Memory a Win32 call gave with `LocalAlloc`.
pub struct Local(pub *mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: allocated by the system for the caller, freed once.
        unsafe { LocalFree(self.0) };
    }
}

/// A SID, owned.
pub struct Sid(Local);

impl Sid {
    pub fn parse(text: &str) -> Res<Sid> {
        let mut p: PSID = std::ptr::null_mut();
        // SAFETY: a NUL-ended string, and a place for the result.
        if unsafe { ConvertStringSidToSidW(wide(text).as_ptr(), &mut p) } == 0 {
            return Err(last("A security identifier cannot be read"));
        }
        Ok(Sid(Local(p.cast())))
    }

    pub fn ptr(&self) -> PSID {
        self.0.0.cast()
    }
}

/// # Safety
/// `sid` is a valid SID.
pub unsafe fn sid_text(sid: PSID) -> Res<String> {
    let mut p: *mut u16 = std::ptr::null_mut();
    // SAFETY: the caller's SID; the text is freed by `Local`.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut p) == 0 {
            return Err(last("A security identifier cannot be written"));
        }
        let _free = Local(p.cast());
        let len = (0..).take_while(|i| *p.add(*i) != 0).count();
        Ok(String::from_utf16_lossy(std::slice::from_raw_parts(p, len)))
    }
}

/// The SID of a local account or group; `None` when there is none of that name.
pub fn account_sid(name: &str) -> Option<String> {
    // `.\name` would not do here: the computer's name keeps a domain account of the same name out.
    let computer = std::env::var("COMPUTERNAME").ok()?;
    let full = wide(format!("{computer}\\{name}"));
    let (mut sid, mut domain) = ([0u64; 16], [0u16; 256]);
    let (mut sid_len, mut domain_len) = (std::mem::size_of_val(&sid) as u32, domain.len() as u32);
    let mut kind: SID_NAME_USE = 0;
    // SAFETY: the buffers and their lengths agree.
    unsafe {
        let ok = LookupAccountNameW(
            std::ptr::null(),
            full.as_ptr(),
            sid.as_mut_ptr().cast(),
            &mut sid_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut kind,
        );
        if ok == 0 {
            return None;
        }
        sid_text(sid.as_mut_ptr().cast()).ok()
    }
}

/// A token's information, in memory aligned for any of its structures.
pub fn token_info(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Res<Vec<u64>> {
    let mut len = 0u32;
    // SAFETY: the first call asks for the size, the second fills a buffer of it.
    unsafe {
        GetTokenInformation(token, class, std::ptr::null_mut(), 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        if GetTokenInformation(token, class, buf.as_mut_ptr().cast(), len, &mut len) == 0 {
            return Err(last("The process token cannot be read"));
        }
        Ok(buf)
    }
}

pub fn own_token(access: u32) -> Res<Handle> {
    let mut h: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo handle of this process, and a place for the result.
    if unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut h) } == 0 {
        return Err(last("The process token cannot be opened"));
    }
    Handle::new(h).ok_or_else(|| "The process has no token.".into())
}

pub fn token_user(token: HANDLE) -> Res<String> {
    let buf = token_info(token, TokenUser)?;
    // SAFETY: the system filled a TOKEN_USER whose SID points into `buf`.
    unsafe { sid_text((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
}

/// The SID of the account this process runs as.
pub fn own_sid() -> Res<String> {
    token_user(own_token(TOKEN_QUERY)?.0)
}

/// A security descriptor from its text form.
pub struct Descriptor(Local);

impl Descriptor {
    pub fn parse(sddl: &str) -> Res<Descriptor> {
        let mut p: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: a NUL-ended string, and a place for the result; revision 1 is the only one.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(sddl).as_ptr(),
                1,
                &mut p,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(last("A security descriptor cannot be made"));
        }
        Ok(Descriptor(Local(p.cast())))
    }

    pub fn ptr(&self) -> PSECURITY_DESCRIPTOR {
        self.0.0.cast()
    }

    pub fn attributes(&self) -> windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
        windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.ptr().cast(),
            bInheritHandle: 0,
        }
    }
}

/// A path without the `\\?\` that `canonicalize` puts before it, which many programs cannot take as
/// their folder. `None` for a network path, which the sandbox does not cover.
pub fn plain(path: &Path) -> Option<PathBuf> {
    let w: Vec<u16> = path.as_os_str().encode_wide().collect();
    let starts = |s: &str| w.len() >= s.len() && w.iter().zip(s.encode_utf16()).all(|(a, b)| *a == b);
    let rest = if starts(r"\\?\") { &w[4..] } else { &w[..] };
    let drive = rest.len() >= 3 && rest[1] == u16::from(b':') && rest[2] == u16::from(b'\\');
    drive.then(|| PathBuf::from(std::ffi::OsString::from_wide(rest)))
}

/// Random bytes from the system.
pub fn random<const N: usize>() -> Res<[u8; N]> {
    use ring::rand::SecureRandom as _;
    let mut b = [0u8; N];
    ring::rand::SystemRandom::new().fill(&mut b).map_err(|_| "Windows gave no random numbers.".to_owned())?;
    Ok(b)
}

/// A text value under HKEY_LOCAL_MACHINE.
pub fn registry_text(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let mut buf = [0u16; 256];
    let mut size = std::mem::size_of_val(&buf) as u32;
    // SAFETY: NUL-ended names, and a buffer of the size given.
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(key).as_ptr(),
            wide(value).as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let len = buf.iter().position(|c| *c == 0)?;
    (r == 0).then(|| String::from_utf16_lossy(&buf[..len]))
}
