use super::*;
use std::path::PathBuf;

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

#[test]
fn plain_calls_are_known() {
    let mut wrong = Wrong::default();
    let both = [
        "git grep -n zzz origin/main -- README.md",
        "git -C sub --no-pager grep zzz",
        "git grep zzz 2>&1",
        "git grep -nE 'a|b' -- '*.rs' ':!docs'",
        "rg -n \"a b|c\" src -g '*.rs' -A5",
        "grep -rn zzz src",
        "git diff --quiet HEAD~1 HEAD",
        "git diff --exit-code main...HEAD",
        "git diff --no-index -U3 a.txt b.txt",
        "git merge-base --is-ancestor abc HEAD",
        "gh pr checks 12 --repo a/b",
    ];
    for script in both {
        for shell in [Shell::PowerShell, Shell::Bash] {
            wrong.check(after(shell, script).is_some(), format!("{shell:?}: {script}"));
        }
    }
    for script in [
        "git grep -n zzz -- README.md; 'this line ran'",
        "cd C:\\work\\repo; git grep zzz | Select-Object -First 5; '---'; Get-Content C:\\work\\a.txt -TotalCount 5",
        "Set-Location 'C:\\my work'\r\nrg -n zzz src 2>$null | select -First 3\r\ngc a.txt | select -Skip 3 -First 5\r\n",
    ] {
        wrong.check(after(Shell::PowerShell, script).is_some(), format!("PowerShell: {script}"));
    }
    for script in ["diff -u a.txt b.txt", "cmp a.txt b.txt", "grep zzz a.txt 2>/dev/null"] {
        wrong.check(after(Shell::Bash, script).is_some(), format!("Bash: {script}"));
    }
}

#[test]
fn everything_else_is_left_alone() {
    let mut wrong = Wrong::default();
    for script in [
        "",
        "cargo test",
        "git grep x; cargo test",
        "cargo test; git grep x",
        "git grep x; git grep y",
        "git grep x && cargo test",
        "git grep x || cargo test",
        "cargo test 2>&1 | grep FAILED",
        "cat f | grep x",
        "git status",
        "git diff",
        "git diff --stat",
        "git merge-base a b",
        "gh pr view 12",
        "gh pr checks 12 --watch",
        "./grep x f",
        "$tool grep x",
        "git grep $x",
        "git grep \"$x\"",
        "git grep 'a'b",
        "git grep x > out",
        "git grep x < in",
        "git grep x 2>err",
        "git grep x (y)",
        "git grep x {a,b}",
        "git grep x *.rs",
        "git grep x &",
        "git grep x # y",
        "'git' grep x",
        "grep x ~/f",
        // Options that are not known, alone and joined.
        "git grep -Oless x",
        "git grep '-Oless' x",
        "git grep -e -- -Oless x",
        "git --work-tree sub grep x",
        "git -c a=b grep x",
        "git diff --quiet --ext-diff",
        "rg --pre cat x",
    ] {
        for shell in [Shell::PowerShell, Shell::Bash] {
            wrong.check(after(shell, script).is_none(), format!("{shell:?}: {script}"));
        }
    }
    for script in [
        "git grep x; Invoke-Expression 'cargo test'",
        "git grep x; .\\check.ps1",
        "git grep x; $r = cargo test",
        "git grep x; \"result $(cargo test)\"",
        "git grep x | Out-File y",
        "git grep x | ForEach-Object { cargo test }",
        "foreach ($p in 'a', 'b') { git grep $p }",
        "git grep x; cd sub",
        "cd Env:; git grep x",
        "Get-Content '[a].txt'; git grep x",
        "Get-Content nofile -EA 0; git grep x",
        "git grep 'a\u{2019}; cargo test; \u{2019}b'",
        "git grep ''",
        "git grep 'a\"b'",
        "git grep 'a b\\'",
        "git grep x `",
        "diff a.txt b.txt",
        "findstr x a.txt",
    ] {
        wrong.check(after(Shell::PowerShell, script).is_none(), format!("PowerShell: {script}"));
    }
    for script in [
        "cd sub && grep x f",
        "echo a; grep x f",
        "! grep x f",
        "UID=1 grep x f",
        "grep x f\ncargo test",
        "grep x f \\",
        "grep x a\\ b",
        "grep x f 2>NUL",
        "git grep x 2>&1 y",
    ] {
        wrong.check(after(Shell::Bash, script).is_none(), format!("Bash: {script}"));
    }
}

/// A repository with two commits and a changed file, a plain folder beside it, and stand-ins for
/// the programs a test computer may lack.
struct Place {
    folder: tempfile::TempDir,
    /// As git sees it: on macOS the temp folder is reached through a link.
    path: PathBuf,
}

impl Place {
    fn new() -> Place {
        let folder = tempfile::tempdir().unwrap();
        let path = if cfg!(windows) { folder.path().into() } else { folder.path().canonicalize().unwrap() };
        let place = Place { folder, path };
        for folder in ["repo", "plain", "bin"] {
            std::fs::create_dir(place.path.join(folder)).unwrap();
        }
        std::fs::write(place.path.join("gitconfig"), "[user]\nname = t\nemail = t@t\n").unwrap();
        for folder in ["repo", "plain"] {
            place.file(folder, "a.txt", "one\n");
            place.file(folder, "b.txt", "two\n");
        }
        place.git(&["init", "-q"]);
        place.git(&["add", "."]);
        place.git(&["commit", "-qm", "x"]);
        place.file("repo", "b.txt", "two\nthree\n");
        place.git(&["commit", "-qam", "y"]);
        place.file("repo", "a.txt", "changed\n");
        place.stand_in("cargo", 101);
        place.stand_in("unknown", 1);
        place.stand_in("gh", 8);
        for name in ["rg", "grep"] {
            if !crate::tools::bash::which(&format!("{name}{}", std::env::consts::EXE_SUFFIX)) {
                place.stand_in(name, 1);
            }
        }
        place
    }

    fn file(&self, folder: &str, name: &str, text: &str) {
        std::fs::write(self.path.join(folder).join(name), text).unwrap();
    }

    fn git(&self, args: &[&str]) {
        let mut git = std::process::Command::new("git");
        self.settle(git.args(args).current_dir(self.path.join("repo")));
        assert!(git.status().unwrap().success(), "git {args:?}");
    }

    /// Neither the user's git settings nor a repository around the temp folder count.
    fn settle(&self, command: &mut std::process::Command) {
        command
            .env("GIT_CONFIG_GLOBAL", self.path.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", &self.path);
    }

    /// A program that ends with `code`: on Windows a real one, as a script is none to the rule.
    fn stand_in(&self, name: &str, code: i32) {
        let file = self.path.join("bin").join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        if cfg!(windows) {
            let source = self.path.join("stand_in.rs");
            std::fs::write(&source, format!("fn main() {{ std::process::exit({code}) }}")).unwrap();
            let rustc = std::env::var_os("RUSTC").unwrap_or("rustc".into());
            let built = std::process::Command::new(rustc).arg(&source).arg("-o").arg(&file).status().unwrap();
            assert!(built.success(), "the stand-in for {name}");
            return;
        }
        std::fs::write(&file, format!("#!/bin/sh\nexit {code}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// The exit code and all output, as the Bash tool's shell gives them, for each shell there is.
    fn run(&self, folder: &str, script: &str) -> Vec<(i32, String)> {
        let own = std::env::var_os("PATH").unwrap();
        let path = std::iter::once(self.path.join("bin")).chain(std::env::split_paths(&own));
        let path = std::env::join_paths(path).unwrap();
        let first = crate::tools::bash::shell(script);
        let mut shells = vec![first.get_program().to_owned()];
        if first.get_program() == "pwsh.exe" {
            shells.push("powershell.exe".into());
        }
        let run = |shell| {
            let mut command = std::process::Command::new(shell);
            self.settle(&mut command);
            let command = command.args(first.get_args()).current_dir(self.path.join(folder)).env("PATH", &path);
            // A function of the user's that stands in for a program, as Bash inherits them.
            let command = command.env("BASH_FUNC_cmp%%", "() { return 1; }");
            let out = command.stdin(std::process::Stdio::null()).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
            (out.status.code().unwrap(), text.into_owned())
        };
        shells.iter().map(run).collect()
    }
}

#[test]
fn an_answer_ends_with_0_and_a_note() {
    let mut wrong = Wrong::default();
    let place = Place::new();
    let shared = [
        ("git grep -n zzz", "nothing was found"),
        ("git grep zzz HEAD -- a.txt", "nothing was found"),
        ("grep zzz a.txt", "nothing was found"),
        ("rg zzz a.txt", "nothing was found"),
        ("git diff --quiet", "there are differences"),
        ("git diff --exit-code", "+changed"),
        ("git diff --quiet HEAD~1 HEAD", "there are differences"),
        ("git diff --quiet HEAD -- a.txt", "there are differences"),
        ("git diff --no-index a.txt b.txt", "+three"),
        ("git merge-base --is-ancestor HEAD HEAD~1", "it is not an ancestor"),
        ("gh pr checks 12", "still pending"),
    ];
    let own: &[(&str, &str)] = if cfg!(windows) {
        &[
            ("cd ..\\plain; cd ..\\repo; git grep zzz | Select-Object -First 5; 'this line ran'", "this line ran\r\n["),
            ("git grep zzz; Get-Content b.txt | select -Skip 1 -First 1", "three\r\n["),
        ]
    } else {
        &[("diff a.txt b.txt", "there are differences"), ("grep zzz a.txt 2>/dev/null", "nothing was found")]
    };
    for (script, expected) in shared.iter().chain(own) {
        for (code, out) in place.run("repo", script) {
            let right = code == 0 && out.contains(expected) && out.contains("[Exit code ");
            wrong.check(right, format!("{script}: {code}, {out}"));
        }
    }
    // Line ends that git remarks on are no error.
    place.git(&["config", "core.autocrlf", "true"]);
    for (code, out) in place.run("repo", "git diff --quiet") {
        wrong.check(code == 0, format!("with autocrlf: {code}, {out}"));
    }
    // A program that found something needs no note.
    for (code, out) in place.run("repo", "git grep -h two") {
        wrong.check((code, out.trim_end()) == (0, "two"), format!("found: {code}, {out}"));
    }
}

/// The folder, the script, and the code it must keep.
#[test]
fn a_failure_keeps_its_code() {
    let mut wrong = Wrong::default();
    let place = Place::new();
    let shared = [
        ("repo", "git grep zzz; cargo test", 101),
        ("repo", "cargo test; git grep zzz", 1),
        ("repo", "git grep zzz; unknown", 1),
        ("repo", "unknown", 1),
        ("repo", "git grep one nosuchrevision", 128),
        ("repo", "git grep '\\('", 128),
        ("repo", "git merge-base --is-ancestor nosuch HEAD", 128),
        ("repo", "git diff --no-index a.txt nofile", 1),
        ("repo", "git diff --quiet ../missing.none a.txt", 1),
        ("repo", "git diff --quiet '../missing.none' '-'", 1),
        ("repo", "git grep -lOfalse two b.txt", 1),
        // Outside a repository git takes the two for paths, and does not find them.
        ("plain", "git diff --quiet HEAD~1 HEAD", 1),
        ("plain", "git grep zzz", 128),
    ];
    let own: &[(&str, &str, i32)] = if cfg!(windows) {
        &[
            ("repo", "cargo test 2>&1 | Select-Object -Last 20", 101),
            ("repo", "git grep zzz; Get-Content nofile; 'done'", 1),
            ("repo", "cd nofolder; git grep zzz", 1),
            ("repo", "git grep zzz; Write-Error 'wrong'", 1),
            ("repo", "findstr xyz /missing.txt", 1),
            ("repo", "findstr /ic:zzz nofile.txt", 1),
            ("repo", "findstr /ig:nopatterns.txt nofile.txt", 2),
            ("repo", "'abc' | findstr 'zzz', 'nofile.txt'", 1),
            ("repo", "Get-Content missing.none -ErrorAction Ignore | findstr xyz", 1),
            ("repo", "$ErrorActionPreference = 'Ignore'\nSet-Location missing.none\ngit grep no_such -- a.txt", 1),
            ("repo", "git grep --% -Ofalse two b.txt", 1),
            ("repo", "git diff --quiet --% --no-index a.txt missing.none", 1),
            ("repo", "git grep -q two -- b.txt\n$map = @{}\n$map[\"$(findstr foo missing.none)\"] = 1", 1),
            ("repo", "[bool]$exited = $false\ngit grep x nosuchrevision", 128),
            ("repo", "git grep -q two -- b.txt\n$LASTEXITCODE++", 1),
            ("repo", "git grep x nosuchrevision\n${LASTEXITCODE} = 1", 1),
            ("repo", "git grep zzzzzz -- a.txt\nGet-Item missing.none\n$Error.RemoveAt(0)", 1),
            ("repo", "git diff --no-index a.txt 'Env:Path'", 1),
            ("repo", "git diff --no-index Temp:\\a.txt b.txt", 1),
            ("repo", "$b = 'b.txt'; $script:b = 'nofile.txt'; git diff --no-index a.txt \"$b\"", 1),
            ("repo", "git diff --quiet @('a.txt', '../nofile.txt')", 1),
            ("plain", "git diff --quiet HEAD~1,HEAD", 129),
            ("plain", "$ErrorActionPreference = 'Stop'; git diff --quiet HEAD~1 HEAD", 1),
        ]
    } else {
        &[
            ("repo", "cd nofolder && grep one a.txt", 1),
            ("repo", "grep one nofile", 2),
            ("repo", "diff a.txt nofile", 2),
            // The function of `Place::run`.
            ("repo", "cmp a.txt nofile", 1),
            ("repo", "grep x a.txt 2>&9", 1),
            ("repo", "grep -q changed a.txt && echo matched >&-", 1),
            ("repo", "git diff --quiet 2>&1 --no-index a.txt missing.none", 1),
            ("repo", "git grep 2>&1 -Ofalse two b.txt", 1),
            ("repo", "grep 'v'$((1/0)) a.txt", 1),
            ("repo", "git grep '2026-'$((08))", 1),
            ("repo", "git diff --quiet {a.txt,../nofile.txt}", 1),
            ("repo", "range='a.txt ../nofile.txt'; git diff --quiet ''$range", 1),
            ("plain", "git diff --quiet {old,new}.txt", 1),
        ]
    };
    for (folder, script, expected) in shared.iter().chain(own) {
        for (code, out) in place.run(folder, script) {
            let right = code == *expected && !out.contains("[Exit code ") && !out.contains("LASTEXITCODE -eq");
            wrong.check(right, format!("{folder}: {script}: {code}, {out}"));
        }
    }
    // A path that leaves the repository through a link, and a file that git cannot read: it ends
    // with 1 for both.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::os::unix::fs::symlink("../plain", place.path.join("repo/link")).unwrap();
        for (code, out) in place.run("repo", "git diff --quiet link/missing.txt a.txt") {
            wrong.check(code != 0, format!("through a link: {code}, {out}"));
        }
        let file = place.path.join("repo/a.txt");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o0)).unwrap();
        // The super user reads it all the same.
        if std::fs::read(&file).is_err() {
            for (code, out) in place.run("repo", "git grep changed 2>/dev/null") {
                wrong.check(code == 1 && !out.contains("[Exit code "), format!("unreadable: {code}, {out}"));
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(place.path.join("repo/a.txt")).unwrap();
        for (code, out) in place.run("repo", "git grep changed 2>$null") {
            wrong.check(code == 1 && !out.contains("[Exit code "), format!("held by another program: {code}, {out}"));
        }
        drop(held);
    }
    drop(place.folder);
}
