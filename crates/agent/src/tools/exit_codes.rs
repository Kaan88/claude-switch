//! Exit codes that are an answer and not a failure: `git grep` ends with 1 when nothing matches.
//!
//! The rule: the script runs exactly one outside program, directly and at most once, that program
//! is in the table of [`answer`], and it gave the code listed there. Everything else in the script
//! must be a command known to run no program. With a second program the code, or a failure it
//! hides, may be the other one's, so the call stays an error.
//!
//! The script is read before it runs and the shell's wrapper (`bash::shell`) turns the code into 0
//! and a note. The wrapper is asked because only it knows whether PowerShell had an error of its
//! own, and because foreground, background and headless commands then all follow the one rule.

use crate::command_safety::{RedirectTarget, Shell, analyze, script::direct_commands};

/// What a wrapper needs to tell an answer from a failure.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Harmless {
    pub code: i32,
    /// For the reader of the output, without a quote in it.
    pub note: String,
    /// A condition in the shell's language that must hold too.
    pub check: Option<String>,
}

/// PowerShell commands that run no program. Their errors are seen in `$Error`.
const CMDLETS: &[&str] = &[
    "%",
    "?",
    "cat",
    "cd",
    "convertfrom-json",
    "convertto-json",
    "dir",
    "echo",
    "foreach",
    "foreach-object",
    "format-list",
    "format-table",
    "ft",
    "fl",
    "gc",
    "gci",
    "get-childitem",
    "get-content",
    "get-date",
    "get-item",
    "get-location",
    "group-object",
    "join-path",
    "ls",
    "measure",
    "measure-object",
    "out-host",
    "out-null",
    "out-string",
    "pop-location",
    "popd",
    "push-location",
    "pushd",
    "pwd",
    "resolve-path",
    "select",
    "select-object",
    "select-string",
    "set-location",
    "sl",
    "sls",
    "sort",
    "sort-object",
    "split-path",
    "start-sleep",
    "test-path",
    "type",
    "where",
    "where-object",
    "write",
    "write-host",
    "write-output",
];
const MOVES: &[&str] = &["cd", "pop-location", "popd", "push-location", "pushd", "set-location", "sl"];
/// Bash keeps no list of errors, so only what does not fail: not `cd` or `printf`, which end with 1 too.
const BUILTINS: &[&str] = &[":", "echo", "true"];

/// The code of `script` that would be an answer, when it is certain which program gives it.
pub(crate) fn harmless(shell: Shell, script: &str) -> Option<Harmless> {
    let found = analyze(shell, script);
    if found.unanalyzable.is_some() {
        return None;
    }
    let runs_nothing = |name: &str| match shell {
        Shell::PowerShell => CMDLETS.contains(&name.to_ascii_lowercase().as_str()),
        Shell::Bash => BUILTINS.contains(&name),
    };
    let mut programs = found.commands.iter().enumerate().filter(|(_, c)| !runs_nothing(&c.words[0]));
    let (at, program) = programs.next()?;
    if programs.next().is_some() || !direct_commands(shell, script)?.contains(&program.words[0]) {
        return None;
    }
    match shell {
        Shell::PowerShell => {
            let text = script.to_ascii_lowercase();
            let sets_code =
                text.match_indices("lastexitcode").any(|(i, m)| text[i + m.len()..].trim_start().starts_with('='));
            if sets_code || text.contains("error.clear") {
                return None;
            }
        }
        // The shell itself ends with 1 when it cannot open a file or expand a word, and a last
        // backslash would join the wrapper's next line.
        Shell::Bash => {
            let expands = |raw: &String| {
                !raw.starts_with('\'') && ["$(", "${", "$[", "`", "<(", ">("].iter().any(|s| raw.contains(s))
            };
            if !found.read_redirects.is_empty()
                || found.write_redirects.iter().any(|r| *r != RedirectTarget::Discard)
                || found.commands.iter().any(|c| c.raw_words.iter().any(expands))
                || script.trim_end().ends_with('\\')
            {
                return None;
            }
        }
    }
    let answer = answer(shell, &program.words, &program.raw_words)?;
    // A check looks at the folder the shell is in at the end.
    let moved = found.commands[at..].iter().any(|c| MOVES.contains(&c.words[0].to_ascii_lowercase().as_str()));
    (answer.check.is_none() || !moved).then_some(answer)
}

/// The programs and their codes, each from its documentation and tried out.
fn answer(shell: Shell, words: &[String], raw: &[String]) -> Option<Harmless> {
    let ps = shell == Shell::PowerShell;
    let name = if ps { words[0].to_ascii_lowercase() } else { words[0].clone() };
    let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    let says = |code: i32, program: &str, what: &str| {
        let note = format!("[Exit code {code} from {program} means that {what}. It is not an error.]");
        Some(Harmless { code, note, check: None })
    };
    const NOTHING: &str = "nothing was found";
    const DIFFERENT: &str = "there are differences";
    match name.strip_suffix(".exe").unwrap_or(&name) {
        program @ ("grep" | "rg") => says(1, program, NOTHING),
        // It ends with 1 for a file it cannot open as well, so only where it reads its input.
        "findstr" if ps => {
            let (options, strings): (Vec<&str>, Vec<&str>) = args.iter().partition(|a| a.starts_with(['/', '-']));
            let has = |letter: &str| options.iter().any(|o| o[1..].to_ascii_lowercase().starts_with(letter));
            let given = usize::from(has("c:"));
            let certain = raw[1..].iter().all(|r| one_word(r)) && !has("f:") && !has("g:") && !has("d:");
            if certain && given + strings.len() == 1 { says(1, "findstr", NOTHING) } else { None }
        }
        "cmp" => says(1, "cmp", DIFFERENT),
        // Without `.exe` these two are aliases of PowerShell's own commands.
        "diff" if !ps || name.ends_with(".exe") => says(1, "diff", DIFFERENT),
        "fc" if ps && name.ends_with(".exe") => says(1, "fc", DIFFERENT),
        "gh" if args.starts_with(&["pr", "checks"]) => says(8, "gh pr checks", "checks are still pending"),
        "git" => {
            let mut sub = 0;
            while args.get(sub)?.starts_with('-') {
                let takes_value = matches!(args[sub], "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace");
                sub += if takes_value { 2 } else { 1 };
            }
            let options: Vec<&str> = args[sub + 1..].iter().copied().take_while(|a| *a != "--").collect();
            match args[sub] {
                "grep" if options.iter().any(|o| o.starts_with("-O") || o.starts_with("--open")) => None,
                "grep" => says(1, "git grep", NOTHING),
                "merge-base" if options.contains(&"--is-ancestor") => {
                    says(1, "git merge-base --is-ancestor", "it is not an ancestor")
                }
                "diff" => {
                    let check = diff_check(shell, &args, raw, sub, &options)?;
                    says(1, "git diff", DIFFERENT).map(|h| Harmless { check, ..h })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether `git diff` answers with its code, and what must hold for a 1 to be that answer.
///
/// Comparing two paths outside of a repository's index, git ends with 1 for a missing one too
/// ("Could not access"). It does that for `--no-index`, and by itself for two operands outside a
/// repository: `git diff --quiet HEAD~1 HEAD` in a wrong folder.
fn diff_check(shell: Shell, args: &[&str], raw: &[String], sub: usize, options: &[&str]) -> Option<Option<String>> {
    let no_index = options.contains(&"--no-index");
    if !no_index && !options.contains(&"--quiet") && !options.contains(&"--exit-code") {
        return None;
    }
    // A bare variable can hold several operands.
    if !raw[1..].iter().all(|r| one_word(r)) {
        return None;
    }
    let after = sub + 1 + options.len();
    let operands: Vec<&str> = options.iter().copied().filter(|a| !a.starts_with('-')).collect();
    let operands: Vec<&str> = operands.into_iter().chain(args.iter().skip(after + 1).copied()).collect();
    if !no_index && operands.len() < 2 {
        return Some(None);
    }
    if !args[..sub].iter().chain(&operands).all(|w| literal(shell, w)) {
        return None;
    }
    let quoted = |w: &str| match shell {
        Shell::PowerShell => format!("'{}'", w.replace('\'', "''")),
        Shell::Bash => format!("'{}'", w.replace('\'', r"'\''")),
    };
    if no_index {
        let [a, b] = operands[..] else { return None };
        if sub != 0 {
            return None;
        }
        let (a, b) = (quoted(a), quoted(b));
        return Some(Some(match shell {
            Shell::PowerShell => {
                format!("(Test-Path -LiteralPath {a} -PathType Leaf) -and (Test-Path -LiteralPath {b} -PathType Leaf)")
            }
            Shell::Bash => format!("[ -f {a} ] && [ -f {b} ]"),
        }));
    }
    // In a repository, git still compares two paths this way when one lies outside of it.
    let may_leave =
        |w: &&str| w.starts_with(['/', '\\', '~']) || w.contains(':') || w.split(['/', '\\']).any(|part| part == "..");
    if operands.iter().any(may_leave) {
        return None;
    }
    let git: String = args[..sub].iter().map(|w| quoted(w) + " ").collect();
    Some(Some(match shell {
        Shell::PowerShell => format!("(git {git}rev-parse --git-dir 2>$null)"),
        Shell::Bash => format!("git {git}rev-parse --git-dir >/dev/null 2>&1"),
    }))
}

/// Whether a word as written is one argument to the program, whatever its variables hold.
fn one_word(raw: &str) -> bool {
    raw.starts_with(['"', '\'']) || !(raw.starts_with(['@', '(']) || raw.contains(['$', '`']))
}

/// Whether the word is what the program gets, so that it can be written down again.
fn literal(shell: Shell, word: &str) -> bool {
    !word.contains(['$', '`', '\n']) && (shell == Shell::PowerShell || !word.contains(['\\', '*', '?', '[', '{', '~']))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: [Shell; 2] = [Shell::PowerShell, Shell::Bash];

    /// Tells every wrong case at once.
    #[derive(Default)]
    struct Wrong(Vec<String>);

    impl Wrong {
        fn check(&mut self, right: bool, what: String) {
            if !right {
                self.0.push(what);
            }
        }
    }

    impl Drop for Wrong {
        fn drop(&mut self) {
            assert!(self.0.is_empty() || std::thread::panicking(), "wrong:\n{}", self.0.join("\n"));
        }
    }

    fn code(shell: Shell, script: &str) -> Option<i32> {
        harmless(shell, script).map(|h| h.code)
    }

    #[test]
    fn a_code_that_is_an_answer_is_known_in_both_shells() {
        let mut wrong = Wrong::default();
        for shell in BOTH {
            for (script, expected) in [
                ("git grep -n zzz origin/main -- README.md", 1),
                ("git -C sub --no-pager grep zzz", 1),
                ("git grep zzz 2>&1", 1),
                ("grep -r zzz src", 1),
                ("rg -n \"a b|c\" src -g '*.rs'", 1),
                ("git grep -n -E \"a|b\" -- '*.rs' ':!docs'", 1),
                ("echo looking; rg zzz", 1),
                ("cmp a.txt b.txt", 1),
                ("git diff --quiet", 1),
                ("git diff --exit-code main...HEAD", 1),
                ("git diff --quiet HEAD -- a.txt", 1),
                ("git diff --no-index a.txt b.txt", 1),
                ("git merge-base --is-ancestor abc HEAD", 1),
                ("gh pr checks 12 --repo a/b", 8),
            ] {
                wrong.check(code(shell, script) == Some(expected), format!("{shell:?}: {script}"));
            }
        }
        for script in [
            "git grep -n zzz origin/main -- README.md; 'this line ran'",
            "Set-Location sub; git grep zzz | Select-Object -First 5; Get-Content a.txt",
            "$hits = git grep zzz; if ($hits) { $hits.Count } else { 'none' }",
            "git merge-base --is-ancestor a b; if ($LASTEXITCODE -eq 0) { 'yes' } else { 'no' }",
            "Set-Location C:\\work\\repo; git grep -n zzz; Write-Output '---'; Get-Content C:\\work\\a.txt -TotalCount 5",
            "git diff --quiet; $code = $LASTEXITCODE; \"code $code\"",
            "git grep zzz || Write-Output 'none'",
            "Get-Content a.txt | findstr /i zzz",
            "'abc' | findstr /i /c:zzz",
            "diff.exe a.txt b.txt",
            "fc.exe a.txt b.txt",
        ] {
            wrong.check(code(Shell::PowerShell, script) == Some(1), format!("PowerShell: {script}"));
        }
        for script in ["diff a.txt b.txt", "grep zzz a.txt 2>/dev/null", "grep zzz a.txt && echo found"] {
            wrong.check(code(Shell::Bash, script) == Some(1), format!("Bash: {script}"));
        }
    }

    #[test]
    fn a_doubtful_code_stays_an_error_in_both_shells() {
        let mut wrong = Wrong::default();
        for shell in BOTH {
            for script in [
                "git grep x; cargo test",
                "cargo test; git grep x",
                "git grep x; git grep y",
                "git grep x && cargo test",
                "cargo test 2>&1 | grep FAILED",
                "cargo test",
                "git status",
                "git grep -Oless x",
                "git diff",
                "git diff --stat",
                "git -C $dir diff --quiet A B",
                "git diff --quiet $range",
                "git diff --quiet a.txt ../other/b.txt",
                "git diff --no-index a.txt $other",
                "git merge-base a b",
                "gh pr view 12",
                "gh pr checks 12; git push",
                "./grep x f",
                "$tool grep x",
            ] {
                wrong.check(code(shell, script).is_none(), format!("{shell:?}: {script}"));
            }
        }
        for script in [
            "cargo test 2>&1 | Select-Object -Last 20",
            "foreach ($p in 'a', 'b') { git grep $p }",
            "'a', 'b' | ForEach-Object { git grep $_ }",
            "git grep x; & $tool",
            "git grep x; Invoke-Expression 'cargo test'",
            "git grep x; .\\check.ps1",
            "git grep x; \"result $(cargo test)\"",
            "git grep x; Write-Output \"result $(cargo test)\"",
            "git grep x; @\"\nresult $(cargo test)\n\"@",
            "git grep x; $r = @(cargo test)",
            "git grep x; $r = @{ a = cargo test }",
            "git grep x; if (cargo test) { 'ok' }",
            "git grep x; try { cargo test } catch { }",
            "git grep x $(cargo test)",
            "git grep x; Get-Content (cargo test)",
            "git grep x; $LASTEXITCODE = 1",
            "Get-Item nofile; $Error.Clear(); git grep x",
            "findstr zzz a.txt",
            "findstr /c:zzz a.txt",
            "findstr /s /g:words.txt",
            "'abc' | findstr /c: \"a b\"",
            "Push-Location sub; git diff --quiet A B; Pop-Location",
            "diff a.txt b.txt",
        ] {
            wrong.check(code(Shell::PowerShell, script).is_none(), format!("PowerShell: {script}"));
        }
        for script in [
            "cd sub && grep x f",
            "cat f | grep x",
            "grep x f || printf %d x",
            "! grep x f",
            "[ -f f ] && grep x f",
            "for f in a b; do grep x $f; done",
            "(grep x f)",
            "grep x < f",
            "grep x f > out/list",
            "grep $((1/0)) f",
            "UID=1 grep x f",
            "grep x f \\",
        ] {
            wrong.check(code(Shell::Bash, script).is_none(), format!("Bash: {script}"));
        }
    }

    /// A repository with two commits and a changed file, a plain folder beside it, and stand-ins
    /// for the programs a test computer may lack.
    struct Place(tempfile::TempDir);

    impl Place {
        fn new() -> Place {
            let place = Place(tempfile::tempdir().unwrap());
            for folder in ["repo", "plain", "bin"] {
                std::fs::create_dir(place.0.path().join(folder)).unwrap();
            }
            for folder in ["repo", "plain"] {
                std::fs::write(place.0.path().join(folder).join("a.txt"), "one\n").unwrap();
                std::fs::write(place.0.path().join(folder).join("b.txt"), "two\n").unwrap();
            }
            for args in ["init -q", "add .", "commit -qm x", "commit -qm y --allow-empty"] {
                let done = std::process::Command::new("git")
                    .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
                    .args(args.split(' '))
                    .current_dir(place.0.path().join("repo"))
                    .status()
                    .unwrap();
                assert!(done.success(), "git {args}");
            }
            std::fs::write(place.0.path().join("repo/a.txt"), "changed\n").unwrap();
            place.stand_in("rg", 1);
            place.stand_in("gh", 8);
            place.stand_in("cargo", 101);
            place.stand_in("unknown", 1);
            if cfg!(windows) {
                place.stand_in("grep", 1);
                place.stand_in("cmp", 1);
            }
            place
        }

        fn stand_in(&self, name: &str, code: i32) {
            let file = self.0.path().join("bin").join(if cfg!(windows) { format!("{name}.cmd") } else { name.into() });
            let text = if cfg!(windows) { format!("@exit /b {code}\r\n") } else { format!("#!/bin/sh\nexit {code}\n") };
            std::fs::write(&file, text).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }

        /// The exit code and the output, as the Bash tool's shell gives them.
        fn run(&self, folder: &str, script: &str) -> (i32, String) {
            let own = std::env::var_os("PATH").unwrap();
            let path = std::iter::once(self.0.path().join("bin")).chain(std::env::split_paths(&own));
            let out = crate::tools::bash::shell(script)
                .current_dir(self.0.path().join(folder))
                .env("PATH", std::env::join_paths(path).unwrap())
                .env("GIT_CEILING_DIRECTORIES", self.0.path())
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into_owned())
        }
    }

    #[test]
    fn the_shell_ends_with_0_and_a_note_when_the_code_is_an_answer() {
        let mut wrong = Wrong::default();
        let place = Place::new();
        let own: &[(&str, &str)] = if cfg!(windows) {
            &[
                ("git grep -n zzz HEAD -- a.txt; 'this line ran'", "this line ran"),
                ("Get-Content a.txt | findstr zzz", "nothing was found"),
                ("fc.exe a.txt b.txt", "there are differences"),
                ("git merge-base --is-ancestor HEAD HEAD~1; if ($LASTEXITCODE) { 'no' }", "no"),
            ]
        } else {
            &[("diff a.txt b.txt", "there are differences"), ("grep zzz a.txt 2>/dev/null", "nothing was found")]
        };
        let shared = [
            ("git grep zzz", "nothing was found"),
            ("grep zzz a.txt", "nothing was found"),
            ("rg zzz", "nothing was found"),
            ("cmp a.txt b.txt", "there are differences"),
            ("git diff --quiet", "there are differences"),
            ("git diff --exit-code", "+changed"),
            ("git diff --quiet HEAD -- a.txt", "there are differences"),
            ("git diff --no-index a.txt b.txt", "+two"),
            ("git merge-base --is-ancestor HEAD HEAD~1", "it is not an ancestor"),
            ("gh pr checks 12", "still pending"),
        ];
        for (script, expected) in shared.iter().chain(own) {
            let (code, out) = place.run("repo", script);
            wrong.check(
                code == 0 && out.contains(expected) && out.contains("[Exit code "),
                format!("{script}: {code}, {out}"),
            );
        }
        // The answer of a program that found something has no note.
        let (code, out) = place.run("repo", "git grep -h two");
        assert_eq!((code, out.trim_end()), (0, "two"));
    }

    #[test]
    fn a_failure_keeps_its_code() {
        let mut wrong = Wrong::default();
        let place = Place::new();
        let own: &[(&str, i32)] = if cfg!(windows) {
            &[
                ("cargo test 2>&1 | Select-Object -Last 20", 101),
                ("git grep zzz; Get-Item nofile; 'done'", 1),
                ("Get-Item nofile; git grep zzz", 1),
                ("git grep zzz; Write-Error 'wrong'", 1),
                ("findstr one nofile", 1),
                ("fc.exe a.txt nofile", 2),
            ]
        } else {
            &[("cd nofolder && grep one a.txt", 1), ("grep one nofile", 2), ("diff a.txt nofile", 2)]
        };
        let shared = [
            ("git grep zzz; cargo test", 101),
            ("cargo test; git grep zzz", 1),
            ("git grep zzz; unknown", 1),
            ("unknown", 1),
            ("git grep one nosuchrevision", 128),
            ("git merge-base --is-ancestor nosuch HEAD", 128),
            ("git diff --no-index a.txt nofile", 1),
        ];
        for (script, expected) in shared.iter().chain(own) {
            let (code, out) = place.run("repo", script);
            wrong.check(code == *expected && !out.contains("[Exit code "), format!("{script}: {code}, {out}"));
        }
        // Outside a repository git compares the two operands as paths, and does not find them.
        for (script, expected) in
            [("git diff --quiet HEAD~1 HEAD", 1), ("git diff --quiet HEAD -- a.txt", 1), ("git grep zzz", 128)]
        {
            wrong.check(place.run("plain", script).0 == expected, format!("outside a repository: {script}"));
        }
        // An unusable pattern: git's own error.
        wrong.check(place.run("repo", "git grep '\\('").0 == 128, "git grep: a bad pattern".into());
        // Any other code of the same program.
        place.stand_in("git", 2);
        wrong.check(place.run("repo", "git grep zzz").0 == 2, "git grep: code 2".into());
    }
}
