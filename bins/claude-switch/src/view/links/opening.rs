//! What a click on a file or folder does. The disk is only asked on other threads, since a drive
//! can take seconds to answer or never do it, and the window must not wait with it. The file opens
//! only if the click still stands by then, and the user is told when no answer came.
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::time::Duration;

use super::{DOCUMENT_TYPES, NamedFile, local_file, local_folder};

/// How long a drive has to answer before the user is told.
const ANSWER: Duration = Duration::from_secs(10);
/// So many answers are waited for at once. A drive that never gives one keeps its place.
const MAX_WAITING: usize = 8;
pub const NO_ANSWER: &str = "The drive did not answer. Check that it is connected, then try again.";

const STANDS: u8 = 0;
const TAKEN: u8 = 1;
const LET_GO: u8 = 2;

/// One click whose file is being checked: until it opens, the click can be let go.
#[derive(Clone, Default)]
pub struct Click(Arc<AtomicU8>);

impl Click {
    /// Nothing opens for this click any more, unless it did already.
    pub fn let_go(&self) {
        let _ = self.0.compare_exchange(STANDS, LET_GO, Ordering::AcqRel, Ordering::Acquire);
    }

    fn take(&self) -> bool {
        self.0.compare_exchange(STANDS, TAKEN, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    fn gone(&self) -> bool {
        self.0.load(Ordering::Acquire) == LET_GO
    }
}

/// Runs `work` on a thread of its own and gives `done` its answer, on another one, or nothing
/// when none came within `wait`.
fn in_time<T: Send + 'static>(
    wait: Duration,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(Option<T>) + Send + 'static,
) {
    static WAITING: AtomicUsize = AtomicUsize::new(0);
    struct Place;
    impl Drop for Place {
        fn drop(&mut self) {
            WAITING.fetch_sub(1, Ordering::AcqRel);
        }
    }
    let taken = WAITING.fetch_add(1, Ordering::AcqRel);
    let place = Place;
    if taken >= MAX_WAITING {
        return done(None);
    }
    let thread = |name: &str| std::thread::Builder::new().name(name.into());
    let _ = thread("link-wait").spawn(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        let asked = thread("link-file").spawn(move || {
            let _place = place;
            let _ = tx.send(work());
        });
        done(asked.ok().and_then(|_| rx.recv_timeout(wait).ok()));
    });
}

/// Reads a file for the viewer; `done` gets [`NO_ANSWER`] when the drive gives none.
pub fn read_in_time<T: Send + 'static>(
    read: impl FnOnce() -> io::Result<T> + Send + 'static,
    done: impl FnOnce(io::Result<T>) + Send + 'static,
) {
    in_time(ANSWER, read, |answer| done(answer.unwrap_or_else(|| Err(io::Error::other(NO_ANSWER)))));
}

impl NamedFile {
    /// Opens the file in its app, or `reveal`s it in Explorer. A folder opens in Explorer (with
    /// `reveal`, Explorer shows it in the folder that holds it), as a file link does. A file that
    /// is not opened by its type (an archive, a program) or that is only shown is revealed.
    /// It returns at once: a failure is shown with the shell's own (`shell_open`).
    pub fn open(&self, reveal: bool) -> Click {
        self.open_within(ANSWER, reveal, |title, why| crate::shell_open::global().report(title, why))
    }

    fn open_within(
        &self,
        wait: Duration,
        reveal: bool,
        tell: impl FnOnce(&'static str, String) + Send + 'static,
    ) -> Click {
        let click = Click::default();
        if self.view_only {
            return click;
        }
        let title = if self.folder { "Could not open the folder" } else { "Could not open the file" };
        let (file, checked, asked) = (self.clone(), click.clone(), click.clone());
        let work = move || file.open_now(title, reveal, &checked);
        in_time(wait, work, move |answer| {
            let why = match answer {
                Some(Ok(())) => return,
                Some(Err(why)) => why.to_string(),
                None => NO_ANSWER.to_owned(),
            };
            if !asked.gone() {
                asked.let_go();
                tell(title, why);
            }
        });
        click
    }

    /// The checks, and the call itself if `click` still stands after them.
    fn open_now(&self, title: &'static str, reveal: bool, click: &Click) -> io::Result<()> {
        if self.folder {
            let folder =
                local_folder(&self.path).ok_or_else(|| io::Error::other("It is no longer a folder on this PC."))?;
            return match (click.take(), reveal) {
                (false, _) => Ok(()),
                (true, true) => crate::run::reveal(&folder),
                (true, false) => crate::run::open_folder(&folder),
            };
        }
        let _checked =
            local_file(&self.path, false).ok_or_else(|| io::Error::other("It is no longer a file on this PC."))?;
        if !click.take() {
            Ok(())
        } else if reveal || !self.opens_in_its_app() {
            crate::run::reveal(&self.path)
        } else {
            crate::shell_open::open_file(title, &self.path, DOCUMENT_TYPES, None).map(|_| ())
        }
    }
}

/// Paths whose drive does not answer, for tests: a check of one waits until it is let go.
#[cfg(test)]
pub(crate) mod held {
    use std::path::{Path, PathBuf};
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;

    static HELD: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    static FREED: Condvar = Condvar::new();

    pub struct Held(PathBuf);

    /// Every check of `path` or of what is in it waits until the returned value is dropped.
    pub fn hold(path: &Path) -> Held {
        HELD.lock().unwrap().push(path.to_owned());
        Held(path.to_owned())
    }

    impl Drop for Held {
        fn drop(&mut self) {
            HELD.lock().unwrap().retain(|p| *p != self.0);
            FREED.notify_all();
        }
    }

    /// Bounded, so that a check on the window's thread fails a test instead of hanging it.
    pub fn wait(path: &Path) {
        let held = |paths: &mut Vec<PathBuf>| paths.iter().any(|p| path.starts_with(p));
        drop(FREED.wait_timeout_while(HELD.lock().unwrap(), Duration::from_secs(12), held));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Instant;

    use super::*;

    fn asked(path: &std::path::Path) -> usize {
        crate::shell_open::asked().iter().filter(|(_, target)| std::path::Path::new(target) == path).count()
    }

    fn opened(path: &std::path::Path) -> bool {
        let until = Instant::now() + Duration::from_secs(10);
        while asked(path) == 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        asked(path) == 1
    }

    #[test]
    fn a_click_waits_for_the_drive_off_the_calling_thread_and_opens_only_while_it_stands() {
        let dir = crate::testing::Scratch::created("cs-link-click");
        let (kept, dropped) = (dir.join("kept.txt"), dir.join("dropped.txt"));
        for path in [&kept, &dropped] {
            std::fs::write(path, "x").unwrap();
        }
        let file = |name: &str| super::super::resolve(name, &dir, &Default::default()).unwrap();
        let (first, second) = (file("dropped.txt"), file("kept.txt"));
        let hold = held::hold(&dir);
        let started = Instant::now();
        let gone = first.open(false);
        let _stands = second.open(false);
        assert!(started.elapsed() < Duration::from_secs(5), "the drive was asked on this thread");
        gone.let_go();
        drop(hold);
        assert!(opened(&kept));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(asked(&dropped), 0, "a click let go opens nothing");
    }

    #[test]
    fn a_drive_that_does_not_answer_is_said_once_and_a_late_answer_opens_nothing() {
        let dir = crate::testing::Scratch::created("cs-link-silent");
        let path = dir.join("late.txt");
        std::fs::write(&path, "x").unwrap();
        let file = super::super::resolve("late.txt", &dir, &Default::default()).unwrap();
        let hold = held::hold(&dir);
        let (tx, said) = mpsc::channel();
        file.open_within(Duration::from_millis(50), false, move |title, why| tx.send((title, why)).unwrap());
        let answer = said.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(answer, ("Could not open the file", NO_ANSWER.to_owned()));
        drop(hold);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(asked(&path), 0);

        // One that is gone by then is said too, and a click let go says nothing.
        std::fs::remove_file(&path).unwrap();
        let (tx, said) = mpsc::channel();
        file.open_within(Duration::from_secs(10), false, move |_, why| tx.send(why).unwrap());
        assert!(said.recv_timeout(Duration::from_secs(10)).unwrap().contains("no longer a file"));
        let hold = held::hold(&dir);
        let (tx, said) = mpsc::channel();
        file.open_within(Duration::from_secs(10), false, move |_, why| tx.send(why).unwrap()).let_go();
        drop(hold);
        assert!(said.recv_timeout(Duration::from_secs(10)).is_err());
    }
}
