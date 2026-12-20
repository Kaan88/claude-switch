//! Whether somebody still holds the other end of stdout, without writing to it.

#[cfg(unix)]
pub fn reader_gone() -> bool {
    let mut out = libc::pollfd { fd: 1, events: libc::POLLOUT, revents: 0 };
    // SAFETY: one local entry; it does not wait.
    let answered = unsafe { libc::poll(&mut out, 1, 0) } > 0;
    // Linux says POLLERR for a pipe nobody reads, macOS POLLHUP.
    answered && out.revents & (libc::POLLERR | libc::POLLHUP) != 0
}

#[cfg(windows)]
pub fn reader_gone() -> bool {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_PIPE_CLOSING_STATE, FILE_PIPE_DISCONNECTED_STATE, FILE_PIPE_LOCAL_INFORMATION, FilePipeLocalInformation,
        NtQueryInformationFile,
    };
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
    let out = std::io::stdout().as_raw_handle();
    // SAFETY: asks about a handle of this process, into local values of the sizes given. (Writing
    // nothing would tell too, but a reader takes an empty write for the end.)
    unsafe {
        if out.is_null() || GetFileType(out) != FILE_TYPE_PIPE {
            return false;
        }
        let mut about: FILE_PIPE_LOCAL_INFORMATION = std::mem::zeroed();
        let mut status = std::mem::zeroed();
        let size = std::mem::size_of::<FILE_PIPE_LOCAL_INFORMATION>() as u32;
        NtQueryInformationFile(out, &mut status, (&raw mut about).cast(), size, FilePipeLocalInformation) == 0
            && matches!(about.NamedPipeState, FILE_PIPE_CLOSING_STATE | FILE_PIPE_DISCONNECTED_STATE)
    }
}
