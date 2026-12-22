# Security

Claude Switch reads Claude Code's local session files and starts the Claude Code CLI and the Claude desktop
app as the account you choose. It keeps separate sign-ins apart. Its native agent tabs run commands and
change files on the computer, and keep API keys and a ChatGPT sign-in in Credential Manager on Windows, in
the Keychain on macOS, and on Linux in a file only you can read, not encrypted.

These are security faults: accounts mixed up, one account's login passed to another, a key or sign-in
sent anywhere but its own service or written to a log or a session file, a native tab doing without asking what its
permission mode says it asks for, and anything sent off the computer that the README's
[Privacy](README.md#privacy) section does not name.

By design, a native tab in Open mode, the default, runs commands without asking and without a sandbox.

## Reporting

Please report it privately: on the repository's **Security** tab choose **Report a vulnerability**. Do not
open a public issue for it.

Say what you did, what happened, and the version. You will get an answer within a week.

## Supported versions

Only the latest release gets fixes.
