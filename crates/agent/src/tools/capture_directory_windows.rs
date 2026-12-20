use std::os::windows::{ffi::OsStrExt as _, io::FromRawHandle as _};
use std::path::Path;
use std::ptr::null_mut;
use std::{fs::File, io};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
    Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW,
        SDDL_REVISION_1, SE_FILE_OBJECT,
    },
    DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetSecurityDescriptorControl, GetTokenInformation,
    OWNER_SECURITY_INFORMATION, PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

fn with_user<T>(use_sid: impl FnOnce(PSID) -> io::Result<T>) -> io::Result<T> {
    // SAFETY: the token is opened and closed here, and the aligned TokenUser buffer
    // holds the SID for the duration of the callback.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0;
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
        let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
        let ok = GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), len, &mut len);
        let error = io::Error::last_os_error();
        CloseHandle(token);
        if ok == 0 {
            return Err(error);
        }
        use_sid((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

pub(super) fn identity() -> io::Result<String> {
    with_user(|sid| {
        // SAFETY: sid is valid during the callback. The API returns a NUL-terminated allocation.
        unsafe {
            let mut text = null_mut();
            if ConvertSidToStringSidW(sid, &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let result = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            Ok(result)
        }
    })
}

fn with_private_attributes<T>(
    path: &Path,
    flags: &str,
    create: impl FnOnce(*const u16, &SECURITY_ATTRIBUTES) -> io::Result<T>,
) -> io::Result<T> {
    let user = identity()?;
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let acl: Vec<u16> = format!("O:{user}D:P(A;{flags};FA;;;{user})\0").encode_utf16().collect();
    // SAFETY: API inputs are NUL-terminated, and the descriptor is freed after the call.
    unsafe {
        let mut descriptor = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let result = create(name.as_ptr(), &attributes);
        LocalFree(descriptor);
        result
    }
}

pub(super) fn create(path: &Path) -> io::Result<()> {
    with_private_attributes(path, "OICI", |name, attributes| {
        // SAFETY: the callback borrows the path and descriptor through the API call.
        let ok = unsafe { CreateDirectoryW(name, attributes) };
        let error = io::Error::last_os_error();
        if ok == 0 && error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
            return Err(error);
        }
        Ok(())
    })
}

pub(super) fn private_file(path: &Path) -> io::Result<File> {
    with_private_attributes(path, "", |name, attributes| {
        // SAFETY: the callback borrows the path and descriptor, and a successful handle is owned.
        unsafe {
            let handle = CreateFileW(
                name,
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            );
            if handle == INVALID_HANDLE_VALUE {
                Err(io::Error::last_os_error())
            } else {
                Ok(File::from_raw_handle(handle))
            }
        }
    })
}

pub(super) fn check(path: &Path) -> io::Result<()> {
    check_acl(path, 3)
}

pub(super) fn check_acl(path: &Path, expected_flags: u8) -> io::Result<()> {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    with_user(|user| {
        // SAFETY: the API keeps owner and ACL inside descriptor. The descriptor stays live
        // through the checks. An allowed ACE contains its SID beginning at SidStart.
        unsafe {
            let (mut owner, mut descriptor) = (null_mut(), null_mut());
            let mut acl: *mut ACL = null_mut();
            let status = GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut acl,
                null_mut(),
                &mut descriptor,
            );
            if status != 0 {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            let (mut control, mut revision, mut ace) = (0, 0, null_mut());
            let valid = !owner.is_null()
                && EqualSid(owner, user) != 0
                && GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) != 0
                && control & SE_DACL_PROTECTED != 0
                && !acl.is_null()
                && (*acl).AceCount == 1
                && GetAce(acl, 0, &mut ace) != 0
                && !ace.is_null()
                && {
                    let header = &*ace.cast::<ACE_HEADER>();
                    // ACCESS_ALLOWED_ACE_TYPE, with the requested inheritance.
                    header.AceType == 0
                        && header.AceFlags == expected_flags
                        && usize::from(header.AceSize) >= size_of::<ACCESS_ALLOWED_ACE>()
                        && EqualSid((&raw const (*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast_mut().cast(), user)
                            != 0
                };
            LocalFree(descriptor);
            if !valid {
                return Err(io::Error::other("command output folder is not private"));
            }
            Ok(())
        }
    })
}
