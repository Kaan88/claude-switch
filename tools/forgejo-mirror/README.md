# A Forgejo mirror of the update files

Claude Switch reads `claude-switch-update.txt` and `claude-code-ok.txt` from one base address.
The app update points to the executable on its tagged GitHub release. Hub reads `hub.txt`
from the same address. By default that is GitHub's
newest release: `https://github.com/Kaan88/claude-switch/releases/latest/download/`. A mirror on
your own Forgejo answers from the local network at once, so the lookup at Switch's start rarely
waits, and needs no token on GitHub and no opening of Forgejo to the internet.

`mirror.yml` is a Forgejo Actions workflow for a small repository of its own. Every 15 minutes, and
when started by hand, it downloads and checks all three files from GitHub, and commits only
what changed, each checked as Switch reads it. The Switch manifest can be up to 8 KiB and is
taken exactly when Switch would read it: as the toolkit's reader takes it (UTF-8, an optional
`notes:` line, comments, each platform whole, an engine or further files of format 2 with both
keys, keys of platforms it does not know), naming Switch's executable at its tagged GitHub URL,
with a size. Both are tested against the same cases (`tools/fixtures/claude-switch-update-vectors.txt`).
The other files can be up to 16 KiB. Downloads follow redirects over https only, and the checkout
action is pinned by its commit.
A file
that cannot be downloaded or does not read is left as it was, with a warning, so Switch keeps
reading the last good copy. Away from home the mirror cannot be reached; Switch then opens the tabs
on the installed Claude Code and says why, as with any failed lookup.

This repository is not on Forgejo: nothing here runs there. Set it up once:

1. On Forgejo (for example `https://git.kweb.ovh/`), create a repository, for example
   `claude-switch-updates`, **public** (Switch reads the files without credentials), with a first
   commit on `main` (a README is enough).
2. In the repository's settings, turn on Actions (Settings › Units › Actions) if it is off, and
   make sure a runner can take its jobs. `runs-on:` in the file must match a label of that runner:
   it says `ubuntu-latest`, the owner's runner's label; change it if yours has another.
3. Add this file to the repository as `.forgejo/workflows/mirror.yml` and push.
4. Run it once by hand (Actions › Mirror the update files › Run workflow) and check that
   `hub.txt` appears in the repository. `claude-switch-update.txt` appears once a release publishes
   it. `claude-code-ok.txt` appears once the compatibility check
   has passed a version and published the file on GitHub; until then the run says it could not be
   downloaded, and Switch, pointed at the mirror, says so at its start.
5. In Claude Switch: Settings › Claude Code › Updates › Address, enter the repository's raw branch
   address and press Save:

       https://git.kweb.ovh/<owner>/claude-switch-updates/raw/branch/main/

   (with your user or organisation for `<owner>`; the trailing slash may be left or dropped).
   Switch reads both update files from that address at its next start. **Check for updates**
   uses the saved address right away.

The owner's mirror (set up 2026-12-02, first run passed and mirrored `hub.txt`) is
`kaan/claude-switch-updates` on `git.kweb.ovh`, on the runner label `ubuntu-latest`; its address
for Switch is:

    https://git.kweb.ovh/kaan/claude-switch-updates/raw/branch/main/

## Withdrawing a version

Nothing to do here. A version is withdrawn in the claude-switch repository, by adding it to
`tools/claude-code-withdrawn.txt` and pushing to main (claude-switch's docs/DESIGN.md,
"Withdrawing a version"); GitHub then publishes `claude-code-ok.txt` again with it as a
`withdrawn:` line, and the mirror takes the new file at its next run, within 15 minutes.

## The token

The commit is pushed with the workflow's automatic token (`secrets.GITHUB_TOKEN`, the same as
`forgejo.token`). It needs **write access to this repository's code**: Forgejo gives the automatic
token that for workflows of the repository itself (not for pull requests from forks), and a push
made with it starts no other workflow.

### If the push is refused

If your Forgejo gives the automatic token read access only, the run ends with the push refused.
Then create an access token for the mirror (your user settings › Applications › Generate new
token) with the scope **write:repository** only, and add it to the mirror repository as the secret
`MIRROR_TOKEN` (Settings › Actions › Secrets). The workflow uses it when it is set.

## What it sends

The workflow fetches the three public release files without credentials. Commits are made as
"Update mirror <update-mirror@localhost>".
