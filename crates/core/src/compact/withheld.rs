//! What looks like a credential in the tool calls and results a handover copies word for word.
//!
//! It goes by the name in front of a value (`API_KEY=...`, `"accessToken": "..."`, `--password ...`,
//! `Authorization: Bearer ...`), by the few prefixes keys are published with, and by the frame of a
//! private key. A secret with no such sign is not found, nor is one a person or the agent wrote in
//! a message: those are kept as they were, as the prompts of every handover are.
use serde_json::Value;

const GONE: &str = "[withheld: looks like a secret]";
/// The ends of names that hold one, in lower case and without `-` and `_`.
const NAMES: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "apikey",
    "accesskey",
    "accesskeyid",
    "secretkey",
    "privatekey",
    "authkey",
    "credential",
    "credentials",
    "authorization",
];
const PREFIXES: &[&str] =
    &["sk-", "ghp_", "gho_", "ghs_", "ghu_", "github_pat_", "glpat-", "npm_", "xoxb-", "xoxp-", "AKIA", "AIza"];
/// A shorter value is a flag or a number of something.
const SHORTEST: usize = 6;

fn named(word: &str) -> bool {
    let plain: String = word.chars().filter(|c| !matches!(c, '-' | '_')).map(|c| c.to_ascii_lowercase()).collect();
    NAMES.iter().any(|name| plain.ends_with(name)) || crate::settings_sync::CREDENTIAL_KEYS.contains(&word)
}

/// A name for a value (`$TOKEN`, `${{ secrets.X }}`, `<your key>`), not the value.
fn stands_for(value: &str) -> bool {
    value.starts_with(['$', '{', '<', '%', '[', '('])
}

/// Where the value after a name lies in `rest`, if one is there.
fn value(rest: &str, flag: bool) -> Option<std::ops::Range<usize>> {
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
    // Without quotes a bare word after a colon or a spaced `=` is code (`token: CancelToken`).
    let bare = close.is_none() && !assigned && !schemed && !flag;
    let code = bare && (!found.contains(|c: char| c.is_ascii_digit()) || found.contains(['(', '<', '[']));
    let from = rest.len() - text.len();
    (found.len() >= SHORTEST && !stands_for(found) && !code).then(|| from..from + found.len())
}

/// `text` with what looks like a credential marked as withheld.
pub(super) fn text(text: &str) -> String {
    const FRAME: &str = "PRIVATE KEY-----";
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    let mut out = String::with_capacity(text.len());
    // Everything before `done` is in `out`; `at` is where the next word is looked for.
    let (mut done, mut at) = (0, 0);
    while let Some(start) = text[at..].find(part).map(|n| at + n) {
        let end = text[start..].find(|c| !part(c)).map_or(text.len(), |n| start + n);
        let word = &text[start..end];
        let rest = &text[end..];
        let gone = if word.starts_with("-----BEGIN") && rest.lines().next().is_some_and(|line| line.contains(FRAME)) {
            let body = end + rest.find(FRAME).expect("just seen") + FRAME.len();
            let close = text[body..].find("-----END").map_or(text.len(), |n| body + n);
            Some(body..close)
        } else if named(word) {
            value(rest, word.starts_with("--")).map(|span| end + span.start..end + span.end)
        } else if word.eq_ignore_ascii_case("bearer") && rest.starts_with(' ') {
            let token = rest[1..].find(char::is_whitespace).map_or(&rest[1..], |n| &rest[1..1 + n]);
            let token = token.split(['"', '\'', '\\', '`']).next().unwrap_or("");
            (token.len() >= 16 && !stands_for(token)).then(|| end + 1..end + 1 + token.len())
        } else {
            let key = word.len() >= 20 && word.contains(|c: char| c.is_ascii_digit());
            (key && PREFIXES.iter().any(|prefix| word.starts_with(prefix))).then_some(start..end)
        };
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
                    Value::String(s) if named(name) && s.len() >= SHORTEST && !stands_for(s) => *s = GONE.into(),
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
        ] {
            assert_eq!(text(from), kept.replace('@', GONE), "{from}");
        }
        let pem = "a\n-----BEGIN RSA PRIVATE KEY-----\nMIIE\nabc\n-----END RSA PRIVATE KEY-----\nb";
        let gone = text(pem);
        assert!(!gone.contains("MIIE") && gone.starts_with("a\n") && gone.ends_with("KEY-----\nb"), "{gone}");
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
        ] {
            assert_eq!(text(same), same);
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
