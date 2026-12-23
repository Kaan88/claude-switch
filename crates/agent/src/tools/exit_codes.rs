//! Exit codes that are an answer and not a failure: `git grep` ends with 1 when nothing matches.
//!
//! The rule accepts a few plain forms that it understands whole, and leaves every other call as it
//! was. The script holds one program of the table in [`answer`], with literal words and known
//! options only. In PowerShell, plain `cd`, `Get-Content`, `Write-Output` and `Select-Object` may
//! stand beside it: they run no program, and their errors are seen in `$Error`. Bash keeps no such
//! list, so there the program stands alone.
//!
//! What only the shell can know is asked after the script, in the shell itself: that the name is a
//! program and no function, and for git, which ends with 1 for a file it cannot read too, that the
//! same command says nothing on its error output when it runs once more.

use crate::command_safety::Shell;

/// PowerShell commands whose words are only printed.
const PRINTS: &str = "echo write-host write-output";
const READS: &str = "gc get-content";
/// Only before the program: git runs once more in the folder where the script ends.
const MOVES: &str = "cd set-location";
const FILTERS: &str = "select select-object";
const CMDLET_OPTIONS: &str = "-first -last -literalpath -path -raw -skip -tail -totalcount";

const GIT_GREP: &str = "-n -i -E -F -P -I -w -l -c -h -o -e -A -B -C -nE -nF -ni -niE -hnE -lE -lP --cached --untracked \
    --no-color";
const GIT_DIFF: &str = "--quiet --exit-code --no-index --cached --staged --stat --numstat --name-only --name-status \
    --no-color --no-ext-diff --ignore-all-space --ignore-cr-at-eol --ignore-space-at-eol -w -U";
const RG: &str = "-n -i -F -w -l -c -e -g -t -A -B -C -ni --glob --type --hidden";
const GREP: &str = "-n -i -E -F -r -w -l -c -h -o -q -e -A -B -C -rn -rnE -rni -rl -nE -ni";

/// A word as written, and without its quotes.
struct Word<'a> {
    raw: &'a str,
    value: &'a str,
}

/// One command of a pipeline.
#[derive(Default)]
struct Part<'a> {
    words: Vec<Word<'a>>,
    /// It ends with `2>&1` or with its errors thrown away.
    redirected: bool,
}

/// The lines for the shell to run after `script`, when a certain exit code of it is an answer: they
/// end the shell with 0 and a note then, and with the code as it is otherwise.
pub(crate) fn after(shell: Shell, script: &str) -> Option<String> {
    let ps = shell == Shell::PowerShell;
    let mut found = None;
    for parts in statements(ps, script)? {
        let (first, filters) = parts.split_first()?;
        if first.words.is_empty() && !first.redirected && filters.is_empty() {
            continue;
        }
        if !filters.iter().all(|part| is_cmdlet(part, FILTERS)) {
            return None;
        }
        let text = ps && first.words.len() == 1 && first.words[0].raw != first.words[0].value;
        let beside = is_cmdlet(first, PRINTS) || is_cmdlet(first, READS) || found.is_none() && is_cmdlet(first, MOVES);
        if text && !first.redirected || ps && beside {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(answer(shell, first)?);
    }
    found
}

/// The statements of a script with their pipelines, when it holds nothing but literal words. Bash
/// has one statement of one command here.
fn statements(ps: bool, script: &str) -> Option<Vec<Vec<Part<'_>>>> {
    let redirects = if ps { ["2>&1", "2>$null"] } else { ["2>&1", "2>/dev/null"] };
    let mut all = vec![vec![Part::default()]];
    let mut rest = script.trim_matches([' ', '\t', '\r', '\n']);
    while let Some(first) = rest.chars().next() {
        let part = all.last_mut()?.last_mut()?;
        let mut len = 1;
        match first {
            ' ' | '\t' => {}
            ';' | '\r' | '\n' if ps => all.push(vec![Part::default()]),
            '|' if ps => all.last_mut()?.push(Part::default()),
            _ if part.redirected => return None,
            _ => {
                if let Some(redirect) = redirects.iter().find(|r| rest.starts_with(**r)) {
                    part.redirected = true;
                    len = redirect.len();
                } else {
                    let word = word(ps, rest)?;
                    len = word.raw.len();
                    part.words.push(word);
                }
                // Joined to something else it would be another word.
                if rest[len..].starts_with(|c| !" \t;|\r\n".contains(c)) {
                    return None;
                }
            }
        }
        rest = &rest[len..];
    }
    Some(all)
}

/// The word at the start of `rest`: bare text of safe characters, or one quoted string in which
/// nothing expands and which reaches the program as one argument.
fn word(ps: bool, rest: &str) -> Option<Word<'_>> {
    let quote = rest.chars().next().filter(|c| ['"', '\''].contains(c));
    let Some(quote) = quote else {
        let safe = |c: char| c.is_ascii_alphanumeric() || "_./:=+-^~".contains(c) || ps && c == '\\';
        let raw = &rest[..rest.find(|c| !safe(c)).unwrap_or(rest.len())];
        return (!raw.is_empty() && !raw.starts_with('~')).then_some(Word { raw, value: raw });
    };
    let value = &rest[1..=rest[1..].find(quote)?];
    let bad = match (ps, quote) {
        // PowerShell also ends a string at a curly quote. Its older versions drop an empty argument,
        // and split one at a double quote or a last backslash.
        (true, _) => {
            value.is_empty()
                || value.ends_with('\\')
                || value.contains(['"', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'])
                || value.contains(['\u{201c}', '\u{201d}', '\u{201e}'])
                || quote == '"' && value.contains(['$', '`'])
        }
        (false, '"') => value.contains(['$', '`', '\\']),
        (false, _) => false,
    };
    let raw = &rest[..value.len() + 2];
    (!bad && !value.contains(char::is_control)).then_some(Word { raw, value })
}

/// Whether `word` is one of `words`.
fn lists(words: &str, word: &str) -> bool {
    words.split_whitespace().any(|w| w == word)
}

/// Whether the command is one of `names`, and could not fail without an entry in `$Error`.
fn is_cmdlet(part: &Part<'_>, names: &str) -> bool {
    let Some((name, args)) = part.words.split_first() else { return false };
    let name = name.raw.to_ascii_lowercase();
    // A pattern without a match is no error, and `Env:` is a place that git does not know.
    let plain = |w: &str| !w.contains(['*', '?', '[']) && w.rfind(':').is_none_or(|at| at == 1);
    lists(names, &name)
        && !part.redirected
        && args.iter().all(|w| {
            if w.raw.starts_with('-') {
                lists(CMDLET_OPTIONS, &w.raw.to_ascii_lowercase())
            } else {
                lists(PRINTS, &name) || plain(w.value)
            }
        })
}

/// The programs and their codes, each from its documentation and tried out.
fn answer(shell: Shell, part: &Part<'_>) -> Option<String> {
    const NOTHING: &str = "nothing was found";
    const DIFFERENT: &str = "there are differences";
    let ps = shell == Shell::PowerShell;
    let (name, args) = part.words.split_first()?;
    let mut args: Vec<&str> = args.iter().map(|w| w.value).collect();
    let mut code = 1;
    let (what, meaning, options) = match name.raw {
        "rg" => ("rg", NOTHING, RG),
        "grep" => ("grep", NOTHING, GREP),
        // In PowerShell `diff` is a command of its own.
        "diff" if !ps => ("diff", DIFFERENT, "-u -r -q -w -ru -rq -U"),
        "cmp" if !ps => ("cmp", DIFFERENT, "-s"),
        "gh" if args.starts_with(&["pr", "checks"]) => {
            code = 8;
            ("gh pr checks", "checks are still pending", "--repo -R --required")
        }
        "git" => {
            loop {
                match args[..] {
                    ["-C", folder, ..] if !folder.starts_with('-') => args.drain(..2),
                    ["--no-pager", ..] => args.drain(..1),
                    _ => break,
                };
            }
            match args[..] {
                ["grep", ..] => ("git grep", NOTHING, GIT_GREP),
                ["merge-base", "--is-ancestor", _, _] => {
                    ("git merge-base --is-ancestor", "it is not an ancestor", "--is-ancestor")
                }
                ["diff", ..] if args.iter().any(|a| lists("--quiet --exit-code --no-index", a)) => {
                    ("git diff", DIFFERENT, GIT_DIFF)
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    // `-A5` is `-A` with its number. Words after `--` are judged alike, so that no value of an
    // option can hide one.
    let known = |a: &&str| {
        let option = a.trim_end_matches(|c: char| c.is_ascii_digit());
        *a == "--" || lists(options, a) || lists("-A -B -C -U", option) && lists(options, option)
    };
    if !args.iter().filter(|a| a.starts_with('-')).all(known) {
        return None;
    }
    let note = format!("[Exit code {code} from {what} means that {meaning}. It is not an error.]");
    let name = name.raw;
    // Git's remark on line ends is no error of its own.
    let again = (name == "git").then(|| {
        let words: Vec<&str> = part.words[1..].iter().map(|w| w.raw).collect();
        format!("git -c core.safecrlf=false {}", words.join(" "))
    });
    Some(if ps {
        let again = again.map_or_else(String::new, |again| {
            format!(
                " -and !({again} 2>&1 | Where-Object {{ $_ -is [System.Management.Automation.ErrorRecord] }}) \
                 -and $LASTEXITCODE -eq {code}"
            )
        });
        format!(
            "$exited = $LASTEXITCODE\n\
             if ($exited -eq {code} -and $Error.Count -eq 0 -and (Get-Command {name}).Path -like '*.exe'{again}) \
             {{ '{note}'; exit 0 }}\n\
             if ($exited) {{ exit $exited }}\n"
        )
    } else {
        let again = again.map_or_else(String::new, |again| {
            format!(" && {{ said=$({again} 2>&1 >/dev/null); [ $? -eq {code} ] && [ -z \"$said\" ]; }}")
        });
        format!(
            "exited=$?\n\
             if [ $exited -eq {code} ] && [ \"$(builtin type -t {name})\" = file ]{again}; then echo '{note}'; exit 0; fi\n\
             exit $exited"
        )
    })
}

#[cfg(test)]
mod tests;
