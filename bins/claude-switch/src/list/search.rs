//! What the Sessions list's search and the quick switcher match: words, quoted phrases and field
//! filters (`title:`, `name:`, `folder:`/`in:`, `prompt:`, `branch:`).
//!
//! Long texts (the original title, the last prompt, the path) match a word only where a word of
//! theirs begins with it, so letters scattered through a long prompt never count. Short labels
//! (the local name, the folder, branch, topic and project names) also take a fuzzy match, but only
//! one whose runs of letters begin words or are at least three letters long. Every word must match
//! somewhere; the score says where, best first: the whole name or title, a word of it, a fuzzy
//! name, the folder and other labels, the path, the prompt.

use mdshared_app::fuzzy;

/// The search equals the local name or the original title.
const EXACT: i32 = 1000;
/// A word starts a word of the local name or the original title (or a phrase is in it).
const TITLE_WORD: i32 = 8;
/// A fuzzy match of the local name.
const NAME_FUZZY: i32 = 6;
/// A word starts a word of the folder, branch, topic or project name.
const PLACE: i32 = 4;
/// A fuzzy match of the folder, branch, topic or project name; a word of the path.
const PLACE_FUZZY: i32 = 3;
/// A word of the last prompt.
const PROMPT: i32 = 2;
/// Found by search by meaning only: below every literal match.
pub const MEANING: i32 = 1;
/// The fewest letters a run of a fuzzy match needs when it does not begin a word.
const MID_WORD_RUN: usize = 3;

/// A field a search word can be limited to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    /// The local name or the original title.
    Title,
    /// The local name only.
    Name,
    /// The folder name or the path.
    Folder,
    Prompt,
    Branch,
}

impl Field {
    /// The chips' order.
    pub const ALL: [Self; 5] = [Self::Title, Self::Name, Self::Folder, Self::Prompt, Self::Branch];

    fn parse(key: &str) -> Option<Self> {
        Some(match key.to_ascii_lowercase().as_str() {
            "title" => Self::Title,
            "name" => Self::Name,
            "folder" | "in" => Self::Folder,
            "prompt" => Self::Prompt,
            "branch" => Self::Branch,
            _ => return None,
        })
    }

    /// The prefix a chip writes.
    pub fn key(self) -> &'static str {
        match self {
            Self::Title => "title:",
            Self::Name => "name:",
            Self::Folder => "in:",
            Self::Prompt => "prompt:",
            Self::Branch => "branch:",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Name => "Name",
            Self::Folder => "Folder",
            Self::Prompt => "Prompt",
            Self::Branch => "Branch",
        }
    }

    /// It picks sessions rather than text inside them: In conversations narrows by it.
    pub fn picks_sessions(self) -> bool {
        self != Self::Prompt
    }
}

/// A word or phrase as typed, with where its `key:` prefix is (empty when it has none) and where
/// its word begins (after the key, or after the blanks that follow it).
struct Token<'a> {
    field: Option<Field>,
    key: std::ops::Range<usize>,
    word_at: usize,
    end: usize,
    value: &'a str,
    phrase: bool,
    /// A `"phrase` whose closing quote is not typed yet: it runs to the end of the text.
    open: bool,
}

impl Token<'_> {
    fn session_field(&self) -> Option<Field> {
        self.field.filter(|f| f.picks_sessions())
    }

    fn conversation_field(&self, fallback: bool) -> Option<Field> {
        self.session_field().filter(|&f| !fallback || f == Field::Folder || self.word_at == self.key.end)
    }
}

/// Without an ordinary search word, spaced non-folder filters supply the words to look for.
fn conversation_fallback(tokens: &[Token<'_>]) -> bool {
    !tokens.iter().any(|t| t.session_field().is_none() && !t.value.trim().is_empty())
}

/// Quotes and brackets a word is wrapped in (`'turkish'`, `` `parser` ``, `“draft”`, `(draft)`):
/// not part of what is looked for.
const WRAPPERS: &[char] =
    &['"', '\'', '`', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{AB}', '\u{BB}', '(', ')', '[', ']', '{', '}'];

/// A typed word without the quotes or brackets around it and the sentence punctuation after it
/// ("parser.", "plan B,"), unless nothing would be left.
fn bare_word(word: &str) -> &str {
    let word = word.trim_matches(WRAPPERS);
    match word.trim_end_matches(|c| WRAPPERS.contains(&c) || sentence_mark(c)) {
        "" => word,
        bare => bare,
    }
}

fn sentence_mark(c: char) -> bool {
    matches!(c, '.' | ',' | ';' | ':' | '!' | '?')
}

/// The field filter `text` begins with (`title:`), and the key's length with its colon.
fn key_at(text: &str) -> Option<(Field, usize)> {
    // Don't search the rest of a pasted paragraph for a colon at every word.
    let len = text.bytes().take(7).take_while(u8::is_ascii_alphabetic).count();
    if text.as_bytes().get(len) != Some(&b':') {
        return None;
    }
    let k = &text[..len];
    Some((Field::parse(k)?, k.len() + 1))
}

/// Splits a search into words and `"quoted phrases"`, each optionally after a field filter
/// (`title:word`, `in:"a phrase"`; also `title: word`, the word after a space, unless it is a
/// filter itself). An unknown `key:` is part of the word.
fn tokens(text: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        let rest = &text[at..];
        at += rest.len() - rest.trim_start().len();
        let rest = &text[at..];
        if rest.is_empty() {
            break;
        }
        let (mut field, mut key, mut start) = (None, at..at, at);
        if let Some((f, len)) = key_at(rest) {
            (field, key, start) = (Some(f), at..at + len, at + len);
            let after = &text[start..];
            let word = after.trim_start();
            if word.len() < after.len() && !word.is_empty() && key_at(word).is_none() {
                start += after.len() - word.len();
            }
        }
        let body = &text[start..];
        let (value, phrase, open, used) = if let Some(after) = body.strip_prefix('"') {
            let end = after.find('"').unwrap_or(after.len());
            let mut used = 1 + end + usize::from(end < after.len());
            let suffix = &body[used..];
            let rest = suffix.trim_start_matches(sentence_mark);
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                used += suffix.len() - rest.len();
            }
            (&after[..end], true, end == after.len(), used)
        } else {
            let end = body.find(char::is_whitespace).unwrap_or(body.len());
            (bare_word(&body[..end]), false, false, end)
        };
        at = start + used;
        out.push(Token { field, key, word_at: start, end: at, value, phrase, open });
    }
    out
}

/// `text` with the `key:` prefixes of the words `which` picks replaced by `to`'s, or dropped
/// (with the blanks between a dropped key and its word). A tight rewrite also drops those blanks.
fn rekey(text: &str, which: impl Fn(&Token) -> bool, to: Option<Field>, tight: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let content_end = text.trim_end().len();
    let mut at = 0;
    for t in tokens(text) {
        out.push_str(&text[at..t.key.start]);
        if which(&t) {
            out.push_str(to.map_or("", Field::key));
            let start = if tight || to.is_none() { t.word_at } else { t.key.end };
            let body = &text[start..t.end];
            if to.is_none() && key_at(body).is_some() {
                // Keep a literal value like `in:cornell` a plain word when its outer key goes.
                out.push('`');
                out.push_str(body);
                out.push('`');
            } else {
                out.push_str(body);
            }
        } else {
            out.push_str(&text[t.key.start..t.end]);
            if to.is_none() && t.field.is_some() && t.end == t.key.end && t.end < content_end {
                // Don't let a retained empty key claim the next word when that word loses its key.
                out.push_str("\"\"");
            }
        }
        at = t.end;
    }
    out.push_str(&text[at..]);
    out
}

/// The search has no word to look for, only blanks, filters waiting for their word or empty
/// quotes: it is treated as no search at all.
pub fn is_blank(text: &str) -> bool {
    tokens(text).iter().all(|t| fold(t.value).is_empty())
}

/// The field the typed prefixes name, when they all name one: a filter still waiting for its
/// word counts. In the list every word must have it; In conversations only the words that pick
/// sessions count, the rest being what to look for.
pub fn typed_field(text: &str, conversations: bool) -> Option<Field> {
    let toks = tokens(text);
    let fallback = conversations && conversation_fallback(&toks);
    let mut fields = toks.iter().filter_map(|t| {
        if conversations {
            t.conversation_field(fallback).map(Some)
        } else if t.field.is_none() && fold(t.value).is_empty() {
            None
        } else {
            Some(t.field)
        }
    });
    let first = fields.next()??;
    fields.all(|f| f == Some(first)).then_some(first)
}

/// Some word has a field prefix that applies (In conversations, one that picks sessions) other
/// than `field`'s (any prefix, for `None`).
pub fn other_prefix(text: &str, conversations: bool, field: Option<Field>) -> bool {
    let toks = tokens(text);
    let fallback = conversations && conversation_fallback(&toks);
    toks.iter().any(|t| {
        let prefix = if conversations { t.conversation_field(fallback) } else { t.field };
        prefix.is_some() && prefix != field
    })
}

/// Rewrite all prefixes the chips can target. In conversations, join keys to their values so a
/// chip makes a real filter even when the spaced form was a fallback search word.
pub fn retarget(text: &str, conversations: bool, to: Option<Field>) -> String {
    rekey(text, |t| if conversations { t.session_field().is_some() } else { t.field.is_some() }, to, conversations)
}

/// Some word has a prefix the chips can rewrite, including a fallback word (see [`retarget`]).
pub fn has_prefix(text: &str, conversations: bool) -> bool {
    tokens(text).iter().any(|t| if conversations { t.session_field().is_some() } else { t.field.is_some() })
}

/// Entering In conversations: the filters that are not a folder become plain words again, which
/// the conversations are searched for, as the button promises.
pub fn keep_folders_only(text: &str) -> String {
    rekey(text, |t| t.session_field().is_some_and(|f| f != Field::Folder), None, false)
}

/// `text` with `field`'s prefix before each word that has none.
pub fn prefix_plain(text: &str, field: Field) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for t in tokens(text).iter().filter(|t| t.field.is_none() && !fold(t.value).is_empty()) {
        out.push_str(&text[at..t.key.start]);
        out.push_str(field.key());
        at = t.key.start;
    }
    out.push_str(&text[at..]);
    out
}

/// The text ends inside a `"phrase` whose closing quote is not typed yet.
pub fn open_quote(text: &str) -> bool {
    tokens(text).last().is_some_and(|t| t.open)
}

/// In conversations: the words that pick sessions (title, name, folder, branch), and the rest,
/// which are what to look for inside them (a `prompt:` word among them). A spaced non-folder
/// filter (`name: code-review`) supplies a search word when there is no ordinary search word.
pub fn conversation_split(text: &str) -> (Query, String) {
    let (filters, words) = conversation_parts(text);
    (filters, words.join(" "))
}

/// The same, with the words to look for as a list: a quoted phrase stays one entry (inner
/// whitespace as one space), so the conversation search can match it as written (2026-12-01
/// review: it was split into separate words there).
pub fn conversation_parts(text: &str) -> (Query, Vec<String>) {
    let toks = tokens(text);
    let fallback = conversation_fallback(&toks);
    let mut filters = Vec::new();
    let mut words = Vec::new();
    for t in toks {
        let value = fold(t.value);
        if value.is_empty() {
            continue;
        }
        if let Some(field) = t.conversation_field(fallback) {
            filters.push(Term { field: Some(field), text: value, phrase: t.phrase });
        } else {
            words.push(value.split_whitespace().collect::<Vec<_>>().join(" "));
        }
    }
    (Query { raw: String::new(), terms: filters }, words)
}

/// One word or phrase of a search, case-folded.
#[derive(Debug, PartialEq, Eq)]
struct Term {
    field: Option<Field>,
    text: String,
    phrase: bool,
}

/// A parsed search.
#[derive(Debug, Default)]
pub struct Query {
    raw: String,
    terms: Vec<Term>,
}

/// The texts of a session a search looks at.
#[derive(Clone, Copy, Debug, Default)]
pub struct Fields<'a> {
    pub name: Option<&'a str>,
    pub title: &'a str,
    pub prompt: &'a str,
    pub folder: &'a str,
    pub path: &'a str,
    pub branch: Option<&'a str>,
    pub topic: Option<&'a str>,
    pub project: Option<&'a str>,
}

/// Lowercase, one char of the text at a time, with each run of whitespace as one space. The dot
/// that lowercasing `İ` leaves after its `i` (U+0307) is dropped, so "istanbul" finds "İstanbul".
fn folded(text: &str) -> impl Iterator<Item = char> + '_ {
    let mut space = false;
    let mut prev = None;
    text.chars().flat_map(char::to_lowercase).filter(move |&c| {
        if c == '\u{307}' && prev == Some('i') {
            return false;
        }
        prev = Some(c);
        let ws = c.is_whitespace();
        let keep = !(ws && space);
        space = ws;
        keep
    })
}

fn fold(text: &str) -> String {
    folded(text.trim()).map(|c| if c.is_whitespace() { ' ' } else { c }).collect()
}

/// `rest` begins a word after `prev`: after a separator or the start, a lower to upper case
/// change, or a letter to digit change (as the toolkit's fuzzy matcher sees words), or at the
/// last capital of a run of capitals that lower-case letters follow ("Server" in "HTTPServer"),
/// but not one a plural's "s" or word-final "es" follows ("PDFs", "APIs", "OSes").
fn word_start(prev: Option<char>, rest: &str) -> bool {
    let mut ahead = rest.chars();
    let Some(c) = ahead.next() else { return false };
    let (next, after) = (ahead.next(), ahead.next());
    let plural = (next == Some('s') && !after.is_some_and(char::is_lowercase))
        || (next == Some('e') && after == Some('s') && !ahead.next().is_some_and(char::is_alphanumeric));
    c.is_alphanumeric()
        && prev.is_none_or(|p| {
            !p.is_alphanumeric()
                || (p.is_lowercase() && c.is_uppercase())
                || (p.is_alphabetic() && c.is_numeric())
                || (p.is_uppercase() && c.is_uppercase() && next.is_some_and(char::is_lowercase) && !plural)
        })
}

/// A path's start that a search word may begin with (`~/.claude`, `./src`, `../foo`): the
/// sessions' paths are absolute, so the word is looked for without it.
fn without_path_start(low: &str) -> &str {
    let mut word = low;
    while let Some(rest) = ["~/", "~\\", "./", ".\\", "../", "..\\"].iter().find_map(|p| word.strip_prefix(p)) {
        word = rest;
    }
    if word.is_empty() { low } else { word }
}

/// A word that begins with one of these, or with a symbol or emoji, matches as written.
const LITERAL_START: &str = ".#-@$~/\\+";

fn literal(word: &str) -> bool {
    word.starts_with(|c: char| !c.is_alphanumeric() && (LITERAL_START.contains(c) || !c.is_ascii()))
        || !word.contains(char::is_alphanumeric)
}

fn starts_with_folded(text: &str, low: &str) -> bool {
    let mut t = folded(text);
    let slash = |c: char| c == '/' || c == '\\';
    low.chars().all(|c| t.next().is_some_and(|d| d == c || (c == ' ' && d.is_whitespace()) || (slash(c) && slash(d))))
}

/// `low`'s letters and digits run on from the start of `text` through the next words, the
/// separators between them skipped, each word passed whole having at least two letters:
/// "turkishsub" in "Turkish subtitle", "claudeswitch" in "Claude Switch", not "abc" in "a-b-c".
fn joined_words(text: &str, low: &str) -> bool {
    // One letter with punctuation ("c++", "c#") is not a word run on: it would start every word.
    if low.chars().filter(|c| c.is_alphanumeric()).nth(1).is_none() {
        return false;
    }
    let mut q = low.chars().filter(|c| c.is_alphanumeric()).peekable();
    let mut run = 0;
    for d in folded(text) {
        let Some(&c) = q.peek() else { break };
        if !d.is_alphanumeric() {
            if run == 1 {
                return false;
            }
            run = 0;
        } else if d == c {
            q.next();
            run += 1;
        } else {
            return false;
        }
    }
    q.peek().is_none()
}

/// A word of `text` (or a camelCase part of one) begins with `low`, or with consecutive words
/// (see [`joined_words`]). A word that begins with `. # - @ $ ~ / +` (`.env`, `#42`,
/// `--resume`), a symbol or an emoji matches as written, anywhere, after a path's start such as
/// `~/` is dropped; other punctuation in front (`_private`) reaches the letters after it.
fn word_match(text: &str, low: &str) -> bool {
    let low = without_path_start(low);
    if literal(low) {
        return phrase_match(text, low);
    }
    let low = low.trim_start_matches(|c: char| !c.is_alphanumeric());
    let mut prev = None;
    text.char_indices().any(|(i, c)| {
        let rest = &text[i..];
        let hit = word_start(prev, rest) && (starts_with_folded(rest, low) || joined_words(rest, low));
        prev = Some(c);
        hit
    })
}

/// `low` appears anywhere in `text`, case and runs of whitespace aside.
fn phrase_match(text: &str, low: &str) -> bool {
    text.char_indices().any(|(i, _)| starts_with_folded(&text[i..], low))
}

/// A fuzzy match of `word` in a short label that is not letters scattered through it: every run of
/// consecutive matched letters begins a word of the label or is at least three letters long.
fn fuzzy_match(text: &str, word: &str) -> bool {
    // The toolkit cuts a longer query, which would then match on its start alone.
    if word.chars().nth(fuzzy::MAX_QUERY).is_some() {
        return false;
    }
    let Some(m) = fuzzy::score(word, text) else { return false };
    let chars: Vec<char> = text.chars().take(fuzzy::MAX_CANDIDATE).collect();
    let begins = |j: usize| {
        let rest: String = chars[j..].iter().take(4).collect();
        word_start(j.checked_sub(1).map(|p| chars[p]), &rest)
    };
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &at in &m.positions {
        let at = at as usize;
        match runs.last_mut() {
            Some((start, len)) if *start + *len == at => *len += 1,
            _ => runs.push((at, 1)),
        }
    }
    !runs.is_empty() && runs.iter().all(|&(start, len)| begins(start) || len >= MID_WORD_RUN)
}

impl Term {
    fn matches(&self, text: &str) -> bool {
        if self.phrase { phrase_match(text, &self.text) } else { word_match(text, &self.text) }
    }

    /// A short label: words, or failing that a fuzzy match of good quality.
    fn label(&self, text: Option<&str>, word: i32, fuzzy: i32) -> Option<i32> {
        let text = text?;
        if self.matches(text) {
            Some(word)
        } else {
            (!self.phrase && !literal(without_path_start(&self.text)) && fuzzy_match(text, &self.text)).then_some(fuzzy)
        }
    }

    fn long(&self, text: &str, tier: i32) -> Option<i32> {
        self.matches(text).then_some(tier)
    }

    /// The best field's score. The last prompt, the lowest and longest, is read only when nothing
    /// else matched.
    fn best(&self, f: &Fields) -> Option<i32> {
        use Field::*;
        let any = self.field.is_none();
        let is = |field| self.field == Some(field);
        let best = [
            (any || is(Title) || is(Name)).then(|| self.label(f.name, TITLE_WORD, NAME_FUZZY)).flatten(),
            (any || is(Title)).then(|| self.long(f.title, TITLE_WORD)).flatten(),
            (any || is(Folder)).then(|| self.label(Some(f.folder), PLACE, PLACE_FUZZY)).flatten(),
            (any || is(Folder)).then(|| self.long(f.path, PLACE_FUZZY)).flatten(),
            (any || is(Branch)).then(|| self.label(f.branch, PLACE, PLACE_FUZZY)).flatten(),
            any.then(|| self.label(f.topic, PLACE, PLACE_FUZZY)).flatten(),
            any.then(|| self.label(f.project, PLACE, PLACE_FUZZY)).flatten(),
        ]
        .into_iter()
        .flatten()
        .max();
        best.or_else(|| (any || is(Prompt)).then(|| self.long(f.prompt, PROMPT)).flatten())
    }
}

impl Query {
    /// The words of a search (see [`tokens`]); a filter with nothing after it is ignored while it
    /// is being typed.
    pub fn parse(text: &str) -> Self {
        Self::parse_in(text, None)
    }

    /// The same, with the words that have no prefix limited to `scope` (the picked chip).
    pub fn parse_in(text: &str, scope: Option<Field>) -> Self {
        let terms = tokens(text)
            .into_iter()
            .filter_map(|t| {
                let text = fold(t.value);
                (!text.is_empty()).then(|| Term { field: t.field.or(scope), text, phrase: t.phrase })
            })
            .collect();
        Self { raw: text.trim().to_owned(), terms }
    }

    /// The search as typed, trimmed.
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// No word to look for (`title:` still waiting for its word, a lone `"`): the same as an
    /// empty search.
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Some word is limited to a field: search by meaning, which has no fields, stays out.
    pub fn has_filters(&self) -> bool {
        self.terms.iter().any(|t| t.field.is_some())
    }

    /// `None` unless every word matches somewhere; higher is a better match. An empty search
    /// matches everything with 0.
    pub fn score(&self, f: &Fields) -> Option<i32> {
        let mut total = 0;
        for term in &self.terms {
            total += term.best(f)?;
        }
        Some(total + if self.exact(f) { EXACT } else { 0 })
    }

    /// The words, joined, are the whole local name or original title.
    fn exact(&self, f: &Fields) -> bool {
        use Field::*;
        if self.terms.is_empty() || self.terms.iter().any(|t| !matches!(t.field, None | Some(Title | Name))) {
            return false;
        }
        let whole = self.terms.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join(" ");
        let name_only = self.terms.iter().any(|t| t.field == Some(Name));
        f.name.is_some_and(|n| fold(n) == whole) || (!name_only && fold(f.title) == whole)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(field: Option<Field>, text: &str, phrase: bool) -> Term {
        Term { field, text: text.into(), phrase }
    }

    #[test]
    fn review_wrapped_and_single_letter_words_and_rooted_paths() {
        let f = fields(None, "Read parser notes for _x and C++ under /a", "", "work");
        let lost: Vec<_> = [r#""parser notes","#, "_x", r"\a", "(`C++!`)."]
            .into_iter()
            .filter(|q| Query::parse(q).score(&f).is_none())
            .collect();
        assert!(lost.is_empty(), "{lost:?}");
        assert!(Query::parse(r"\a").score(&fields(None, "another place", "", "")).is_none());
    }

    #[test]
    fn review_literal_prefix_is_not_a_fuzzy_label() {
        assert!(Query::parse("name:.env").score(&fields(Some(".en-name-vault"), "", "", "")).is_none());
    }

    #[test]
    fn words_phrases_and_filters_parse() {
        let q =
            Query::parse(r#"  Turkish title:Sub "Exact  Phrase" in:"my folder" prompt:http://x name: branch: nope:y"#);
        assert_eq!(
            q.terms,
            [
                term(None, "turkish", false),
                term(Some(Field::Title), "sub", false),
                term(None, "exact phrase", true),
                term(Some(Field::Folder), "my folder", true),
                term(Some(Field::Prompt), "http://x", false),
                term(Some(Field::Branch), "nope:y", false),
            ]
        );
        assert!(q.has_filters());
        assert!(!Query::parse("a \"b c").has_filters());
        assert_eq!(Query::parse("a \"b c").terms[1], term(None, "b c", true), "an open quote runs to the end");
        assert_eq!(Query::parse("NAME:x FOLDER:y").terms[1].field, Some(Field::Folder), "keys in any case");
        assert!(Query::parse("title:  ").terms.is_empty());
        assert_eq!(Query::parse("C:\\Users").terms[0], term(None, "c:\\users", false));
    }

    #[test]
    fn a_space_after_the_colon_still_gives_the_filter_its_word() {
        use Field::*;
        assert_eq!(
            Query::parse("title: turkish sub").terms,
            [term(Some(Title), "turkish", false), term(None, "sub", false)]
        );
        assert_eq!(Query::parse("in:  \"my folder\"").terms, [term(Some(Folder), "my folder", true)]);
        assert_eq!(
            Query::parse("name: in: x").terms,
            [term(Some(Folder), "x", false)],
            "a filter is not another filter's word"
        );
        assert_eq!(typed_field("title: turkish", false), Some(Title));
        assert_eq!(retarget("title: turkish x", false, Some(Folder)), "in: turkish x");
        assert_eq!(retarget("a title: turkish x", false, None), "a turkish x", "the blank goes with the key");
        assert_eq!(keep_folders_only("title:  a in: b"), "a in: b");
        assert_eq!(conversation_split("in: cornell caustica").1, "caustica");
        assert!(is_blank("title: ") && is_blank("in: title:"));
    }

    #[test]
    fn chips_read_and_rewrite_the_typed_prefixes() {
        use Field::*;
        assert_eq!(typed_field("title:a TITLE:\"b c\"", false), Some(Title));
        assert_eq!(typed_field("title:", false), Some(Title), "a filter waiting for its word");
        assert_eq!(typed_field("in:a folder:b", false), Some(Folder));
        assert_eq!(typed_field("title:a b", false), None, "a plain word: the chip says");
        assert_eq!(typed_field("title:a name:b", false), None);
        assert_eq!(typed_field("caustica", false), None);
        assert_eq!(typed_field("in:cornell caustica", true), Some(Folder), "the rest is what to look for");
        assert_eq!(typed_field("caustica prompt:x", true), None, "prompt: picks no sessions");
        assert_eq!(retarget("title:a  x title:\"b c\"", false, Some(Folder)), "in:a  x in:\"b c\"");
        assert_eq!(retarget("title:a in:b prompt:c x", false, Some(Name)), "name:a name:b name:c x", "mixed too");
        assert_eq!(retarget("title:a in:b prompt:c x", true, None), "a b prompt:c x", "all that pick sessions");
        assert_eq!(retarget("title:a in:b prompt:c x", true, Some(Branch)), "branch:a branch:b prompt:c x");
        assert_eq!(prefix_plain("cornell  title:x \"a b\"", Folder), "in:cornell  title:x in:\"a b\"");
        let (filters, words) = conversation_split("in:cornell Caustica prompt:lens \"two words\" branch:");
        assert_eq!(filters.terms, [term(Some(Folder), "cornell", false)]);
        assert_eq!(words, "caustica lens two words");
        let q = Query::parse_in("turkish branch:main", Some(Title));
        assert_eq!(q.terms, [term(Some(Title), "turkish", false), term(Some(Branch), "main", false)]);
    }

    #[test]
    fn a_quoted_phrase_stays_one_conversation_term() {
        let (_, words) = conversation_parts("exit \"exit  code\" caustica");
        assert_eq!(words, ["exit", "exit code", "caustica"]);
    }

    #[test]
    fn a_search_with_no_word_is_blank() {
        for blank in ["", "  ", "title:", "in:", "branch:", "title:\"\"", "\"", "in: title: \"\""] {
            assert!(is_blank(blank) && Query::parse(blank).is_empty(), "{blank}");
        }
        for word in ["title:a", "nope:", "a", "\"a"] {
            assert!(!is_blank(word) && !Query::parse(word).is_empty(), "{word}");
        }
    }

    #[test]
    fn entering_conversations_keeps_only_folder_filters_and_all_drops_every_prefix() {
        assert_eq!(
            keep_folders_only("title:a name:b branch:c in:d folder:e prompt:f g"),
            "a b c in:d folder:e prompt:f g"
        );
        assert_eq!(retarget("title:a in:\"b c\" prompt:d e", false, None), "a \"b c\" d e");
        assert!(has_prefix("x prompt:y", false) && !has_prefix("x prompt:y", true) && !has_prefix("nope:y", false));
        assert!(other_prefix("x prompt:y", false, None) && !other_prefix("x prompt:y", true, None));
        assert!(other_prefix("x branch:", true, None) && !other_prefix("x nope:y", false, None));
        assert!(
            !other_prefix("x title:y", false, Some(Field::Title)) && other_prefix("x in:y", false, Some(Field::Title))
        );
    }

    #[test]
    fn a_dotted_capital_i_folds_to_a_plain_i() {
        assert_eq!(fold("İSTANBUL İstanbul"), "istanbul istanbul");
        assert_eq!(fold("ılık çeşme ğöü"), "ılık çeşme ğöü", "other Turkish letters are kept");
        for place in ["İstanbul", "İSTANBUL"] {
            let title = format!("{place} gezisi");
            let f = fields(None, &title, "", place);
            for word in ["istanbul", "ISTANBUL", "İstanbul", "ist", "İST"] {
                let hit = |q: &str| Query::parse(q).score(&f).is_some();
                assert!(hit(word) && hit(&format!("title:{word}")) && hit(&format!("in:{word}")), "{word} {place}");
            }
            assert!(word_match(&format!("{place} Gezisi"), "istanbulgez"), "joined words");
            assert!(fuzzy_match(&format!("{place}-gezi"), &fold("İSTGEZ")), "fuzzy");
            assert!(fuzzy_match(&format!("{place}-gezi"), &fold("istgez")), "fuzzy");
        }
    }

    #[test]
    fn the_prompt_counts_only_when_nothing_better_matched() {
        let t = |text: &str| Term { field: None, text: text.into(), phrase: false };
        let f = fields(None, "Fix the parser", "parser crash in the parser", "a");
        assert_eq!(t("parser").best(&f), Some(TITLE_WORD));
        assert_eq!(t("crash").best(&f), Some(PROMPT));
        assert_eq!(t("nothing").best(&f), None);
    }

    #[test]
    fn long_texts_match_word_starts_not_scattered_letters() {
        let prompt = "Can you audit the status tick logic and check that the cache invalidates";
        assert!(!word_match(prompt, "caustica"));
        assert!(word_match(prompt, "invalid"));
        assert!(word_match(prompt, "aud"));
        assert!(!word_match(prompt, "udit"), "not inside a word");
        assert!(word_match("Fix FieldInput caret", "input"), "a camelCase part");
        assert!(word_match("Fix FieldInput caret", "fieldinput"));
        assert!(word_match("İstanbul Çeviri ŞEKER", "çev"), "Unicode case folding");
        assert!(word_match("İstanbul Çeviri ŞEKER", "şeker"));
        assert!(word_match("sfera_1042490_tr_tr.json", "1042490"));
        assert!(word_match("C:\\Users\\me\\claude-switch", "claude-switch"));
        assert!(word_match("Sfera Turkish subtitle acceptance", "turkishsub"), "words run together");
        assert!(word_match("Fix the Sessions list search in Claude Switch", "claudeswitch"));
        assert!(word_match("Fix the Sessions list search in Claude Switch", "searchin"));
        assert!(!word_match("A loose a-b-c", "abc"), "not across one-letter words");
        assert!(!word_match("Turkish subtitle", "turkishtitle"), "not skipping part of a word");
        assert!(phrase_match("Turkish\n\n subtitle  proofread", "subtitle proofread"));
        assert!(phrase_match("netflix", "tfl"), "a phrase is a substring");
    }

    #[test]
    fn acronyms_punctuation_and_emoji() {
        assert!(word_match("Fix the HTTPServer pool", "server"), "after a run of capitals");
        assert!(word_match("Fix the HTTPServer pool", "http") && word_match("XMLParser", "parser"));
        assert!(!word_match("Fix the HTTPServer pool", "tpserver"));
        assert!(fuzzy_match("HTTPServer", "hs"), "an acronym's word starts in a label");
        // A word that begins with punctuation matches as written: no longer every word with its
        // letters at the start.
        assert!(word_match("edit the .env file", ".env") && word_match("src/.envrc", ".env"));
        assert!(!word_match("environment setup", ".env"));
        assert!(word_match("fix issue #42 today", "#42") && !word_match("fix issue 421", "#42"));
        assert!(word_match("claude --resume abc", "--resume") && !word_match("resume work", "--resume"));
        assert!(word_match("a -- b", "--") && !word_match("a - b", "--"));
        assert!(word_match("🚀 launch plan", "🚀") && !word_match("launch plan", "🚀"));
        // One letter with punctuation is not a run of words.
        assert!(word_match("port it to C++ now", "c++") && !word_match("Claude Switch cache", "c++"));
        assert!(!word_match("Claude Switch cache", "c#"));
        assert!(word_match("fix the parser", "parser."), "trailing punctuation still drops");
        let f = fields(None, "Ship 🚀 today", "", "a");
        assert!(Query::parse("🚀").score(&f).is_some() && Query::parse("🎉").score(&f).is_none());
    }

    #[test]
    fn a_word_of_symbols_only_matches_as_written() {
        let f = fields(None, "Tom & Jerry: R & D => quoi ?", "", "a");
        let hit = |q: &str| Query::parse(q).score(&f).is_some();
        assert!(hit("Tom & Jerry") && hit("r & d") && hit("=>") && hit("quoi ?") && hit("&"));
        let plain = fields(None, "Tom and Jerry", "", "a");
        assert!(Query::parse("tom & jerry").score(&plain).is_none() && Query::parse("=>").score(&plain).is_none());
    }

    #[test]
    fn plural_acronyms_stay_one_word() {
        assert!(!word_match("Merge the PDFs", "fs") && !word_match("Call the APIs", "is"));
        assert!(!word_match("Fix the IDs list", "ds"));
        assert!(word_match("Merge the PDFs", "pdfs") && word_match("Call the APIs", "api"));
        assert!(word_match("HTTPServer", "server") && word_match("XMLParser", "parser"));
        assert!(word_match("HTTPSession", "session"), "an s that starts a longer word still splits");
        assert!(!fuzzy_match("PDFs", "fs"), "in a label too");
    }

    #[test]
    fn word_final_es_does_not_split_an_acronym() {
        for text in ["OSes", "Try OSes first", "Try OSes."] {
            assert!(!word_match(text, "ses"), "{text}");
            assert!(word_match(text, "oses"), "{text}");
        }
        assert!(!fuzzy_match("OSes", "se"), "not a word start in a label either");
        for (text, word) in [("HTTPServer", "server"), ("XMLParser", "parser"), ("HTTPSession", "session")] {
            assert!(word_match(text, word), "{text}");
        }
    }

    #[test]
    fn quoted_or_bracketed_words_are_found_by_their_letters() {
        let f = fields(None, "Turkish subtitle draft for the parser", "", "a");
        let hit = |q: &str| Query::parse(q).score(&f).is_some();
        for q in [
            "'turkish'",
            "`parser`",
            "\u{201C}turkish\u{201D}",
            "\u{2018}draft\u{2019}",
            "(draft)",
            "[draft]",
            "{draft}",
            "'turkish subtitle'",
            "title:'turkish'",
            "(draft).",
            "\u{AB}draft\u{BB}",
        ] {
            assert!(hit(q), "{q}");
        }
        assert!(!hit("'caustica'") && !hit("(caustica)"));
        assert_eq!(Query::parse("'turkish subtitle'").terms.len(), 2, "two words, both must match");
        assert!(is_blank("()") && is_blank("''"));
        // Sentence punctuation after a word, even a single letter, is dropped.
        let plan = fields(None, "Ship plan B", "", "a");
        assert!(Query::parse("b.").score(&plan).is_some() && Query::parse("B,").score(&plan).is_some());
        assert!(Query::parse("c++").score(&plan).is_none(), "but not a + or #");
    }

    #[test]
    fn path_starts_reach_the_path() {
        let f = Fields { path: "C:\\Users\\me\\.claude\\projects", ..fields(None, "x", "", "projects") };
        let hit = |q: &str| Query::parse(q).score(&f).is_some();
        assert!(hit("~/.claude") && hit("~/.claude/projects") && hit("in:~/.claude"));
        let src = Fields { path: "C:\\work\\app\\src", ..fields(None, "x", "", "src") };
        assert!(Query::parse("./src").score(&src).is_some() && Query::parse("../app").score(&src).is_some());
        assert!(Query::parse("../../app/src").score(&src).is_some());
        assert!(Query::parse("~/.cargo").score(&f).is_none());
        assert!(word_match("C:\\work\\app", "work/app"), "either slash");
    }

    #[test]
    fn conversations_keep_a_spaced_filter_word_when_nothing_else_is_looked_for() {
        use Field::*;
        let (filters, words) = conversation_split("name: code-review");
        assert!(filters.terms.is_empty() && words == "code-review");
        assert_eq!(conversation_split("title: Foo").1, "foo");
        let (filters, words) = conversation_split("branch: main caustica");
        assert_eq!((filters.terms, words.as_str()), (vec![term(Some(Branch), "main", false)], "caustica"));
        for text in ["in:cornell", "in: cornell", "folder: cornell"] {
            let (filters, words) = conversation_split(text);
            assert_eq!((filters.terms, words.as_str()), (vec![term(Some(Folder), "cornell", false)], ""), "{text}");
        }
        let (filters, words) = conversation_split("in:cornell name: parser");
        assert_eq!((filters.terms, words.as_str()), (vec![term(Some(Folder), "cornell", false)], "parser"));
    }

    #[test]
    fn an_unclosed_quote_is_seen() {
        assert!(open_quote("caustica \"two wor") && open_quote("\"") && open_quote("a \"b c "));
        assert!(!open_quote("\"two words\"") && !open_quote("a\"b") && !open_quote("caustica"));
    }

    #[test]
    fn short_labels_take_only_good_fuzzy_matches() {
        assert!(fuzzy_match("turkish-dub-kit", "tdk"), "initials");
        assert!(fuzzy_match("claude-switch", "claudeswitch"));
        assert!(fuzzy_match("mdplay-fresh", "mdplayfr"));
        assert!(fuzzy_match("markdowneditor", "editor"), "a long run inside a word");
        assert!(!fuzzy_match("Claude flash bridge", "caustica"));
        assert!(!fuzzy_match("Sfera Netflix Turkish subtitles", "foobar"));
        assert!(!fuzzy_match("conversation-search-cache", "caustica"));
        assert!(!fuzzy_match("toolkit", "tlk"), "single letters inside a word");
        // The toolkit cuts a query at 64 letters; a longer word must not match on its start.
        let label = "a".repeat(64);
        assert!(fuzzy_match(&label, &"a".repeat(64)) && !fuzzy_match(&label, &format!("{label}zzz")));
    }

    fn fields<'a>(name: Option<&'a str>, title: &'a str, prompt: &'a str, folder: &'a str) -> Fields<'a> {
        Fields { name, title, prompt, folder, path: "C:\\Users\\me\\Desktop", ..Default::default() }
    }

    #[test]
    fn filters_limit_where_a_word_matches() {
        let f = Fields {
            branch: Some("feat/field-input"),
            topic: Some("Subtitles"),
            ..fields(Some("tdk db work"), "Turkish subtitle proofread", "please fix the parser", "sozluk")
        };
        let hit = |q: &str| Query::parse(q).score(&f).is_some();
        assert!(hit("title:turkish") && hit("title:tdk") && hit("name:tdk"));
        assert!(!hit("name:turkish"), "the original title is not the local name");
        assert!(hit("parser") && hit("prompt:parser") && !hit("title:parser"));
        assert!(hit("in:sozluk") && hit("folder:desktop") && !hit("folder:parser"));
        assert!(hit("branch:fieldinput") && !hit("branch:turkish"));
        assert!(hit("subtitles"), "the topic, without a filter");
        assert!(hit("turkish prompt:fix") && !hit("turkish prompt:turkish"), "all words must match");
        assert!(hit("title:\"subtitle proof\"") && !hit("title:\"proof subtitle\""));
        assert!(!hit("caustica"));
    }

    #[test]
    fn exact_then_title_words_then_folder_then_prompt() {
        let q = Query::parse("Turkish Sub");
        let exact = q.score(&fields(Some("turkish sub"), "x", "", "a")).unwrap();
        let title = q.score(&fields(None, "Turkish subtitle proofread", "", "a")).unwrap();
        let fuzzy_name = Query::parse("turkishsub").score(&fields(Some("Turkish sub"), "x", "", "a")).unwrap();
        let folder = q.score(&fields(None, "x", "", "turkish-subs")).unwrap();
        let prompt = q.score(&fields(None, "x", "turkish subtitles please", "a")).unwrap();
        assert!(exact > title && title > folder && folder > prompt, "{exact} {title} {folder} {prompt}");
        assert!(fuzzy_name < title && fuzzy_name > PLACE);
        assert_eq!(Query::parse("").score(&fields(None, "x", "", "a")), Some(0));
    }
}
