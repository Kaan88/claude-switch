//! What Sandbox mode runs unasked because the sandbox holds it: programs are looked for by name,
//! and a forced delete runs where all it names is inside the writable folders.

use std::path::{Component, Path, PathBuf};

use super::{LEAVE_SANDBOX, RUNNERS, Rules, program_name};
use crate::command_safety::{self, AnalyzedCommand, Shell};
use crate::path_policy::{self, EnvView};

/// Of [`super::LEAVE_SANDBOX`] what is also a program on Windows. There `kill` is PowerShell's
/// own, which reaches no process outside the container.
const LEAVE_ON_WINDOWS: &[&str] = &["docker", "podman", "nerdctl", "kubectl"];

/// Of [`super::LEAVE_SANDBOX`] what is also an everyday word or a function in code: not looked for
/// in the arguments of an interpreter.
const EVERYDAY: &[&str] = &["open", "kill", "security", "gio"];

/// Of [`super::RUNNERS`] those whose other programs the analysis finds by itself, or that run none.
const PLAIN_RUNNERS: &[&str] = &["find", "fd", "awk", "gawk", "mawk", "sed", "gsed", "tee"];

/// Whether a script runs a program that reaches past the sandbox, or may do so.
pub(crate) fn leaves(shell: Shell, script: &str, cwd: &Path, env: &EnvView) -> bool {
    let list = if shell == Shell::PowerShell { LEAVE_ON_WINDOWS } else { LEAVE_SANDBOX };
    let analysis = command_safety::analyze_with_context(shell, script, cwd, env);
    let any_word = |except: &[&str]| {
        script.split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '\\'))).any(|w| {
            let name = program_name(w);
            list.contains(&name.as_str()) && !except.contains(&name.as_str())
        })
    };
    if analysis.unanalyzable.is_some() {
        return any_word(&[]);
    }
    let programs: Vec<String> =
        analysis.commands.iter().filter_map(|c| c.words.first()).map(|w| program_name(w)).collect();
    if programs.iter().any(|p| list.contains(&p.as_str())) {
        return true;
    }
    programs.iter().any(|p| runs_other_programs(p)) && any_word(EVERYDAY)
}

/// Whether a program runs code or programs that the analysis does not see.
pub(crate) fn runs_other_programs(program: &str) -> bool {
    (RUNNERS.contains(&program) || program.starts_with("python")) && !PLAIN_RUNNERS.contains(&program)
}

impl Rules {
    /// Whether all that is dangerous in a script is deleting things inside the writable folders.
    pub(super) fn deletes_only_inside(&self, cwd: &Path, shell: Shell, script: &str, env: &EnvView) -> bool {
        let joined = (shell == Shell::PowerShell).then(|| joined_lists(script));
        let script = joined.as_deref().unwrap_or(script);
        let analysis = command_safety::analyze_with_context(shell, script, cwd, env);
        if analysis.unanalyzable.is_some() {
            return false;
        }
        let relative = stays_in_place(shell, script, &analysis.commands, env);
        // Check every removal in a mixed script, even one without a force option.
        let mut deletes = 0;
        for (index, command) in analysis.commands.iter().enumerate() {
            if !needs_check(shell, command) {
                continue;
            }
            // Ordinary cleanup in a script stays under the OS sandbox. Keep the
            // stricter checks for every operand if any removal is forced.
            if shell == Shell::Bash
                && analysis.dangerous.is_none()
                && command.words.first().is_some_and(|w| program_name(w) == "rm")
                && !unresolved_option(script, command)
                && (index > 0 || command.raw_words.iter().any(|word| word.contains('$')))
            {
                deletes += 1;
                continue;
            }
            // An earlier program could have replaced even an absolute path with a link.
            // Allow only simple checks, changes of directory and other checked removals.
            if analysis.commands[..index].iter().any(|earlier| {
                !needs_check(shell, earlier)
                    && !earlier.words.first().is_some_and(|w| {
                        matches!(
                            w.to_ascii_lowercase().as_str(),
                            "cd" | "chdir" | "set-location" | "sl" | "test-path" | "test" | "[" | "echo"
                        )
                    })
            }) {
                return false;
            }
            if !self.deletes_inside(cwd, shell, command, relative, &analysis.commands) {
                return false;
            }
            deletes += 1;
        }
        // PowerShell's list also looks at a script as a whole: nothing else in it may be there.
        deletes > 0 && (shell == Shell::Bash || !command_safety::check(shell, &without_force(script)).dangerous)
    }

    /// `relative`: it is certain which folder the command runs in. `all`: the script's commands.
    fn deletes_inside(
        &self,
        cwd: &Path,
        shell: Shell,
        command: &AnalyzedCommand,
        relative: bool,
        all: &[AnalyzedCommand],
    ) -> bool {
        // A variable may have been set by a part of the script that did not run, or by none.
        if command.raw_words.iter().any(|w| w.contains('$') && !w.eq_ignore_ascii_case("-confirm:$false")) {
            return false;
        }
        // `xargs` supplies names, `find -execdir` changes folders and `-follow` can leave
        // the tree. Wrappers appear after the command in the analysis.
        let runs = |c: &AnalyzedCommand, program: &str| c.words.first().is_some_and(|w| program_name(w) == program);
        if all.iter().any(|c| {
            runs(c, "xargs")
                || runs(c, "env") // May specify a different working directory.
                || (runs(c, "find") && c.words.iter().any(|w| matches!(w.as_str(), "-execdir" | "-okdir" | "-follow")))
        }) {
            return false;
        }
        let Some(mut targets) = targets(shell, &command.words) else { return false };
        // `find` puts in what it found, all below the folders it is given.
        if targets.iter().any(|t| t == "{}") {
            targets.retain(|t| t != "{}");
            for find in all.iter().filter(|c| runs(c, "find")) {
                let folders: Vec<String> =
                    find.words[1..].iter().take_while(|w| !w.starts_with(['-', '(', '!'])).cloned().collect();
                if folders.is_empty() || find.raw_words.iter().any(|w| w.contains('$')) {
                    return false;
                }
                targets.extend(folders);
            }
        }
        let (Some(folder), false) = (command.cwd.as_path(), targets.is_empty()) else { return false };
        let project = path_policy::resolve_path(Path::new(""), cwd);
        let mut roots = vec![project.clone()];
        roots.extend(self.auto_writable.iter().filter(|p| crate::sandbox::unchanged_extra(p)).cloned());
        // Plain, absolute rm operands may name sandbox scratch files. Do not expand
        // the scope of forced deletes, relative paths or a compound command.
        if shell == Shell::Bash
            && all.len() == 1
            && program_name(&command.words[0]) == "rm"
            && targets.iter().all(|word| Path::new(word).is_absolute())
            && command.words[1..]
                .iter()
                .all(|word| matches!(word.as_str(), "-i" | "--") || Path::new(word).is_absolute())
        {
            roots.extend(crate::sandbox::Sandbox::for_folder(cwd, false).writable.into_iter().skip(1));
        }
        targets.iter().all(|target| {
            let Some(target) = place(folder, target).filter(|_| relative || Path::new(target).is_absolute()) else {
                return false;
            };
            // Removing a link removes its own entry. Checking only its destination would
            // wrongly accept a link outside the project that points into it.
            if path_policy::link_target(&target).is_some() {
                return false;
            }
            let real = path_policy::resolve_path(Path::new(""), &target);
            let inside = roots.iter().filter_map(|r| path_policy::strip_prefix_platform(&real, r));
            let inside: Vec<PathBuf> = inside.filter(|rel| !rel.as_os_str().is_empty()).collect();
            !inside.is_empty()
                && inside.iter().all(|rel| path_policy::match_protected_relative(rel).is_none())
                && !path_policy::path_contains(&real, &project)
                && !path_policy::matches_git_pointer_target(&project, &real)
                // A repository in it may hold work that is nowhere else. Where that cannot be told, it asks.
                && crate::sandbox::scan::look(&real).is_ok_and(|f| f.git.is_empty() && f.bare.is_empty() && f.protected.is_empty())
        })
    }
}

/// Commands after which a relative path may mean another place: they change the folder, run a
/// script that may.
const MOVES: &[&str] =
    &["cd", "chdir", "pushd", "popd", "set-location", "sl", "push-location", "pop-location", "source", "."];

/// Whether it is certain which folder each command of a script runs in. After a change of folder
/// that is so only where every one leads to a folder that is there and `&&` alone joins the
/// commands: after `;` or `||` the next one runs where the first failed to go.
fn stays_in_place(shell: Shell, script: &str, commands: &[AnalyzedCommand], env: &EnvView) -> bool {
    let moves = |c: &AnalyzedCommand| {
        c.words.first().is_some_and(|w| w.to_ascii_lowercase().ends_with(".ps1") || MOVES.contains(&&*program_name(w)))
    };
    if !commands.iter().any(moves) {
        return true;
    }
    let goes = |c: &AnalyzedCommand| {
        let known = matches!(&*program_name(&c.words[0]), "cd" | "chdir" | "set-location" | "sl");
        let ([_, folder], Some(from)) = (&c.words[..], c.cwd.as_path()) else { return false };
        known && place(from, folder).is_some_and(|f| from.is_absolute() && f.is_dir()) && !folder.contains(['*', '?'])
    };
    // CDPATH sends a relative `cd` elsewhere.
    (shell == Shell::PowerShell || env.get("CDPATH").is_none())
        && joined_by_and(script) == Some(commands.len())
        && commands.iter().filter(|c| moves(c)).all(goes)
}

/// A PowerShell script with `a, b` written as `a,b`, which is the same and which its parser here
/// reads.
fn joined_lists(script: &str) -> String {
    if script.contains("@'") || script.contains("@\"") {
        return script.to_owned();
    }
    let (mut out, mut quote, mut after_comma) = (String::with_capacity(script.len()), None, false);
    for c in script.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            None if matches!(c, '\'' | '"') => quote = Some(c),
            None if after_comma && c == ' ' => continue,
            _ => {}
        }
        after_comma = quote.is_none() && c == ',';
        out.push(c);
    }
    out
}

/// Whether a script gives a variable a value that begins with `-`, by an assignment or a loop.
fn gives_option(script: &str) -> bool {
    let dash = |value: &str| value.trim_start_matches(['$', '"', '\'']).starts_with('-');
    let split = |c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '{' | '}');
    let (mut before, mut last, mut looping) = ("", "", false);
    for word in script.split(split).filter(|w| !w.is_empty()) {
        // A default inside an assignment: F="${F:--rf}".
        if word.contains(":--") || word.contains(":=-") {
            return true;
        }
        if word == "in" && before == "for" {
            looping = true;
        } else if word == "do" || word.ends_with('$') || word.contains('`') {
            // From here on the words are a command's, not the loop's values.
            looping = false;
        } else if looping && dash(word) {
            return true;
        }
        if let Some((name, value)) = word.split_once('=')
            && !name.is_empty()
            && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '+'))
            && dash(value)
        {
            return true;
        }
        (before, last) = (last, word);
    }
    false
}

/// An expansion may supply options until the explicit end of options: an unquoted one always, a
/// quoted one where it begins the word and is a command's output, a list or the script's own
/// arguments, or where the script gives a variable a value that begins with `-`.
/// The analysis has already replaced variables whose values are known.
fn unresolved_option(script: &str, command: &AnalyzedCommand) -> bool {
    let gives_option = gives_option(script);
    command.words.iter().zip(&command.raw_words).skip(1).take_while(|(word, _)| *word != "--").any(|(word, raw)| {
        if !word.contains(['$', '`']) {
            return false;
        }
        let output = (raw.starts_with("\"$(") && !raw.starts_with("\"$(pwd)")) || raw.starts_with("\"`");
        let list = ["\"$@", "\"$*", "\"${@", "\"${*"].iter().any(|start| raw.starts_with(start))
            || (raw.starts_with("\"${") && (raw.contains("[@]") || raw.contains("[*]")));
        let default = raw.starts_with("\"${") && (raw.contains(":--") || raw.contains(":=-"));
        if word.starts_with('-') || output || list || default || (gives_option && raw.starts_with("\"$")) {
            return true;
        }
        let mut quote = None;
        let mut chars = raw.chars();
        while let Some(c) = chars.next() {
            match (quote, c) {
                (Some(q), c) if q == c => quote = None,
                (None, '\'' | '"') => quote = Some(c),
                (None | Some('"'), '\\') => {
                    chars.next();
                }
                (None, '$' | '`') => return true,
                _ => {}
            }
        }
        false
    })
}

fn needs_check(shell: Shell, command: &AnalyzedCommand) -> bool {
    command_safety::script::is_dangerous(shell, command)
        // A direct removal still needs checking when its particular options cannot
        // be parsed. Package and build subcommands belong only to the saved-rule policy.
        || command.words.first().is_some_and(|word| super::DELETERS.contains(&program_name(word).as_str()))
        || (command.words.first().is_some_and(|w| program_name(w) == "find")
            && command.words.iter().any(|w| w == "-delete"))
}

/// Include plain removals and commands only the whole analysis sees (`find -exec rm -rf`).
pub(super) fn hides_a_delete(shell: Shell, script: &str, cwd: &Path, env: &EnvView) -> bool {
    let analysis = command_safety::analyze_with_context(shell, script, cwd, env);
    analysis.commands.iter().any(|c| needs_check(shell, c))
}

/// The number of commands in a script that joins them with `&&` alone. `None` for any other one.
fn joined_by_and(script: &str) -> Option<usize> {
    let (mut count, mut quote) = (1, None);
    let mut chars = script.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '&') if chars.next_if_eq(&'&').is_some() => count += 1,
            (None, '&' | '|' | ';' | '\n' | '\r' | '(' | ')' | '{' | '}' | '`' | '$' | '#' | '!') => return None,
            _ => {}
        }
    }
    quote.is_none().then_some(count)
}

/// What a delete names, as written. `None`: it is no plain delete, or an option is not known.
fn targets(shell: Shell, words: &[String]) -> Option<Vec<String>> {
    let (program, args) = words.split_first()?;
    let mut out = Vec::new();
    if shell == Shell::Bash {
        let program = program_name(program);
        if !matches!(program.as_str(), "rm" | "rmdir") {
            return None;
        }
        let mut options = true;
        for word in args {
            match word.as_str() {
                "--" if options => options = false,
                _ if options && word.len() > 1 && word.starts_with('-') => {
                    // rmdir -p also removes ancestors not named by the operands.
                    if program == "rmdir" {
                        return None;
                    }
                }
                _ => out.push(word.clone()),
            }
        }
        return Some(out);
    }
    let program = program.to_ascii_lowercase();
    if !matches!(program.as_str(), "remove-item" | "ri" | "rm" | "del" | "erase" | "rd" | "rmdir") {
        return None;
    }
    let mut args = args.iter();
    while let Some(word) = args.next() {
        let Some(option) = word.strip_prefix('-') else {
            out.push(word.clone());
            continue;
        };
        let option = option.to_ascii_lowercase();
        match option.as_str() {
            "recurse" | "r" | "force" | "fo" | "verbose" | "confirm:$false" => {}
            "path" | "literalpath" | "lp" => out.push(args.next()?.clone()),
            "erroraction" | "ea" => {
                args.next()?;
            }
            _ => return None,
        }
    }
    // Each of a list keeps its quotes. A quote left over is one around a comma, and asks.
    let plain = |t: &str| {
        let quoted = |q: char| t.strip_prefix(q).and_then(|t| t.strip_suffix(q)).filter(|t| !t.contains(q));
        quoted('\'').or_else(|| quoted('"')).unwrap_or(t).to_owned()
    };
    let split = out.iter().flat_map(|t| t.split(',')).map(|t| plain(t.trim()));
    Some(split.filter(|t| !t.is_empty()).collect())
}

/// The path a target means, or the folder a pattern in it looks in. `None` where the script does
/// not show it.
fn place(folder: &Path, target: &str) -> Option<PathBuf> {
    if target.is_empty()
        || target.starts_with('~')
        || target.contains(['$', '`', '(', ')', '{', '}', '[', ']', '@', '%', '"', '\''])
    {
        return None;
    }
    let path = Path::new(target);
    let mut plain = PathBuf::new();
    let mut pattern = false;
    for part in path.components() {
        match part {
            // A wildcard in a parent position may traverse a link which the scan skips.
            _ if pattern => return None,
            Component::Normal(name) if name.to_string_lossy().contains(['*', '?']) => pattern = true,
            part => plain.push(part),
        }
    }
    let full = if plain.is_absolute() { plain } else { folder.join(plain) };
    full.is_absolute().then_some(full)
}

/// A PowerShell script without the option that makes a delete a forced one.
fn without_force(script: &str) -> String {
    let lower = script.to_ascii_lowercase();
    let mut out = String::with_capacity(script.len());
    let mut from = 0;
    for (at, found) in lower.match_indices("-force") {
        let end = at + found.len();
        let word = lower[end..].chars().next().is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '-' | '_' | ':')));
        if word && lower[..at].chars().next_back().is_some_and(char::is_whitespace) {
            out.push_str(&script[from..at]);
            from = end;
        }
    }
    out.push_str(&script[from..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::Availability;
    use crate::sandbox::testing::SandboxOverride;
    use serde_json::json;

    fn sandbox_mode() -> Rules {
        Rules { auto: true, sandbox_mode: true, ..Rules::default() }
    }

    fn asks(rules: &Rules, cwd: &Path, shell: Shell, script: &str) -> bool {
        !rules.allows(cwd, shell, "Bash", &json!({"command": script}))
    }

    #[test]
    fn a_word_in_a_text_is_no_program_that_leaves_the_sandbox() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();
        let rules = sandbox_mode();
        for (shell, script) in [
            (Shell::Bash, "echo 'open the security door' > notes.txt"),
            (Shell::Bash, "for f in open kill; do echo $f; done"),
            (Shell::Bash, "grep -rn security src > out.txt"),
            (Shell::Bash, "git checkout open && cat docker"),
            (Shell::Bash, "python3 - <<'EOF'\nf = open('a.txt')\nEOF"),
            (Shell::Bash, "find docker -name '*.yml' > list.txt"),
            (Shell::PowerShell, "$x = 'open security'; Write-Output $x > a.txt"),
            (Shell::PowerShell, "Stop-Process -Id 5; Write-Output kill | Out-File a.txt"),
            (Shell::PowerShell, "kill 5"),
        ] {
            assert!(!asks(&rules, dir.path(), shell, script), "{shell:?}: {script}");
        }
        for (shell, script) in [
            (Shell::Bash, "docker ps"),
            (Shell::Bash, "/usr/bin/docker ps > out.txt"),
            (Shell::Bash, "if true; then systemd-run --user id; fi"),
            (Shell::Bash, "env A=1 docker ps > x"),
            (Shell::Bash, "echo image | xargs -n1 docker inspect > x"),
            (Shell::Bash, "echo $(kill -9 -1)"),
            (Shell::Bash, "find . -name x -exec open {} \\;"),
            (Shell::Bash, "bash -c 'docker ps' > x"),
            (Shell::Bash, "flock lock docker ps"),
            (Shell::Bash, "python3 - <<'EOF'\nimport os; os.system('docker ps')\nEOF"),
            (Shell::Bash, "$X ps docker"),
            (Shell::PowerShell, "docker ps > out.txt"),
            (Shell::PowerShell, "& 'C:\\Program Files\\Docker\\docker.exe' ps | Out-String"),
            (Shell::PowerShell, "Start-Process docker -ArgumentList ps"),
            (Shell::PowerShell, "if ($true) { kubectl get pods }"),
        ] {
            assert!(asks(&rules, dir.path(), shell, script), "{shell:?}: {script}");
        }
    }

    #[test]
    fn forced_deletes_run_where_all_they_name_is_inside_the_writable_folders() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("project");
        let cache = path_policy::resolve_path(Path::new(""), &dir.path().join("cache"));
        let clone = cwd.join("clone");
        std::fs::create_dir_all(clone.join(".git")).unwrap();
        std::fs::create_dir_all(cwd.join("vendor/deep/clone/.git")).unwrap();
        std::fs::create_dir_all(cwd.join("sub")).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        let mut rules = sandbox_mode();
        rules.auto_writable = vec![cache.clone()];
        let (cached, cache) = (cache.join("x").display().to_string(), cache.display().to_string());
        let project = cwd.display().to_string();
        let bash = |s: &str| (Shell::Bash, s.replace('\\', "/"));
        let ps = |s: &str| (Shell::PowerShell, s.to_owned());
        for (shell, script) in [
            bash("rm -rf target"),
            bash("rm -rf ./target node_modules && cargo build > log.txt"),
            bash("cd sub && rm -rf ../target out"),
            bash("rm -f target/*.log"),
            bash(&format!("rm -rf '{cached}' '{project}/target'")),
            ps("Remove-Item -Recurse -Force target"),
            ps("Remove-Item target, out -Recurse -Force"),
            ps("Remove-Item 'target', \"a b\" -Recurse -Force"),
            ps("Remove-Item target -Recurse -Force -ErrorAction SilentlyContinue; cargo build"),
            ps(&format!("Remove-Item -LiteralPath '{cached}' -Force")),
            ps("if (Test-Path target) { Remove-Item -Path target -Recurse -Force }"),
        ] {
            let seen = command_safety::analyze_with_context(shell, &script, &cwd, &EnvView::process());
            assert!(!asks(&rules, &cwd, shell, &script), "{shell:?}: {script}: {seen:?}");
            // The headless binary's auto mode, and a call that leaves the sandbox, ask as before.
            let before = Rules { sandbox_mode: false, ..rules.clone() };
            assert!(asks(&before, &cwd, shell, &script), "{shell:?}: {script}");
            let outside = json!({"command": script, "outside_sandbox": true});
            assert!(!rules.allows(&cwd, shell, "Bash", &outside), "{shell:?}: {script}");
        }
        // The plain list of dangerous commands does not see into `find`.
        assert!(!asks(&rules, &cwd, Shell::Bash, "find target sub -name x -exec rm -rf {} +"));
        for (shell, script) in [
            bash("rm -rf ."),
            bash("rm -rf *"),
            bash("rm -rf ./*"),
            bash("rm -rf sub/.."),
            bash("rm -rf sub/*/../.."),
            bash("rm -rf .git"),
            bash("rm -rf sub/.git/hooks"),
            bash("rm -rf clone"),
            bash("rm -rf vendor"),
            bash("rm -rf vendor/*"),
            bash("rm -rf ../other"),
            bash("rm -rf \"$BUILD_DIR\""),
            bash("rm -rf \"$(pwd)\""),
            bash("rm -rf target /"),
            bash("rm -rf ~/x"),
            bash("rm -rf {target,/}"),
            bash("cd \"$X\" && rm -rf target"),
            bash("sudo rm -rf target"),
            bash(&format!("rm -rf '{project}'")),
            bash(&format!("rm -rf '{cache}'")),
            // What the variable holds depends on what ran before.
            bash("d=target; rm -rf \"$d\""),
            bash("OUT=.; [ -d dist ] && OUT=dist; rm -rf \"$OUT\"/*"),
            bash("OUT=target; read OUT; rm -rf $OUT/*"),
            bash("find . -name x -exec rm -rf {} +"),
            bash("find -name x -exec rm -rf {} +"),
            bash("find target .. -name x -exec rm -rf {} +"),
            // `xargs` puts in what it reads, wherever a `find` in the script looks.
            bash("find backup -type f | sed 's|^backup/||' | xargs -I{} rm -f {}"),
            bash("find dist -type f | wc -l; ls | xargs -I{} rm -rf {}"),
            bash("find dist -type f | wc -l; ls | xargs -I {} rm -rf {}"),
            bash("find dist -type f | wc -l; ls | xargs -i rm -rf {}"),
            bash("find dist -exec rm -rf {} +; ls | xargs -I{} rm -rf {}"),
            bash("ls | xargs -I{} find dist -exec rm -rf {} +"),
            bash("ls | xargs -0I {} rm -rf {}"),
            bash("ls | xargs -I F rm -rf F"),
            bash("ls | xargs -J F rm -rf F"),
            bash("ls | xargs rm -rf target"),
            bash("ls | xargs sh -c 'rm -rf target'"),
            ps("$d = 'target'; Remove-Item -Recurse -Force $d"),
            ps("Remove-Item -Recurse -Force ."),
            ps("Remove-Item -Recurse -Force *"),
            ps("Remove-Item -Recurse -Force .git"),
            ps("Remove-Item -Recurse -Force target, ..\\other"),
            ps("Remove-Item -Recurse -Force target,..\\other"),
            ps("Remove-Item -Recurse -Force $env:USERPROFILE"),
            ps("Get-ChildItem | Remove-Item -Recurse -Force"),
            ps("Remove-Item -Force target; Start-Process https://example.com"),
            ps("cmd /c del /f x"),
        ] {
            assert!(asks(&rules, &cwd, shell, &script), "{shell:?}: {script}");
        }
    }

    #[test]
    fn a_delete_asks_when_its_scan_does_not_cover_every_target() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(cwd.join("build/.vscode")).unwrap();
        let rules = sandbox_mode();
        for script in [
            "rm -rf build",
            "rm -rf target; rm ../other",
            "mv replacement target && rm -rf target/*",
            "env -C .. rm -rf old",
            "find ../other -delete",
            r"find target -execdir rm -rf old \;",
        ] {
            assert!(asks(&rules, &cwd, Shell::Bash, script), "{script}");
        }
    }

    #[test]
    fn sandboxed_plain_cleanup_after_a_build_does_not_ask() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();
        let rules = sandbox_mode();
        for command in ["cargo build && rm output", "file=output; rm \"$file\""] {
            assert!(!asks(&rules, dir.path(), Shell::Bash, command), "{command}");
        }
        assert!(asks(&rules, dir.path(), Shell::Bash, "cargo build && rm -f ../outside"));
    }

    #[test]
    fn unresolved_rm_options_do_not_get_the_plain_cleanup_exemption() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();
        let rules = sandbox_mode();
        for command in [
            "[ -d x ] && F=-rf; rm $F dist",
            "rm ${FLAGS} dist",
            "cargo build && rm output -$FLAGS",
            "rm $FLAGS -- dist",
            "[ -d x ] && F=-rf; rm \"$F\" dist",
            "[ -d x ] && F='-rf'; rm \"$F\" dist",
            "true; rm -\"$F\" dist",
            "true; rm \"${F:--rf}\" dist",
            "true; rm `echo -rf` dist",
            "true; rm \"$(echo -rf)\" dist",
            "args=(-rf dist); rm \"${args[@]}\"",
            "set -- -rf dist; rm \"$@\"",
            "for o in -rf; do rm \"$o\" dist; done",
            "[ -d x ] && F=$'-rf'; rm \"$F\" dist",
            "F=\"${F:--rf}\"; rm \"$F\" dist",
            ": \"${F:=-rf}\"; rm \"$F\" dist",
        ] {
            assert!(asks(&rules, dir.path(), Shell::Bash, command), "{command}");
        }
        for command in [
            "F=-i; rm $F dist",
            "file=output; rm $file",
            "rm -- $file",
            "rm '$file'",
            "rm \"$file\"",
            "git log --format='- %s'; rm \"$file\"",
            "for f in a b; do rm \"$f\"; done",
            "for f in $(find . -name '*.tmp'); do rm \"$f\"; done",
            "for f in `ls -a`; do rm \"$f\"; done",
            "true; rm \"$(pwd)/output\"",
            "cargo build && rm output",
        ] {
            assert!(!asks(&rules, dir.path(), Shell::Bash, command), "{command}");
        }
    }

    #[test]
    fn package_and_build_operations_are_not_direct_file_removals() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();
        for script in [
            "make clean",
            "cargo clean",
            "mvn clean install",
            "npm uninstall example",
            "pip uninstall example",
            "rmdir build",
        ] {
            assert!(!asks(&sandbox_mode(), dir.path(), Shell::Bash, script), "{script}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_plain_absolute_removal_can_use_the_sandbox_temp_folder() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let temporary = dir.path().join("result.txt");
        std::fs::write(&temporary, "test").unwrap();
        let path = temporary.display();
        assert!(!asks(&sandbox_mode(), work.path(), Shell::Bash, &format!("rm '{path}'")));
        assert!(asks(&sandbox_mode(), work.path(), Shell::Bash, &format!("rm -f '{path}'")));
        for flags in ["--", "-i", "-i --"] {
            assert!(!asks(&sandbox_mode(), work.path(), Shell::Bash, &format!("rm {flags} '{path}'")));
        }
        for flags in ["--force", "-if", "-rf", "-- -i"] {
            assert!(asks(&sandbox_mode(), work.path(), Shell::Bash, &format!("rm {flags} '{path}'")));
        }
    }

    #[test]
    fn direct_removals_ask_when_the_targets_are_unknown_or_outside() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();
        for (shell, script) in [
            (Shell::Bash, "unlink ../other"),
            (Shell::Bash, "shred ../other"),
            (Shell::Bash, "trash ../other"),
            (Shell::Bash, "rmdir ../other"),
            (Shell::Bash, "rmdir -p build/sub"),
            (Shell::PowerShell, "Remove-Item -WhatIf ../other"),
            (Shell::PowerShell, "Remove-Item -Filter *.txt ../other"),
        ] {
            let rules = sandbox_mode();
            assert!(asks(&rules, dir.path(), shell, script), "{script}");
            assert!(rules.would_save(dir.path(), shell, "Bash", &json!({"command":script})).is_empty());
        }
        assert!(!asks(&sandbox_mode(), dir.path(), Shell::Bash, "rmdir -- build"));
    }

    #[test]
    fn an_unbounded_delete_cannot_offer_always() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();
        let rules = sandbox_mode();
        let input = json!({"command":"rm ../other"});
        assert!(!rules.allows(dir.path(), Shell::Bash, "Bash", &input));
        assert!(rules.would_save(dir.path(), Shell::Bash, "Bash", &input).is_empty());
    }

    #[test]
    fn plain_removals_outside_the_project_ask_even_with_a_broad_grant() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("project");
        std::fs::create_dir(&cwd).unwrap();
        for rules in
            [sandbox_mode(), Rules { shell: true, ..sandbox_mode() }, Rules { all_tools: true, ..sandbox_mode() }]
        {
            assert!(asks(&rules, &cwd, Shell::Bash, "rm ../other"));
            assert!(asks(&rules, &cwd, Shell::PowerShell, "Remove-Item ../other"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_cannot_change_which_tree_a_delete_approves() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("project");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(cwd.join("target")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, cwd.join("target/link")).unwrap();
        std::os::unix::fs::symlink(cwd.join("target"), dir.path().join("inward")).unwrap();
        let rules = sandbox_mode();
        for script in [
            "rm -rf target/*/old",
            "rm -rf ../inward",
            &format!("ln -s ../outside dest && rm -rf '{}/dest/old'", cwd.display()),
        ] {
            assert!(asks(&rules, &cwd, Shell::Bash, script), "{script}");
        }
        let rules = Rules { auto_writable: vec![cwd.join("target/link")], ..rules };
        assert!(asks(&rules, &cwd, Shell::Bash, "rm -rf ../outside/old"));
    }

    #[test]
    fn after_a_change_of_folder_a_delete_runs_unasked_only_where_it_surely_lands() {
        let _sb = SandboxOverride::availability(Availability::Ready);
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(cwd.join("build/deep")).unwrap();
        std::fs::create_dir_all(cwd.join("other")).unwrap();
        let rules = sandbox_mode();
        let absolute = cwd.join("other").display().to_string();
        for (shell, delete) in [(Shell::Bash, "rm -rf"), (Shell::PowerShell, "Remove-Item -Recurse -Force")] {
            // Where it runs does not matter for a whole path.
            let script = format!("cd missing; {delete} '{absolute}'");
            assert!(!asks(&rules, &cwd, shell, &script), "{shell:?}: {script}");
            for script in [
                format!("cd build && {delete} *"),
                format!("cd build && cd deep && {delete} x"),
                format!("cd build && {delete} ../other && echo done"),
            ] {
                // The PowerShell parser does not know `&&`, so there it asks.
                assert_eq!(asks(&rules, &cwd, shell, &script), shell == Shell::PowerShell, "{shell:?}: {script}");
            }
            for script in [
                format!("cd missing && {delete} *"),
                format!("cd missing; {delete} *"),
                format!("cd build; {delete} *"),
                format!("cd build || {delete} *"),
                format!("cd build & {delete} *"),
                format!("cd build\n{delete} *"),
                format!("cd build && echo x; {delete} *"),
                format!("cd build && echo x || {delete} *"),
                format!("cd build | {delete} *"),
                format!("(cd build) && {delete} *"),
                format!("cd build && cd missing && {delete} *"),
                format!("mkdir new && cd new && {delete} *"),
                format!("pushd build && popd && {delete} deep"),
                format!("cd - && {delete} deep"),
            ] {
                assert!(asks(&rules, &cwd, shell, &script), "{shell:?}: {script}");
            }
        }
        for (shell, script) in [
            (Shell::Bash, "bash -c 'cd build; rm -rf *'"),
            (Shell::Bash, "bash -c 'cd build && rm -rf *'"),
            (Shell::Bash, "if cd build; then echo; fi; rm -rf *"),
            (Shell::Bash, "source env.sh && rm -rf build"),
            (Shell::Bash, ". ./env.sh; rm -rf build"),
            (Shell::Bash, "ln -s . link && rm -rf link/*"),
            (Shell::Bash, "command cd missing; rm -rf build/*"),
            (Shell::PowerShell, ". .\\env.ps1; Remove-Item -Recurse -Force build"),
            (Shell::PowerShell, "Set-Location build; Remove-Item -Recurse -Force *"),
            (Shell::PowerShell, "New-Item -ItemType Junction link -Target .; Remove-Item -Recurse -Force link\\*"),
        ] {
            assert!(asks(&rules, &cwd, shell, script), "{shell:?}: {script}");
        }
    }

    #[test]
    fn web_tools_run_with_the_network_on_and_mcp_tools_ask() {
        let dir = tempfile::tempdir().unwrap();
        let mut rules = sandbox_mode();
        let allows = |r: &Rules, name: &str| {
            r.allows(dir.path(), Shell::here(), name, &json!({"url": "https://example.com", "query": "x"}))
        };
        assert!(!allows(&rules, "WebFetch") && !allows(&rules, "WebSearch"));
        rules.auto_network = true;
        assert!(allows(&rules, "WebFetch") && allows(&rules, "WebSearch"));
        assert!(!allows(&rules, "mcp__server__tool"));
        // Not for another mode with the switch left on, nor for the headless binary's auto mode.
        assert!(!allows(&Rules { auto: false, sandbox_mode: false, ..rules.clone() }, "WebFetch"));
        assert!(!allows(&Rules { sandbox_mode: false, ..rules }, "WebSearch"));
    }
}
