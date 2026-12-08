//! The handover channel on Unix: a stream socket in a private per-user directory. The client
//! writes its request and shuts its side down; the window answers and closes.

use super::*;

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Instant;

fn me() -> u32 {
    // SAFETY: no arguments; it cannot fail.
    unsafe { libc::geteuid() }
}

/// A directory only `uid` can enter: a real directory (not a link) owned by `uid`, with no
/// group or other permissions.
fn private(dir: &Path, uid: u32) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0)
}

/// The channel's directory: `claude-switch` in `$XDG_RUNTIME_DIR` when that is an absolute
/// directory private to this user (as the spec requires), else in `/run/user/<uid>` when that is
/// (so a process started without the variable finds the same one), else `claude-switch-<uid>` in
/// the temporary folder. `create` makes it (0700) when missing; `Ok(None)` when it is missing and
/// not created. An existing one that is not private to this user is refused, never repaired.
fn channel_dir(
    xdg: Option<OsString>,
    run_user: &Path,
    temp: &Path,
    uid: u32,
    create: bool,
) -> Result<Option<PathBuf>, String> {
    let runtime = xdg.map(PathBuf::from).filter(|dir| dir.is_absolute() && private(dir, uid));
    let dir = match runtime.or_else(|| Some(run_user.join(uid.to_string())).filter(|dir| private(dir, uid))) {
        Some(runtime) => runtime.join("claude-switch"),
        None => temp.join(format!("claude-switch-{uid}")),
    };
    if create {
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("Could not create {}: {e}.", dir.display())),
        }
    } else if fs::symlink_metadata(&dir).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Ok(None);
    }
    if !private(&dir, uid) {
        return Err(format!("{} is not a folder private to this user.", dir.display()));
    }
    Ok(Some(dir))
}

/// Where this user's channel lives, and whose peers it accepts.
struct Channel {
    dir: PathBuf,
    suffix: String,
    /// The uid the other end must run as.
    uid: u32,
}

impl Channel {
    fn current(create: bool) -> Result<Option<Channel>, String> {
        let uid = me();
        let (xdg, run_user) = (std::env::var_os("XDG_RUNTIME_DIR"), Path::new("/run/user"));
        let dir = channel_dir(xdg, run_user, &std::env::temp_dir(), uid, create)?;
        Ok(dir.map(|dir| Channel { dir, suffix: String::new(), uid }))
    }

    fn socket(&self) -> PathBuf {
        self.dir.join(format!("handover{}.sock", self.suffix))
    }

    fn lock(&self) -> PathBuf {
        self.dir.join(format!("handover{}.lock", self.suffix))
    }
}

/// The uid of the process at the other end of `stream`: for a client, the window that listens;
/// for the window, the client (both as they were when the connection was made).
#[cfg(any(target_os = "linux", target_os = "android"))]
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: a connected socket; the buffer is a `ucred` of the length given.
    let ok = unsafe {
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &mut len)
    } == 0;
    (ok && len as usize == size_of::<libc::ucred>()).then_some(cred.uid)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: a connected socket; both out pointers are valid.
    (unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } == 0).then_some(uid)
}

enum ReadEnd {
    TooLong,
    TimedOut,
    Failed,
}

/// Everything the other end writes before it shuts its side, at most `limit` bytes, by `deadline`.
fn read_all(stream: &mut UnixStream, limit: usize, deadline: Instant) -> Result<Vec<u8>, ReadEnd> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ReadEnd::TimedOut);
        }
        // poll, not a read timeout: macOS refuses `SO_RCVTIMEO` (EINVAL) on a socket that has
        // been shut down, as the client's is once its request is written.
        let mut ready = libc::pollfd { fd: stream.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ms = i32::try_from(left.as_millis() + 1).unwrap_or(i32::MAX);
        // SAFETY: one valid pollfd for a descriptor `stream` keeps open.
        match unsafe { libc::poll(&raw mut ready, 1, ms) } {
            0 => continue,
            n if n < 0 => {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(ReadEnd::Failed);
            }
            _ => {}
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(out),
            Ok(n) => {
                out.extend_from_slice(&chunk[..n]);
                if out.len() > limit {
                    return Err(ReadEnd::TooLong);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                return Err(ReadEnd::TimedOut);
            }
            Err(_) => return Err(ReadEnd::Failed),
        }
    }
}

/// Hands `payload` to the running window and waits for its answer.
pub fn send(payload: &[u8]) -> Sent {
    match Channel::current(false) {
        Ok(Some(channel)) => send_on(&channel, payload),
        Ok(None) => Sent::NotRunning,
        Err(e) => Sent::NoAnswer(format!("The handover channel is not safe to use: {e} Nothing was sent.")),
    }
}

fn send_on(channel: &Channel, payload: &[u8]) -> Sent {
    let mut stream = match UnixStream::connect(channel.socket()) {
        Ok(stream) => stream,
        // No socket, or one a window that has ended left behind.
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => {
            return Sent::NotRunning;
        }
        Err(_) => return Sent::NoAnswer("Claude Switch is running but refused the handover request.".into()),
    };
    if peer_uid(&stream) != Some(channel.uid) {
        return Sent::NoAnswer("The handover channel is not owned by this user. Nothing was sent.".into());
    }
    let sent = stream.set_write_timeout(Some(READ_WAIT)).is_ok()
        && stream.write_all(payload).is_ok()
        && stream.shutdown(Shutdown::Write).is_ok();
    if !sent {
        return Sent::NoAnswer("Could not hand the request to Claude Switch.".into());
    }
    // The window bounds its own wait; this bound only guards against a hung window.
    match read_all(&mut stream, MAX_REPLY, Instant::now() + REPLY_WAIT + Duration::from_secs(5)) {
        Ok(bytes) if !bytes.is_empty() => read_reply(&bytes),
        Err(ReadEnd::TimedOut) => Sent::NoAnswer(
            "Timed out waiting for Claude Switch. The outcome is unknown; check for the tab before retrying.".into(),
        ),
        Ok(_) | Err(ReadEnd::TooLong | ReadEnd::Failed) => {
            Sent::NoAnswer("Claude Switch closed the handover request without an answer.".into())
        }
    }
}

/// The channel, claimed before the window restores anything; requests queue in the socket's
/// backlog until [`Listener::serve`] runs. Dropping it (unserved) frees the name.
pub struct Listener {
    socket: UnixListener,
    path: PathBuf,
    /// The socket file's (device, inode), so only this listener's own file is removed.
    id: (u64, u64),
    /// Held (`flock`) for as long as this process holds the name.
    lock: File,
    uid: u32,
}

impl Drop for Listener {
    fn drop(&mut self) {
        // The file goes before the lock, so it is never another window's socket that goes.
        if fs::symlink_metadata(&self.path).is_ok_and(|m| (m.dev(), m.ino()) == self.id) {
            let _ = fs::remove_file(&self.path);
        }
        // Unlocked before it closes: a child forked meanwhile may still share the descriptor.
        let _ = self.lock.unlock();
    }
}

/// Claims the channel name for this process: the first process to lock it holds it; a socket
/// file left by one that ended is replaced.
pub fn claim() -> Claim {
    match Channel::current(true) {
        Ok(Some(channel)) => claim_on(&channel),
        Ok(None) => Claim::Failed("The handover channel's folder is missing.".into()),
        Err(e) => Claim::Failed(e),
    }
}

fn claim_on(channel: &Channel) -> Claim {
    let lock = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(channel.lock())
    {
        Ok(lock) => lock,
        Err(e) => return Claim::Failed(format!("Could not open the handover channel's lock: {e}.")),
    };
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Claim::Taken,
        Err(TryLockError::Error(e)) => return Claim::Failed(format!("Could not lock the handover channel: {e}.")),
    }
    // Holding the lock, any socket file there is one an ended window left.
    let path = channel.socket();
    let failed = |e: io::Error, lock: &File| {
        let _ = lock.unlock();
        Claim::Failed(format!("Could not create the handover channel: {e}."))
    };
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return failed(e, &lock),
    }
    let socket = match UnixListener::bind(&path) {
        Ok(socket) => socket,
        Err(e) => return failed(e, &lock),
    };
    let id = match fs::symlink_metadata(&path) {
        Ok(m) => (m.dev(), m.ino()),
        Err(e) => return failed(e, &lock),
    };
    let listener = Listener { socket, path, id, lock, uid: channel.uid };
    // The folder is private already; the socket is too.
    if let Err(e) = fs::set_permissions(&listener.path, fs::Permissions::from_mode(0o600)) {
        return Claim::Failed(format!("Could not create the handover channel: {e}."));
    }
    Claim::Mine(listener)
}

/// Connections served at once; more are closed unanswered (the client says it got no answer).
const AT_ONCE: usize = 8;

impl Listener {
    /// Serves on a thread for the rest of the process; `answer` gets each allowed request.
    /// Each connection has its own thread: a client's wait starts when it connects, so one
    /// queued behind a slow request (held for Claude Code's update) must not run out of time
    /// before the window even reads it, while the window may still act on it after.
    pub fn serve(self, answer: impl Fn(Vec<u8>) -> Vec<u8> + Send + Sync + 'static) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let answer = Arc::new(answer);
        let busy = Arc::new(AtomicUsize::new(0));
        std::thread::spawn(move || {
            let listener = self;
            let mut failures = 0u32;
            loop {
                match listener.socket.accept() {
                    Ok((stream, _)) => {
                        failures = 0;
                        if busy.fetch_add(1, Ordering::AcqRel) >= AT_ONCE {
                            busy.fetch_sub(1, Ordering::AcqRel);
                            let _ = stream.shutdown(Shutdown::Both);
                            continue;
                        }
                        let (answer, done, uid) = (answer.clone(), busy.clone(), listener.uid);
                        let spawned = std::thread::Builder::new().name("handover-request".into()).spawn(move || {
                            handle(stream, uid, &*answer);
                            done.fetch_sub(1, Ordering::AcqRel);
                        });
                        if spawned.is_err() {
                            busy.fetch_sub(1, Ordering::AcqRel);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        // Back off rather than spin while accept keeps failing.
                        failures = (failures + 1).min(7);
                        std::thread::sleep(Duration::from_millis(50 << failures));
                    }
                }
            }
        });
    }
}

/// One connection: a client of this user that writes a request within [`READ_WAIT`] gets the answer.
fn handle(mut stream: UnixStream, uid: u32, answer: &dyn Fn(Vec<u8>) -> Vec<u8>) {
    if peer_uid(&stream) == Some(uid)
        && let Ok(request) = read_all(&mut stream, MAX_REQUEST, Instant::now() + READ_WAIT)
        && !request.is_empty()
    {
        let _ = stream.set_write_timeout(Some(READ_WAIT));
        let _ = stream.write_all(&answer(request));
    }
    let _ = stream.shutdown(Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Scratch;

    /// A channel in a private scratch folder, with peers expected to run as `uid`.
    fn channel(dir: &Path, uid: u32) -> Channel {
        Channel { dir: dir.to_owned(), suffix: "-test".into(), uid }
    }

    fn private_scratch(tag: &str) -> Scratch {
        let scratch = Scratch::short(tag);
        fs::set_permissions(&scratch, fs::Permissions::from_mode(0o700)).unwrap();
        scratch
    }

    fn serving(channel: &Channel, answer: impl Fn(Vec<u8>) -> Vec<u8> + Send + Sync + 'static) {
        let Claim::Mine(listener) = claim_on(channel) else { panic!("the first claim gets the name") };
        listener.serve(answer);
    }

    #[test]
    fn same_user_request_gets_the_answer_and_a_second_claim_is_refused() {
        let dir = private_scratch("hp-same");
        let channel = channel(&dir, me());
        assert_eq!(send_on(&channel, b"x"), Sent::NotRunning);
        let answer = |request: Vec<u8>| {
            reply(&if request == b"open" { Answer::Done(Outcome::NewTab) } else { Answer::Shown("no".into()) })
        };
        let Claim::Mine(listener) = claim_on(&channel) else { panic!("first claim") };
        assert!(matches!(claim_on(&channel), Claim::Taken), "only the first window holds the name");
        let mode = fs::metadata(channel.socket()).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");
        // A request sent before the window serves waits in the socket's backlog.
        let early = std::thread::spawn({
            let channel = Channel { dir: channel.dir.clone(), suffix: channel.suffix.clone(), uid: channel.uid };
            move || send_on(&channel, b"open")
        });
        std::thread::sleep(Duration::from_millis(200));
        listener.serve(answer);
        assert_eq!(early.join().unwrap(), Sent::Answered(Ok(Outcome::NewTab)));
        assert_eq!(send_on(&channel, b"other"), Sent::Shown("no".into()));
        let long = vec![b'a'; MAX_REQUEST + 1];
        assert!(matches!(send_on(&channel, &long), Sent::NoAnswer(_)));
        assert_eq!(send_on(&channel, b"open"), Sent::Answered(Ok(Outcome::NewTab)), "still serves after a refusal");
    }

    #[test]
    fn a_client_that_never_writes_does_not_block_the_next() {
        let dir = private_scratch("hp-idle");
        let channel = channel(&dir, me());
        serving(&channel, |_| reply(&Answer::Done(Outcome::InPlace)));
        let idle = UnixStream::connect(channel.socket()).unwrap();
        assert_eq!(peer_uid(&idle), Some(me()), "the window runs as this user");
        let start = Instant::now();
        assert_eq!(send_on(&channel, b"x"), Sent::Answered(Ok(Outcome::InPlace)));
        assert!(start.elapsed() < READ_WAIT + Duration::from_secs(4), "{:?}", start.elapsed());
        drop(idle);
    }

    #[test]
    fn a_slow_request_does_not_hold_up_the_next() {
        let dir = private_scratch("hp-slow");
        let channel = channel(&dir, me());
        serving(&channel, |request| {
            if request == b"slow" {
                std::thread::sleep(Duration::from_secs(3));
            }
            reply(&Answer::Done(Outcome::NewTab))
        });
        let slow = std::thread::spawn({
            let channel = Channel { dir: channel.dir.clone(), suffix: channel.suffix.clone(), uid: channel.uid };
            move || send_on(&channel, b"slow")
        });
        std::thread::sleep(Duration::from_millis(100));
        let start = Instant::now();
        assert_eq!(send_on(&channel, b"quick"), Sent::Answered(Ok(Outcome::NewTab)));
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        assert_eq!(slow.join().unwrap(), Sent::Answered(Ok(Outcome::NewTab)));
    }

    #[test]
    fn a_socket_left_by_an_ended_window_is_not_running_and_is_replaced() {
        let dir = private_scratch("hp-stale");
        let channel = channel(&dir, me());
        // A window that ended without removing its socket: the file stays, nobody listens.
        drop(UnixListener::bind(channel.socket()).unwrap());
        assert!(channel.socket().exists());
        assert_eq!(send_on(&channel, b"x"), Sent::NotRunning);
        serving(&channel, |_| reply(&Answer::Done(Outcome::NewTab)));
        assert_eq!(send_on(&channel, b"x"), Sent::Answered(Ok(Outcome::NewTab)));
    }

    #[test]
    fn an_unserved_claim_frees_the_name_when_dropped() {
        let dir = private_scratch("hp-drop");
        let channel = channel(&dir, me());
        let Claim::Mine(first) = claim_on(&channel) else { panic!("first claim") };
        drop(first);
        assert!(!channel.socket().exists(), "its socket goes with it");
        assert!(matches!(claim_on(&channel), Claim::Mine(_)), "the next window gets the name");
    }

    #[test]
    fn another_users_peer_is_refused_on_both_ends() {
        let dir = private_scratch("hp-peer");
        let stranger = me().wrapping_add(1);
        // The window expects another uid than the client's: it answers nothing.
        serving(&channel(&dir, stranger), |_| reply(&Answer::Done(Outcome::NewTab)));
        // Refused before or after the client wrote, so either of two reasons.
        assert!(matches!(send_on(&channel(&dir, me()), b"x"), Sent::NoAnswer(_)));
        // The client expects another uid than the window's: it sends nothing.
        let dir = private_scratch("hp-owner");
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        serving(&channel(&dir, me()), {
            let asked = asked.clone();
            move |_| {
                asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                reply(&Answer::Done(Outcome::NewTab))
            }
        });
        let Sent::NoAnswer(e) = send_on(&channel(&dir, stranger), b"x") else { panic!("refused") };
        assert!(e.contains("not owned by this user"), "{e}");
        assert_eq!(send_on(&channel(&dir, me()), b"x"), Sent::Answered(Ok(Outcome::NewTab)));
        assert_eq!(
            asked.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the refused client's empty request is no request"
        );
    }

    #[test]
    fn without_the_variable_the_private_run_user_folder_is_used() {
        let uid = me();
        let (run, temp) = (Scratch::created("hp-run-user"), private_scratch("hp-temp2"));
        let mine = run.join(uid.to_string());
        fs::DirBuilder::new().mode(0o700).create(&mine).unwrap();
        assert_eq!(channel_dir(None, &run, &temp, uid, true).unwrap(), Some(mine.join("claude-switch")));
        // Not private: the temporary folder's instead.
        fs::set_permissions(&mine, fs::Permissions::from_mode(0o755)).unwrap();
        let fallback = temp.join(format!("claude-switch-{uid}"));
        assert_eq!(channel_dir(None, &run, &temp, uid, true).unwrap(), Some(fallback));
    }

    #[test]
    fn the_folder_is_the_private_runtime_one_or_a_private_one_in_temp() {
        let uid = me();
        let temp = private_scratch("hp-temp");
        let runtime = private_scratch("hp-run");
        let no_run = temp.join("no-run-user");
        // The runtime folder, private: its own subfolder, made 0700.
        let dir = channel_dir(Some(runtime.as_os_str().into()), &no_run, &temp, uid, true).unwrap().unwrap();
        assert_eq!(dir, runtime.join("claude-switch"));
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        // Unset, relative or open to others: the temporary folder's per-user one.
        let fallback = temp.join(format!("claude-switch-{uid}"));
        assert_eq!(channel_dir(None, &no_run, &temp, uid, false).unwrap(), None, "not made just to send");
        assert_eq!(channel_dir(Some("run/user".into()), &no_run, &temp, uid, true).unwrap(), Some(fallback.clone()));
        let open = Scratch::created("hp-open");
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            channel_dir(Some(open.as_os_str().into()), &no_run, &temp, uid, false).unwrap(),
            Some(fallback.clone())
        );
        // A folder owned by another user (here: one not owned by the uid asked for) is refused.
        let other = uid.wrapping_add(1);
        fs::DirBuilder::new().mode(0o700).create(temp.join(format!("claude-switch-{other}"))).unwrap();
        assert!(
            channel_dir(None, &no_run, &temp, other, false).is_err()
                && channel_dir(None, &no_run, &temp, other, true).is_err()
        );
        // An existing one that others may enter, or a link, is refused and left as it is.
        fs::set_permissions(&fallback, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(channel_dir(None, &no_run, &temp, uid, true).is_err());
        assert_eq!(fs::metadata(&fallback).unwrap().mode() & 0o777, 0o755, "never repaired");
        fs::remove_dir(&fallback).unwrap();
        std::os::unix::fs::symlink(runtime.join("claude-switch"), &fallback).unwrap();
        assert!(channel_dir(None, &no_run, &temp, uid, true).is_err(), "a link is not the folder");
    }
}
