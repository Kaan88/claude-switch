//! Local disk capture and bounded previews, adapted from OpenCode c3a0e3dea16b
//! (packages/core/src/shell/capture.ts and tool-output.ts, MIT, copyright 2025 opencode).
//! See tools/notice-assets/opencode-mit.txt.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

use super::capture_budget as budget;

const BYTES: usize = 50 * 1024;
const LINES: usize = 2_000;
const FILTER_BYTES: u64 = 1024 * 1024;
const RETENTION: Duration = Duration::from_secs(7 * 24 * 3600);

#[cfg(all(test, windows))]
pub(crate) fn save_probe_for_test(dir: &Path, text: &str) -> PathBuf {
    let mut capture = Capture::in_dir(dir, dir, budget::COMMAND).unwrap();
    capture.push(text.as_bytes());
    capture.path.clone()
}

/// A lock a panic poisoned is taken all the same: what it guards is command output, which stays
/// usable, and a second panic on an `unwrap` would leave a turn that never ends.
pub(super) trait Unpoisoned<T> {
    fn held(&self) -> MutexGuard<'_, T>;
}

impl<T> Unpoisoned<T> for Mutex<T> {
    fn held(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn closed() -> io::Error {
    io::Error::other("the command log was already closed")
}

pub(super) struct Capture {
    file: Option<File>,
    path: PathBuf,
    root: PathBuf,
    size: u64,
    #[cfg(test)]
    read: u64,
    dropped: u64,
    unsaved: Unsaved,
    observed: Unsaved,
    incomplete: bool,
    max_bytes: u64,
    lease: Option<File>,
    failure: Option<io::Error>,
    privacy: crate::redact::CommandOutput,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct SavedCapture {
    name: String,
    dropped: u64,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CommandPreview {
    from: usize,
    to: usize,
    /// End of the contiguous prefix actually shown, in stored bytes.
    /// The later tail is useful context but cannot acknowledge the gap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    through: Option<usize>,
    pub(crate) text: String,
    incomplete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) log: Option<String>,
}

impl CommandPreview {
    pub(super) fn end(&self) -> usize {
        self.to
    }
    pub(super) fn unavailable(from: usize) -> Self {
        Self { from, to: from, through: Some(from), text: String::new(), incomplete: true, log: None }
    }

    /// The one to keep. An incomplete candidate that reaches no further than the one kept adds
    /// nothing. The length of the rendered text is no measure: many short lines after long ones
    /// render shorter, and still are the later output.
    pub(super) fn retain(candidate: Self, prior: Option<&Self>) -> Self {
        if let Some(prior) = prior
            && candidate.incomplete
            && candidate.end() <= prior.end()
        {
            return prior.clone();
        }
        candidate
    }

    /// Hides every key `privacy` knows in the text. Each gives way to marks of its own length,
    /// so the byte offsets stay.
    pub(super) fn hide(&mut self, privacy: &crate::redact::CommandOutput) {
        privacy.redact(&mut self.text);
    }

    pub(super) fn show(&self, from: usize, filter: Option<&regex::Regex>, note: &str) -> (String, usize) {
        let (mut text, note, to) = self.parts(from, filter, note);
        if !note.is_empty() {
            text.push_str(&format!("\n[{note}]"));
        }
        (text, to)
    }

    pub(super) fn parts(&self, from: usize, filter: Option<&regex::Regex>, note: &str) -> (String, String, usize) {
        let mut text = if from < self.to { self.text.clone() } else { String::new() };
        if let Some(filter) = filter {
            text = text.lines().filter(|line| filter.is_match(line)).collect::<Vec<_>>().join("\n");
        }
        let mut notice = String::new();
        if self.incomplete || from == 0 || from < self.from.max(self.to) {
            if from > self.from && from < self.to {
                notice.push_str("The saved preview may include some output already read. ");
            }
            notice.push_str(note);
            if let Some(path) = &self.log {
                notice.push_str(&format!(" Full command log location: {path}"));
            }
        }
        // Legacy short previews did not store a receipt. An incomplete
        // or shortened one cannot prove the range across its cut.
        let through = self.through.unwrap_or_else(|| {
            if self.incomplete || self.text.len() != self.to.saturating_sub(self.from) { self.from } else { self.to }
        });
        (text, notice, from.max(through.min(self.to)))
    }
}

/// Bounded, masked in-memory preview maintained independently of the capture file and quota lock.
/// Used when a close/Stop checkpoint cannot acquire the capture mutex without blocking.
pub(super) struct LivePreview {
    observed: Unsaved,
    eof: bool,
    log: Option<String>,
    privacy: crate::redact::CommandOutput,
}

impl LivePreview {
    pub(super) fn push(&mut self, bytes: &[u8], eof: bool) {
        self.observed.push(bytes);
        if eof {
            self.eof = true;
        }
    }

    pub(super) fn hand_over(&mut self, privacy: &crate::redact::CommandOutput) {
        privacy.include_keys(&self.privacy);
        self.privacy = privacy.clone();
    }

    pub(super) fn preview(&mut self, from: usize, keys: &crate::redact::Redactor, running: bool) -> CommandPreview {
        self.privacy.include(keys);
        let running = running && !self.eof;
        let to = self.observed.total as usize;
        let pending = if !running || keys.is_empty() {
            0
        } else {
            let end = self.observed.len() as usize;
            let len = end.min(keys.overlap());
            let mut tail = Vec::with_capacity(len);
            self.observed.append_to(&mut tail, end - len, len);
            len - crate::redact::OutputMask::default().release(keys, &tail, false).len()
        };
        let mut bytes = Vec::new();
        let at = self.observed.retained_offset(from.min(to) as u64);
        self.observed.append_to(&mut bytes, 0, self.observed.len() as usize);
        self.privacy.redact_bytes(&mut bytes);
        bytes.drain(..at as usize);
        bytes.truncate(bytes.len().saturating_sub(pending));
        let to = to.saturating_sub(pending);
        let mut n = bytes.len();
        let mut text =
            if bytes.len() <= BYTES && line_count(&bytes) <= LINES && String::from_utf8_lossy(&bytes).len() <= BYTES {
                String::from_utf8_lossy(&bytes).into_owned()
            } else {
                n = shown_prefix(&bytes);
                let tail = tail_bytes(bytes.len() as u64);
                retain_ends(&bytes, &bytes[bytes.len() - tail..], bytes.len() as u64, Path::new(""), false)
            };
        self.privacy.redact(&mut text);
        keys.output(&mut text);
        if self.observed.total > self.observed.len() && from < self.observed.head.len() {
            n = n.min(self.observed.head.len() - from);
        }
        CommandPreview {
            from,
            to,
            through: Some(from.saturating_add(n).min(to)),
            text,
            incomplete: true,
            log: self.log.clone(),
        }
    }
}

/// A bounded preview for bytes written after saving stopped.
#[derive(Default)]
struct Unsaved {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: u64,
}

impl Unsaved {
    fn push(&mut self, bytes: &[u8]) {
        let head = (BYTES / 2 - self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..head]);
        // Evict before appending. Even a single large write occupies at most half a
        // preview, and a small write never shifts the previous tail down in memory.
        let last = &bytes[head.max(bytes.len().saturating_sub(BYTES / 2))..];
        let trim = (self.tail.len() + last.len()).saturating_sub(BYTES / 2);
        self.tail.drain(..trim);
        self.tail.extend(last);
        self.total += bytes.len() as u64;
    }

    fn len(&self) -> u64 {
        (self.head.len() + self.tail.len()) as u64
    }

    fn retained_offset(&self, offset: u64) -> u64 {
        let head = self.head.len() as u64;
        if offset <= head { offset } else { offset.saturating_sub(self.total - self.len()).max(head) }
    }

    fn append_to(&self, bytes: &mut Vec<u8>, offset: usize, len: usize) {
        let head = self.head.len();
        let end = offset + len;
        bytes.extend_from_slice(&self.head[offset.min(head)..end.min(head)]);
        bytes.extend(self.tail.range(offset.saturating_sub(head)..end.saturating_sub(head)));
    }
}

impl Capture {
    pub fn new(cx: &super::Context) -> Self {
        #[cfg(test)]
        if let Some(dir) = &cx.capture_root {
            return Self::with_locations(cx, dir, || Ok(dir.clone()));
        }
        Self::with_locations(cx, &root(), fallback_root)
    }

    pub(super) fn with_locations(
        cx: &super::Context,
        primary: &Path,
        fallback: impl FnOnce() -> io::Result<PathBuf>,
    ) -> Self {
        let open = |path: &Path| {
            let dir = prepare(path)?;
            if cx.is_private(&dir) {
                return Err(io::Error::other("command output folder is inside Switch settings"));
            }
            let session = cx.capture_space.output_dir(&dir)?;
            let mut capture = Self::in_dir(&dir, &session, budget::COMMAND)?;
            capture.privacy = cx.command_output.clone();
            capture.privacy.remember_log(&capture.path);
            Ok(capture)
        };
        // A busy lock is both folders': the second would only be waited for again.
        let other = |error: io::Error| match error.kind() {
            io::ErrorKind::WouldBlock => Err(error),
            _ => open(&fallback()?),
        };
        open(primary).or_else(other).unwrap_or_else(|error| Self {
            file: None,
            path: PathBuf::new(),
            root: PathBuf::new(),
            size: 0,
            #[cfg(test)]
            read: 0,
            dropped: 0,
            unsaved: Unsaved::default(),
            observed: Unsaved::default(),
            incomplete: false,
            max_bytes: budget::COMMAND,
            lease: None,
            failure: Some(error),
            privacy: cx.command_output.clone(),
        })
    }

    fn in_dir(root: &Path, dir: &Path, max_bytes: u64) -> io::Result<Self> {
        let _quota = budget::lock(root)?;
        let path = dir.join(format!("bash-{}.log", uuid::Uuid::new_v4()));
        let lease = budget::lease(&path)?;
        let file = match private_file(&path) {
            Ok(file) => file,
            Err(error) => {
                drop(lease);
                let _ = fs::remove_file(path.with_extension("active"));
                return Err(error);
            }
        };
        let privacy = crate::redact::CommandOutput::default();
        privacy.remember_log(&path);
        Ok(Self {
            file: Some(file),
            path,
            root: root.to_path_buf(),
            size: 0,
            #[cfg(test)]
            read: 0,
            dropped: 0,
            unsaved: Unsaved::default(),
            observed: Unsaved::default(),
            incomplete: false,
            max_bytes,
            lease: Some(lease),
            failure: None,
            privacy,
        })
    }

    #[cfg(test)]
    pub(super) fn prepare_test_root(root: &Path) -> PathBuf {
        make_private_dir(root).expect("private test capture root")
    }

    #[cfg(test)]
    pub(super) fn fixture(cx: &super::Context, root: &Path) -> (Self, PathBuf) {
        let mut capture = Self::in_dir(root, root, budget::COMMAND).unwrap();
        capture.privacy = cx.command_output.clone();
        capture.privacy.remember_log(&capture.path);
        let path = capture.path.clone();
        (capture, path)
    }

    pub fn push(&mut self, bytes: &[u8]) {
        if !self.path.as_os_str().is_empty() {
            self.observed.push(bytes);
        }
        // A write for a log with no file (closed when its end was published, say) is kept in
        // memory, and the output says why.
        if self.failure.is_none() && self.file.is_none() {
            self.failure = Some(closed());
        }
        if self.failure.is_none() {
            let before = self.total();
            let growth = (bytes.len() as u64).min(self.max_bytes.saturating_sub(self.size));
            let (root, path) = (self.root.clone(), self.path.clone());
            let result = budget::grow(&root, &path, growth, || self.save(bytes));
            if let Err(error) = result {
                self.failure = Some(error);
                self.unsaved.push(&bytes[self.total().saturating_sub(before).min(bytes.len())..]);
                return;
            } else {
                return;
            }
        }
        self.unsaved.push(bytes);
    }

    /// Keep the beginning in place. Discard a batch from the middle when the tail
    /// reaches the cap, leaving room for subsequent writes without copying each time.
    fn save(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        let head = self.max_bytes / 2;
        if self.size < head {
            let len = bytes.len().min((head - self.size) as usize);
            self.append(&bytes[..len])?;
            bytes = &bytes[len..];
        }
        let tail_limit = self.max_bytes - head;
        if bytes.len() as u64 > tail_limit {
            let skip = bytes.len() - tail_limit as usize;
            self.dropped += skip as u64;
            bytes = &bytes[skip..];
        }
        let overflow = (self.size + bytes.len() as u64).saturating_sub(self.max_bytes);
        if overflow > 0 {
            let discard = overflow.max(tail_limit / 10).min(self.size - head);
            let file = self.file.as_mut().ok_or_else(closed)?;
            let mut to = head;
            let mut buf = [0; 64 * 1024];
            while to + discard < self.size {
                let len = (self.size - to - discard).min(buf.len() as u64) as usize;
                file.seek(SeekFrom::Start(to + discard))?;
                file.read_exact(&mut buf[..len])?;
                file.seek(SeekFrom::Start(to))?;
                file.write_all(&buf[..len])?;
                to += len as u64;
            }
            file.set_len(to)?;
            self.size = to;
            self.dropped += discard;
        }
        self.append(bytes)
    }

    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        let file = self.file.as_mut().ok_or_else(closed)?;
        file.seek(SeekFrom::Start(self.size))?;
        file.write_all(bytes)?;
        self.size += bytes.len() as u64;
        Ok(())
    }

    pub fn finish(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.set_modified(SystemTime::now());
        }
    }

    pub(super) fn mark_incomplete(&mut self) {
        self.incomplete = true;
    }

    pub(super) fn hand_over(&mut self, privacy: &crate::redact::CommandOutput) {
        privacy.include_keys(&self.privacy);
        if !self.path.as_os_str().is_empty() {
            privacy.remember_log(&self.path);
        }
        self.privacy = privacy.clone();
    }

    pub fn released_summary(&mut self) {
        if self.file.is_some() || self.lease.is_none() {
            return;
        }
        self.release();
    }

    fn release(&mut self) {
        let unlock = |lease: Option<File>| {
            if let Some(file) = lease {
                let _ = file.unlock();
            }
        };
        if let Ok(_quota) = budget::lock(&self.root) {
            unlock(self.lease.take());
            let _ = fs::remove_file(self.path.with_extension("active"));
        } else {
            unlock(self.lease.take());
        }
    }

    pub(super) fn live_preview(&self) -> LivePreview {
        LivePreview {
            observed: Unsaved::default(),
            eof: false,
            log: (!self.path.as_os_str().is_empty()).then(|| super::shown(&self.path)),
            privacy: self.privacy.clone(),
        }
    }

    pub(super) fn discard(mut self) {
        self.finish();
        self.released_summary();
        if !self.path.as_os_str().is_empty() && self.size == 0 {
            let _ = fs::remove_file(&self.path);
        }
    }

    pub fn saved(&self) -> Option<SavedCapture> {
        Some(SavedCapture { name: self.path.file_name()?.to_str()?.to_owned(), dropped: self.dropped })
    }

    #[cfg(test)]
    pub(super) fn path_for_test(&self) -> PathBuf {
        self.path.clone()
    }

    pub fn restore(cx: &super::Context, saved: SavedCapture) -> Option<Self> {
        let id = saved.name.strip_prefix("bash-")?.strip_suffix(".log")?;
        let id = uuid::Uuid::parse_str(id).ok()?;
        let (root, path, metadata) = existing_roots().find_map(|root| {
            if cx.is_private(&root) {
                return None;
            }
            let path = cx.capture_space.output_path(&root).join(format!("bash-{id}.log"));
            let metadata = fs::symlink_metadata(&path).ok()?;
            (metadata.is_file() && fs::canonicalize(&path).ok()? == path).then_some((root, path, metadata))
        })?;
        Some(Self {
            file: None,
            path,
            root,
            size: metadata.len(),
            #[cfg(test)]
            read: 0,
            dropped: saved.dropped,
            unsaved: Unsaved::default(),
            observed: Unsaved::default(),
            incomplete: false,
            max_bytes: budget::COMMAND,
            lease: None,
            failure: None,
            privacy: cx.command_output.clone(),
        })
    }

    pub fn total(&self) -> usize {
        (self.size + self.dropped + self.unsaved.total) as usize
    }

    #[cfg(test)]
    pub fn preview(&mut self, unread: bool, consume: bool, filter: Option<&regex::Regex>) -> String {
        let logical_start = if unread { self.read } else { 0 };
        let text = self.preview_at(logical_start as usize, filter);
        if consume {
            self.read = self.total() as u64;
        }
        text
    }

    #[cfg(test)]
    pub fn preview_at(&mut self, logical_start: usize, filter: Option<&regex::Regex>) -> String {
        let Some((text, _)) = self.try_preview_at(logical_start, filter, 0) else {
            return self
                .memory_preview(logical_start, 0)
                .show(
                    logical_start,
                    filter,
                    "The saved command log is unavailable. Only the in-memory preview is shown.",
                )
                .0;
        };
        text
    }

    /// A key learned since the last write may start at the live edge.
    /// Hold that prefix back on reads and checkpoints without changing the log.
    pub(super) fn pending(&mut self, keys: &crate::redact::Redactor, running: bool) -> usize {
        self.privacy.include(keys);
        if !running || keys.is_empty() {
            return 0;
        }
        let end = self.size + self.unsaved.len();
        let len = end.min(keys.overlap() as u64) as usize;
        let Ok(bytes) = self.raw_bytes(end - len as u64, len) else { return len };
        len - crate::redact::OutputMask::default().release(keys, &bytes, false).len()
    }

    fn receipt(&self, from: usize, to: usize, prefix: Option<usize>) -> usize {
        let mut end = prefix.map_or(to, |n| from.saturating_add(n).min(to));
        for (at, missing) in [
            (self.max_bytes / 2, self.dropped),
            (self.size + self.dropped + self.unsaved.head.len() as u64, self.unsaved.total - self.unsaved.len()),
        ] {
            if missing > 0 && (from as u64) < at {
                end = end.min(at as usize);
            }
        }
        end.max(from)
    }

    pub(super) fn try_preview_at(
        &mut self,
        logical_start: usize,
        filter: Option<&regex::Regex>,
        pending: usize,
    ) -> Option<(String, usize)> {
        if self.file.is_none() && !self.path.as_os_str().is_empty() && !self.path.is_file() {
            return None;
        }
        let (start, omitted) = self.retained_start(logical_start);
        let path = self.path.clone();
        let mut to = self.total().saturating_sub(pending).max(logical_start);
        let mut text = self
            .privacy
            .clone()
            .read(&path, || {
                let (text, prefix) = self.preview_from(start, filter, &path, pending)?;
                to = self.receipt(logical_start, to, prefix);
                Ok::<_, io::Error>(text)
            })?
            .ok()?;
        if omitted != 0 {
            let path = super::shown(&self.path);
            text.push_str(&format!(
                "\n[{omitted} bytes dropped at the per-command limit. Saved command output: {path}]",
            ));
        }
        if let Some(reason) = &self.failure
            && self.unsaved.total > 0
        {
            let missing = self.unsaved.total - self.unsaved.len();
            text.push_str(&format!("\n[{} bytes were not saved to a log: {reason}.", self.unsaved.total));
            if missing > 0 {
                text.push_str(&format!(" {missing} bytes outside the in-memory preview were not kept."));
            }
            if self.size > 0 {
                text.push_str(&format!(" Saved command output: {}", super::shown(&self.path)));
            }
            text.push(']');
        }
        if self.incomplete {
            text.push_str("\n[The command output stream could not be read to its end.]");
        }
        Some((text, to))
    }

    pub(super) fn ledger_preview(&mut self, from: usize, pending: usize) -> CommandPreview {
        let (start, omitted) = self.retained_start(from);
        let log = (!self.path.as_os_str().is_empty()).then(|| super::shown(&self.path));
        let path = self.path.clone();
        let to = self.total().saturating_sub(pending);
        let mut through = None;
        match self.privacy.clone().read(&path, || {
            let (text, prefix) = self.preview_from(start, None, Path::new(""), pending)?;
            through = Some(self.receipt(from, to, prefix));
            Ok::<_, io::Error>(text)
        }) {
            Some(Ok(text)) => CommandPreview {
                from,
                to,
                through,
                text,
                incomplete: self.incomplete || omitted > 0 || self.unsaved.len() < self.unsaved.total,
                log,
            },
            _ => self.memory_preview(from, pending),
        }
    }

    fn memory_preview(&self, from: usize, pending: usize) -> CommandPreview {
        let to = self.total();
        let mut bytes = Vec::new();
        let memory = if self.path.as_os_str().is_empty() { &self.unsaved } else { &self.observed };
        if memory.total as usize == to {
            let at = memory.retained_offset(from.min(to) as u64);
            memory.append_to(&mut bytes, 0, memory.len() as usize);
            self.privacy.redact_bytes(&mut bytes);
            bytes.drain(..at as usize);
        }
        bytes.truncate(bytes.len().saturating_sub(pending));
        let to = to.saturating_sub(pending);
        let mut n = bytes.len();
        let mut text =
            if bytes.len() <= BYTES && line_count(&bytes) <= LINES && String::from_utf8_lossy(&bytes).len() <= BYTES {
                String::from_utf8_lossy(&bytes).into_owned()
            } else {
                n = shown_prefix(&bytes);
                let tail = tail_bytes(bytes.len() as u64);
                retain_ends(&bytes, &bytes[bytes.len() - tail..], bytes.len() as u64, Path::new(""), false)
            };
        self.privacy.redact(&mut text);
        let log = (!self.path.as_os_str().is_empty()).then(|| super::shown(&self.path));
        if memory.total > memory.len() && from < memory.head.len() {
            n = n.min(memory.head.len() - from);
        }
        CommandPreview { from, to, through: Some(from.saturating_add(n).min(to)), text, incomplete: true, log }
    }

    fn retained_start(&self, logical_start: usize) -> (u64, u64) {
        let logical_start = (logical_start as u64).min(self.total() as u64);
        let disk_end = self.size + self.dropped;
        let head = self.max_bytes / 2;
        let start = if logical_start >= disk_end {
            self.size + self.unsaved.retained_offset(logical_start - disk_end)
        } else if logical_start <= head {
            logical_start
        } else {
            logical_start.saturating_sub(self.dropped).max(head)
        };
        let omitted = self.dropped.min((head + self.dropped).saturating_sub(logical_start));
        (start, omitted)
    }

    fn bytes(&mut self, start: u64, len: usize) -> io::Result<Vec<u8>> {
        let overlap = self.privacy.overlap();
        if overlap == 0 {
            let mut bytes = self.raw_bytes(start, len)?;
            self.privacy.redact_bytes(&mut bytes);
            return Ok(bytes);
        }
        let first = start.saturating_sub(overlap);
        let last = (start + len as u64 + overlap).min(self.size + self.unsaved.len());
        let mut bytes = self.raw_bytes(first, (last - first) as usize)?;
        self.privacy.redact_bytes(&mut bytes);
        let offset = (start - first) as usize;
        Ok(bytes[offset..offset + len].to_vec())
    }

    fn raw_bytes(&mut self, start: u64, len: usize) -> io::Result<Vec<u8>> {
        let disk = self.size.saturating_sub(start).min(len as u64) as usize;
        let mut bytes = vec![0; disk];
        if disk > 0 {
            let mut finished;
            let file = match &mut self.file {
                Some(file) => file,
                None => {
                    finished = File::open(&self.path)?;
                    &mut finished
                }
            };
            file.seek(SeekFrom::Start(start))?;
            file.read_exact(&mut bytes)?;
        }
        if disk < len {
            self.unsaved.append_to(&mut bytes, (start + disk as u64).saturating_sub(self.size) as usize, len - disk);
        }
        Ok(bytes)
    }

    fn preview_from(
        &mut self,
        start: u64,
        filter: Option<&regex::Regex>,
        path: &Path,
        pending: usize,
    ) -> io::Result<(String, Option<usize>)> {
        let end = (self.size + self.unsaved.len()).saturating_sub(pending as u64);
        let size = end.saturating_sub(start);
        if let Some(filter) = filter {
            let keep = size.min(FILTER_BYTES);
            let bytes = self.bytes(end - keep, keep as usize)?;
            let filtered = String::from_utf8_lossy(&bytes)
                .lines()
                .filter(|line| filter.is_match(line))
                .collect::<Vec<_>>()
                .join("\n");
            let mut prefix = (keep < size).then_some(0);
            let mut text = if filtered.len() <= BYTES && line_count(filtered.as_bytes()) <= LINES {
                filtered
            } else {
                if prefix.is_none() {
                    // Map the displayed head back to complete source lines, before
                    // UTF-8 replacement, CRLF normalization and filtering.
                    let head = shown_prefix(filtered.as_bytes());
                    let mut rendered = 0;
                    let mut consumed = 0;
                    for raw in bytes.split_inclusive(|b| *b == b'\n') {
                        let line = String::from_utf8_lossy(raw);
                        let line = line.lines().next().unwrap_or_default();
                        if filter.is_match(line) {
                            if rendered + line.len() > head {
                                break;
                            }
                            rendered += line.len() + 1;
                        }
                        consumed += raw.len();
                    }
                    prefix = Some(consumed);
                }
                let bytes = filtered.as_bytes();
                retain_ends(
                    bytes,
                    &bytes[bytes.len() - tail_bytes(bytes.len() as u64)..],
                    bytes.len() as u64,
                    path,
                    self.dropped == 0 && self.failure.is_none(),
                )
            };
            if keep < size && !path.as_os_str().is_empty() {
                let path = super::shown(path);
                let saved =
                    if self.dropped == 0 && self.failure.is_none() { "Full command" } else { "Retained command" };
                text.push_str(&format!("\n[Filter searched the latest 1 MiB. {saved} output saved to {path}]"));
            }
            return Ok((text, prefix));
        }
        let head = self.bytes(start, size.min(BYTES as u64) as usize)?;
        if size <= BYTES as u64 && line_count(&head) <= LINES {
            let text = String::from_utf8_lossy(&head);
            if text.len() <= BYTES {
                return Ok((text.into_owned(), None));
            }
        }
        // Each end gets half of both budgets. Extra bytes let us find UTF-8 boundaries.
        let tail_len = tail_bytes(size);
        let tail = self.bytes(end - tail_len as u64, tail_len)?;
        let prefix = shown_prefix(&head);
        Ok((retain_ends(&head, &tail, size, path, self.dropped == 0 && self.failure.is_none()), Some(prefix)))
    }
}

fn shown_prefix(head: &[u8]) -> usize {
    let prefix = start_end(head, BYTES / 2, LINES / 2);
    let shown = String::from_utf8_lossy(&head[..prefix]);
    if shown.len() <= BYTES / 2 {
        prefix
    } else {
        // Invalid UTF-8 can expand on display. Count only whole source
        // bytes whose replacement characters fit the displayed prefix.
        let mut used = 0;
        let mut room = BYTES / 2;
        for chunk in head[..prefix].utf8_chunks() {
            let valid = chunk.valid();
            let n = valid.floor_char_boundary(valid.len().min(room));
            used += n;
            room -= n;
            if n < valid.len() || room < 3 {
                break;
            }
            if !chunk.invalid().is_empty() {
                used += chunk.invalid().len();
                room -= 3;
            }
        }
        used
    }
}

fn tail_bytes(size: u64) -> usize {
    (size / 2).min((BYTES / 2) as u64) as usize + 3
}

fn retain_ends(head: &[u8], tail: &[u8], size: u64, path: &Path, full: bool) -> String {
    let h = start_end(head, BYTES / 2, LINES / 2);
    let t = end_start(tail, 3, LINES / 2);
    let cut = size - h as u64 - (tail.len() - t) as u64;
    let start = String::from_utf8_lossy(&head[..h]);
    let end = String::from_utf8_lossy(&tail[t..]);
    let start = &start[..start.floor_char_boundary(start.len().min(BYTES / 2))];
    let end = &end[end.ceil_char_boundary(end.len().saturating_sub(BYTES / 2))..];
    let location = if path.as_os_str().is_empty() {
        String::new()
    } else {
        let saved = if full { "full command" } else { "retained command" };
        format!("; {saved} output saved to {}", super::shown(path))
    };
    format!("{start}\n\n[{cut} bytes cut{location}]\n\n{end}")
}

fn line_count(bytes: &[u8]) -> usize {
    bytes.strip_suffix(b"\n").unwrap_or(bytes).iter().filter(|&&b| b == b'\n').count() + usize::from(!bytes.is_empty())
}

fn start_end(bytes: &[u8], bound: usize, lines: usize) -> usize {
    let bound = bound.min(bytes.len() / 2);
    let mut breaks = bytes[..bound].iter().enumerate().filter(|&(_, &b)| b == b'\n');
    let mut last = 0;
    for _ in 0..lines {
        let Some((i, _)) = breaks.next() else {
            return if last > bound / 2 {
                last
            } else {
                (0..=bound).rev().find(|&i| !continuation(bytes[i])).unwrap_or(0)
            };
        };
        last = i + 1;
    }
    last
}

fn end_start(bytes: &[u8], from: usize, lines: usize) -> usize {
    let end = bytes.len() - usize::from(bytes.ends_with(b"\n"));
    let mut breaks = (from - 1..end).rev().filter(|&i| bytes[i] == b'\n');
    let mut last = bytes.len();
    for _ in 0..lines {
        let Some(i) = breaks.next() else {
            return if last - from < (bytes.len() - from) / 2 {
                last
            } else {
                (from..bytes.len()).find(|&i| !continuation(bytes[i])).unwrap_or(bytes.len())
            };
        };
        last = i + 1;
    }
    last
}

fn continuation(b: u8) -> bool {
    b & 0xc0 == 0x80
}

pub(super) const OUTPUT_DIR: &str = "claude-switch-output";

/// Tests, and the fake builds they use, keep their output apart from the user's.
fn own_cache(cache: PathBuf) -> PathBuf {
    if cfg!(any(test, feature = "fake")) { cache.join("claude-switch-test-cache") } else { cache }
}

pub(super) fn root() -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        #[cfg(target_os = "macos")]
        let cache = account_home().map(|home| home.join("Library/Caches"));
        #[cfg(all(unix, not(target_os = "macos")))]
        let cache = account_home().map(|home| home.join(".cache"));
        #[cfg(windows)]
        let cache = claude_switch_core::launch::local_app_data();
        cache.filter(|p| p.is_absolute()).map(own_cache).unwrap_or_default().join(OUTPUT_DIR)
    })
    .clone()
}

#[cfg(unix)]
fn account_home() -> Option<PathBuf> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    let mut buffer = vec![0_u8; 16384];
    loop {
        let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: the entry, result pointer, and string buffer are writable for the call.
        let status = unsafe {
            libc::getpwuid_r(libc::geteuid(), entry.as_mut_ptr(), buffer.as_mut_ptr().cast(), buffer.len(), &mut result)
        };
        if status == 0 && result == entry.as_mut_ptr() {
            // SAFETY: a successful lookup returning the supplied entry initialized it.
            let entry = unsafe { entry.assume_init() };
            let offset = entry.pw_dir.addr().checked_sub(buffer.as_ptr().addr())?;
            let bytes = buffer.get(offset..)?;
            let end = bytes.iter().position(|&byte| byte == 0)?;
            return Some(PathBuf::from(OsStr::from_bytes(&bytes[..end])));
        }
        if status != libc::ERANGE || buffer.len() >= 1024 * 1024 {
            return None;
        }
        buffer.resize(buffer.len() * 2, 0);
    }
}

pub(super) fn directory() -> io::Result<PathBuf> {
    prepare(&root()).or_else(|error| match error.kind() {
        // The fallback shares the busy lock: it would only be waited for again.
        io::ErrorKind::WouldBlock => Err(error),
        _ => prepare(&fallback_root()?),
    })
}

pub(super) fn existing_roots() -> impl Iterator<Item = PathBuf> {
    [Ok(root()), fallback_root()]
        .into_iter()
        .filter_map(Result::ok)
        .filter_map(|root| fs::canonicalize(check_private_dir(&root).ok()?).ok())
}

/// Every output-storage root Switch may use (primary and fallback), from the exact production
/// path functions, so the Windows sandbox deny list covers both even before creation.
pub(crate) fn privacy_roots() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let primary = root();
    if primary.is_absolute() {
        out.push(primary);
    }
    if let Ok(fallback) = fallback_root()
        && fallback.is_absolute()
        && !out.contains(&fallback)
    {
        out.push(fallback);
    }
    out
}

fn fallback_root() -> io::Result<PathBuf> {
    #[cfg(unix)]
    // SAFETY: geteuid has no arguments and reads the process identity.
    let identity = unsafe { libc::geteuid() }.to_string();
    #[cfg(windows)]
    let identity = windows_directory::identity()?;
    #[cfg(unix)]
    let temp = PathBuf::from("/tmp");
    #[cfg(windows)]
    let temp =
        claude_switch_core::launch::local_app_data().map(|path| path.join("Temp")).unwrap_or_else(std::env::temp_dir);
    let parent = fs::canonicalize(temp).or_else(|_| fs::canonicalize(std::env::temp_dir()))?;
    Ok(own_cache(parent).join(format!("{OUTPUT_DIR}-{identity}")))
}

fn prepare(output: &Path) -> io::Result<PathBuf> {
    let dir = make_private_dir(output)?;
    drop(budget::lock(&dir)?);
    static ROOTS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    let start_sweeper = {
        let mut roots = ROOTS.held();
        if !roots.contains(&dir) {
            roots.push(dir.clone());
            true
        } else {
            false
        }
    };
    if start_sweeper {
        let dir = dir.clone();
        std::thread::spawn(move || {
            loop {
                sweep(&dir);
                std::thread::sleep(Duration::from_secs(3600));
            }
        });
    }
    Ok(dir)
}

pub(super) fn quota_root(root: &Path) -> PathBuf {
    static SHARED: OnceLock<Option<PathBuf>> = OnceLock::new();
    if !root.file_name().and_then(|s| s.to_str()).is_some_and(|name| name.starts_with(OUTPUT_DIR)) {
        return root.to_owned();
    }
    SHARED
        .get_or_init(|| fallback_root().and_then(|path| make_private_dir(&path)).ok())
        .clone()
        .unwrap_or_else(|| root.to_owned())
}

fn make_private_dir(output: &Path) -> io::Result<PathBuf> {
    if !output.is_absolute() {
        return Err(io::Error::other("the user cache folder is unavailable"));
    }
    fs::create_dir_all(output.parent().expect("output has a cache parent"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        match fs::DirBuilder::new().mode(0o700).create(output) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    #[cfg(windows)]
    windows_directory::create(output)?;
    fs::canonicalize(check_private_dir(output)?)
}

fn check_private_dir(dir: &Path) -> io::Result<&Path> {
    if !dir.is_absolute() {
        return Err(io::Error::other("the user cache folder is unavailable"));
    }
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::other("command output folder is not a directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        // SAFETY: geteuid has no arguments and reads the process identity.
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(io::Error::other("command output folder is not private"));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("command output folder is a reparse point"));
        }
        windows_directory::check(dir)?;
    }
    Ok(dir)
}

#[cfg(windows)]
#[path = "capture_directory_windows.rs"]
mod windows_directory;
fn sweep(dir: &Path) {
    let Ok(entries) = budget::logs(dir) else { return };
    let now = SystemTime::now();
    let expired: Vec<PathBuf> = entries
        .into_iter()
        .filter(|path| {
            fs::metadata(path).is_ok_and(|m| {
                m.is_file()
                    && m.modified().ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age >= RETENTION)
            })
        })
        .collect();
    if expired.is_empty() {
        return;
    }
    let Ok(_quota) = budget::lock(dir) else { return };
    for path in expired {
        if fs::metadata(&path).is_ok_and(|m| {
            m.is_file()
                && m.modified().ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age >= RETENTION)
        }) {
            let _ = budget::remove_finished(&path);
        }
    }
}

#[cfg(unix)]
pub(super) fn private_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    fs::OpenOptions::new().create_new(true).read(true).write(true).mode(0o600).open(path)
}

#[cfg(windows)]
pub(super) fn private_file(path: &Path) -> io::Result<File> {
    windows_directory::private_file(path)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapped_shell_preview_keeps_both_ends_without_reserving_a_whole_burst() {
        let input: Vec<u8> = (0..BYTES * 8 + 13).map(|i| (i % 251) as u8).collect();
        let half = BYTES / 2;
        let expected = [&input[..half], &input[input.len() - half..]].concat();
        for chunk in [8192, 997, input.len()] {
            let mut preview = Unsaved::default();
            for part in input.chunks(chunk) {
                preview.push(part);
            }
            assert_eq!(preview.len(), BYTES as u64);
            assert_eq!(preview.total, input.len() as u64);
            assert_eq!(preview.retained_offset(preview.total - 7), (BYTES - 7) as u64);
            for span in [0..BYTES, half - 5..half + 10, half + 7..BYTES - 4, BYTES - 7..BYTES] {
                let mut bytes = Vec::new();
                preview.append_to(&mut bytes, span.start, span.len());
                assert!(bytes == expected[span.clone()], "chunk {chunk}, range {span:?}");
            }
            assert!(preview.tail.capacity() <= BYTES, "chunk {chunk}, reserved {}", preview.tail.capacity());
        }
    }

    #[test]
    fn an_unusable_cache_uses_a_private_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let canonical = fs::canonicalize(temp.path()).unwrap();
        let cache = canonical.join("unwritable-cache");
        fs::write(&cache, []).unwrap();
        let fallback = canonical.join(OUTPUT_DIR);
        let cx = super::super::Context::new(canonical);
        let mut log = Capture::with_locations(&cx, &cache, || Ok(fallback.clone()));
        log.push(b"sample output");
        log.finish();
        assert_eq!(check_private_dir(&fallback).unwrap(), fallback);
        assert_eq!(fs::read(&log.path).unwrap(), b"sample output");
        #[cfg(windows)]
        windows_directory::check_acl(&log.path, 0).unwrap();
    }

    #[test]
    fn an_unusable_cache_and_fallback_keep_both_ends_in_memory() {
        let temp = tempfile::tempdir().unwrap();
        let cx = super::super::Context::new(temp.path().to_owned());
        let blocked = temp.path().join("regular-file");
        fs::write(&blocked, []).unwrap();
        let mut log = Capture::with_locations(&cx, &blocked, || Ok(blocked.clone()));
        log.push(b"first marker\n");
        log.push(&vec![b'x'; BYTES * 2]);
        log.push(b"\nlast marker");
        log.finish();
        let text = log.preview_at(0, None);
        assert!(text.contains("first marker") && text.contains("last marker"), "{text}");
        assert!(text.contains("outside the in-memory preview were not kept"));
        assert!(!text.contains("output saved to ") && !text.contains("Saved command output: "), "{text}");
        assert!(log.saved().is_none());
        assert_eq!(log.unsaved.len(), BYTES as u64);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_or_public_directory_cannot_be_the_fallback() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("public");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        let link = temp.path().join(OUTPUT_DIR);
        symlink(&target, &link).unwrap();
        assert!(prepare(&target).is_err());
        assert!(prepare(&link).is_err());
    }

    struct TestFolder(PathBuf);

    impl TestFolder {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("cs-capture-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestFolder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn capture_limit_keeps_first_and_latest_output_and_tracks_unread_bytes() {
        let dir = TestFolder::new();
        let mut capture = Capture::in_dir(dir.path(), dir.path(), 20).unwrap();
        capture.save(b"0123456789abcdefghij").unwrap();
        assert_eq!(capture.preview(true, true, None), "0123456789abcdefghij");

        capture.save(b"klmnop").unwrap();
        assert_eq!(fs::read(&capture.path).unwrap(), b"0123456789ghijklmnop");
        assert_eq!(capture.preview(true, true, None), "klmnop");
        let report = capture.preview(false, false, None);
        assert!(report.contains("6 bytes dropped"), "{report}");
        assert!(report.contains(&super::super::shown(&capture.path)), "{report}");

        capture.save(b"ABCDEFGHIJKLMNOPQRSTUVWXYZ").unwrap();
        assert_eq!(fs::read(&capture.path).unwrap(), b"0123456789QRSTUVWXYZ");
        assert!(capture.preview(true, true, None).contains("16 bytes dropped"));
    }

    #[test]
    fn saving_stops_below_the_free_space_floor_but_output_is_still_visible() {
        let dir = TestFolder::new();
        let mut log = Capture::in_dir(dir.path(), dir.path(), 20).unwrap();
        log.save(b"start ").unwrap();
        log.failure = budget::reserve(dir.path(), 1, 0, budget::FOLDER, budget::FREE).err();
        log.push(b"one");
        assert!(log.preview(true, true, None).starts_with("start one"));
        log.push(b" two");
        let report = log.preview(true, true, None);
        assert!(report.starts_with(" two"));
        assert!(report.contains("less than 5 GB of free disk space"));
        assert_eq!(fs::read(&log.path).unwrap(), b"start ");
        log.push(&vec![b'x'; BYTES * 2]);
        log.push(b"latest");
        let report = log.preview(false, false, None);
        assert!(report.starts_with("start one two"));
        assert!(report.contains("latest"));
        assert!(log.unsaved.len() <= BYTES as u64);
    }

    #[test]
    fn filtered_receipts_stop_at_the_first_omitted_match() {
        let dir = TestFolder::new();
        let mut log = Capture::in_dir(dir.path(), dir.path(), 2_000_000).unwrap();
        let re = regex::Regex::new("hit").unwrap();
        log.save(&b"skip\nhit\r\n".repeat(11000)).unwrap();
        let (_, to) = log.try_preview_at(0, Some(&re), 0).unwrap();
        assert_eq!(to, 1000 * 10 + 5);
        assert!(log.try_preview_at(to, None, 0).unwrap().0.starts_with("hit"));
        log.save(&vec![b'x'; FILTER_BYTES as usize]).unwrap();
        assert_eq!(log.try_preview_at(0, Some(&re), 0).unwrap().1, 0);
    }

    #[test]
    fn quota_checks_free_space_and_evicts_oldest_finished_capture() {
        let dir = TestFolder::new();
        let old = dir.path().join(format!("bash-{}.log", uuid::Uuid::new_v4()));
        let recent = dir.path().join(format!("bash-{}.log", uuid::Uuid::new_v4()));
        fs::write(&old, b"old").unwrap();
        fs::write(&recent, b"recent").unwrap();
        File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        let mut running = Capture::in_dir(dir.path(), dir.path(), 20).unwrap();
        running.save(b"active").unwrap();
        File::options()
            .write(true)
            .open(&running.path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(120))
            .unwrap();

        let _quota = budget::lock(dir.path()).unwrap();
        // 15: full enough that the two bytes do not fit, and the oldest alone frees a tenth.
        let error = budget::reserve(dir.path(), 2, 5, 15, 5).unwrap_err();
        assert!(error.to_string().contains("free disk space"));
        assert!(old.exists());
        budget::reserve(dir.path(), 2, 7, 15, 5).unwrap();
        assert!(!old.exists());
        assert!(recent.exists() && running.path.exists());
        let error = budget::reserve(dir.path(), 10, 100, 15, 5).unwrap_err();
        assert!(error.to_string().contains("folder"));
        assert!(running.path.exists());
    }

    #[test]
    fn ancestor_tools_can_see_child_logs_but_not_unrelated_logs() {
        use crate::tools::{Context, Glob, Grep, Handler, Read};
        use serde_json::json;
        let cwd = TestFolder::new();
        let parent_id = uuid::Uuid::new_v4();
        let parent = Context::new(cwd.path().into()).with_capture_scope(&[parent_id]);
        let mut child = Context::new(cwd.path().into()).with_capture_scope(&[parent_id, uuid::Uuid::new_v4()]);
        child.command_output = parent.command_output.clone();
        let stranger = Context::new(cwd.path().into());
        let mut parent_log = Capture::new(&parent);
        let mut child_log = Capture::new(&child);
        let mut other_log = Capture::new(&stranger);
        for log in [&mut parent_log, &mut child_log, &mut other_log] {
            log.save(b"an output fixture\n").unwrap();
        }

        let archive = child_log.path.with_file_name(format!("ledger-{}.log", uuid::Uuid::new_v4()));
        fs::write(&archive, b"ledgerfixture").unwrap();
        assert!(Read.call(&parent, json!({"file_path":archive}).as_object().unwrap()).is_err());
        assert!(Grep.call(&parent, json!({"path":archive,"pattern":"ledgerfixture"}).as_object().unwrap()).is_err());
        let hits = Grep
            .call(
                &parent,
                json!({"path":archive.parent(),"pattern":"ledgerfixture","output_mode":"content"}).as_object().unwrap(),
            )
            .unwrap();
        assert!(!hits.contains("ledgerfixture"));
        let project = cwd.path().join(archive.file_name().unwrap());
        fs::copy(&archive, &project).unwrap();
        assert!(
            Read.call(&parent, json!({"file_path":project}).as_object().unwrap()).unwrap().contains("ledgerfixture")
        );
        fs::remove_file(archive).unwrap();
        let read = json!({"file_path": child_log.path});
        assert!(Read.call(&parent, read.as_object().unwrap()).unwrap().contains("an output fixture"));
        assert!(Read.call(&stranger, read.as_object().unwrap()).is_err());
        let read_parent = json!({"file_path": parent_log.path});
        assert!(Read.call(&child, read_parent.as_object().unwrap()).is_err());
        let glob = json!({"path": child_log.root, "pattern": "**/bash-*.log"});
        let found = Glob.call(&parent, glob.as_object().unwrap()).unwrap();
        assert!(found.contains(&super::super::shown(&child_log.path)));
        assert!(!found.contains(&super::super::shown(&other_log.path)));
        let grep = json!({"path": child_log.root, "pattern": "an output fixture"});
        let found = Grep.call(&parent, grep.as_object().unwrap()).unwrap();
        assert!(!found.contains(&super::super::shown(&child_log.path)));
        assert!(!found.contains(&super::super::shown(&other_log.path)));
        let grep_private = json!({"path": other_log.path, "pattern": "an output fixture"});
        assert!(Grep.call(&parent, grep_private.as_object().unwrap()).is_err());

        for mut log in [parent_log, child_log, other_log] {
            log.finish();
            let path = log.path.clone();
            drop(log);
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn a_finished_capture_closes_its_writer_and_can_still_be_read() {
        let dir = TestFolder::new();
        let mut log = Capture::in_dir(dir.path(), dir.path(), 20).unwrap();
        log.save(b"finished").unwrap();
        log.finish();
        assert!(log.file.is_none());
        assert_eq!(log.preview(false, false, None), "finished");
        assert!(log.file.is_none());
    }

    #[test]
    fn a_saved_capture_resolves_only_in_its_own_session() {
        let dir = TestFolder::new();
        let owner = super::super::Context::new(dir.path().to_path_buf());
        let other = super::super::Context::new(dir.path().to_path_buf());
        let mut capture = Capture::new(&owner);
        capture.push(b"the saved command output");
        capture.finish();
        let mut reopened = Capture::restore(&owner, capture.saved().unwrap()).unwrap();
        assert_eq!(reopened.preview_at(4, None), "saved command output");
        assert!(Capture::restore(&other, capture.saved().unwrap()).is_none());
        fs::remove_file(&capture.path).unwrap();
    }

    #[test]
    fn sweeper_keeps_a_running_capture_past_its_retention_age() {
        let dir = TestFolder::new();
        let mut log = Capture::in_dir(dir.path(), dir.path(), 20).unwrap();
        log.save(b"active").unwrap();
        let expired = SystemTime::now() - RETENTION - Duration::from_secs(60);
        log.file.as_ref().unwrap().set_modified(expired).unwrap();
        sweep(dir.path());
        assert!(log.path.exists());
        log.finish();
        log.released_summary();
        File::options().write(true).open(&log.path).unwrap().set_modified(expired).unwrap();
        sweep(dir.path());
        assert!(!log.path.exists());
    }

    #[test]
    fn eviction_waits_for_the_finished_answer() {
        let dir = TestFolder::new();
        let mut log = Capture::in_dir(dir.path(), dir.path(), 20).unwrap();
        log.save(b"answer").unwrap();
        log.finish();
        let _quota = budget::lock(dir.path()).unwrap();
        assert!(!budget::remove_finished(&log.path).unwrap());
        drop(_quota);
        assert_eq!(log.preview_at(0, None), "answer");
        log.released_summary();
        let _quota = budget::lock(dir.path()).unwrap();
        assert!(budget::remove_finished(&log.path).unwrap());
    }

    #[test]
    fn only_expired_capture_files_are_swept() {
        let dir = std::env::temp_dir().join(format!("cs-sweep-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let expired = dir.join(format!("bash-{}.log", uuid::Uuid::new_v4()));
        let recent = dir.join(format!("bash-{}.log", uuid::Uuid::new_v4()));
        let unrelated = dir.join("unrelated.log");
        let old = SystemTime::now() - RETENTION - Duration::from_secs(3600);
        File::create(&expired).unwrap().set_modified(old).unwrap();
        File::create(&unrelated).unwrap().set_modified(old).unwrap();
        fs::write(&recent, "recent").unwrap();
        sweep(&dir);
        assert!(!expired.exists());
        assert!(recent.exists() && unrelated.exists());
        for path in [recent, unrelated] {
            fs::remove_file(path).unwrap();
        }
        fs::remove_file(dir.join(".quota-v2")).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}

#[cfg(test)]
mod busy_tests {
    #[test]
    fn a_busy_cache_is_said_and_not_tried_again_in_the_fallback_folder() {
        super::budget::BUSY.set(true);
        let error = super::directory().unwrap_err();
        super::budget::BUSY.set(false);
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    }
}
