//! Which parts of the messages Switch sent from the message box were long pastes (owner,
//! 2026-12-13). Claude Code records any long bracketed paste inside `<pasted_content>` tags, and
//! Chat sends what was typed as a bracketed paste too, so the transcript alone cannot tell a
//! pasted card from text typed in Chat. Switch keeps its own record, `sent-pastes.json` beside
//! `config.json`: for each prompt it sent with cards, the session, the prompt's offset in its
//! transcript and the byte ranges of the text that was pasted. The conversation shows a card
//! where the record says so, and nothing where it says nothing (a message sent before the record,
//! or typed in the terminal, shows as it did before the cards).
//!
//! The file holds no text: session ids, offsets and range pairs only.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Refusal;
use crate::util::{lock_beside, read_bounded, write_private};

const FILE: &str = "sent-pastes.json";
/// What is kept: the sessions with the newest record, and of each its newest prompts.
const MOST_SESSIONS: usize = 500;
const MOST_PROMPTS: usize = 200;

/// Every recorded prompt, by session (its id in lower case) and by the prompt's offset in its
/// transcript, with the byte ranges of its text that were pasted.
#[derive(Clone, Debug, Default)]
pub struct Records {
    sessions: BTreeMap<String, Session>,
    revision: u64,
}

impl PartialEq for Records {
    fn eq(&self, other: &Self) -> bool {
        self.sessions == other.sessions
    }
}

impl Eq for Records {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Session {
    updated_ms: u64,
    prompts: BTreeMap<u64, Vec<Range<usize>>>,
}

impl Records {
    pub fn path(roots: &crate::Roots) -> PathBuf {
        roots.config_file().with_file_name(FILE)
    }

    /// The record as the file at `path` holds it; a missing or damaged file is an empty one.
    pub fn load(path: &Path) -> Self {
        read_bounded(path, crate::APP_FILE_LIMIT).map_or_else(|_| Self::default(), |bytes| Self::parse(&bytes))
    }

    fn parse(bytes: &[u8]) -> Self {
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else { return Self::default() };
        let mut records = Self::default();
        for (id, session) in value["sessions"].as_object().into_iter().flatten() {
            let mut entry = Session { updated_ms: session["updatedMs"].as_u64().unwrap_or(0), ..Default::default() };
            for (offset, ranges) in session["prompts"].as_object().into_iter().flatten() {
                let ranges = ranges.as_array().map(|pairs| {
                    pairs
                        .iter()
                        .filter_map(|pair| {
                            let start = usize::try_from(pair[0].as_u64()?).ok()?;
                            let end = usize::try_from(pair[1].as_u64()?).ok()?;
                            Some(start..end)
                        })
                        .collect::<Vec<_>>()
                });
                if let Some(ranges) = ranges.filter(|ranges| !ranges.is_empty())
                    && let Ok(offset) = offset.parse::<u64>()
                {
                    entry.prompts.insert(offset, ranges);
                }
            }
            if !entry.prompts.is_empty() {
                records.sessions.insert(id.to_ascii_lowercase(), entry);
            }
        }
        records
    }

    /// Bumps on every change, so a view can cache its layout by it.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The pasted ranges of the prompt at `offset` of `session`, when Switch recorded it.
    pub fn ranges(&self, session: &str, offset: u64) -> Option<&[Range<usize>]> {
        self.sessions.get(&session.to_ascii_lowercase())?.prompts.get(&offset).map(Vec::as_slice)
    }

    /// Records the pasted ranges of the prompt at `offset` of `session`.
    pub fn record(&mut self, session: &str, offset: u64, ranges: &[Range<usize>], now_ms: u64) {
        if session.is_empty() || ranges.is_empty() {
            return;
        }
        let entry = self.sessions.entry(session.to_ascii_lowercase()).or_default();
        entry.updated_ms = entry.updated_ms.max(now_ms);
        entry.prompts.insert(offset, ranges.to_vec());
        self.revision = self.revision.wrapping_add(1);
        while entry.prompts.len() > MOST_PROMPTS {
            let oldest = *entry.prompts.keys().next().expect("not empty");
            entry.prompts.remove(&oldest);
        }
        while self.sessions.len() > MOST_SESSIONS {
            let oldest = self
                .sessions
                .iter()
                .min_by_key(|(_, session)| session.updated_ms)
                .map(|(id, _)| id.clone())
                .expect("not empty");
            self.sessions.remove(&oldest);
        }
    }

    /// Takes in what the file holds that this record does not: each prompt's ranges are written
    /// whole by one sender, so both sets of prompts are kept.
    fn merge(&mut self, file: &Self) {
        for (id, session) in &file.sessions {
            let entry = self.sessions.entry(id.clone()).or_default();
            entry.updated_ms = entry.updated_ms.max(session.updated_ms);
            for (offset, ranges) in &session.prompts {
                entry.prompts.entry(*offset).or_insert_with(|| ranges.clone());
            }
        }
    }

    fn json(&self) -> Value {
        let sessions: serde_json::Map<String, Value> = self
            .sessions
            .iter()
            .map(|(id, session)| {
                let prompts: serde_json::Map<String, Value> = session
                    .prompts
                    .iter()
                    .map(|(offset, ranges)| {
                        (offset.to_string(), Value::Array(ranges.iter().map(|r| json!([r.start, r.end])).collect()))
                    })
                    .collect();
                (id.clone(), json!({ "updatedMs": session.updated_ms, "prompts": prompts }))
            })
            .collect();
        json!({ "version": 1, "sessions": sessions })
    }

    /// Writes the record to `path` beside the app lock, with what the file holds meanwhile.
    pub fn save(&self, path: &Path) -> Result<(), Refusal> {
        let _lock = lock_beside(path)?;
        let mut merged = self.clone();
        if let Ok(bytes) = read_bounded(path, crate::APP_FILE_LIMIT) {
            merged.merge(&Self::parse(&bytes));
        }
        let bytes = crate::util::json_bytes(path, &merged.json())?;
        write_private(path, &bytes)
    }
}

/// Of `ranges`, those that are not empty, lie one after another and end on characters of `text`.
pub fn valid(text: &str, ranges: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut kept = Vec::with_capacity(ranges.len());
    let mut end = 0;
    for range in ranges {
        if !range.is_empty() && range.start >= end && text.get(range.clone()).is_some() {
            kept.push(range.clone());
            end = range.end;
        }
    }
    kept
}

/// Where the pastes of a message Switch sent stand in the prompt the transcript records for it.
///
/// `prompt` is the record's text with Claude Code's paste tags taken out and `tags` where each
/// stood; `sent` is the message as Switch wrote it and `pastes` the ranges of its cards. Claude
/// Code puts line breaks between what was typed and a paste, so between two parts any number of
/// line breaks is allowed, and after the last; each part is found in a tag of its own, or as it
/// was sent. `None` when the record is not this message: nothing is guessed from it.
pub fn placed(prompt: &str, tags: &[Range<usize>], sent: &str, pastes: &[Range<usize>]) -> Option<Vec<Range<usize>>> {
    let pastes = valid(sent, pastes);
    if pastes.is_empty() {
        return None;
    }
    // The parts of the message in order: what was typed and each paste, no empty typed part.
    let mut parts = Vec::new();
    let mut at = 0;
    for range in &pastes {
        if at < range.start {
            parts.push((&sent[at..range.start], false));
        }
        parts.push((&sent[range.clone()], true));
        at = range.end;
    }
    if at < sent.len() {
        parts.push((&sent[at..], false));
    }
    let mut pos = picture_markers(prompt);
    let mut tag = 0;
    let mut placed = Vec::with_capacity(pastes.len());
    for (part, pasted) in parts {
        while tags.get(tag).is_some_and(|t| t.end <= pos) {
            tag += 1;
        }
        let breaks = prompt[pos..].bytes().take_while(|&b| b == b'\n').count();
        let as_sent = (0..=breaks)
            .find(|&skip| prompt[pos + skip..].starts_with(part))
            .map(|skip| pos + skip..pos + skip + part.len());
        // In a tag of its own comes first: the line breaks Claude Code put around the tags are
        // not taken for the paste's own blank lines.
        let own = tags.get(tag).filter(|t| {
            prompt.get(pos..t.start).is_some_and(|gap| gap.bytes().all(|b| b == b'\n'))
                && prompt.get(t.start..t.end) == Some(part)
        });
        let range = own.cloned().or(as_sent)?;
        pos = range.end;
        if own.is_some() {
            tag += 1;
        }
        if pasted {
            placed.push(range);
        }
    }
    (placed.len() == pastes.len() && prompt[pos..].bytes().all(|b| b == b'\n')).then_some(placed)
}

/// Where the text starts in a prompt that begins with Claude Code's picture markers
/// ("[Image #1][Image #2] look at this"): after them and the spaces among them.
fn picture_markers(prompt: &str) -> usize {
    let mut rest = prompt;
    loop {
        let trimmed = rest.trim_start_matches(' ');
        let Some(after) = trimmed.strip_prefix("[Image #") else { break };
        let Some((digits, tail)) = after.split_once(']') else { break };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        rest = tail;
    }
    prompt.len() - rest.trim_start_matches(' ').len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str, part: &str) -> Range<usize> {
        let start = text.find(part).expect("the part is in the text");
        start..start + part.len()
    }

    fn one(range: Range<usize>) -> Vec<Range<usize>> {
        std::iter::once(range).collect()
    }

    #[test]
    fn each_pasted_card_is_placed_where_the_transcript_records_it() {
        let paste = "\n\nline 1\nline 2\nline 3\nline 4\n\n";
        let whole = 0..paste.len();
        // A message that is only a paste, in a tag of its own or as sent, blank lines kept.
        let prompt = format!("{paste}\n");
        assert_eq!(
            placed(&prompt, &one(at(&prompt, paste)), paste, std::slice::from_ref(&whole)),
            Some(one(at(&prompt, paste)))
        );
        assert_eq!(placed(paste, &[], paste, std::slice::from_ref(&whole)), Some(one(whole.clone())));
        // A paste, then a caption.
        let sent = format!("{paste}please explain");
        let prompt = format!("{paste}\n\nplease explain");
        assert_eq!(
            placed(&prompt, std::slice::from_ref(&whole), &sent, std::slice::from_ref(&whole)),
            Some(one(whole.clone()))
        );
        // A caption, then the paste.
        let caption = "Look at this:";
        let sent = format!("{caption}{paste}");
        let prompt = format!("{caption}\n{paste}");
        let tag = at(&prompt, paste);
        assert_eq!(placed(&prompt, std::slice::from_ref(&tag), &sent, &one(caption.len()..sent.len())), Some(one(tag)));
        // Typed text, a paste, typed text: what was typed is no card, though it has line breaks.
        let (typed, card, after) = ("one\ntwo\nthree\nfour", "p1\np2\np3\np4", "and\nthen\nsome\nmore");
        let sent = format!("{typed}{card}{after}");
        let prompt = format!("{typed}\n\n{card}\n\n{after}\n");
        let (t1, t2, t3) = (at(&prompt, typed), at(&prompt, card), at(&prompt, after));
        assert_eq!(
            placed(&prompt, &[t1, t2.clone(), t3], &sent, &one(typed.len()..typed.len() + card.len())),
            Some(one(t2))
        );
        // Two pastes in a row with nothing typed between, as 2.1.346 records them.
        let (first, second) = ("Fix this", "m\nm\nm");
        let sent = format!("{first}{second}");
        let prompt = format!("{first}\n\n\n{second}\n");
        let (a, b) = (at(&prompt, first), at(&prompt, second));
        assert_eq!(
            placed(&prompt, &[a.clone(), b.clone()], &sent, &[0..first.len(), first.len()..sent.len()]),
            Some(vec![a, b])
        );
        // Picture markers Claude Code writes in front of the message.
        let prompt = format!("[Image #1][Image #2] {first}\n{second}");
        let base = "[Image #1][Image #2] ".len();
        assert_eq!(
            placed(&prompt, &[], &sent, &[0..first.len(), first.len()..sent.len()]),
            Some(vec![base..base + first.len(), base + first.len() + 1..base + sent.len() + 1])
        );
    }

    #[test]
    fn nothing_is_guessed_from_a_prompt_that_is_not_the_message() {
        let paste = "a\nb\nc\nd";
        let whole = one(0..paste.len());
        assert_eq!(placed(paste, &[], paste, &whole), Some(whole.clone()));
        assert_eq!(placed("a\nb\nc\nd later", &[], paste, &whole), None, "other words after");
        assert_eq!(placed("x a\nb\nc\nd", &[], paste, &whole), None, "other words before");
        assert_eq!(placed("a\nb\nc\nd x", &[], "a\nb\nc\nd y", &whole), None, "other words at the end");
        assert_eq!(placed("ab", &[], "ab", &one(1..1)), None, "an empty range");
        assert_eq!(placed(paste, &[], "x", &one(0..1)), None, "a range outside the message");
        assert_eq!(valid("é", &[0..1, 1..2, 0..2]), one(0..2), "only whole characters, in order");
        assert_eq!(valid("abcd", &[2..4, 1..3, 1..1]), one(2..4));
    }

    #[test]
    fn the_record_round_trips_without_text_and_survives_a_damaged_file() {
        let dir = std::env::temp_dir().join(format!("claude-switch-sent-pastes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join(FILE);
        let mut records = Records::default();
        assert!(records.ranges("s", 1).is_none());
        records.record("S1", 40, &[0..10, 12..20], 2);
        records.record("s1", 7, &one(3..5), 1);
        records.record("", 1, &one(0..1), 1);
        records.record("s2", 1, &[], 1);
        assert_eq!(records.ranges("S1", 40), Some(&[0..10, 12..20][..]));
        assert_eq!(records.ranges("s1", 7), Some(one(3..5).as_slice()));
        assert!(records.ranges("s2", 1).is_none() && records.ranges("", 1).is_none());
        records.save(&file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"prompts\"") && !text.contains("line"), "no text is kept: {text}");
        assert_eq!(Records::load(&file), records);
        // Another window's record is kept beside this one's.
        let mut other = Records::default();
        other.record("s1", 9, &one(0..2), 3);
        other.save(&file).unwrap();
        assert_eq!(Records::load(&file).ranges("s1", 9), Some(one(0..2).as_slice()));
        records.save(&file).unwrap();
        let both = Records::load(&file);
        assert_eq!((both.ranges("s1", 9).is_some(), both.ranges("S1", 40).is_some()), (true, true));
        // A damaged or missing file is an empty record.
        std::fs::write(&file, b"{not json").unwrap();
        assert_eq!(Records::load(&file), Records::default());
        assert_eq!(Records::load(&dir.join("missing")), Records::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_record_stays_bounded() {
        let mut records = Records::default();
        let unit = one(0..1);
        for i in 0..(MOST_PROMPTS as u64 + 5) {
            records.record("s", i, &unit, i);
        }
        assert_eq!(records.sessions["s"].prompts.len(), MOST_PROMPTS);
        assert_eq!(
            (records.ranges("s", 0).is_none(), records.ranges("s", MOST_PROMPTS as u64 + 4).is_some()),
            (true, true)
        );
        let mut many = Records::default();
        for i in 0..(MOST_SESSIONS + 5) {
            many.record(&format!("s{i}"), 1, &unit, i as u64);
        }
        assert_eq!(many.sessions.len(), MOST_SESSIONS);
        assert_eq!((many.ranges("s0", 1).is_none(), many.ranges("s504", 1).is_some()), (true, true));
    }
}
