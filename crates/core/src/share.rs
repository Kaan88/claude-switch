//! What a further account shares with the first: links in its CLI folder, and the MCP server list.
//!
//! A program can break a hard link by saving a new file under the old name. Existing copies
//! and directories are never replaced, even when they appear identical.

use crate::util::{io_refusal, publish_new_private};
use crate::{Account, Refusal, Roots};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The names shared by link, in order: `projects`, `skills`, `agents`, `plugins`, `mcp-servers`,
/// `rules` (folders), `CLAUDE.md`, `keybindings.json` (files). `settings.json` is not among them: Claude
/// Code saves it as a new file, which breaks a hard link, so it is copied instead
/// ([`crate::settings_sync`]).
pub const SHARED: [&str; 8] =
    ["projects", "skills", "agents", "plugins", "mcp-servers", "rules", "CLAUDE.md", "keybindings.json"];

/// The instructions among them. Since Claude Code 2.1.347 an account with a folder of its own reads
/// the first account's only through these, so a broken link leaves its sessions without them.
pub const INSTRUCTIONS: [&str; 2] = ["rules", "CLAUDE.md"];

/// How one shared name stands in an account's CLI folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    /// It is a link to (or, for a file, the same file as) the first account's.
    Linked,
    /// The first account has no such folder or file, so there is nothing to share.
    NoSource,
    /// Nothing is there yet; [`apply`] will make the link.
    Missing,
    /// Something of the account's own is there. It is left for the owner to resolve.
    Conflict,
}

/// One row of [`status`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareState {
    /// One of [`SHARED`].
    pub name: &'static str,
    /// How it stands.
    pub state: LinkState,
}

/// Whether two paths name the same file on disk (a hard link counts).
#[cfg(windows)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    fn identity(path: &Path) -> Option<(u32, u32, u32)> {
        let file = std::fs::File::open(path).ok()?;
        // SAFETY: the struct is plain data, so all zeroes is a valid value to be overwritten.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle belongs to `file`, which is open for the whole call, and `info` is a
        // live struct of the type the call writes.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0;
        ok.then_some((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
    }
    matches!((identity(a), identity(b)), (Some(x), Some(y)) if x == y)
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

#[cfg(not(any(windows, unix)))]
fn same_file(a: &Path, b: &Path) -> bool {
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

/// Whether `dir` is a real folder (not a link) with nothing in it.
fn is_empty_real_dir(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_dir())
        && std::fs::read_dir(dir).is_ok_and(|mut rd| rd.next().is_none())
}

fn state_of(source: &Path, target: &Path) -> LinkState {
    let Ok(src) = std::fs::metadata(source) else { return LinkState::NoSource };
    let Ok(dst) = std::fs::symlink_metadata(target) else { return LinkState::Missing };
    if src.is_dir() {
        let same = matches!(
            (std::fs::canonicalize(source), std::fs::canonicalize(target)),
            (Ok(a), Ok(b)) if a == b
        );
        if same {
            LinkState::Linked
        } else if is_empty_real_dir(target) {
            // Claude makes empty folders on first use; an empty one holds nothing of the owner's.
            LinkState::Missing
        } else {
            LinkState::Conflict
        }
    } else if !dst.file_type().is_dir() && same_file(source, target) {
        // The same file: a hard link, or a file link that leads to it.
        LinkState::Linked
    } else {
        // A different file, a folder with content, or a link elsewhere: the owner's, left alone.
        LinkState::Conflict
    }
}

/// The account's own `CLAUDE.md` brings in the first account's with the line Claude Code documents
/// for it, which does what the link does.
fn imports_instructions(target: &Path) -> bool {
    use std::io::Read;
    const MAX: u64 = 1024 * 1024;
    if !std::fs::symlink_metadata(target).is_ok_and(|m| m.is_file() && !crate::util::reparse(&m) && m.len() <= MAX) {
        return false;
    }
    let Ok(file) = std::fs::File::open(target) else { return false };
    let mut text = String::new();
    file.take(MAX + 1).read_to_string(&mut text).is_ok_and(|n| n <= MAX as usize)
        && text.lines().any(|line| line.trim() == "@~/.claude/CLAUDE.md")
}

/// The actual links. Provisioning never needs to read the text of an account's instructions.
fn links(roots: &Roots, account: &Account) -> Vec<ShareState> {
    let primary = roots.primary_cli_dir();
    SHARED
        .iter()
        .map(|&name| ShareState {
            name,
            state: if account.primary {
                LinkState::Linked
            } else {
                state_of(&primary.join(name), &account.cli_dir.join(name))
            },
        })
        .collect()
}

/// The Accounts dialog also recognizes Claude Code's documented import. Read on a worker.
pub fn status(roots: &Roots, account: &Account) -> Vec<ShareState> {
    let mut rows = links(roots, account);
    if let Some(row) = rows.iter_mut().find(|row| row.name == "CLAUDE.md" && row.state == LinkState::Conflict)
        && imports_instructions(&account.cli_dir.join(row.name))
    {
        row.state = LinkState::Linked;
    }
    rows
}

/// Where Claude Code as `account` should keep its memory: the first account's CLI folder as it is
/// on disk, when the account's `projects` is a link to the `projects` folder in it. `None` for
/// the first account and for an account whose `projects` is its own or leads elsewhere.
///
/// Claude Code keeps a project's memory in `projects/<project>/memory` of its config folder.
/// Through the link that is a file outside the working folders, under a `.claude` folder, so it
/// asks before every write. Told this folder instead ([`crate::launch`] sets it for a session),
/// it names the same files without the link and writes them as the first account does.
pub fn memory_root(roots: &Roots, account: &Account) -> Option<PathBuf> {
    if account.primary {
        return None;
    }
    linked_memory_root(&roots.primary_cli_dir(), &account.cli_dir)
}

/// [`memory_root`] for the CLI folder `cli_dir` beside the first account's (`primary`).
pub fn linked_memory_root(primary: &Path, cli_dir: &Path) -> Option<PathBuf> {
    let link = cli_dir.join("projects");
    let metadata = std::fs::symlink_metadata(&link).ok()?;
    if !(metadata.file_type().is_symlink() || crate::util::reparse(&metadata)) {
        return None;
    }
    // Claude Code adds `projects` to the folder it is given and compares paths as text, so the
    // real folder must be exactly that: no link on the way, nothing spelled another way.
    let root = std::fs::canonicalize(primary).ok()?;
    if !link.is_dir() || std::fs::canonicalize(&link).ok()? != root.join("projects") {
        return None;
    }
    plain_path(&root)
}

/// A canonical path as programs spell it, without Windows' long-path prefix. `None` for a path
/// that is not on a drive letter (a network share), which Claude Code does not take as a memory
/// folder, and for one that is not Unicode.
fn plain_path(path: &Path) -> Option<PathBuf> {
    use std::path::{Component, Prefix};
    path.to_str()?;
    let mut parts = path.components();
    let mut out = match parts.next()? {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::VerbatimDisk(drive) | Prefix::Disk(drive) => PathBuf::from(format!("{}:", char::from(drive))),
            _ => return None,
        },
        root @ Component::RootDir => PathBuf::from(root.as_os_str()),
        _ => return None,
    };
    out.extend(parts);
    Some(out)
}

/// Makes a directory junction `link` pointing at `target`.
#[cfg(windows)]
#[path = "share/junction.rs"]
pub(crate) mod junction;

#[cfg(windows)]
fn make_junction(link: &Path, target: &Path) -> Result<(), Refusal> {
    junction::create(link, target).map_err(|e| io_refusal("link", link, &e))
}

#[cfg(unix)]
fn make_junction(link: &Path, target: &Path) -> Result<(), Refusal> {
    std::os::unix::fs::symlink(target, link).map_err(|e| io_refusal("link", link, &e))
}

#[cfg(not(any(windows, unix)))]
fn make_junction(link: &Path, _target: &Path) -> Result<(), Refusal> {
    Err(io_refusal("link", link, &"links are not supported here"))
}

/// Makes every `Missing` link (directory junctions for folders; hard links for files; an empty
/// real folder in the way is removed first). A folder with content or an existing copy
/// is left alone: Claude does not participate in our locks. An error making one
/// link does not stop the others; the first such error is returned after all were tried.
pub fn apply(roots: &Roots, account: &Account) -> Result<Vec<ShareState>, Refusal> {
    if account.primary {
        return Ok(links(roots, account));
    }
    let primary = roots.primary_cli_dir();
    let mut first_error = None;
    let mut note = |r: Result<(), Refusal>| {
        if let Err(e) = r
            && first_error.is_none()
        {
            first_error = Some(e);
        }
    };
    for row in links(roots, account) {
        let source = primary.join(row.name);
        let target = account.cli_dir.join(row.name);
        if row.state != LinkState::Missing {
            continue;
        }
        if let Err(e) = std::fs::create_dir_all(&account.cli_dir) {
            note(Err(io_refusal("create the folder", &account.cli_dir, &e)));
            continue;
        }
        if is_empty_real_dir(&target) {
            // `remove_dir` removes only an empty folder, so nothing of the owner's can go here.
            if let Err(e) = std::fs::remove_dir(&target) {
                note(Err(io_refusal("remove the empty folder", &target, &e)));
                continue;
            }
        }
        if source.is_dir() {
            note(make_junction(&target, &source));
        } else {
            note(std::fs::hard_link(&source, &target).map_err(|e| io_refusal("link", &target, &e)));
        }
    }
    let states = links(roots, account);
    match first_error {
        Some(e) => Err(e),
        None => Ok(states),
    }
}

/// Before a launch: makes the account's missing links and checks the session's transcript is
/// reachable. An account kept `separate` gets no links; it uses its own folders as they are.
pub(crate) fn prepare_cli(
    roots: &Roots,
    account: &Account,
    session: Option<&crate::Session>,
    separate: bool,
) -> Result<(), Refusal> {
    let projects = account.cli_dir.join("projects");
    if account.primary || separate {
        return check_transcript(&projects, account, session);
    }
    let primary = roots.primary_cli_dir().join("projects");
    std::fs::create_dir_all(&primary).map_err(|e| io_refusal("create projects", &primary, &e))?;
    let applied = apply(roots, account);
    if state_of(&primary, &projects) != LinkState::Linked {
        // An existing independent tree is never replaced. Only a transcript already in that
        // account's actual tree can be resumed or forked there.
        let reachable = session.is_some_and(|session| transcript_reachable(&projects, &session.file, &session.id));
        if !reachable {
            return Err(Refusal::Invalid(format!(
                "Could not use Main's projects directory for {}. The account's projects path was left unchanged; \
                 only existing transcripts reachable through that path can be opened with this account.",
                account.name
            )));
        }
    }
    applied?;
    check_transcript(&projects, account, session)
}

fn check_transcript(projects: &Path, account: &Account, session: Option<&crate::Session>) -> Result<(), Refusal> {
    if let Some(session) = session.filter(|session| !session.file.as_os_str().is_empty())
        && !transcript_reachable(projects, &session.file, &session.id)
    {
        return Err(Refusal::Invalid(format!(
            "{} cannot reach this transcript through its projects directory. No directories were changed to resolve it.",
            account.name
        )));
    }
    Ok(())
}

fn transcript_reachable(projects: &Path, file: &Path, id: &str) -> bool {
    let Some(folder) = file.parent().and_then(Path::file_name) else { return false };
    let expected = projects.join(folder).join(format!("{id}.jsonl"));
    matches!((std::fs::canonicalize(expected), std::fs::canonicalize(file)), (Ok(a), Ok(b)) if a == b && a.is_file())
}

/// Publish only the elected user-scope servers. A racing Claude-created file wins.
pub(crate) fn seed_mcp(path: &Path, servers: &Value) -> Result<(), Refusal> {
    publish_new_private(path, &crate::util::json_bytes(path, &serde_json::json!({"mcpServers": servers}))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::read_json;
    use crate::util::testing::{TempDir, further, put};

    fn states(rows: &[ShareState]) -> Vec<(&'static str, LinkState)> {
        rows.iter().map(|r| (r.name, r.state)).collect()
    }

    #[test]
    fn the_first_account_is_always_linked() {
        let t = TempDir::new("sh-primary");
        let roots = t.roots();
        let main = crate::config::load(&roots).accounts.remove(0);
        assert!(status(&roots, &main).iter().all(|r| r.state == LinkState::Linked));
        assert!(apply(&roots, &main).unwrap().iter().all(|r| r.state == LinkState::Linked));
        assert!(!roots.primary_cli_dir().exists(), "nothing is made for the first account");
    }

    #[test]
    fn apply_makes_junctions_and_hard_links_and_leaves_a_conflict() {
        let t = TempDir::new("sh-apply");
        let roots = t.roots();
        let p = roots.primary_cli_dir();
        put(&p.join("projects").join("C--x").join("s.jsonl"), "{}");
        std::fs::create_dir_all(p.join("skills")).unwrap();
        put(&p.join("agents").join("a.md"), "primary agent");
        put(&p.join("settings.json"), r#"{"theme":"dark"}"#);
        put(&p.join("keybindings.json"), r#"{"bindings":[]}"#);
        put(&p.join("CLAUDE.md"), "primary notes");
        let work = further(&roots, "work", "Work");
        // The account's own things: a folder with content and a different file; an empty folder.
        put(&work.cli_dir.join("agents").join("mine.md"), "my agent");
        put(&work.cli_dir.join("CLAUDE.md"), "my notes");
        std::fs::create_dir_all(work.cli_dir.join("skills")).unwrap();
        let before = status(&roots, &work);
        assert_eq!(
            states(&before),
            [
                ("projects", LinkState::Missing),
                ("skills", LinkState::Missing),
                ("agents", LinkState::Conflict),
                ("plugins", LinkState::NoSource),
                ("mcp-servers", LinkState::NoSource),
                ("rules", LinkState::NoSource),
                ("CLAUDE.md", LinkState::Conflict),
                ("keybindings.json", LinkState::Missing),
            ]
        );
        let after = apply(&roots, &work).unwrap();
        let expected: Vec<_> = states(&before)
            .into_iter()
            .map(|(n, s)| (n, if s == LinkState::Missing { LinkState::Linked } else { s }))
            .collect();
        assert_eq!(states(&after), expected);
        assert!(work.cli_dir.join("projects").join("C--x").join("s.jsonl").is_file());
        assert!(std::fs::symlink_metadata(work.cli_dir.join("projects")).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(work.cli_dir.join("agents").join("mine.md")).unwrap(), "my agent");
        assert!(!work.cli_dir.join("agents").join("a.md").exists());
        assert_eq!(std::fs::read_to_string(work.cli_dir.join("CLAUDE.md")).unwrap(), "my notes");
        // The hard link is the same file: a change through it shows in the first account's.
        std::fs::write(work.cli_dir.join("keybindings.json"), r#"{"bindings":[1]}"#).unwrap();
        assert_eq!(std::fs::read_to_string(p.join("keybindings.json")).unwrap(), r#"{"bindings":[1]}"#);
        // settings.json is copied by the settings sync, never linked.
        assert!(!work.cli_dir.join("settings.json").exists());
        // Doing it again changes nothing.
        assert_eq!(states(&apply(&roots, &work).unwrap()), expected);
    }

    #[test]
    fn rules_are_linked_and_a_link_that_no_longer_leads_there_is_a_conflict() {
        let t = TempDir::new("sh-rules");
        let roots = t.roots();
        let p = roots.primary_cli_dir();
        put(&p.join("rules").join("style.md"), "short words");
        put(&p.join("CLAUDE.md"), "primary notes");
        let work = further(&roots, "work", "Work");
        let instructions = || {
            let rows = status(&roots, &work);
            INSTRUCTIONS.map(|name| rows.iter().find(|row| row.name == name).unwrap().state)
        };
        apply(&roots, &work).unwrap();
        assert_eq!(instructions(), [LinkState::Linked; 2]);
        assert_eq!(std::fs::read_to_string(work.cli_dir.join("rules").join("style.md")).unwrap(), "short words");
        // Saved as a new file by a program, and a folder put in the link's place.
        std::fs::remove_file(work.cli_dir.join("CLAUDE.md")).unwrap();
        put(&work.cli_dir.join("CLAUDE.md"), "primary notes, edited");
        #[cfg(windows)]
        std::fs::remove_dir(work.cli_dir.join("rules")).unwrap();
        #[cfg(not(windows))]
        std::fs::remove_file(work.cli_dir.join("rules")).unwrap();
        put(&work.cli_dir.join("rules").join("own.md"), "own");
        assert_eq!(instructions(), [LinkState::Conflict; 2]);
        apply(&roots, &work).unwrap();
        assert_eq!(instructions(), [LinkState::Conflict; 2], "the account's own is never replaced");
        // The documented line in a CLAUDE.md of its own does what the link does.
        put(&work.cli_dir.join("CLAUDE.md"), "@~/.claude/CLAUDE.md\nand mine");
        assert_eq!(instructions(), [LinkState::Conflict, LinkState::Linked]);
        // Provisioning works on physical links. It must not open the account's notes.
        let physical = apply(&roots, &work).unwrap();
        assert_eq!(physical.iter().find(|row| row.name == "CLAUDE.md").unwrap().state, LinkState::Conflict);
        // Leave unbounded or unreadable instructions to the owner.
        put(&work.cli_dir.join("CLAUDE.md"), &format!("@~/.claude/CLAUDE.md\n{}", "x".repeat(1024 * 1024)));
        assert_eq!(instructions(), [LinkState::Conflict; 2]);
    }

    #[test]
    fn existing_settings_copies_are_never_replaced_even_when_identical() {
        let t = TempDir::new("sh-relink");
        let roots = t.roots();
        let p = roots.primary_cli_dir();
        put(&p.join("settings.json"), "{\"a\":1}");
        put(&p.join("CLAUDE.md"), "notes one");
        let big = "k".repeat(1024);
        put(&p.join("keybindings.json"), &big);
        put(&p.join("skills").join("s.md"), "skill");
        let work = further(&roots, "work", "Work");
        // Copies of the account's own: identical and diverged files, and a nonempty directory.
        put(&work.cli_dir.join("settings.json"), "{\"a\":1}");
        put(&work.cli_dir.join("CLAUDE.md"), "notes two");
        put(&work.cli_dir.join("keybindings.json"), &big);
        put(&work.cli_dir.join("skills").join("s.md"), "skill");
        let state = |rows: &[ShareState], name: &str| rows.iter().find(|r| r.name == name).unwrap().state;
        let after = apply(&roots, &work).unwrap();
        assert!(after.iter().all(|r| r.name != "settings.json"), "not a link any more");
        assert_eq!(state(&after, "CLAUDE.md"), LinkState::Conflict);
        assert_eq!(state(&after, "keybindings.json"), LinkState::Conflict);
        assert_eq!(state(&after, "skills"), LinkState::Conflict);
        assert_eq!(std::fs::read_to_string(work.cli_dir.join("CLAUDE.md")).unwrap(), "notes two");
        assert_eq!(std::fs::read_to_string(p.join("CLAUDE.md")).unwrap(), "notes one");
        std::fs::write(work.cli_dir.join("settings.json"), "{\"a\":2}").unwrap();
        assert_eq!(std::fs::read_to_string(p.join("settings.json")).unwrap(), "{\"a\":1}");
    }

    #[test]
    fn provisioning_does_not_overwrite_a_file_created_since_the_absence_check() {
        let t = TempDir::new("sh-putback");
        let target = t.0.join("settings.json");
        put(&target, "mine");
        let refused = publish_new_private(&target, b"new");
        assert!(matches!(refused, Err(Refusal::Io(_))));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "mine");
    }

    #[test]
    fn a_junction_to_somewhere_else_is_a_conflict() {
        let t = TempDir::new("sh-elsewhere");
        let roots = t.roots();
        std::fs::create_dir_all(roots.primary_cli_dir().join("skills")).unwrap();
        let elsewhere = t.0.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let work = further(&roots, "work", "Work");
        std::fs::create_dir_all(&work.cli_dir).unwrap();
        make_junction(&work.cli_dir.join("skills"), &elsewhere).unwrap();
        let row = status(&roots, &work).into_iter().find(|r| r.name == "skills").unwrap();
        assert_eq!(row.state, LinkState::Conflict);
        apply(&roots, &work).unwrap();
        assert_eq!(
            std::fs::canonicalize(work.cli_dir.join("skills")).unwrap(),
            std::fs::canonicalize(&elsewhere).unwrap()
        );
    }

    #[test]
    fn the_memory_folder_is_the_first_accounts_only_through_a_link_to_its_own_projects() {
        let t = TempDir::new("sh-memory");
        let roots = t.roots();
        let p = roots.primary_cli_dir();
        put(&p.join("projects").join("C--x").join("s.jsonl"), "{}");
        let main = crate::config::load(&roots).accounts.remove(0);
        let work = further(&roots, "work", "Work");
        assert_eq!(memory_root(&roots, &work), None, "nothing is linked yet");
        apply(&roots, &work).unwrap();
        let root = memory_root(&roots, &work).expect("linked");
        // The real folder, spelled as programs spell it: Claude Code compares paths as text.
        assert!(!root.to_string_lossy().starts_with(r"\\?\"), "{}", root.display());
        assert_eq!(std::fs::canonicalize(&root).unwrap(), std::fs::canonicalize(&p).unwrap());
        assert_eq!(plain_path(&std::fs::canonicalize(&p).unwrap()), Some(root.clone()));
        assert_eq!(memory_root(&roots, &main), None, "never the first account");

        // Projects of its own (a real folder): nothing to say.
        let home = further(&roots, "home", "Home");
        put(&home.cli_dir.join("projects").join("C--y").join("s.jsonl"), "{}");
        assert_eq!(memory_root(&roots, &home), None);

        // A link that leads somewhere else is not the first account's.
        let elsewhere = t.0.join("elsewhere").join("projects");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let other = further(&roots, "other", "Other");
        std::fs::create_dir_all(&other.cli_dir).unwrap();
        make_junction(&other.cli_dir.join("projects"), &elsewhere).unwrap();
        assert_eq!(memory_root(&roots, &other), None);

        // A symbolic link counts as a junction does: to the first account's `projects` it is
        // linked, to another folder it is not. Making one needs a right not every user has, so
        // this part is skipped where Windows refuses.
        #[cfg(windows)]
        {
            use std::os::windows::fs::symlink_dir;
            let sym = further(&roots, "sym", "Sym");
            std::fs::create_dir_all(&sym.cli_dir).unwrap();
            if symlink_dir(p.join("projects"), sym.cli_dir.join("projects")).is_ok() {
                assert_eq!(memory_root(&roots, &sym), Some(root.clone()), "a symbolic link");
                let away = further(&roots, "away", "Away");
                std::fs::create_dir_all(&away.cli_dir).unwrap();
                symlink_dir(&elsewhere, away.cli_dir.join("projects")).unwrap();
                assert_eq!(memory_root(&roots, &away), None, "a symbolic link to another folder");
            } else {
                eprintln!("symbolic links cannot be made here: that part was skipped");
            }
        }

        // The first account's whole folder moved behind a link: the real one is named.
        let moved = TempDir::new("sh-memory-moved");
        let roots = moved.roots();
        let real = moved.0.join("real").join(".claude");
        std::fs::create_dir_all(real.join("projects")).unwrap();
        std::fs::create_dir_all(&roots.home).unwrap();
        make_junction(&roots.primary_cli_dir(), &real).unwrap();
        let work = further(&roots, "work", "Work");
        apply(&roots, &work).unwrap();
        let root = memory_root(&roots, &work).expect("linked");
        assert_eq!(Some(root), plain_path(&std::fs::canonicalize(&real).unwrap()));

        // Only the first account's `projects` moved behind a link: its real parent is not the
        // first account's folder, so nothing is said and Claude Code keeps asking.
        let split = TempDir::new("sh-memory-split");
        let roots = split.roots();
        let store = split.0.join("store").join("projects");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::create_dir_all(roots.primary_cli_dir()).unwrap();
        make_junction(&roots.primary_cli_dir().join("projects"), &store).unwrap();
        let work = further(&roots, "work", "Work");
        apply(&roots, &work).unwrap();
        assert_eq!(status(&roots, &work)[0], ShareState { name: "projects", state: LinkState::Linked });
        assert_eq!(memory_root(&roots, &work), None);
    }

    #[test]
    fn a_projects_link_to_a_file_cannot_select_the_memory_root() {
        let t = TempDir::new("memory-file");
        let roots = t.roots();
        let projects = roots.primary_cli_dir().join("projects");
        put(&projects, "not a directory");
        let work = further(&roots, "work", "Work");
        std::fs::create_dir_all(&work.cli_dir).unwrap();
        #[cfg(windows)]
        if let Err(error) = std::os::windows::fs::symlink_file(&projects, work.cli_dir.join("projects")) {
            if error.raw_os_error() != Some(1314) {
                panic!("{error}");
            }
            // Without symlink privilege we can still exercise a broken directory junction.
            make_junction(&work.cli_dir.join("projects"), &projects).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&projects, work.cli_dir.join("projects")).unwrap();
        assert_eq!(memory_root(&roots, &work), None);
    }

    #[test]
    fn a_plain_path_has_a_drive_letter_and_no_long_path_prefix() {
        assert_eq!(plain_path(Path::new("relative")), None);
        #[cfg(windows)]
        {
            let plain = |text: &str| plain_path(Path::new(text)).map(|p| p.to_string_lossy().into_owned());
            assert_eq!(plain(r"\\?\C:\Users\x\.claude").as_deref(), Some(r"C:\Users\x\.claude"));
            assert_eq!(plain(r"C:\Users\x\.claude").as_deref(), Some(r"C:\Users\x\.claude"));
            assert_eq!(plain(r"\\?\UNC\server\share\.claude"), None, "a network share");
            assert_eq!(plain(r"\\server\share\.claude"), None);
        }
    }

    #[test]
    fn seeding_publishes_only_the_elected_servers_and_never_replaces_an_existing_file() {
        let t = TempDir::new("sh-mcp");
        let path = t.0.join("cli/.claude.json");
        let servers = serde_json::json!({"a":{"command":"run-a"}});
        seed_mcp(&path, &servers).unwrap();
        assert_eq!(read_json(&path).unwrap(), serde_json::json!({"mcpServers":servers}));
        for own in [r#"{"oauthAccount":{},"projects":{}}"#, "[]", "{ broken"] {
            put(&path, own);
            assert!(seed_mcp(&path, &servers).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), own);
        }
    }
}
