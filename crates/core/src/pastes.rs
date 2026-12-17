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

use serde_json::Value;

use crate::Refusal;
use crate::util::{lock_beside, read_bounded, write_private};

const FILE: &str = "sent-pastes.json";
/// What is kept: the sessions with the newest record, and of each its newest prompts.
const MOST_SESSIONS: usize = 500;
const MOST_PROMPTS: usize = 200;

/// Claude Code's threshold (2.1.346, measured). Ignore surrounding line breaks.
pub fn long(text: &str) -> bool {
    let text = text.trim_matches(['\n', '\r']);
    text.encode_utf16().count() > 800 || line_breaks(text) > 2
}

/// CRLF counts as one break. Lone CR and LF each count as one as well.
pub fn line_breaks(text: &str) -> usize {
    text.match_indices(['\r', '\n']).filter(|&(at, ending)| ending == "\n" || !text[at + 1..].starts_with('\n')).count()
}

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
        Self::retain_prompts(entry);
        self.retain_sessions();
    }

    fn retain_prompts(entry: &mut Session) {
        while entry.prompts.len() > MOST_PROMPTS {
            entry.prompts.pop_first();
        }
    }

    fn retain_sessions(&mut self) {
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

    /// Writes complete prompt entries newest first, leaving room for both closing objects.
    fn bounded_json(&self, limit: usize) -> Vec<u8> {
        let mut newest: Vec<_> = self.sessions.iter().collect();
        newest.sort_unstable_by_key(|(id, session)| std::cmp::Reverse((session.updated_ms, *id)));
        let mut bytes = br#"{"version":1,"sessions":{"#.to_vec();
        let start = bytes.len();
        for (id, session) in newest {
            let key = serde_json::to_string(id).expect("a session id serializes");
            let header = format!(r#"{key}:{{"updatedMs":{},"prompts":{{"#, session.updated_ms);
            let rollback = bytes.len();
            // Allow one session separator and four closing braces.
            if rollback + header.len() + 5 > limit {
                continue;
            }
            if rollback > start {
                bytes.push(b',');
            }
            bytes.extend_from_slice(header.as_bytes());
            let prompts = bytes.len();
            for (offset, ranges) in session.prompts.iter().rev() {
                let pairs: Vec<_> = ranges.iter().map(|r| [r.start, r.end]).collect();
                let pairs = serde_json::to_vec(&pairs).expect("integer ranges serialize");
                let key = format!(r#""{offset}":"#);
                let comma = usize::from(bytes.len() > prompts);
                if bytes.len() + comma + key.len() + pairs.len() + 4 > limit {
                    continue;
                }
                if comma != 0 {
                    bytes.push(b',');
                }
                bytes.extend_from_slice(key.as_bytes());
                bytes.extend_from_slice(&pairs);
            }
            if bytes.len() == prompts {
                bytes.truncate(rollback);
            } else {
                bytes.extend_from_slice(b"}}");
            }
        }
        bytes.extend_from_slice(b"}}");
        bytes
    }

    /// Writes the record to `path` beside the app lock, with what the file holds meanwhile.
    pub fn save(&self, path: &Path) -> Result<(), Refusal> {
        let _lock = lock_beside(path)?;
        let mut merged = self.clone();
        if let Ok(bytes) = read_bounded(path, crate::APP_FILE_LIMIT) {
            merged.merge(&Self::parse(&bytes));
        }
        merged.sessions.values_mut().for_each(Self::retain_prompts);
        merged.retain_sessions();
        write_private(path, &merged.bounded_json(crate::APP_FILE_LIMIT))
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
/// was sent. An empty input range list matches a plain send and returns an empty list.
/// `None` when the record is not this message: nothing is guessed from it.
pub fn placed(
    prompt: &str,
    tags: &[Range<usize>],
    sent: &str,
    pastes: &[Range<usize>],
    pictures: usize,
) -> Option<Vec<Range<usize>>> {
    let ranges = valid(sent, pastes);
    if (!pastes.is_empty() && ranges.is_empty()) || (sent.is_empty() && pictures == 0) {
        return None;
    }
    let pastes = ranges;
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
    if prompt == sent {
        return Some(pastes);
    }
    align(prompt, tags, &parts, 0).or_else(|| {
        let pos = picture_markers(prompt, pictures)?;
        let spaces = prompt[pos..].bytes().take_while(|&b| b == b' ').count();
        (0..=spaces).find_map(|skip| align(prompt, tags, &parts, pos + skip))
    })
}

fn align(prompt: &str, tags: &[Range<usize>], parts: &[(&str, bool)], mut pos: usize) -> Option<Vec<Range<usize>>> {
    let mut tag = 0;
    let mut placed = Vec::new();
    for &(part, pasted) in parts {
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
    prompt[pos..].bytes().all(|b| b == b'\n').then_some(placed)
}

/// Reads at most the number of image blocks confirmed by the transcript.
fn picture_markers(prompt: &str, pictures: usize) -> Option<usize> {
    let mut rest = prompt;
    for _ in 0..pictures {
        let Some(after) = rest.trim_start_matches(' ').strip_prefix("[Image #") else { break };
        let Some((digits, tail)) = after.split_once(']') else { break };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        rest = tail;
    }
    (rest.len() < prompt.len()).then_some(prompt.len() - rest.len())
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
            placed(&prompt, &one(at(&prompt, paste)), paste, std::slice::from_ref(&whole), 0),
            Some(one(at(&prompt, paste)))
        );
        assert_eq!(placed(paste, &[], paste, std::slice::from_ref(&whole), 0), Some(one(whole.clone())));
        // A paste, then a caption.
        let sent = format!("{paste}please explain");
        let prompt = format!("{paste}\n\nplease explain");
        assert_eq!(
            placed(&prompt, std::slice::from_ref(&whole), &sent, std::slice::from_ref(&whole), 0),
            Some(one(whole.clone()))
        );
        // A caption, then the paste.
        let caption = "Look at this:";
        let sent = format!("{caption}{paste}");
        let prompt = format!("{caption}\n{paste}");
        let tag = at(&prompt, paste);
        assert_eq!(
            placed(&prompt, std::slice::from_ref(&tag), &sent, &one(caption.len()..sent.len()), 0),
            Some(one(tag))
        );
        // Typed text, a paste, typed text: what was typed is no card, though it has line breaks.
        let (typed, card, after) = ("one\ntwo\nthree\nfour", "p1\np2\np3\np4", "and\nthen\nsome\nmore");
        let sent = format!("{typed}{card}{after}");
        let prompt = format!("{typed}\n\n{card}\n\n{after}\n");
        let (t1, t2, t3) = (at(&prompt, typed), at(&prompt, card), at(&prompt, after));
        assert_eq!(
            placed(&prompt, &[t1, t2.clone(), t3], &sent, &one(typed.len()..typed.len() + card.len()), 0),
            Some(one(t2))
        );
        // Two pastes in a row with nothing typed between, as 2.1.346 records them.
        let (first, second) = ("Fix this", "m\nm\nm");
        let sent = format!("{first}{second}");
        let prompt = format!("{first}\n\n\n{second}\n");
        let (a, b) = (at(&prompt, first), at(&prompt, second));
        assert_eq!(
            placed(&prompt, &[a.clone(), b.clone()], &sent, &[0..first.len(), first.len()..sent.len()], 0),
            Some(vec![a, b])
        );
        // Picture markers Claude Code writes in front of the message.
        let prompt = format!("[Image #1][Image #2] {first}\n{second}");
        let base = "[Image #1][Image #2] ".len();
        assert_eq!(
            placed(&prompt, &[], &sent, &[0..first.len(), first.len()..sent.len()], 2),
            Some(vec![base..base + first.len(), base + first.len() + 1..base + sent.len() + 1])
        );
    }

    #[test]
    fn nothing_is_guessed_from_a_prompt_that_is_not_the_message() {
        let paste = "a\nb\nc\nd";
        let whole = one(0..paste.len());
        assert_eq!(placed(paste, &[], paste, &whole, 0), Some(whole.clone()));
        assert_eq!(placed("a\nb\nc\nd later", &[], paste, &whole, 0), None, "other words after");
        assert_eq!(placed("x a\nb\nc\nd", &[], paste, &whole, 0), None, "other words before");
        assert_eq!(placed("a\nb\nc\nd x", &[], "a\nb\nc\nd y", &whole, 0), None, "other words at the end");
        assert_eq!(placed("ab", &[], "ab", &one(1..1), 0), None, "an empty range");
        assert_eq!(placed(paste, &[], "x", &one(0..1), 0), None, "a range outside the message");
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

    #[test]
    fn alignment_keeps_indents_and_literal_image_markers() {
        for text in ["    indented\nline\nline\nline", "[Image #1] literal\nline\nline\nline"] {
            let whole = one(0..text.len());
            assert_eq!(placed(text, &[], text, &whole, 0), Some(whole.clone()));
            let with_wrapper = format!("\n{text}\n");
            assert_eq!(placed(&with_wrapper, &[], text, &whole, 0), Some(one(1..1 + text.len())));
            let with_picture = format!("[Image #9] {text}");
            assert_eq!(placed(&with_picture, &[], text, &whole, 0), None);
            assert_eq!(placed(&with_picture, &[], text, &whole, 1), Some(one(11..11 + text.len())));
        }
    }

    #[test]
    fn saving_prunes_after_merging_and_keeps_the_file_readable_at_its_size_limit() {
        let scratch = crate::util::testing::TempDir::new("sent-pastes-retention");
        let file = scratch.0.join(FILE);
        let mut records = Records::default();
        for i in 0..MOST_PROMPTS as u64 {
            records.record("s", i, &one(0..1), i);
        }
        records.save(&file).unwrap();
        records.record("s", MOST_PROMPTS as u64, &one(0..1), 1000);
        records.save(&file).unwrap();
        let loaded = Records::load(&file);
        assert_eq!(loaded.sessions["s"].prompts.len(), MOST_PROMPTS);
        assert!(loaded.ranges("s", 0).is_none());
        assert!(loaded.ranges("s", MOST_PROMPTS as u64).is_some());

        let ranges: Vec<_> = (10_000_000..10_040_000).map(|i| i * 2..i * 2 + 1).collect();
        let mut oversized = Records::default();
        for i in 0..20 {
            oversized.record("large", i, &ranges, i);
        }
        oversized.save(&file).unwrap();
        assert!(std::fs::metadata(&file).unwrap().len() <= crate::APP_FILE_LIMIT as u64);
        let loaded = Records::load(&file);
        assert!(loaded.ranges("large", 0).is_none());
        assert_eq!(loaded.ranges("large", 19), Some(ranges.as_slice()));
    }
}
