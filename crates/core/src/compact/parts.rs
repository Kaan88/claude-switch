//! Optional incremental handovers. The boundaries and binary reduction
//! tree are exactly the ones used by a single foreground make().
use super::*;
use crate::util;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(super) struct Options {
    pub background: bool,
    clean: Box<dyn Fn(&str) -> String + Send + Sync>,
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
        self.parts = Some(Options { background, clean: Box::new(clean) });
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
        if !data.has_finished_part() {
            return Ok(empty);
        }
        let path = data.session.file.with_extension("parts");
        let wait = if options.background { Duration::ZERO } else { Duration::from_secs(180) };
        // Lock before reading, across the writer calls. A foreground job
        // reuses everything a concurrent background job has just finished.
        let lock = util::lock_beside_until(&path, Instant::now() + wait, || true)
            .map_err(|_| "Could not lock the session's summary parts.")?;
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
            return Ok(fields);
        }
        self.saved.insert(key, fields.clone());
        let bytes = serde_json::to_vec(&self.saved).expect("summary strings serialize");
        util::write_private(path, &bytes).map_err(|_| "Could not save the session's summary parts.")?;
        Ok(fields)
    }
}
