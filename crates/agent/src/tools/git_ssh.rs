//! Preserve Git's SSH transport while disabling prompts in recognized OpenSSH invocations.

fn inherited(key: &str, removed: &[String]) -> Option<std::ffi::OsString> {
    let removed = removed.iter().any(|s| if cfg!(windows) { s.eq_ignore_ascii_case(key) } else { s == key });
    if removed { None } else { std::env::var_os(key) }
}

pub(super) fn batch_command(removed: &[String]) -> Option<String> {
    let variant = inherited("GIT_SSH_VARIANT", removed);
    if variant.is_some_and(|v| v != "ssh" && v != "auto") {
        return None;
    }
    // An injected GIT_SSH_COMMAND would override core.sshCommand, including in a
    // different repository selected by a command's git -C or cd.
    let command = inherited("GIT_SSH_COMMAND", removed)?;
    add_batch_mode(command.to_str()?)
}

fn add_batch_mode(command: &str) -> Option<String> {
    // A compound shell command could have options intended for a wrapper or a different
    // executable. Leave those transports to Git with the normal prompt controls.
    if command.contains(['|', '&', ';', '<', '>', '$', char::from(96), '\n', '\r']) {
        return None;
    }
    let text = command.trim_start();
    let first = if let Some(quote) = text.chars().next().filter(|c| matches!(c, '\'' | '"')) {
        let end = text[1..].find(quote)? + 2;
        if !text[end..].is_empty() && !text[end..].starts_with(char::is_whitespace) {
            return None;
        }
        &text[..end]
    } else {
        text.split_whitespace().next()?
    };
    let program = shlex::split(first)?.pop()?;
    let program = program.rsplit(['/', '\\']).next()?;
    if program != "ssh"
        && !(cfg!(windows) && (program.eq_ignore_ascii_case("ssh") || program.eq_ignore_ascii_case("ssh.exe")))
    {
        return None;
    }
    // OpenSSH uses the first value for BatchMode. Insert before the user's options, which
    // otherwise keep their original spelling, quoting and order.
    let end = command.len() - text.len() + first.len();
    Some(format!("{} -o BatchMode=yes{}", &command[..end], &command[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_mode_keeps_openssh_options_and_leaves_custom_commands_untouched() {
        assert_eq!(
            add_batch_mode("ssh -F 'company ssh.conf' -i key"),
            Some("ssh -o BatchMode=yes -F 'company ssh.conf' -i key".into())
        );
        assert_eq!(
            add_batch_mode("'/opt/company dir/ssh' -o BatchMode=no"),
            Some("'/opt/company dir/ssh' -o BatchMode=yes -o BatchMode=no".into())
        );
        assert_eq!(add_batch_mode("ssh-wrapper -F fixture.conf"), None);
        assert_eq!(add_batch_mode("ssh 'host' && another-command"), None);
    }
}
