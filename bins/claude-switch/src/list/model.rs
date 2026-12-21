//! Grouping, filters and search ranking. No drawing and no clock reads.

use claude_switch_core::Session;

use crate::list::search::{Fields, Query};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Running,
    Waiting,
    Pinned,
    Unseen,
    Hidden,
    Archived,
}

impl Filter {
    pub const ALL: [Self; 7] =
        [Self::All, Self::Running, Self::Waiting, Self::Pinned, Self::Unseen, Self::Hidden, Self::Archived];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Running => "Running",
            Self::Waiting => "Waiting",
            Self::Pinned => "Pinned",
            Self::Unseen => "Unseen",
            Self::Hidden => "Hidden",
            Self::Archived => "Archived here",
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Flags {
    pub running: bool,
    /// True when a session is actively executing a turn or background work (distinct from an open
    /// idle tab, so Scout shows Idle when resting and animated/reduced only while working; L12).
    pub working: bool,
    pub waiting: bool,
    pub pinned: bool,
    pub unseen: bool,
    pub hidden: bool,
}

impl Flags {
    pub fn matches(self, filter: Filter) -> bool {
        match filter {
            Filter::All => true,
            Filter::Running => self.running,
            Filter::Waiting => self.waiting,
            Filter::Pinned => self.pinned,
            Filter::Unseen => self.unseen,
            Filter::Hidden => self.hidden,
            Filter::Archived => false, // Local archive visibility is handled before this filter.
        }
    }
}

pub const DAY: u64 = 86_400_000;
pub const BUCKETS: [&str; 5] = ["Today", "Yesterday", "This week", "Earlier this month", "Older"];

pub fn local_day(ms: u64, offset: i32) -> i64 {
    (ms as i64 + i64::from(offset) * 60_000).div_euclid(DAY as i64)
}

pub struct Calendar {
    offset: i32,
    today: i64,
    week_start: i64,
    month_start: i64,
}

impl Calendar {
    pub fn at(now: u64, offset: i32) -> Self {
        let today = local_day(now, offset);
        let date = mdshared_app::fmt::date((now / 1000) as i64, offset);
        let month_day = date.rsplit_once('-').and_then(|(_, day)| day.parse::<i64>().ok()).unwrap_or(1);
        Self { offset, today, week_start: today - (today + 3).rem_euclid(7), month_start: today + 1 - month_day }
    }
    pub fn bucket(&self, at: u64) -> usize {
        if at == 0 {
            return 4;
        }
        let day = local_day(at, self.offset);
        match self.today - day {
            ..=0 => 0,
            1 => 1,
            _ if day >= self.week_start => 2,
            _ if day >= self.month_start => 3,
            _ => 4,
        }
    }
}

/// What a session found by its id scores: above any match of the words.
const BY_ID: i32 = i32::MAX / 2;
/// The fewest hex digits a pasted id prefix needs; a shorter one is an ordinary search.
const ID_PREFIX: usize = 8;

/// The session id a query names: the query itself when it is a whole id or a prefix of at least
/// eight hex digits, or the id after `--resume` in a pasted command line (`claude --resume <id>`,
/// as hand-overs give it). Lowercase.
fn queried_id(query: &str) -> Option<String> {
    let words: Vec<&str> = query.split_whitespace().collect();
    let id = match words.iter().position(|w| *w == "--resume" || w.starts_with("--resume=")) {
        Some(at) => words[at].strip_prefix("--resume=").or_else(|| words.get(at + 1).copied())?,
        None if words.len() == 1 => words[0],
        None => return None,
    };
    let id = id.trim_matches(['"', '\'']);
    let hex = id.chars().filter(char::is_ascii_hexdigit).count();
    let shape =
        id.starts_with(|c: char| c.is_ascii_hexdigit()) && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    (shape && hex >= ID_PREFIX).then(|| id.to_ascii_lowercase())
}

/// The query names this session by its id (whole, a prefix, or in a pasted `--resume` line).
pub fn id_matches(query: &str, s: &Session) -> bool {
    queried_id(query).is_some_and(|id| s.id.to_ascii_lowercase().starts_with(id.as_str()))
}

/// How well `query` matches a session: [`BY_ID`] when it names the session's id, else the
/// words' match (see [`search`]); `None` when it does not match.
pub fn score(query: &Query, f: &SessionFields) -> Option<i32> {
    let by_id = id_matches(query.raw(), f.session).then_some(BY_ID);
    by_id.max(query.score(&f.search()))
}

/// The candidates `query` matches, best first, newer first among equals.
pub fn rank<'a>(query: &str, candidates: impl IntoIterator<Item = (usize, SessionFields<'a>)>) -> Vec<usize> {
    let query = Query::parse(query);
    let mut ranked: Vec<_> = candidates
        .into_iter()
        .filter_map(|(i, f)| {
            let quality = if query.is_empty() { 0 } else { score(&query, &f)? };
            Some((std::cmp::Reverse((quality, f.session.last_active_ms)), i))
        })
        .collect();
    ranked.sort_unstable();
    ranked.into_iter().map(|(_, i)| i).collect()
}

/// What a session is searched by, beside its own fields.
pub struct SessionFields<'a> {
    pub name: Option<&'a str>,
    pub session: &'a Session,
    pub folder: &'a str,
    pub topic: Option<&'a str>,
    /// The project's name, where the list groups by project.
    pub project: Option<&'a str>,
}

impl<'a> SessionFields<'a> {
    pub fn new(session: &'a Session, name: Option<&'a str>, folder: &'a str) -> Self {
        Self { name, session, folder, topic: None, project: None }
    }

    pub(crate) fn search(&self) -> Fields<'a> {
        let s = self.session;
        Fields {
            name: self.name,
            title: &s.title,
            prompt: &s.last_prompt,
            folder: self.folder,
            path: s.cwd.to_str().unwrap_or_default(),
            branch: s.branch.as_deref(),
            topic: self.topic,
            project: self.project,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_midnight_week_month_and_unknown() {
        let bucket = |now, at, offset| Calendar::at(now, offset).bucket(at);
        let thursday = 1_764_244_800_000; // 2025-11-27 12:00 UTC
        assert_eq!(bucket(thursday, thursday, 0), 0);
        assert_eq!(bucket(thursday, thursday - DAY, 0), 1);
        assert_eq!(bucket(thursday, thursday - 2 * DAY, 0), 2);
        assert_eq!(bucket(thursday, thursday - 7 * DAY, 0), 3);
        assert_eq!(bucket(thursday, thursday - 30 * DAY, 0), 4);
        assert_eq!(bucket(thursday, 0, 0), 4);
        let midnight = thursday / DAY * DAY;
        assert_eq!(bucket(midnight, midnight - 10 * 60_000, 0), 1);
        assert_eq!(bucket(midnight, midnight - 10 * 60_000, 60), 0);
        let monday = midnight + 4 * DAY;
        assert_eq!(bucket(monday, monday - 2 * DAY, 0), 4);
    }

    #[test]
    fn better_match_then_newer_and_all_search_fields() {
        let mut list = crate::demo::scan(&crate::demo::config()).sessions;
        list.truncate(5);
        for (i, s) in list.iter_mut().enumerate() {
            s.last_active_ms = 1_000 - i as u64;
            s.title = format!("Session {i}");
            s.last_prompt = String::new();
            s.branch = None;
        }
        list[0].title = "A loose a-b-c".into();
        list[1].title = "ABC older".into();
        list[2].last_prompt = "Unique needle from user".into();
        list[3].last_prompt = format!("{}needle in the end", "z ".repeat(472));
        list[4].title = "abc".into();
        list[4].branch = Some("feat/abc-thing".into());
        let candidates = || {
            list.iter().enumerate().map(|(i, session)| {
                let folder = if i == 2 { "xyz-folder" } else { "" };
                (i, SessionFields::new(session, (i == 3).then_some("ABC renamed"), folder))
            })
        };
        // The exact title first, then title or name words, newest first; letters spread
        // through "a-b-c" are not "abc".
        assert_eq!(rank("ABC", candidates()), [4, 1, 3]);
        assert_eq!(rank("unique needle", candidates()), [2]);
        assert_eq!(rank("xyz-folder", candidates()), [2]);
        assert_eq!(rank("xyzfolder", candidates()), [2], "a fuzzy folder");
        assert_eq!(rank("renamed", candidates()), [3]);
        assert_eq!(rank("needle in the end", candidates()), [3]);
        assert_eq!(rank("thing", candidates()), [4], "the branch");
        assert_eq!(rank("title:needle", candidates()), Vec::<usize>::new());
        assert_eq!(rank("", candidates()), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn a_word_in_the_title_beats_the_same_word_in_a_newer_prompt() {
        let mut list = crate::demo::scan(&crate::demo::config()).sessions;
        list.truncate(3);
        list[0].last_active_ms = 3;
        list[0].title = "Other".into();
        list[0].last_prompt = "check the turkish subtitles".into();
        list[1].last_active_ms = 2;
        list[1].title = "Turkish subtitle proofread".into();
        list[2].last_active_ms = 1;
        list[2].title = "Other".into();
        list[2].cwd = r"C:\work\turkish-subs".into();
        let candidates = || list.iter().enumerate().map(|(i, s)| (i, SessionFields::new(s, None, "")));
        assert_eq!(rank("turkish sub", candidates()), [1, 2, 0]);
        assert_eq!(rank("prompt:turkish", candidates()), [0]);
    }

    #[test]
    fn a_session_is_found_by_its_id_a_prefix_or_a_pasted_resume_line() {
        let mut list = crate::demo::scan(&crate::demo::config()).sessions;
        list.truncate(3);
        list[0].id = "0a1b2c3d-1111-4222-8333-444455556666".into();
        list[1].id = "0a1b2c3d-9999-4222-8333-444455556666".into();
        list[2].id = "7f00e2aa-1111-4222-8333-444455556666".into();
        // An older title that names the id's start word for word still comes after the id.
        list[2].title = "notes on 7f00e2aa".into();
        list[0].title = "Fix the parser".into();
        let candidates = || list.iter().enumerate().map(|(i, session)| (i, SessionFields::new(session, None, "")));
        assert_eq!(rank("0a1b2c3d-1111-4222-8333-444455556666", candidates()), [0]);
        assert_eq!(rank("0A1B2C3D-1111-4222-8333-444455556666", candidates()), [0], "any case");
        assert_eq!(rank("0a1b2c3d-1111", candidates()), [0]);
        let both = rank("0a1b2c3d", candidates());
        assert!(both.len() == 2 && both.contains(&0) && both.contains(&1), "a prefix both share: both");
        assert_eq!(rank("claude --resume 0a1b2c3d-9999-4222-8333-444455556666", candidates()), [1]);
        assert_eq!(rank("  claude  --resume \"0a1b2c3d-9999-4222-8333-444455556666\" --model x", candidates()), [1]);
        assert_eq!(rank("--resume=7f00e2aa-1111-4222-8333-444455556666", candidates()), [2]);
        assert_eq!(rank("cd x && claude --resume 7f00e2aa", candidates()), [2]);
        // Fewer than eight hex digits, or other words around an id: ordinary search, as before.
        assert_eq!(queried_id("0a1b2c3"), None);
        assert_eq!(queried_id("7f00e2aa parser"), None);
        assert_eq!(queried_id("deadline-2026"), None);
        assert_eq!(queried_id("--resume"), None);
        assert_eq!(rank("7f00e2aa", candidates()), [2]);
        assert_eq!(rank("Fix the parser", candidates())[0], 0);
    }
}
