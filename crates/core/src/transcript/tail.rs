use super::MAX_LINE;
use std::fs::{self, File, Metadata};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub(super) const CHECKPOINT_BYTES: u64 = 256;

/// Keep at most `limit` bytes of a record, but consume it all up to newline or EOF.
pub(super) fn bounded_line(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    oversized: &mut bool,
    limit: usize,
) -> io::Result<(u64, bool)> {
    let mut consumed = 0;
    loop {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            return Ok((consumed, false));
        }
        let end = newline(bytes);
        let n = end.map_or(bytes.len(), |i| i + 1);
        if !*oversized {
            *oversized = n > limit.saturating_sub(line.len());
            if *oversized {
                line.clear();
            } else {
                line.extend_from_slice(&bytes[..n]);
            }
        }
        reader.consume(n);
        consumed += n as u64;
        if end.is_some() {
            return Ok((consumed, true));
        }
    }
}

/// Byte cursor shared by session views and the lightweight agent statistics reducer.
pub(super) struct Tail {
    pub(super) path: PathBuf,
    file: File,
    pub(super) chunk: usize,
    cursor: u64,
    history: History,
    pending_start: u64,
    pending: Vec<u8>,
    clipped: bool,
    oversized: bool,
    checkpoint: Vec<u8>,
    modified: Option<std::time::SystemTime>,
}

#[derive(Default)]
struct History {
    /// The next backward read starts just before this byte, possibly inside a record.
    head: u64,
    /// End of that record's suffix, including any clipped bytes still in `Tail::pending`.
    /// The length is `end - head`, even if oversized.
    end: u64,
    /// In reverse order so an older fragment can be appended without moving the newer bytes.
    suffix: Vec<u8>,
}

impl History {
    fn at(offset: u64) -> Self {
        Self { head: offset, end: offset, suffix: Vec::new() }
    }

    fn oversized(&self) -> bool {
        self.end - self.head > MAX_LINE as u64
    }

    fn prepend(&mut self, start: u64, bytes: &[u8]) {
        self.head = start;
        if self.oversized() {
            self.suffix = Vec::new();
        } else {
            self.suffix.extend(bytes.iter().rev());
        }
    }
}

impl Tail {
    pub(super) fn open(path: &Path, chunk: usize) -> io::Result<Self> {
        let file = File::open(path)?;
        Ok(Self {
            path: path.to_owned(),
            file,
            chunk,
            cursor: 0,
            history: History::default(),
            pending_start: 0,
            pending: Vec::new(),
            clipped: false,
            oversized: false,
            checkpoint: Vec::new(),
            modified: None,
        })
    }

    /// How far the file has been read (past a record still being written, too).
    pub(super) fn offset(&self) -> u64 {
        self.cursor
    }

    /// Where the whole records read so far end: a record still being written starts here.
    pub(super) fn complete_to(&self) -> u64 {
        self.pending_start
    }

    pub(super) fn sample(&self) -> Option<(u64, std::time::SystemTime)> {
        self.modified.map(|time| (self.pending_start, time))
    }

    /// The length of the file this tail holds open (it can outlive the path, deleted or moved).
    pub(super) fn held_len(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    pub(super) fn modified(&self) -> Option<std::time::SystemTime> {
        self.file.metadata().ok()?.modified().ok()
    }

    pub(super) fn created(&self) -> Option<std::time::SystemTime> {
        self.file.metadata().ok()?.created().ok()
    }

    /// Begin following at a process's attachment point, not inside a pre-existing record.
    pub(super) fn from_offset(path: &Path, offset: u64) -> io::Result<Self> {
        let mut tail = Self::open(path, 0)?;
        let meta = tail.file.metadata()?;
        tail.cursor = if offset <= meta.len() { offset } else { 0 };
        tail.pending_start = tail.cursor;
        if tail.cursor != 0 && tail.read(tail.cursor - 1, 1)? != b"\n" {
            tail.clipped = true;
            tail.history = History::at(tail.cursor);
        }
        tail.remember(meta.modified().ok())?;
        Ok(tail)
    }

    /// Start an unpolled attachment at the beginning, keeping its original open file.
    pub(super) fn rewind_unread(&mut self) {
        debug_assert!(self.pending.is_empty());
        self.cursor = 0;
        self.pending_start = 0;
        self.history = History::at(0);
        self.clipped = false;
        self.checkpoint.clear();
    }

    /// As [`Tail::rewind_unread`], but from `at` (a byte before the cursor): a record cut there is
    /// skipped, as when a tail opens at an offset.
    pub(super) fn rewind_unread_to(&mut self, at: u64) -> io::Result<()> {
        let at = at.min(self.cursor);
        self.rewind_unread();
        if at > 0 {
            self.cursor = at;
            self.pending_start = at;
            self.history = History::at(at);
            self.clipped = self.read(at - 1, 1)? != b"\n";
        }
        Ok(())
    }

    pub(super) fn read(&mut self, start: u64, len: u64) -> io::Result<Vec<u8>> {
        self.file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        self.file.by_ref().take(len).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    pub(super) fn initial(&mut self, mut visit: impl FnMut(u64, &[u8])) -> io::Result<()> {
        let meta = self.file.metadata()?;
        let size = meta.len();
        let start = size.saturating_sub(self.chunk.min(MAX_LINE) as u64);
        let bytes = self.read(start, size - start)?;
        self.cursor = start + bytes.len() as u64;
        self.remember(meta.modified().ok())?;
        let skip = if start == 0 {
            0
        } else if let Some(i) = newline(&bytes) {
            i + 1
        } else {
            self.history = History { end: self.cursor, ..History::at(start) };
            self.clipped = true;
            self.pending_start = start;
            self.pending = bytes;
            return Ok(());
        };
        let mut offset = start + skip as u64;
        self.history = History::at(offset);
        for line in bytes[skip..].split_inclusive(|&byte| byte == b'\n') {
            if line.ends_with(b"\n") {
                visit(offset, line);
                offset += line.len() as u64;
            } else {
                self.pending.extend_from_slice(line);
            }
        }
        self.pending_start = offset;
        Ok(())
    }

    fn remember(&mut self, modified: Option<std::time::SystemTime>) -> io::Result<()> {
        let start = self.cursor.saturating_sub(CHECKPOINT_BYTES);
        self.checkpoint = self.read(start, self.cursor - start)?;
        self.modified = modified;
        Ok(())
    }

    pub(super) fn replaced(&mut self) -> io::Result<bool> {
        let held = self.file.metadata()?;
        if held.len() < self.cursor {
            return Ok(true);
        }
        if self.cursor != 0 {
            if held.len() == self.cursor && self.modified.is_some() && held.modified().ok() != self.modified {
                return Ok(true);
            }
            let len = self.checkpoint.len() as u64;
            if len != 0 && self.read(self.cursor - len, len)? != self.checkpoint {
                return Ok(true);
            }
        }
        let path_meta = match fs::metadata(&self.path) {
            Ok(meta) => meta,
            // The writer may be between rename and recreate. Keep the old view until a new path exists.
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        };
        Ok(different_identity(&held, &path_meta)
            // On Windows stable std doesn't expose the file index. Comparing against the open handle
            // also catches replacements that inherit the former path's creation time.
            || ((path_meta.len(), path_meta.modified().ok()) != (held.len(), held.modified().ok())
                && self.file.metadata().is_ok_and(|now| {
                    (now.len(), now.modified().ok()) == (held.len(), held.modified().ok())
                })))
    }

    pub(super) fn append(&mut self, mut visit: impl FnMut(u64, &[u8])) -> io::Result<()> {
        self.append_until(
            || false,
            |at, line| {
                if let Some(line) = line {
                    visit(at, line);
                }
            },
        )?;
        Ok(())
    }

    /// Resume from the last byte, retaining progress if the worker yields between records.
    /// `None` passed to the visitor is an oversized record. The return value proves a complete
    /// snapshot through the sampled length, with no partial record at its end.
    pub(super) fn append_until(
        &mut self,
        yield_now: impl Fn() -> bool,
        mut visit: impl FnMut(u64, Option<&[u8]>),
    ) -> io::Result<bool> {
        let meta = self.file.metadata()?;
        if meta.len() <= self.cursor {
            return Ok(self.pending_start == self.cursor && !self.clipped);
        }
        self.file.seek(SeekFrom::Start(self.cursor))?;
        let mut reader = BufReader::new(self.file.by_ref().take(meta.len() - self.cursor));
        while !yield_now() {
            let limit = if self.clipped {
                (MAX_LINE as u64).saturating_sub(self.pending_start - self.history.head) as usize
            } else {
                MAX_LINE
            };
            let (count, complete) = bounded_line(&mut reader, &mut self.pending, &mut self.oversized, limit)?;
            self.cursor += count;
            if self.clipped {
                self.history.end = self.cursor;
                if self.oversized {
                    self.history.suffix = Vec::new();
                }
            }
            if !complete {
                break;
            }
            if self.clipped {
                // The line began outside the initial budget. Hand its newly completed suffix to
                // history, including any part of its prefix a previous press already read.
                self.clipped = false;
                if !self.oversized {
                    self.pending.reverse();
                    self.pending.append(&mut self.history.suffix);
                    std::mem::swap(&mut self.history.suffix, &mut self.pending);
                }
            } else {
                visit(self.pending_start, (!self.oversized).then_some(&self.pending));
            }
            self.pending.clear();
            self.oversized = false;
            self.pending_start = self.cursor;
        }
        drop(reader);
        self.remember(meta.modified().ok())?;
        Ok(self.cursor == meta.len() && self.pending_start == self.cursor && !self.clipped)
    }

    pub(super) fn has_earlier(&self) -> bool {
        self.history.head != 0
    }

    /// Where the records read so far begin: those before it are history not yet read.
    pub(super) fn head(&self) -> u64 {
        self.history.head
    }

    /// Read each byte once, keeping split records across chunks and presses. Visit only whole
    /// lines, in file order within this chunk, without borrowing bytes from the next chunk.
    pub(super) fn earlier(&mut self, limit: u64, mut visit: impl FnMut(u64, &[u8])) -> io::Result<u64> {
        let end = self.history.head;
        let count = limit.min(end);
        if count == 0 {
            return Ok(0);
        }
        let start = end - count;
        let bytes = self.read(start, count)?;
        if bytes.len() as u64 != count {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let Some(last) = bytes.iter().rposition(|&b| b == b'\n').map(|i| i + 1).or((start == 0).then_some(0)) else {
            self.history.prepend(start, &bytes);
            if self.clipped && self.history.oversized() {
                self.pending.clear();
                self.oversized = true;
            }
            return Ok(count);
        };
        let first = if start == 0 { 0 } else { newline(&bytes).unwrap() + 1 };
        let mut offset = start + first as u64;
        for line in bytes[first..last].split_inclusive(|&b| b == b'\n') {
            if line.len() <= MAX_LINE {
                visit(offset, line);
            }
            offset += line.len() as u64;
        }
        self.history.prepend(offset, &bytes[last..]);
        if self.clipped {
            // The previously clipped line is still live. Keep its recovered prefix for poll.
            self.oversized |= self.history.oversized();
            if self.oversized {
                self.pending.clear();
            } else {
                self.history.suffix.reverse();
                self.history.suffix.append(&mut self.pending);
                std::mem::swap(&mut self.history.suffix, &mut self.pending);
            }
            self.pending_start = offset;
            self.clipped = false;
        } else if offset < self.history.end && !self.history.oversized() {
            self.history.suffix.reverse();
            visit(offset, &self.history.suffix);
        }
        self.history = History::at(start + first as u64);
        self.history.prepend(start, &bytes[..first]);
        Ok(count)
    }
}

#[cfg(unix)]
fn different_identity(a: &Metadata, b: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.dev(), a.ino()) != (b.dev(), b.ino())
}

#[cfg(not(unix))]
fn different_identity(a: &Metadata, b: &Metadata) -> bool {
    a.created().ok() != b.created().ok()
}

fn newline(bytes: &[u8]) -> Option<usize> {
    bytes.iter().position(|&byte| byte == b'\n')
}
