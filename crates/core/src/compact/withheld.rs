//! What looks like a credential in the tool calls and results a handover copies.
//!
//! A precaution, not a guarantee: the transcript beside the handover has all of it anyway, and this
//! only keeps the usual forms out of one more copy. It goes by the name in front of a value
//! (`API_KEY=...`, `"accessToken": "..."`, `--password ...`, `Authorization: Bearer ...`, a cookie, a
//! `.netrc` line), by the place in a URL or behind `curl -u`, by the few prefixes keys are published
//! with, and by the frame of a private key. A secret with no such sign is not found, nor is one a
//! person, a report or the agent wrote in a message: those are kept as they were, as the prompts of
//! every handover are.
use serde_json::Value;
use std::ops::Range;

const GONE: &str = "[withheld: looks like a secret]";
/// The ends of names that hold one, in lower case and without `-` and `_`.
const NAMES: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "apikey",
    "accesskey",
    "accesskeyid",
    "secretkey",
    "privatekey",
    "authkey",
    "authorization",
];
/// The same, of names that are as often a parser's or a type's.
const LOOSE: &[&str] = &["token", "credential", "credentials"];
const PREFIXES: &[&str] = &[
    "sk-",
    "sk_",
    "rk_",
    "whsec_",
    "ghp_",
    "gho_",
    "ghs_",
    "ghu_",
    "github_pat_",
    "glpat-",
    "npm_",
    "xoxb-",
    "xoxp-",
    "AKIA",
    "ASIA",
    "AIza",
];
/// Types and words that stand after a name in code.
const TYPES: &[&str] = &["String", "string", "Option", "undefined", "required", "optional", "SecretString"];
/// A shorter value is a flag or a number of something.
const SHORTEST: usize = 6;
/// How far a private key's end is looked for (one of 4096 bits has 3,300 characters).
const KEY_ROOM: usize = 16 * 1024;

fn part(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
}

/// Whether `word` ends with one of `names`, letter case, `-` and `_` aside.
fn ends_with(word: &str, names: &[&str]) -> bool {
    names.iter().any(|name| {
        let mut plain = word.bytes().rev().filter(|b| !matches!(b, b'-' | b'_')).map(|b| b.to_ascii_lowercase());
        name.bytes().rev().all(|b| plain.next() == Some(b))
    })
}

fn named(word: &str) -> bool {
    ends_with(word, NAMES) || ends_with(word, LOOSE) || crate::settings_sync::CREDENTIAL_KEYS.contains(&word)
}

/// A name for a value (`$TOKEN`, `${{ secrets.X }}`, `<your key>`), not the value.
fn stands_for(value: &str) -> bool {
    let digit = |c: char| c.is_ascii_digit();
    match value.strip_prefix('$') {
        Some(name) => {
            name.starts_with(['{', '('])
                || name.chars().all(|c| part(c) || c == ':')
                    && !(name.contains(digit) && name.contains(|c: char| c.is_ascii_lowercase()))
        }
        None => value.starts_with(['{', '<', '%', '[', '(']),
    }
}

/// Whether `value`, found behind the name `word`, can be a secret and not a count, a kind of token
/// or a type.
fn secret(word: &str, value: &str) -> bool {
    if value.len() < SHORTEST || stands_for(value) || TYPES.contains(&value) {
        return false;
    }
    if !ends_with(word, LOOSE) {
        return true;
    }
    // Token counts and a parser's token kinds are common diagnostics. A qualified
    // credential name (ACCESS_TOKEN, refreshToken, ...) is neither.
    if word.eq_ignore_ascii_case("max_token") && value.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    !(word.eq_ignore_ascii_case("token") && value == "Identifier")
}

/// Where the value after the name `word` lies in `rest`, if one is there.
fn value(word: &str, rest: &str) -> Option<Range<usize>> {
    let flag = word.starts_with('-');
    let quotes = ['"', '\'', '\\', '`'];
    let mark = rest.trim_start_matches(quotes).trim_start_matches([' ', '\t']);
    let after = match mark.strip_prefix(['=', ':']) {
        Some(after) => after.trim_start_matches(['=', '>']),
        None if flag && rest.starts_with([' ', '\t']) => mark,
        None => return None,
    };
    let mut text = after.trim_start_matches([' ', '\t']);
    let close = text.trim_start_matches('\\').chars().next().filter(|c| matches!(c, '"' | '\'' | '`'));
    text = text.trim_start_matches(quotes);
    let assigned = mark.starts_with('=') && !after.starts_with([' ', '\t']);
    let mut schemed = false;
    for scheme in ["Bearer ", "Basic ", "token "] {
        if text.get(..scheme.len()).is_some_and(|start| start.eq_ignore_ascii_case(scheme)) {
            (text, schemed) = (text[scheme.len()..].trim_start(), true);
        }
    }
    let end = match close {
        Some(quote) => text.find([quote, '\n']),
        None => text.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ',' | ';' | '&' | '|')),
    };
    let found = text[..end.unwrap_or(text.len())].trim_end_matches('\\');
    // The frame of a private key is looked at by itself, all its lines.
    if found.starts_with("-----BEGIN") {
        return None;
    }
    // Without quotes a word after a colon or a spaced `=` can be code (`token: CancelToken`).
    let bare = close.is_none() && !assigned && !schemed && !flag;
    let loose =
        LOOSE.iter().any(|name| word.eq_ignore_ascii_case(name)) && !found.contains(|c: char| c.is_ascii_digit());
    let code = bare && (loose || found.contains(['(', '<', '[']) || found.contains("::"));
    let from = rest.len() - text.len();
    (secret(word, found) && !code).then(|| from..from + found.len())
}

/// The password of `user:password` at the start of `text`, which ends before `end`.
fn user_password(text: &str) -> Option<Range<usize>> {
    let close = text.chars().next().filter(|c| matches!(c, '"' | '\''));
    let to = match close {
        Some(quote) => text[1..].find([quote, '\n']).map(|n| n + 1),
        None => text.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\\')),
    }
    .unwrap_or(text.len());
    let from = text[..to].find(':').filter(|n| *n > 0)? + 1;
    let value = text.get(from..to)?;
    (value.len() >= SHORTEST && !stands_for(value) && !value.starts_with("//")).then_some(from..to)
}

/// What is secret of the address behind `://`: its password, or a key in the user's place.
fn address(text: &str) -> Option<Range<usize>> {
    let end =
        text.find(|c: char| c.is_whitespace() || matches!(c, '/' | '"' | '\'' | '`' | '<' | '>')).unwrap_or(text.len());
    let user = text[..end].rfind('@')?;
    match text[..user].find(':') {
        Some(n) => (n + 1 < user && !stands_for(&text[n + 1..user])).then_some(n + 1..user),
        None => (user >= 16 && !stands_for(&text[..user])).then_some(0..user),
    }
}

/// The body of a private key whose first frame ends at the start of `text`. Without its end, only
/// what can be nothing else: the rest is more likely a message that quotes the frame.
fn key_body(text: &str) -> Range<usize> {
    let near = &text[..text.floor_char_boundary(KEY_ROOM)];
    let line = |s: &str| {
        let s = s.trim();
        let after = s.trim_start_matches(|c: char| c.is_ascii_digit());
        let s =
            if after.len() < s.len() { after.strip_prefix([':', '|', '→', '\t']).map_or(s, str::trim) } else { s };
        s.contains(": ")
            || s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'\\' | b' '))
    };
    if let Some(end) = near.find("-----END").filter(|end| near[..*end].lines().all(line)) {
        return 0..end;
    }
    let mut end = 0;
    for word in near.split_inclusive(|c: char| c.is_whitespace()) {
        let bare = word.trim().trim_start_matches("\\n");
        if !bare.is_empty() && (bare.len() < 40 || !line(bare)) {
            break;
        }
        end += word.len();
    }
    0..near[..end].trim_end().len()
}

/// `text` with what looks like a credential marked as withheld.
pub(crate) fn text(text: &str) -> String {
    const FRAME: &str = "PRIVATE KEY-----";
    let mut out = String::with_capacity(text.len());
    // Everything before `done` is in `out`; `at` is where the next word is looked for.
    let (mut done, mut at) = (0, 0);
    while let Some(start) = text[at..].find(part).map(|n| at + n) {
        let end = text[start..].find(|c| !part(c)).map_or(text.len(), |n| start + n);
        let word = &text[start..end];
        let rest = &text[end..];
        let moved = |from: usize, span: Range<usize>| from + span.start..from + span.end;
        let head = &rest[..rest.floor_char_boundary(48)];
        let gone = if word.starts_with("-----BEGIN")
            && let Some(body) = head.find(FRAME).map(|n| end + n + FRAME.len())
        {
            Some(moved(body, key_body(&text[body..]))).filter(|span| !span.is_empty())
        } else if let Some(address_at) = rest.strip_prefix("://") {
            address(address_at).map(|span| moved(end + 3, span))
        } else if matches!(word, "-u" | "--user" | "--proxy-user") && rest.starts_with([' ', '=']) {
            let arg = rest[1..].trim_start_matches([' ', '\t', '\\']);
            user_password(arg).map(|span| moved(text.len() - arg.len(), span))
        } else if ends_with(word, &["cookie"])
            && let Some(cookies) = rest.strip_prefix(':')
        {
            // Stop at the end of the outer shell argument. Quotes *inside* a
            // cookie delimit a value and are part of what must be removed.
            let outer = text[..start].chars().next_back().filter(|c| matches!(c, '"' | '\''));
            let to = cookies.find(|c| c == '\n' || Some(c) == outer).unwrap_or(cookies.len());
            cookies[..to].contains('=').then(|| {
                let from = end + 1 + cookies.len() - cookies.trim_start_matches(' ').len();
                from..end + 1 + to
            })
        } else if word.eq_ignore_ascii_case("password") && rest.starts_with([' ', '\t']) {
            // `.netrc`: `machine example.org login me password ...`, in one line or three.
            let before = &text[text.ceil_char_boundary(start.saturating_sub(300))..start];
            let value = rest.trim_start_matches([' ', '\t']);
            let from = text.len() - value.len();
            let to = from + value.find(char::is_whitespace).unwrap_or(value.len());
            (!value.starts_with(['=', ':']) && before.contains("machine ") && before.contains("login "))
                .then_some(from..to)
        } else if word.eq_ignore_ascii_case("bearer") && rest.starts_with(' ') {
            let token = rest[1..].find(char::is_whitespace).map_or(&rest[1..], |n| &rest[1..1 + n]);
            let token = token.split(['"', '\'', '\\', '`']).next().unwrap_or("");
            (token.len() >= 16 && !stands_for(token)).then(|| end + 1..end + 1 + token.len())
        } else if word.starts_with("eyJ") && rest.starts_with(".eyJ") {
            // A JSON Web Token: three parts, the first two of them JSON.
            let to = text[start..].find(|c| !part(c) && c != '.').map_or(text.len(), |n| start + n);
            Some(start..to)
        } else {
            let key = word.len() >= 20 && word.contains(|c: char| c.is_ascii_digit());
            (key && PREFIXES.iter().any(|prefix| word.starts_with(prefix))).then_some(start..end)
        };
        // A special spelling that did not match must not shadow an ordinary assignment.
        let gone = gone.or_else(|| if named(word) { value(word, rest).map(|span| moved(end, span)) } else { None });
        at = end;
        if let Some(gone) = gone {
            out.push_str(&text[done..gone.start]);
            out.push_str(GONE);
            (done, at) = (gone.end, gone.end);
        }
    }
    out.push_str(&text[done..]);
    out
}

/// A tool call's input, likewise.
pub(super) fn json(value: &mut Value) {
    match value {
        Value::String(s) => *s = text(s),
        Value::Array(all) => all.iter_mut().for_each(json),
        Value::Object(fields) => {
            for (name, value) in fields.iter_mut() {
                match value {
                    Value::String(s) if named(name) && secret(name, s) => *s = GONE.into(),
                    Value::Number(n) if named(name) && secret(name, &n.to_string()) => {
                        *value = Value::String(GONE.into())
                    }
                    _ => json(value),
                }
            }
        }
        _ => {}
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// A sample with the frame of a private key put in: written out here, tools that look for keys
    /// would take this file for one.
    fn framed(sample: &str) -> String {
        sample.replace("<key>", "PRIVATE KEY")
    }

    #[test]
    fn values_with_a_secrets_name_or_look_go_and_the_text_around_them_stays() {
        for (from, kept) in [
            ("export API_KEY=abc123xyz; ls", "export API_KEY=@; ls"),
            ("GITHUB_TOKEN=correcthorse cargo run", "GITHUB_TOKEN=@ cargo run"),
            (r#"{"accessToken": "a b-c.d", "n": 1}"#, r#"{"accessToken": "@", "n": 1}"#),
            (r#"{\"refreshToken\":\"abcdefgh\"}"#, r#"{\"refreshToken\":\"@\"}"#),
            ("curl -H 'Authorization: Bearer abc.def.ghi' x", "curl -H 'Authorization: Bearer @' x"),
            ("sent Bearer abcdefgh12345678 ok", "sent Bearer @ ok"),
            ("login --password hunter22 --user me", "login --password @ --user me"),
            ("password: hunter22x", "password: @"),
            ("key sk-ant-api03-abcdefghijk012345 é", "key @ é"),
            // Review F1 and the second review's list.
            ("password: correcthorse", "password: @"),
            ("API_KEY = correcthorse", "API_KEY = @"),
            ("X-Api-Key: abcdefghijklmnop", "X-Api-Key: @"),
            ("DATABASE_URL=postgres://alice:example123@db/app", "DATABASE_URL=postgres://alice:@@db/app"),
            ("git clone https://abcdefghijklmnop1234@host/x", "git clone https://@@host/x"),
            ("curl -u alice:example123 https://h", "curl -u alice:@ https://h"),
            ("curl --user 'alice:example123' h", "curl --user 'alice:@' h"),
            ("Connect -Password example123 -Force", "Connect -Password @ -Force"),
            (r#"{"password":"$example123"}"#, r#"{"password":"@"}"#),
            ("sk_live_abcdefghijkl123456", "@"),
            ("Cookie: session=example123456789; a=b\nok", "Cookie: @\nok"),
            ("curl -H 'Set-Cookie: id=12345678' h", "curl -H 'Set-Cookie: @' h"),
            (
                "machine example.org\n  login me\n  password example123\n",
                "machine example.org\n  login me\n  password @\n",
            ),
            ("got eyJhbGciOiJI.eyJzdWIiOiIx.c2lnbmF0dXJl.", "got @"),
        ] {
            assert_eq!(
                text(from),
                kept.replace("@@", "\0").replace('@', GONE).replace('\0', &format!("{GONE}@")),
                "{from}"
            );
        }
        let pem = "a\n-----BEGIN RSA <key>-----\nMIIE\nabc\n-----END RSA <key>-----\nb";
        let gone = text(&framed(pem));
        assert!(!gone.contains("MIIE") && gone.starts_with("a\n") && gone.ends_with("KEY-----\nb"), "{gone}");
        // Behind a variable's name, over several lines, and as JSON writes it in one.
        for pem in [
            "TLS_PRIVATE_KEY=\"-----BEGIN <key>-----\nMIIEsecret\nabc=\n-----END <key>-----\"\nPORT=1",
            r#"{"private_key": "-----BEGIN <key>-----\nMIIEsecret\nabc=\n-----END <key>-----\n", "n": 1}"#,
        ] {
            let gone = text(&framed(pem));
            assert!(!gone.contains("MIIEsecret") && gone.contains(&framed("-----END <key>-----")), "{gone}");
        }
    }

    #[test]
    fn assignments_and_quoted_arguments_are_masked_in_full() {
        for line in [
            "password = example123",
            "password = \"example123\"",
            r#"{"token":"abcdefghijklmno"}"#,
            "ACCESS_TOKEN=1234567890123456",
            r#"{"token":"ExampleKey"}"#,
            "curl -u \"alice:example password\"",
            "Cookie: session=\"example123456\"",
            "1: -----BEGIN <key>-----\n2: MIIEexample\n3: -----END <key>-----",
        ] {
            let masked = text(&framed(line));
            assert!(masked.contains(GONE));
            assert!(
                !masked.contains("example")
                    && !masked.contains(" password")
                    && !masked.contains("123456")
                    && !masked.contains("abcdef")
            );
        }
    }

    #[test]
    fn ordinary_results_are_kept_as_they_were() {
        for same in [
            "token: CancelToken, secret: Option<String>",
            "let token = next_token(&mut lexer);",
            "max_tokens: 128000, input_tokens=400000",
            "curl -H \"Authorization: Bearer $TOKEN\" -u ${{ secrets.API_KEY }}",
            "test result: ok. 41 passed; 0 failed",
            "the token expired; ask for a new password.",
            "error[E0425]: cannot find value `api_key` in this scope",
            "commit 663cf0df7a1b sk-1 ünïcode",
            "expected token=Identifier, got {\"token\":\"Identifier\"}",
            "max_token: 128000",
            "password: String, api_key: Option<String>, secret: SecretString",
            "git push -u origin fix/x && docker run -u 1000:1000 x",
            "https://example.org/a?b=c mailto:me@example.org",
            // A frame that is only quoted does not take the diagnostics after it along.
            "panicked at \"-----BEGIN <key>-----\"\nerror: the parser stopped at line 3\nleft: 1",
        ] {
            let same = framed(same);
            assert_eq!(text(&same), same);
        }
    }

    #[test]
    fn a_calls_input_keeps_its_shape() {
        let mut input =
            serde_json::json!({"command": "deploy --token abc12345", "env": {"API_KEY": "p a s s"}, "n": 3});
        json(&mut input);
        let want = serde_json::json!({"command": format!("deploy --token {GONE}"), "env": {"API_KEY": GONE}, "n": 3});
        assert_eq!(input, want);
    }
}
