//! Cargo targets are approved by directory identity and removed through a no-follow walk.

use std::io;
use std::path::Path;

#[cfg(windows)]
#[path = "target_windows.rs"]
mod platform;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "target_unix.rs"]
mod platform;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Identity(u64, u64);

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn changed() -> io::Error {
    io::Error::other("the build directory changed since it was checked")
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn verify_tag(mut tag: std::fs::File) -> io::Result<()> {
    use io::Read as _;
    let meta = tag.metadata()?;
    if !meta.is_file() || crate::delete::is_link(&meta) {
        return Err(io::Error::other("the Cargo cache tag is not a regular file"));
    }
    let mut text = String::new();
    (&mut tag).take(4097).read_to_string(&mut text)?;
    if text.len() > 4096
        || text.lines().next() != Some("Signature: 8a477f597d28d172789f06886806bc55")
        || !text.lines().any(|line| line == "# This file is a cache directory tag created by cargo.")
    {
        return Err(io::Error::other("the folder has no verified Cargo cache tag"));
    }
    Ok(())
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(super) fn inspect(path: &Path) -> io::Result<(Identity, u64)> {
    platform::inspect(path)
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(super) fn remove(path: &Path, expected: &Identity, removed: &mut u64) -> io::Result<()> {
    platform::remove(path, expected, removed)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(super) fn inspect(_: &Path) -> io::Result<(Identity, u64)> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(super) fn remove(_: &Path, _: &Identity, _: &mut u64) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
