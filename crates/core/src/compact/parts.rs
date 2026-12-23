//! Optional incremental handovers. The boundaries and binary reduction
//! tree are exactly the ones used by a single foreground make().
use super::*;
use crate::util;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(super) struct Options {
    pub background: bool,
    clean: Box<dyn Fn(&str) -> String + Send + Sync>,
    keep: Box<dyn Fn() -> bool + Send + Sync>,
    /// Why the background asks no writer any more ([`Handover::check_request`]).
    pub unusable: std::sync::OnceLock<String>,
}

/// Why a summary could not use the session's parts: another writer has them.
pub const PARTS_BUSY: &str = "Another summary of this session is still being written.";

/// Removes the parts of the session in `file` when one was saved since `time`: an undo took back
/// work that they may tell of. A later summary writes again what it needs.
pub fn forget_parts_since(file: &Path, time: std::time::SystemTime) {
    let path = file.with_extension("parts");
    let newer = |m: std::fs::Metadata| m.is_file() && m.modified().map_or(true, |saved| saved >= time);
    if std::fs::symlink_metadata(&path).is_ok_and(newer) {
        let _ = std::fs::remove_file(&path);
    }
}

impl Handover {
    /// Opt in separately for each snapshot. Ordinary Claude handovers
    /// have no cache and make exactly the requests they always made.
    pub fn with_parts(mut self, background: bool, clean: impl Fn(&str) -> String + Send + Sync + 'static) -> Self {
        // Mask whole fields before a part boundary can split a key.
        for work in self.turns.iter_mut().flat_map(|turn| &mut turn.work) {
            let (super::Work::Answer(text)
            | super::Work::Tool(text)
            | super::Work::Notice(text)
            | super::Work::Failure(text)) = work;
            *text = clean(text);
        }
        self.parts =
            Some(Options { background, clean: Box::new(clean), keep: Box::new(|| true), unusable: Default::default() });
        self
    }

    /// After [`Self::with_parts`]: an answer that arrives when `keep` says no is not saved.
    pub fn keep_parts_while(mut self, keep: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        if let Some(parts) = &mut self.parts {
            parts.keep = Box::new(keep);
        }
        self
    }

    /// A still-growing last part is never eligible, even if it is long.
    pub fn has_finished_part(&self) -> bool {
        self.visit_parts(PART_CHARS, false, |_, sealed| if sealed { Err(()) } else { Ok(()) }).is_err()
    }
}

#[derive(Default)]
pub(super) struct Cache<'a> {
    native: bool,
    file: Option<(PathBuf, &'a Options, util::Held)>,
    saved: BTreeMap<String, [String; FIELDS]>,
}

impl<'a> Cache<'a> {
    pub fn open(data: &'a Handover) -> Result<Self, String> {
        let empty = Self { native: data.summary_only, ..Default::default() };
        let Some(options) = &data.parts else { return Ok(empty) };
        let path = data.session.file.with_extension("parts");
        // Another writer can have begun when there still was a finished part, before a compaction.
        if !data.has_finished_part() && (options.background || !path.with_extension("parts.lock").exists()) {
            return Ok(empty);
        }
        // The background waits only for a writer that was ended and has not yet let go.
        let wait = Duration::from_secs(if options.background { 2 } else { 180 });
        // What forbids a request (Stop, closing, other settings) ends the wait. The checks can read
        // the settings: not at every look at the lock.
        let checked = std::cell::Cell::new(Instant::now());
        let refused = std::cell::RefCell::new(None);
        let goes_on = || {
            if checked.get().elapsed() >= Duration::from_millis(100) {
                *refused.borrow_mut() = data.check_request().err();
                checked.set(Instant::now());
            }
            refused.borrow().is_none()
        };
        // Lock before reading, across the writer calls. A foreground job
        // reuses everything a concurrent background job has just finished.
        let lock = util::lock_beside_until(&path, Instant::now() + wait, goes_on);
        if let Some(why) = refused.into_inner() {
            return Err(why);
        }
        let lock = lock.map_err(|e| match e {
            util::LockError::Busy => PARTS_BUSY,
            util::LockError::Refused(_) => "Could not lock the session's summary parts.",
        })?;
        let saved = util::read_regular_bounded(&path, 16 * 1024 * 1024)
            .ok()
            .and_then(|(bytes, _)| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Ok(Self { file: Some((path, options, lock)), saved, ..empty })
    }

    pub fn step(
        &mut self,
        end: usize,
        depth: usize,
        name: &str,
        input: &str,
        submit: &mut impl FnMut(&str) -> Result<String, String>,
    ) -> Result<[String; FIELDS], String> {
        let Some((path, options, _)) = &self.file else { return summarize_step(name, input, self.native, submit) };
        // End alone can alias an edit, an undo branch or a change of focus.
        // Include the exact evidence and instructions in the identity.
        let digest = ring::digest::digest(&ring::digest::SHA256, input.as_bytes());
        let key = format!("v2-{end}-{depth}-{digest:?}");
        if let Some(fields) = self.saved.get(&key)
            && (!self.native || informative(fields))
        {
            return Ok(fields.clone().map(|field| (options.clean)(&field)));
        }
        let mut fields = summarize_step(name, input, self.native, submit)?;
        for field in &mut fields {
            *field = (options.clean)(field)
        }
        // Unknown fields are legal intermediate answers, but cannot
        // satisfy a final merge. Leave them retryable.
        if !fields.iter().any(|field| says_something(field)) {
            if options.background {
                // The writer has failed: what it writes would be paid again after each stretch of
                // the conversation. Another writer does not take over, or this one is asked first
                // the next time too.
                let why = format!("{name} returned no readable handover fields after two attempts.");
                return Err(options.unusable.get_or_init(|| why).clone());
            }
            return Ok(fields);
        }
        if !(options.keep)() {
            return Err("Stopped.".into());
        }
        self.saved.insert(key, fields.clone());
        let bytes = serde_json::to_vec(&self.saved).expect("summary strings serialize");
        util::write_private(path, &bytes).map_err(|_| "Could not save the session's summary parts.")?;
        Ok(fields)
    }
}
