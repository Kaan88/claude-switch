//! Permissions on files and folders: adding and removing entries of our own SIDs, and nothing else.

use std::ffi::c_void;
use std::path::Path;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::Security::Authorization::{
    EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, GetSecurityInfo, REVOKE_ACCESS, SE_FILE_OBJECT,
    SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
    GetSecurityDescriptorControl, InitializeSecurityDescriptor, OBJECT_INHERIT_ACE, PSECURITY_DESCRIPTOR,
    SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED, SECURITY_DESCRIPTOR, SetKernelObjectSecurity,
    SetSecurityDescriptorControl, SetSecurityDescriptorDacl,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_EXECUTE,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_TRAVERSE, OPEN_EXISTING, READ_CONTROL, SYNCHRONIZE, WRITE_DAC,
};

use super::sys::{Handle, Local, Res, Sid, code, last, wide};

/// Reading, and starting programs.
pub const READ: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
/// Reading, writing, making and deleting; not changing permissions or the owner.
pub const WRITE: u32 = READ | FILE_GENERIC_WRITE | DELETE;
/// Seeing that a folder is there, not what is in it: what programs need that look at each folder
/// on the way to a file.
pub const PASS: u32 = FILE_READ_ATTRIBUTES | FILE_TRAVERSE | READ_CONTROL | SYNCHRONIZE;

/// The part of [`PASS`] that matters, which others may have given already.
pub const SEEN: u32 = FILE_READ_ATTRIBUTES | FILE_TRAVERSE;

const INHERIT: u32 = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;

fn entry(sid: &Sid, mask: u32, inherit: u32, mode: i32) -> EXPLICIT_ACCESS_W {
    EXPLICIT_ACCESS_W {
        grfAccessPermissions: mask,
        grfAccessMode: mode,
        grfInheritance: inherit,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: sid.ptr().cast(),
        },
    }
}

/// A file's access list, and the descriptor that holds it.
fn read(path: &Path) -> Res<(*mut ACL, Local)> {
    let (mut dacl, mut sd): (*mut ACL, PSECURITY_DESCRIPTOR) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: places for the results; the list points into the descriptor, which `Local` frees.
    let r = unsafe {
        GetNamedSecurityInfoW(
            wide(path).as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    let sd = Local(sd.cast());
    if r != ERROR_SUCCESS {
        return Err(code(&format!("The permissions of {} cannot be read", path.display()), r));
    }
    if dacl.is_null() {
        return Err(format!("{} is open to everyone (it has no access list).", path.display()));
    }
    Ok((dacl, sd))
}

fn changed(path: &Path, old: *mut ACL, entries: &[EXPLICIT_ACCESS_W]) -> Res<Local> {
    let mut new: *mut ACL = std::ptr::null_mut();
    // SAFETY: the entries and the old list outlive the call; the new list is freed by `Local`.
    let r = unsafe { SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), old, &mut new) };
    if r != ERROR_SUCCESS {
        return Err(code(&format!("New permissions for {} cannot be made", path.display()), r));
    }
    Ok(Local(new.cast::<c_void>()))
}

fn write(path: &Path, dacl: &Local) -> Res<()> {
    // SAFETY: a list this module made. What is under a folder takes its inherited entries over.
    let r = unsafe {
        SetNamedSecurityInfoW(
            wide(path).as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl.0.cast(),
            std::ptr::null_mut(),
        )
    };
    if r != ERROR_SUCCESS {
        return Err(code(&format!("The permissions of {} cannot be changed", path.display()), r));
    }
    Ok(())
}

/// Gives each SID its rights on a file, or on a folder and everything in it.
pub fn grant(path: &Path, rights: &[(&Sid, u32)]) -> Res<()> {
    let inherit = if path.is_dir() { INHERIT } else { 0 };
    let (old, _sd) = read(path)?;
    let entries: Vec<_> = rights.iter().map(|(sid, mask)| entry(sid, *mask, inherit, GRANT_ACCESS)).collect();
    write(path, &changed(path, old, &entries)?)
}

/// Takes every entry of the SIDs away again, from what inherited them too.
pub fn revoke(path: &Path, sids: &[&Sid]) -> Res<()> {
    let (old, _sd) = read(path)?;
    let entries: Vec<_> = sids.iter().map(|sid| entry(sid, 0, 0, REVOKE_ACCESS)).collect();
    write(path, &changed(path, old, &entries)?)
}

/// Whether the file itself gives `sid` all of `mask`.
pub fn has(path: &Path, sid: &Sid, mask: u32) -> Res<bool> {
    let (dacl, _sd) = read(path)?;
    let mut got = 0;
    // SAFETY: the list is valid while `_sd` lives; GetAce gives pointers into it.
    unsafe {
        for i in 0..u32::from((*dacl).AceCount) {
            let mut ace: *mut c_void = std::ptr::null_mut();
            if GetAce(dacl, i, &mut ace) == 0 {
                return Err(last("An access list cannot be read"));
            }
            let head = &*ace.cast::<ACE_HEADER>();
            let applies = u32::from(head.AceFlags) & windows_sys::Win32::Security::INHERIT_ONLY_ACE == 0;
            if head.AceType == 0 && applies {
                let a = ace.cast::<ACCESS_ALLOWED_ACE>();
                if EqualSid(std::ptr::addr_of_mut!((*a).SidStart).cast(), sid.ptr()) != 0 {
                    got |= (*a).Mask;
                }
            }
        }
    }
    Ok(got & mask == mask)
}

/// Changes only the folder's own list, for a folder on the way to one the sandbox uses. The usual
/// call walks everything under it, which for a profile folder is the whole profile.
pub fn set_alone(path: &Path, sid: &Sid, mask: Option<u32>) -> Res<()> {
    // SAFETY: plain calls on a handle and buffers this function owns.
    unsafe {
        let h = CreateFileW(
            wide(path).as_ptr(),
            READ_CONTROL | WRITE_DAC,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        );
        let Some(h) = Handle::new(h) else {
            return Err(last(&format!("{} cannot be opened to change its permissions", path.display())));
        };
        let (mut dacl, mut sd): (*mut ACL, PSECURITY_DESCRIPTOR) = (std::ptr::null_mut(), std::ptr::null_mut());
        let r = GetSecurityInfo(
            h.0,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        );
        let _sd = Local(sd.cast());
        if r != ERROR_SUCCESS || dacl.is_null() {
            return Err(code(&format!("The permissions of {} cannot be read", path.display()), r));
        }
        let (mut control, mut revision) = (0u16, 0u32);
        GetSecurityDescriptorControl(sd, &mut control, &mut revision);
        let e = match mask {
            Some(mask) => entry(sid, mask, 0, GRANT_ACCESS),
            None => entry(sid, 0, 0, REVOKE_ACCESS),
        };
        let new = changed(path, dacl, &[e])?;
        let mut out: SECURITY_DESCRIPTOR = std::mem::zeroed();
        let out = std::ptr::from_mut(&mut out).cast();
        if InitializeSecurityDescriptor(out, 1) == 0 || SetSecurityDescriptorDacl(out, 1, new.0.cast(), 0) == 0 {
            return Err(last("A security descriptor cannot be made"));
        }
        // The list keeps saying how it came about: whether it inherits from the folder above.
        let keep = control & (SE_DACL_AUTO_INHERITED | SE_DACL_PROTECTED);
        SetSecurityDescriptorControl(out, SE_DACL_AUTO_INHERITED | SE_DACL_PROTECTED, keep);
        if SetKernelObjectSecurity(h.0, DACL_SECURITY_INFORMATION, out) == 0 {
            return Err(last(&format!("The permissions of {} cannot be changed", path.display())));
        }
    }
    Ok(())
}

/// Whether everyone on this computer may already look at the folder itself.
pub fn public(path: &Path) -> Res<bool> {
    for who in ["S-1-1-0", "S-1-5-11", "S-1-5-32-545"] {
        if has(path, &Sid::parse(who)?, SEEN)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Replaces owner and access list with the descriptor's, for a folder of the sandbox's own.
pub fn set_whole(path: &Path, sd: &super::sys::Descriptor) -> Res<()> {
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION,
    };
    let (mut present, mut default, mut dacl) = (0, 0, std::ptr::null_mut::<ACL>());
    let mut owner = std::ptr::null_mut();
    // SAFETY: both point into `sd`, which outlives the call that uses them.
    let r = unsafe {
        if GetSecurityDescriptorDacl(sd.ptr(), &mut present, &mut dacl, &mut default) == 0
            || GetSecurityDescriptorOwner(sd.ptr(), &mut owner, &mut default) == 0
        {
            return Err(last("A security descriptor cannot be read"));
        }
        SetNamedSecurityInfoW(
            wide(path).as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            owner,
            std::ptr::null_mut(),
            dacl,
            std::ptr::null_mut(),
        )
    };
    if r != ERROR_SUCCESS {
        return Err(code(&format!("The permissions of {} cannot be set", path.display()), r));
    }
    Ok(())
}
