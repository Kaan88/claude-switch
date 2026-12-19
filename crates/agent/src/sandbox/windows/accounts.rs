//! The two local accounts the sandbox runs commands as, and their group. Only the elevated setup
//! and removal change anything here.
//!
//! Follows OpenAI Codex's `windows-sandbox-rs/src/setup_provisioning/sandbox_users.rs` at
//! 8aedba0c4f5e0f52abb8e49388d9cc8b1f84ec1e (Apache-2.0), changed: our own names, per Windows
//! user; no membership in Users; sign-ins other than the one the sandbox uses are refused.

#![allow(non_upper_case_globals, reason = "Windows names its own constants in patterns here")]

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, STATUS_OBJECT_NAME_NOT_FOUND};
use windows_sys::Win32::NetworkManagement::NetManagement::{
    LOCALGROUP_INFO_1, LOCALGROUP_MEMBERS_INFO_0, NERR_GroupExists, NERR_GroupNotFound, NERR_Success, NERR_UserExists,
    NERR_UserNotFound, NetLocalGroupAdd, NetLocalGroupAddMembers, NetLocalGroupDel, NetUserAdd, NetUserDel,
    NetUserSetInfo, UF_DONT_EXPIRE_PASSWD, UF_PASSWD_CANT_CHANGE, UF_SCRIPT, USER_INFO_1, USER_INFO_1003,
    USER_PRIV_USER,
};
use windows_sys::Win32::Security::Authentication::Identity::{
    LSA_HANDLE, LSA_OBJECT_ATTRIBUTES, LSA_UNICODE_STRING, LsaAddAccountRights, LsaClose, LsaNtStatusToWinError,
    LsaOpenPolicy, LsaRemoveAccountRights, POLICY_CREATE_ACCOUNT, POLICY_LOOKUP_NAMES,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, RegCloseKey, RegCreateKeyExW,
    RegDeleteKeyValueW, RegSetValueExW,
};

use super::sys::{Res, Sid, account_sid, code, random, wide};

const ERROR_MEMBER_IN_ALIAS: u32 = 1378;
const ERROR_ALIAS_EXISTS: u32 = 1379;
const ERROR_NO_SUCH_ALIAS: u32 = 1376;
/// Windows hides the accounts named here from its sign-in screen.
const HIDDEN: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\SpecialAccounts\UserList";
/// Every way to sign in but the one the sandbox uses (`CreateProcessWithLogonW`, interactive).
const REFUSED: [&str; 4] = [
    "SeDenyNetworkLogonRight",
    "SeDenyBatchLogonRight",
    "SeDenyServiceLogonRight",
    "SeDenyRemoteInteractiveLogonRight",
];

/// A password that meets Windows' rules on kinds of characters.
pub fn new_password() -> Res<String> {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let bytes: [u8; 32] = random()?;
    let mut p: String = bytes.iter().map(|b| char::from(LETTERS[usize::from(b % 64)])).collect();
    p.push_str("aA1-");
    Ok(p)
}

pub fn add_group(name: &str, about: &str) -> Res<()> {
    let (mut n, mut c) = (wide(name), wide(about));
    let info = LOCALGROUP_INFO_1 { lgrpi1_name: n.as_mut_ptr(), lgrpi1_comment: c.as_mut_ptr() };
    // SAFETY: level 1 takes this structure, whose strings outlive the call.
    let r = unsafe { NetLocalGroupAdd(std::ptr::null(), 1, std::ptr::from_ref(&info).cast(), std::ptr::null_mut()) };
    match r {
        NERR_Success | NERR_GroupExists | ERROR_ALIAS_EXISTS => Ok(()),
        r => Err(code("The sandbox's group cannot be made", r)),
    }
}

/// Makes the account, or gives the one a setup made before a new password.
pub fn add_user(name: &str, about: &str, password: &str, group: &str) -> Res<String> {
    let (mut n, mut p, mut c) = (wide(name), wide(password), wide(about));
    let info = USER_INFO_1 {
        usri1_name: n.as_mut_ptr(),
        usri1_password: p.as_mut_ptr(),
        usri1_password_age: 0,
        usri1_priv: USER_PRIV_USER,
        usri1_home_dir: std::ptr::null_mut(),
        usri1_comment: c.as_mut_ptr(),
        usri1_flags: UF_SCRIPT | UF_DONT_EXPIRE_PASSWD | UF_PASSWD_CANT_CHANGE,
        usri1_script_path: std::ptr::null_mut(),
    };
    // SAFETY: level 1 takes this structure, whose strings outlive the call; below, level 1003.
    let r = unsafe { NetUserAdd(std::ptr::null(), 1, std::ptr::from_ref(&info).cast(), std::ptr::null_mut()) };
    match r {
        NERR_Success => {}
        NERR_UserExists => {
            let info = USER_INFO_1003 { usri1003_password: p.as_mut_ptr() };
            // SAFETY: as above.
            let r = unsafe {
                NetUserSetInfo(
                    std::ptr::null(),
                    n.as_ptr(),
                    1003,
                    std::ptr::from_ref(&info).cast(),
                    std::ptr::null_mut(),
                )
            };
            if r != NERR_Success {
                return Err(code("The sandbox account's password cannot be set", r));
            }
        }
        r => return Err(code("The sandbox's account cannot be made", r)),
    }
    let sid = account_sid(name).ok_or("The sandbox's account was made but cannot be found.")?;
    let s = Sid::parse(&sid)?;
    let member = LOCALGROUP_MEMBERS_INFO_0 { lgrmi0_sid: s.ptr() };
    // SAFETY: level 0 takes SIDs.
    let r = unsafe {
        NetLocalGroupAddMembers(std::ptr::null(), wide(group).as_ptr(), 0, std::ptr::from_ref(&member).cast(), 1)
    };
    if r != NERR_Success && r != ERROR_MEMBER_IN_ALIAS {
        return Err(code("The sandbox's account cannot join its group", r));
    }
    rights(&s, true)?;
    hide(name, true)?;
    Ok(sid)
}

/// Whether anything of this name is left in Windows.
pub fn exists(name: &str) -> bool {
    account_sid(name).is_some()
}

pub fn delete_user(name: &str) -> Res<()> {
    if let Some(sid) = account_sid(name) {
        rights(&Sid::parse(&sid)?, false)?;
    }
    hide(name, false)?;
    // SAFETY: a NUL-ended name.
    match unsafe { NetUserDel(std::ptr::null(), wide(name).as_ptr()) } {
        NERR_Success | NERR_UserNotFound => Ok(()),
        r => Err(code("The sandbox's account cannot be removed", r)),
    }
}

pub fn delete_group(name: &str) -> Res<()> {
    // SAFETY: a NUL-ended name.
    match unsafe { NetLocalGroupDel(std::ptr::null(), wide(name).as_ptr()) } {
        NERR_Success | NERR_GroupNotFound | ERROR_NO_SUCH_ALIAS => Ok(()),
        r => Err(code("The sandbox's group cannot be removed", r)),
    }
}

/// Adds [`REFUSED`] to the account, or takes everything Windows noted about its rights away.
fn rights(sid: &Sid, add: bool) -> Res<()> {
    // SAFETY: the policy handle is closed below; the names outlive the calls that take them.
    unsafe {
        let about: LSA_OBJECT_ATTRIBUTES = std::mem::zeroed();
        let mut policy: LSA_HANDLE = std::mem::zeroed();
        let access = (POLICY_CREATE_ACCOUNT | POLICY_LOOKUP_NAMES) as u32;
        let r = LsaOpenPolicy(std::ptr::null(), &about, access, &mut policy);
        if r != 0 {
            return Err(code("The computer's sign-in rules cannot be opened", LsaNtStatusToWinError(r)));
        }
        let r = if add {
            let mut names: Vec<Vec<u16>> = REFUSED.iter().map(wide).collect();
            let list: Vec<LSA_UNICODE_STRING> = names
                .iter_mut()
                .map(|n| LSA_UNICODE_STRING {
                    Length: ((n.len() - 1) * 2) as u16,
                    MaximumLength: (n.len() * 2) as u16,
                    Buffer: n.as_mut_ptr(),
                })
                .collect();
            LsaAddAccountRights(policy, sid.ptr(), list.as_ptr(), list.len() as u32)
        } else {
            LsaRemoveAccountRights(policy, sid.ptr(), 1, std::ptr::null(), 0)
        };
        LsaClose(policy);
        if r != 0 && !(r == STATUS_OBJECT_NAME_NOT_FOUND && !add) {
            return Err(code("The sandbox account's sign-in rules cannot be changed", LsaNtStatusToWinError(r)));
        }
    }
    Ok(())
}

fn hide(name: &str, hide: bool) -> Res<()> {
    let (key, value) = (wide(HIDDEN), wide(name));
    // SAFETY: NUL-ended names, and a DWORD of four bytes; the key is closed.
    unsafe {
        if !hide {
            return match RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), value.as_ptr()) {
                ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
                r => Err(code("The sandbox's account cannot be taken off the sign-in screen's list", r)),
            };
        }
        let mut h: HKEY = std::ptr::null_mut();
        let r = RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut h,
            std::ptr::null_mut(),
        );
        if r != ERROR_SUCCESS {
            return Err(code("The sandbox's account cannot be hidden from the sign-in screen", r));
        }
        let zero = 0u32;
        let r = RegSetValueExW(h, value.as_ptr(), 0, REG_DWORD, std::ptr::from_ref(&zero).cast(), 4);
        RegCloseKey(h);
        if r != ERROR_SUCCESS {
            return Err(code("The sandbox's account cannot be hidden from the sign-in screen", r));
        }
    }
    Ok(())
}
