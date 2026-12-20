//! Parse untrusted PDFs in a disposable process with memory and wall-clock limits.

use std::io::{self, Read as _, Write as _};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub const ARG: &str = "--native-pdf-worker";
const MEMORY: usize = 384 * 1024 * 1024;
const TIME: Duration = Duration::from_secs(8);
const RESPONSE: u64 = 2 * 1024 * 1024;
const FRAME: &str = "\0SWITCH-PDF\0";
#[cfg(unix)]
const DEADLINE_EXIT: i32 = 124;

// Darwin includes mappings outside the parser in RLIMIT_AS. Count all Rust
// allocations made by the PDF worker instead, including lopdf's unpacking.
#[cfg(target_os = "macos")]
mod allocation {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

    pub struct WorkerAllocator;
    static ZONE: AtomicPtr<libc::malloc_zone_t> = AtomicPtr::new(null_mut());
    static REMAINING: AtomicUsize = AtomicUsize::new(super::MEMORY);

    unsafe extern "C" {
        fn malloc_create_zone(start_size: usize, flags: u32) -> *mut libc::malloc_zone_t;
        fn malloc_zone_memalign(zone: *mut libc::malloc_zone_t, alignment: usize, size: usize) -> *mut libc::c_void;
    }

    pub(super) fn start() -> bool {
        // SAFETY: zero requests the default size and flags. The worker owns the zone until exit.
        let zone = unsafe { malloc_create_zone(0, 0) };
        ZONE.store(zone, Ordering::Release);
        !zone.is_null()
    }

    // SAFETY: allocations use the caller's layout. Darwin identifies the pointer's zone,
    // so only allocations charged to the worker's private zone can return its budget.
    unsafe impl GlobalAlloc for WorkerAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let zone = ZONE.load(Ordering::Acquire);
            if zone.is_null() {
                return unsafe { System.alloc(layout) };
            }
            let bytes = layout.size();
            if REMAINING.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(bytes)).is_err() {
                return null_mut();
            }
            let ptr = unsafe { malloc_zone_memalign(zone, layout.align().max(size_of::<usize>()), bytes) };
            if ptr.is_null() {
                REMAINING.fetch_add(bytes, Ordering::Relaxed);
            }
            ptr.cast()
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            let zone = ZONE.load(Ordering::Acquire);
            if !zone.is_null() && unsafe { libc::malloc_zone_from_ptr(ptr.cast()) } == zone {
                unsafe { libc::malloc_zone_free(zone, ptr.cast()) };
                REMAINING.fetch_add(layout.size(), Ordering::Relaxed);
            } else {
                unsafe { System.dealloc(ptr, layout) };
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use allocation::WorkerAllocator;

fn command() -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg(ARG);
    Ok(command)
}

#[cfg(feature = "fake")]
pub(crate) fn test_command(test: &str) -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args(["--exact", test, "--nocapture", "--ignored"]);
    Ok(command)
}

pub(crate) fn read(
    bytes: Vec<u8>,
    first: u32,
    last: u32,
    #[cfg(feature = "fake")] test_worker: Option<&str>,
) -> Result<String, String> {
    #[cfg(feature = "fake")]
    let process = test_worker.map_or_else(command, test_command);
    #[cfg(not(feature = "fake"))]
    let process = command();

    run(process.map_err(start_error)?, bytes, first, last, TIME)
}

fn start_error(error: io::Error) -> String {
    format!("Cannot start the bounded PDF reader: {error}")
}

fn run(mut command: Command, bytes: Vec<u8>, first: u32, last: u32, timeout: Duration) -> Result<String, String> {
    command.env_clear().stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let started = Instant::now();
    // The Windows worker must join its resource-limited job before it receives any PDF bytes.
    let (mut child, _limit) = limited_spawn(&mut command).map_err(start_error)?;
    let mut input = child.stdin.take().expect("worker stdin is piped");
    let output = child.stdout.take().expect("worker stdout is piped");
    let sender = std::thread::spawn(move || {
        input.write_all(&first.to_le_bytes())?;
        input.write_all(&last.to_le_bytes())?;
        input.write_all(&bytes)
    });
    let receiver = std::thread::spawn(move || {
        let mut reply = Vec::new();
        output.take(RESPONSE).read_to_end(&mut reply).map(|_| reply)
    });

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if started.elapsed() < timeout => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => break Err("The PDF reader exceeded its time limit.".to_owned()),
            Err(_) => break Err("Could not wait for the PDF reader.".to_owned()),
        }
    };
    if status.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let sent = sender.join();
    let received = receiver.join();
    let status = status?;
    #[cfg(unix)]
    if status.code() == Some(DEADLINE_EXIT) {
        return Err("The PDF reader exceeded its time limit.".to_owned());
    }
    if !status.success() {
        return Err("The PDF reader stopped before it could finish. It may have exceeded its memory limit.".into());
    }
    if !matches!(sent, Ok(Ok(()))) {
        return Err("Could not send the PDF to the reader.".into());
    }
    let received = received.ok().and_then(Result::ok).ok_or("Could not read the PDF reader's answer.")?;
    let reply = std::str::from_utf8(&received).map_err(|_| "The PDF reader's answer is invalid.")?;
    let frame = reply
        .split_once(FRAME)
        .and_then(|(_, body)| body.lines().next())
        .ok_or("The PDF reader did not return an answer.")?;
    serde_json::from_str::<Result<String, String>>(frame).map_err(|_| "The PDF reader's answer is invalid.")?
}

/// Entry point called by the window and headless binaries before normal startup.
pub fn entry() -> i32 {
    #[cfg(unix)]
    worker_deadline(TIME);
    #[cfg(target_os = "macos")]
    if !allocation::start() {
        return 1;
    }
    let mut reader = io::stdin().lock();
    let mut range = [0; 8];
    let mut bytes = Vec::new();
    if reader.read_exact(&mut range).is_err()
        || reader.take(super::tools::read_media::PDF_LIMIT + 1).read_to_end(&mut bytes).is_err()
        || bytes.len() as u64 > super::tools::read_media::PDF_LIMIT
    {
        return 1;
    }
    let first = u32::from_le_bytes(range[..4].try_into().unwrap());
    let last = u32::from_le_bytes(range[4..].try_into().unwrap());
    if first == 0 || first > last || last - first >= super::tools::read_media::PDF_PAGE_LIMIT {
        return 1;
    }
    let result = super::tools::read_media::extract(&bytes, first, last);
    let frame = serde_json::to_string(&result).expect("PDF result is serializable");
    if writeln!(io::stdout().lock(), "{FRAME}{frame}").is_ok() { 0 } else { 1 }
}

#[cfg(unix)]
fn worker_deadline(timeout: Duration) {
    std::thread::spawn(move || {
        std::thread::sleep(timeout);
        std::process::exit(DEADLINE_EXIT);
    });
}

#[cfg(all(unix, not(target_os = "macos")))]
fn limited_spawn(command: &mut Command) -> io::Result<(Child, ())> {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: setrlimit is async-signal-safe and the closure captures no borrowed resources.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit { rlim_cur: MEMORY as libc::rlim_t, rlim_max: MEMORY as libc::rlim_t };
            if libc::setrlimit(libc::RLIMIT_AS, &limit) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn().map(|child| (child, ()))
}

#[cfg(target_os = "macos")]
fn limited_spawn(command: &mut Command) -> io::Result<(Child, ())> {
    command.spawn().map(|child| (child, ()))
}

#[cfg(windows)]
fn limited_spawn(command: &mut Command) -> io::Result<(Child, std::os::windows::io::OwnedHandle)> {
    use std::os::windows::{
        io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
        process::CommandExt as _,
    };
    use std::ptr::null;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    // SAFETY: the job handle is owned here; the limit structure is initialized and live across the call.
    unsafe {
        let raw = CreateJobObjectW(null(), null());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        info.ProcessMemoryLimit = MEMORY;
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut child = command.spawn()?;
        if AssignProcessToJobObject(raw, child.as_raw_handle()) == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok((child, job))
    }
}

#[cfg(all(test, feature = "fake"))]
mod tests {
    use super::*;

    #[test]
    #[ignore = "invoked as a subprocess by the deadline test"]
    fn pdf_reader_stalled_child() {
        loop {
            std::thread::park();
        }
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "invoked as a subprocess by the independent deadline test"]
    fn pdf_reader_own_deadline_fixture() {
        worker_deadline(Duration::from_millis(50));
        pdf_reader_stalled_child();
    }

    #[cfg(unix)]
    #[test]
    fn pdf_worker_exits_with_its_own_deadline() {
        let mut child = test_command("pdf_worker::tests::pdf_reader_own_deadline_fixture").unwrap();
        let status = child.spawn().unwrap().wait().unwrap();
        assert_eq!(status.code(), Some(DEADLINE_EXIT));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn pdf_worker_has_a_hard_memory_limit_before_reading() {
        let child = test_command("pdf_worker::tests::pdf_reader_limit_fixture").unwrap();
        assert_eq!(run(child, vec![], 1, 1, TIME).unwrap(), "limited");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_pdf_memory_cap_counts_live_worker_allocations() {
        let status = test_command("pdf_worker::tests::macos_memory_limit_fixture").unwrap().status().unwrap();
        assert!(status.success());
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "invoked in an isolated process by the macOS memory-limit test"]
    fn macos_memory_limit_fixture() {
        use std::alloc::{GlobalAlloc, Layout};
        let allocator = WorkerAllocator;
        let small = Layout::from_size_align(1024, 64).unwrap();
        let large = Layout::from_size_align(MEMORY / 2 + 1, 64).unwrap();
        let over = Layout::from_size_align(MEMORY + 1, 64).unwrap();
        // SAFETY: live allocations are freed with their original layouts and nulls are never freed.
        unsafe {
            let old = allocator.alloc(small);
            assert!(!old.is_null());
            assert!(allocation::start());
            allocator.dealloc(old, small);
            assert!(allocator.alloc(over).is_null(), "pre-worker allocations must not credit the worker");
            for _ in 0..3 {
                let ptr = allocator.alloc(large);
                assert!(!ptr.is_null() && ptr.addr().is_multiple_of(64));
                assert!(allocator.alloc(large).is_null(), "live allocations must fit in the cap");
                allocator.dealloc(ptr, large);
            }
        }
    }

    #[test]
    #[ignore = "invoked as a subprocess by the memory-limit test"]
    fn pdf_reader_limit_fixture() {
        let mut range = [0; 8];
        io::stdin().read_exact(&mut range).unwrap();
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            // SAFETY: limit is writable and getrlimit initializes it on success.
            assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut limit) }, 0);
            assert_eq!(limit.rlim_max, MEMORY as libc::rlim_t);
        }
        #[cfg(windows)]
        {
            use std::ptr::null_mut;
            use windows_sys::Win32::System::JobObjects::{
                JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JobObjectExtendedLimitInformation, QueryInformationJobObject,
            };
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            // SAFETY: a null handle asks for this process's job; info is writable.
            assert_ne!(
                unsafe {
                    QueryInformationJobObject(
                        null_mut(),
                        JobObjectExtendedLimitInformation,
                        (&mut info as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                        size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                        null_mut(),
                    )
                },
                0
            );
            assert_ne!(info.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_PROCESS_MEMORY, 0);
            assert_eq!(info.ProcessMemoryLimit, MEMORY);
        }
        println!("{FRAME}{{\"Ok\":\"limited\"}}");
    }

    #[test]
    fn pdf_worker_deadline_terminates_the_process() {
        let child = test_command("pdf_worker::tests::pdf_reader_stalled_child").unwrap();
        let error = run(child, vec![], 1, 1, Duration::from_millis(400)).unwrap_err();
        assert_eq!(error, "The PDF reader exceeded its time limit.");
    }
}
