use super::{Identity, changed, verify_tag};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _};
use std::os::unix::{ffi::OsStrExt as _, fs::MetadataExt as _};
use std::path::{Component, Path, PathBuf};

fn name(part: &[u8]) -> io::Result<CString> {
    CString::new(part).map_err(io::Error::other)
}

fn open(dir: &File, name: &CStr, flags: i32) -> io::Result<File> {
    // SAFETY: dir is open and name points to a terminated string.
    let fd = unsafe {
        libc::openat(dir.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | flags)
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned an owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn parent(path: &Path) -> io::Result<(File, CString)> {
    let mut dir = File::open("/")?;
    let mut parts = path.components().peekable();
    if parts.next() != Some(Component::RootDir) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    while let Some(Component::Normal(part)) = parts.next() {
        let part = name(part.as_bytes())?;
        if parts.peek().is_none() {
            return Ok((dir, part));
        }
        dir = open(&dir, &part, libc::O_DIRECTORY)?;
    }
    Err(io::ErrorKind::InvalidInput.into())
}

fn stat(dir: &File, name: &CStr) -> io::Result<libc::stat> {
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: fstatat initializes stat on success and does not follow the final link.
    if unsafe { libc::fstatat(dir.as_raw_fd(), name.as_ptr(), stat.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { stat.assume_init() })
}

fn identity(file: &File) -> io::Result<Identity> {
    let meta = file.metadata()?;
    Ok(Identity(meta.dev(), meta.ino()))
}

fn same_entry(parent: &File, name: &CStr, expected: &Identity) -> io::Result<()> {
    let current = open(parent, name, libc::O_DIRECTORY)?;
    if identity(&current)? != *expected {
        return Err(changed());
    }
    Ok(())
}

fn unlink(dir: &File, name: &CStr, flags: i32) -> io::Result<()> {
    // SAFETY: the directory is open and the name is a single terminated component.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn entries(dir: &File) -> io::Result<Vec<CString>> {
    struct Stream(*mut libc::DIR);
    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: Stream owns this directory stream.
            unsafe { libc::closedir(self.0) };
        }
    }
    let listing = open(dir, c".", libc::O_DIRECTORY)?;
    use std::os::fd::IntoRawFd as _;
    let fd = listing.into_raw_fd();
    // SAFETY: fdopendir takes ownership on success. Close fd ourselves on failure.
    let stream = unsafe { libc::fdopendir(fd) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(error);
    }
    let stream = Stream(stream);
    let mut names = Vec::new();
    loop {
        // SAFETY: errno is thread-local. Each returned entry remains valid until the next call.
        unsafe {
            #[cfg(target_os = "linux")]
            let errno = libc::__errno_location();
            #[cfg(target_os = "macos")]
            let errno = libc::__error();
            *errno = 0;
            let entry = libc::readdir(stream.0);
            if entry.is_null() {
                return if *errno == 0 { Ok(names) } else { Err(io::Error::from_raw_os_error(*errno)) };
            }
            let name = CStr::from_ptr((*entry).d_name.as_ptr());
            if name != c"." && name != c".." {
                names.push(name.to_owned());
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn mount_id(dir: &File) -> io::Result<String> {
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", dir.as_raw_fd()))?;
    info.lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))
        .map(str::trim)
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("could not verify the target's mount"))
}

#[cfg(target_os = "macos")]
fn mount_id(dir: &File) -> io::Result<u64> {
    Ok(dir.metadata()?.dev())
}

#[cfg(target_os = "linux")]
fn check_mounts(path: &Path) -> io::Result<()> {
    let info = std::fs::read("/proc/self/mountinfo")?;
    for line in info.split(|&c| c == b'\n').filter(|line| !line.is_empty()) {
        let mount = line.split(|&c| c == b' ').nth(4).ok_or(io::ErrorKind::InvalidData)?;
        let mut decoded = Vec::new();
        let mut bytes = mount.iter().copied();
        while let Some(byte) = bytes.next() {
            if byte == b'\\' {
                let mut value = 0u8;
                for _ in 0..3 {
                    let digit = bytes.next().filter(|b| (b'0'..=b'7').contains(b)).ok_or(io::ErrorKind::InvalidData)?;
                    value = value
                        .checked_mul(8)
                        .and_then(|v| v.checked_add(digit - b'0'))
                        .ok_or(io::ErrorKind::InvalidData)?;
                }
                decoded.push(value);
            } else {
                decoded.push(byte);
            }
        }
        if Path::new(std::ffi::OsStr::from_bytes(&decoded)).starts_with(path) {
            return Err(io::Error::other("the target is or contains a mount point"));
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn check_mounts(path: &Path) -> io::Result<()> {
    // SAFETY: a null buffer asks getfsstat for the number of mounts.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count <= 0 {
        return Err(io::Error::last_os_error());
    }
    let mut mounts = Vec::<libc::statfs>::with_capacity(count as usize + 1);
    let bytes = (mounts.capacity() * size_of::<libc::statfs>()).try_into().map_err(io::Error::other)?;
    // SAFETY: the capacity is sufficient for the byte count and only returned records are read.
    let read = unsafe { libc::getfsstat(mounts.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
    if read <= 0 || read as usize >= mounts.capacity() {
        return Err(io::Error::other("could not verify all mounts"));
    }
    unsafe { mounts.set_len(read as usize) };
    for mount in mounts {
        // SAFETY: getfsstat returns a NUL-terminated mount path.
        let name = unsafe { CStr::from_ptr(mount.f_mntonname.as_ptr()) };
        if Path::new(std::ffi::OsStr::from_bytes(name.to_bytes())).starts_with(path) {
            return Err(io::Error::other("the target is or contains a mount point"));
        }
    }
    Ok(())
}

fn walk(
    dir: &File,
    path: &Path,
    checked: &mut BTreeMap<PathBuf, Identity>,
    remove: bool,
    bytes: &mut u64,
) -> io::Result<()> {
    let current = identity(dir)?;
    if remove {
        if checked.get(path) != Some(&current) {
            return Err(changed());
        }
    } else {
        checked.insert(path.to_owned(), current);
    }
    let mount = mount_id(dir)?;
    for name in entries(dir)? {
        let part = std::ffi::OsStr::from_bytes(name.to_bytes());
        if part.eq_ignore_ascii_case(".git") {
            return Err(io::Error::other("the target contains Git checkout data"));
        }
        let entry = stat(dir, &name)?;
        let kind = entry.st_mode & libc::S_IFMT;
        if kind == libc::S_IFDIR {
            let child = open(dir, &name, libc::O_DIRECTORY)?;
            let expected = identity(&child)?;
            #[allow(clippy::unnecessary_cast)] // dev_t and ino_t differ between Linux and macOS.
            let listed = Identity(entry.st_dev as u64, entry.st_ino as u64);
            if expected != listed || mount_id(&child)? != mount {
                return Err(changed());
            }
            walk(&child, &path.join(part), checked, remove, bytes)?;
            if remove {
                same_entry(dir, &name, &expected)?;
                unlink(dir, &name, libc::AT_REMOVEDIR)?;
            }
        } else {
            if kind != libc::S_IFREG && kind != libc::S_IFLNK {
                return Err(io::Error::other("the target contains a special file"));
            }
            if remove {
                unlink(dir, &name, 0)?;
            }
            *bytes = bytes.saturating_add(entry.st_size.try_into().unwrap_or(0));
        }
    }
    Ok(())
}

pub(super) fn inspect(path: &Path) -> io::Result<(Identity, u64)> {
    check_mounts(path)?;
    let (parent, name) = parent(path)?;
    let dir = open(&parent, &name, libc::O_DIRECTORY)?;
    if mount_id(&dir)? != mount_id(&parent)? {
        return Err(io::Error::other("the target is a mount point"));
    }
    verify_tag(open(&dir, c"CACHEDIR.TAG", libc::O_NONBLOCK)?)?;
    let mut bytes = 0;
    walk(&dir, path, &mut BTreeMap::new(), false, &mut bytes)?;
    Ok((identity(&dir)?, bytes))
}

pub(super) fn remove(path: &Path, expected: &Identity, removed: &mut u64) -> io::Result<()> {
    check_mounts(path)?;
    let (original_parent, name) = parent(path)?;
    let dir = open(&original_parent, &name, libc::O_DIRECTORY)?;
    if identity(&dir)? != *expected {
        return Err(changed());
    }
    if mount_id(&dir)? != mount_id(&original_parent)? {
        return Err(io::Error::other("the target is a mount point"));
    }
    verify_tag(open(&dir, c"CACHEDIR.TAG", libc::O_NONBLOCK)?)?;
    let mut checked = BTreeMap::new();
    walk(&dir, path, &mut checked, false, &mut 0)?;
    check_mounts(path)?;
    let (parent, name) = parent(path)?;
    if identity(&parent)? != identity(&original_parent)? {
        return Err(changed());
    }
    same_entry(&parent, &name, expected)?;
    walk(&dir, path, &mut checked, true, removed)?;
    same_entry(&parent, &name, expected)?;
    unlink(&parent, &name, libc::AT_REMOVEDIR)
}
