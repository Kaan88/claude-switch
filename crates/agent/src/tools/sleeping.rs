//! Waiting without sleeping. A command that only sleeps, or looks at something again and again,
//! holds the model up to its last second, also when what it waits for ended long before. Where
//! there is a better way to wait, such a command is refused and the model is told of it: the main
//! chat hears of the end of background work, a subagent waits with `BashOutput`.
//!
//! What cannot be read (a script that does not parse) runs as before, and a duration that is not
//! written out counts as nothing: only a loop with a long time limit is refused then.

use crate::command_safety::{Shell, analyze};

/// The longest a command may sleep in the foreground, all its sleeps together.
const LONGEST: f64 = 30.0;
/// The longest time limit a command with a loop that sleeps may ask for.
const LOOP_LIMIT_MS: u64 = super::bash::DEFAULT_TIMEOUT_MS;

/// Why `command` is not run in the foreground, and what to do instead. `child`: a subagent's.
pub(super) fn refusal(shell: Shell, command: &str, timeout_ms: Option<u64>, child: bool) -> Option<String> {
    if !command.to_ascii_lowercase().contains("sleep") {
        return None;
    }
    let script = analyze(shell, command);
    let sleeps: Vec<(usize, f64)> =
        script.commands.iter().enumerate().filter_map(|(i, c)| Some((i, seconds(shell, &c.words)?))).collect();
    let why = if sleeps.iter().map(|(_, s)| s).sum::<f64>() > LONGEST {
        "it sleeps for more than 30 seconds"
    } else if timeout_ms.is_some_and(|ms| ms > LOOP_LIMIT_MS) && sleeps.iter().any(|(i, _)| script.looped.contains(i)) {
        "it has a loop that sleeps and a time limit of more than 2 minutes,"
    } else {
        return None;
    };
    let instead = if child {
        "To wait for a background command, call BashOutput with its bash_id and wait_seconds: it answers as soon as \
         the command ends. To wait for anything else, start this command with run_in_background and wait for it the \
         same way. Do not end your turn while a command whose result you need still runs: you are not told of its end."
    } else {
        "Do not wait for a background command: go on with other work or end your turn, you are told when it ends. To \
         wait for anything else, start this command with run_in_background, and you are told when that ends."
    };
    Some(format!("Nothing of this command was run, because {why} in the foreground. {instead}"))
}

/// How long the command sleeps, if it is a sleep. What its words do not show counts as nothing.
fn seconds(shell: Shell, words: &[String]) -> Option<f64> {
    let (name, args) = words.split_first()?;
    let name = name.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    match shell {
        Shell::Bash => (name == "sleep").then(|| args.iter().filter_map(|a| unix(a)).sum()),
        Shell::PowerShell => matches!(name, "sleep" | "start-sleep").then(|| powershell(args)),
    }
}

/// `90`, `1.5m`, `infinity`.
fn unix(word: &str) -> Option<f64> {
    let (number, unit) = match word.char_indices().next_back()? {
        (at, 's') => (&word[..at], 1.0),
        (at, 'm') => (&word[..at], 60.0),
        (at, 'h') => (&word[..at], 3600.0),
        (at, 'd') => (&word[..at], 86_400.0),
        _ => (word, 1.0),
    };
    Some(number.parse::<f64>().ok()?.max(0.0) * unit)
}

/// `90`, `-Seconds 90`, `-s:90`, `-Milliseconds 500`.
fn powershell(args: &[String]) -> f64 {
    let mut unit = 1.0;
    for arg in args {
        let mut value = arg.as_str();
        if let Some(flag) = arg.strip_prefix('-') {
            let (flag, given) = flag.split_once(':').unwrap_or((flag, ""));
            let flag = flag.to_ascii_lowercase();
            unit = if flag == "ms" || (!flag.is_empty() && "milliseconds".starts_with(&flag)) { 0.001 } else { 1.0 };
            value = given;
        }
        if let Ok(number) = value.parse::<f64>() {
            return number.max(0.0) * unit;
        }
    }
    0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(shell: Shell, command: &str, timeout: Option<u64>) -> bool {
        refusal(shell, command, timeout, false).is_some()
    }

    #[test]
    fn long_sleeps_are_refused_and_short_ones_run() {
        use Shell::{Bash, PowerShell};
        for (shell, command) in [
            (PowerShell, "Start-Sleep 580; Select-String D:\\b1.txt -Pattern '^(caught|MISSED)' | % Line"),
            (PowerShell, "Start-Sleep -Seconds 590; windows-ci status"),
            (PowerShell, "start-sleep -s 31"),
            (PowerShell, "sleep -Seconds:45"),
            (PowerShell, "Start-Sleep -Milliseconds 31000"),
            (PowerShell, "Start-Sleep 20; git status; Start-Sleep 20"),
            (PowerShell, "if ($true) { Start-Sleep 400 }"),
            (Bash, "sleep 31"),
            (Bash, "sleep 5m && tail log"),
            (Bash, "/bin/sleep infinity"),
        ] {
            assert!(refused(shell, command, None), "{command}");
        }
        for (shell, command) in [
            (PowerShell, "Start-Sleep 30; git status"),
            (PowerShell, "Start-Sleep -Milliseconds 500"),
            (PowerShell, "Start-Sleep $n"),
            (PowerShell, "Write-Output 'Start-Sleep 580'"),
            (PowerShell, "Select-String log.txt -Pattern 'sleep 600'"),
            (Bash, "sleep 30"),
            (Bash, "grep 'sleep 600' run.sh"),
            (Bash, "echo sleep 600"),
        ] {
            assert!(!refused(shell, command, Some(600_000)), "{command}");
        }
    }

    #[test]
    fn a_loop_that_sleeps_may_not_ask_for_a_long_time_limit() {
        use Shell::{Bash, PowerShell};
        for (shell, command) in [
            (
                PowerShell,
                "$e=(Get-Date).AddSeconds(585); while((Get-Date) -lt $e){ Start-Sleep 15; if(Test-Path a){ break } }",
            ),
            (PowerShell, "do { Start-Sleep 10 } while (-not (Test-Path a))"),
            (PowerShell, "foreach ($i in 1..60) { Start-Sleep 5 }"),
            (Bash, "while ! test -f a; do sleep 5; done"),
            (Bash, "until test -f a; do sleep 5; done"),
            (Bash, "for i in 1 2 3; do sleep 5; done"),
        ] {
            assert!(refused(shell, command, Some(600_000)), "{command}");
            assert!(!refused(shell, command, Some(120_000)), "{command}");
            assert!(!refused(shell, command, None), "{command}");
        }
        // The sleep is not the loop's.
        assert!(!refused(PowerShell, "foreach ($f in 1..3) { git status }; Start-Sleep 5", Some(600_000)));
        assert!(!refused(Bash, "for f in a b; do cat $f; done; sleep 5", Some(600_000)));
    }

    #[test]
    fn each_is_told_the_way_it_has() {
        let main = refusal(Shell::here(), "sleep 60", None, false).unwrap();
        assert!(main.contains("you are told when it ends") && !main.contains("wait_seconds"), "{main}");
        let child = refusal(Shell::here(), "sleep 60", None, true).unwrap();
        assert!(child.contains("wait_seconds") && child.contains("you are not told"), "{child}");
    }
}
