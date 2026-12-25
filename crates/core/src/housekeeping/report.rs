//! Grouping, sorting, safety hints and summary for Housekeeping ([`Found`]).
//!
//! Pure functions over a scan result and orphaned marks: no filesystem or Git access.

use std::path::{Path, PathBuf};

use crate::compact::{HandoverMarker, HandoverNote};

use super::remove::Removal;
use super::{Build, Drive, Found, Loose, ONLY_BRANCHES, SQUASHED, Worktree, not_merged, shown_path, size_text};

/// Groups below this total size start collapsed by default (unless every non-empty group is small,
/// in which case the largest non-empty group starts expanded).
pub const SMALL_GROUP_BYTES: u64 = 10 * 1024 * 1024;

/// The category of a housekeeping group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GroupKind {
    BuildFolders,
    Worktrees,
    FormerWorktrees,
    HandoverNotes,
    SessionMarks,
}

impl GroupKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::BuildFolders => "Build folders",
            Self::Worktrees => "Git worktrees",
            Self::FormerWorktrees => "Folders that once were worktrees",
            Self::HandoverNotes => "Handover notes",
            Self::SessionMarks => "Orphaned session marks",
        }
    }

    pub fn empty_note(self) -> &'static str {
        match self {
            Self::BuildFolders => "None found",
            Self::Worktrees => "None besides the session folders' repositories",
            Self::FormerWorktrees => "None",
            Self::HandoverNotes => "No saved notes",
            Self::SessionMarks => "None",
        }
    }

    /// What the group is, and what removing one of its rows means.
    pub fn about(self) -> &'static str {
        match self {
            Self::BuildFolders => "Cargo makes its output again with the next build",
            Self::Worktrees => "On Windows, only idle, clean worktrees with merged and pushed commits can go",
            Self::FormerWorktrees => "Git no longer knows them; removable when nothing but its marker is left",
            Self::HandoverNotes => "Removable a day after they were saved, unless they wait to be opened",
            Self::SessionMarks => "Names and pins of sessions that are gone; Switch clears them after 90 days",
        }
    }

    fn unit(self, count: usize) -> &'static str {
        match (self, count) {
            (Self::BuildFolders, 1) => "folder",
            (Self::BuildFolders, _) => "folders",
            (Self::Worktrees, 1) => "worktree",
            (Self::Worktrees, _) => "worktrees",
            (Self::FormerWorktrees, 1) => "folder",
            (Self::FormerWorktrees, _) => "folders",
            (Self::HandoverNotes, 1) => "note",
            (Self::HandoverNotes, _) => "notes",
            (Self::SessionMarks, 1) => "mark",
            (Self::SessionMarks, _) => "marks",
        }
    }

    fn tie_order(self) -> u8 {
        match self {
            Self::BuildFolders => 0,
            Self::Worktrees => 1,
            Self::FormerWorktrees => 2,
            Self::HandoverNotes => 3,
            Self::SessionMarks => 4,
        }
    }
}

/// What the scan knows about whether an item looks safe to remove by hand.
/// Ordered most-likely-safe first so size ties place safer items first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Safety {
    /// Scan facts point toward safe manual cleanup (for example a merged, pushed worktree after
    /// checking `git status`, a missing worktree registration, or an empty former worktree).
    LikelySafe,
    /// The scan does not know enough to judge safety (or the row is informational).
    Unknown,
    /// The scan found a reason to be cautious (in use, unmerged, unpushed, locked, unopened note,
    /// or unverified files in a former worktree).
    Keep,
}

/// Non-destructive action for a listed item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemAction {
    /// Copy a read-only inspection command (for example `git -C <path> status`).
    CopyCommand(String),
    /// Copy the item's path on disk.
    CopyPath(PathBuf),
    /// Informational only; no copy action.
    Info,
}

/// An orphaned `marks.json` entry supplied by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrphanMark {
    pub id: String,
    pub name: Option<String>,
}

/// One row inside a [`Group`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportItem {
    pub title: String,
    /// One short plain line saying what it is and, when the scan knows, whether it looks safe to
    /// remove by hand (with the scan's reasons).
    pub summary: String,
    /// Optional secondary line (for example the full path when `title` is a short name).
    pub path_note: Option<String>,
    pub size: u64,
    pub safety: Safety,
    pub action: ItemAction,
    /// Existing folder on disk that "Open folder" can open, if any.
    pub open_folder: Option<PathBuf>,
    /// What the Recycle Bin can take, or the sentence that says why this row is only reported.
    pub removal: Result<Removal, String>,
}

/// One collapsible section of the Housekeeping report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub kind: GroupKind,
    pub title: &'static str,
    pub items: Vec<ReportItem>,
    pub total_size: u64,
    pub count: usize,
    /// Extra group-level detail (drive free space, or marks status).
    pub detail: Option<String>,
    /// Optional guidance shown when the group is expanded and empty.
    pub empty_hint: Option<&'static str>,
    /// Whether this group starts expanded by default.
    pub default_expanded: bool,
}

impl Group {
    /// Text shown beside/below the group title in its collapsible header.
    pub fn header_detail(&self) -> String {
        let mut base = if self.count == 0 {
            self.kind.empty_note().to_owned()
        } else if self.total_size > 0 {
            format!("{} {}  ·  {}", self.count, self.kind.unit(self.count), size_text(self.total_size))
        } else {
            format!("{} {}", self.count, self.kind.unit(self.count))
        };
        if let Some(extra) = self.detail.as_deref().filter(|s| !s.is_empty()) {
            base.push_str("  ·  ");
            base.push_str(extra);
        }
        base
    }
}

/// Grouped, sorted, and summarized view of a Housekeeping scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub total_size: u64,
    pub summary: String,
    pub groups: Vec<Group>,
    pub problems: Vec<String>,
}

impl Report {
    /// Takes out a row that was removed, with any row inside it, and what they added to the totals.
    pub fn removed(&mut self, removal: &Removal) {
        for group in &mut self.groups {
            group.items.retain(|item| !item.removal.as_ref().is_ok_and(|own| own.path().starts_with(removal.path())));
            group.count = group.items.len();
            group.total_size = group.items.iter().map(|item| item.size).sum();
        }
        self.total_size = self.groups.iter().map(|group| group.total_size).sum();
        self.summary = format_summary(self.total_size, &self.groups);
    }

    /// The number of things of one kind, in words that tell the kinds apart ("3 worktrees").
    pub fn counted(kind: GroupKind, count: usize) -> String {
        let which = match kind {
            GroupKind::BuildFolders => "build ",
            GroupKind::FormerWorktrees => "former worktree ",
            _ => "",
        };
        format!("{count} {which}{}", kind.unit(count))
    }
}

/// Builds a grouped, sorted, and summarized [`Report`] from a [`Found`] scan and orphaned marks.
pub fn report(found: &Found, marks: &[OrphanMark], marks_total: usize) -> Report {
    let mut groups = vec![
        build_group(found),
        worktree_group(found),
        former_worktree_group(found),
        handover_group(found),
        marks_group(found, marks, marks_total),
    ];

    for group in &mut groups {
        group.items.sort_by(|a, b| {
            b.size.cmp(&a.size).then_with(|| a.safety.cmp(&b.safety)).then_with(|| a.title.cmp(&b.title))
        });
    }

    groups.sort_by(|a, b| {
        b.total_size
            .cmp(&a.total_size)
            .then_with(|| (!a.items.is_empty()).cmp(&!b.items.is_empty()).reverse())
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| a.kind.tie_order().cmp(&b.kind.tie_order()))
    });

    // Collapse empty and small groups by default. If every non-empty group is small, expand the
    // largest non-empty group so the page does not open completely folded.
    let mut any_expanded = false;
    for group in &mut groups {
        group.default_expanded = !group.items.is_empty() && group.total_size >= SMALL_GROUP_BYTES;
        any_expanded |= group.default_expanded;
    }
    if !any_expanded && let Some(first_non_empty) = groups.iter_mut().find(|g| !g.items.is_empty()) {
        first_non_empty.default_expanded = true;
    }

    let total_size: u64 = groups.iter().map(|g| g.total_size).sum();
    let summary = format_summary(total_size, &groups);

    Report { total_size, summary, groups, problems: found.problems.clone() }
}

fn format_summary(total_size: u64, groups: &[Group]) -> String {
    if total_size > 0 {
        let mut parts = vec![format!("{} total", size_text(total_size))];
        for group in groups.iter().filter(|g| g.total_size > 0).take(2) {
            parts.push(format!(
                "{}: {} in {} {}",
                group.title,
                size_text(group.total_size),
                group.count,
                group.kind.unit(group.count),
            ));
        }
        parts.join("  ·  ")
    } else {
        let non_empty: Vec<String> = groups
            .iter()
            .filter(|g| g.count > 0)
            .take(2)
            .map(|g| format!("{} {}", g.count, g.kind.unit(g.count)))
            .collect();
        if non_empty.is_empty() {
            "Nothing left behind".into()
        } else {
            format!("0 bytes total  ·  {}", non_empty.join("  ·  "))
        }
    }
}

fn name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

fn drives_text(drives: &[Drive]) -> Option<String> {
    if drives.is_empty() {
        return None;
    }
    Some(
        drives
            .iter()
            .map(|d| format!("{} has {} free of {}", d.root.display(), size_text(d.free), size_text(d.total)))
            .collect::<Vec<_>>()
            .join("  ·  "),
    )
}

fn build_group(found: &Found) -> Group {
    let unchecked = found
        .builds_using_includes
        .iter()
        .map(|folder| (folder, "Configured build folder not checked (config uses include)".to_owned()))
        .chain(
            found
                .unchecked_default_builds
                .iter()
                .map(|(folder, reason)| (folder, format!("Default build folder not checked ({reason})"))),
        )
        .map(|(folder, summary)| ReportItem {
            title: folder.display().to_string(),
            summary,
            path_note: None,
            size: 0,
            safety: Safety::Unknown,
            action: ItemAction::Info,
            open_folder: None,
            removal: Err("There is nothing here to remove: this folder was not looked at.".into()),
        });

    let items: Vec<ReportItem> = found.builds.iter().map(build_item).chain(unchecked).collect();
    let total_size = items.iter().map(|i| i.size).sum();
    let count = items.len();
    let empty_hint = if count == 0 {
        Some("Name the folders cargo builds into in Settings › Sessions, Build folders.")
    } else {
        None
    };
    let detail = drives_text(&found.drives).or_else(|| (count > 0).then(|| GroupKind::BuildFolders.about().to_owned()));
    Group {
        kind: GroupKind::BuildFolders,
        title: GroupKind::BuildFolders.title(),
        items,
        total_size,
        count,
        detail,
        empty_hint,
        default_expanded: false,
    }
}

fn build_item(b: &Build) -> ReportItem {
    ReportItem {
        title: b.path.display().to_string(),
        summary: match &b.kept {
            None => "Build output  ·  unchanged for a day, and no project in use builds into it".into(),
            Some(why) => format!("Build output  ·  {why}"),
        },
        path_note: None,
        size: b.size,
        safety: if b.kept.is_none() { Safety::LikelySafe } else { Safety::Keep },
        action: ItemAction::CopyPath(b.path.clone()),
        open_folder: Some(b.path.clone()),
        removal: match &b.kept {
            None => Ok(Removal::Build(b.path.clone())),
            Some(why) => Err(why.clone()),
        },
    }
}

fn worktree_group(found: &Found) -> Group {
    let items: Vec<ReportItem> = found.worktrees.iter().map(worktree_item).collect();
    let total_size = items.iter().map(|i| i.size).sum();
    let count = items.len();
    Group {
        kind: GroupKind::Worktrees,
        title: GroupKind::Worktrees.title(),
        items,
        total_size,
        count,
        detail: (count > 0).then(|| GroupKind::Worktrees.about().to_owned()),
        empty_hint: None,
        default_expanded: false,
    }
}

fn worktree_item(w: &Worktree) -> ReportItem {
    let branch = w.branch.as_deref().map_or_else(|| "detached".to_owned(), |b| format!("branch {b}"));
    let (safety, summary) = worktree_assessment(w);
    let command = if w.gone {
        format!("git -C {} worktree prune --dry-run --verbose --expire now", shell_path(&w.repo))
    } else {
        format!("git -C {} status", shell_path(&w.path))
    };
    ReportItem {
        title: format!("{}  ·  {branch}  ·  {}", name(&w.path), name(&w.repo)),
        summary,
        path_note: Some(shown_path(&w.path)),
        size: w.size,
        safety,
        action: ItemAction::CopyCommand(command),
        open_folder: (!w.gone).then(|| w.path.clone()),
        removal: w.removal.clone().unwrap_or_else(|| Err(worktree_stays(w))),
    }
}

/// Explain a missing or ineligible checkout.
fn worktree_stays(w: &Worktree) -> String {
    let (state, more) = if w.gone {
        return "Its folder is already gone. Copy command gives a preview of what Git would clear.".into();
    } else if w.busy {
        ("A session or tab works in it".to_owned(), "")
    } else if w.locked {
        ("It is locked in Git".into(), "")
    } else if w.prunable {
        ("Git marks its registration as prunable".into(), "")
    } else if w.branch.is_none() {
        ("It is on no branch".into(), ONLY_BRANCHES)
    } else if w.history_error.is_some() || w.merged.is_none() {
        ("Git could not tell whether its commits are in the main branch".into(), "")
    } else if w.merged == Some(false) {
        (not_merged(&w.compared), SQUASHED)
    } else if w.unpushed > 0 {
        (format!("{} on no remote", commits(w.unpushed)), "")
    } else if cfg!(windows) {
        ("Its commits are merged and pushed, but its files were not checked".into(), "")
    } else {
        ("Its commits are merged and pushed".into(), "")
    };
    let end = if cfg!(windows) {
        ", so Switch only lists it."
    } else {
        ". Switch only lists worktrees here. Moving worktrees is available only on Windows."
    };
    format!("{state}{end} {more}").trim_end().to_owned()
}

fn commits(count: usize) -> String {
    if count == 1 { "1 of its commits is".into() } else { format!("{count} of its commits are") }
}
fn worktree_assessment(w: &Worktree) -> (Safety, String) {
    if w.gone {
        if w.locked {
            return (Safety::Keep, "Folder gone · locked in Git".into());
        }
        return (Safety::LikelySafe, "Folder gone · stale Git registration can be pruned".into());
    }

    match &w.removal {
        Some(Ok(Removal::Worktree { ignored, merged_into, .. })) => {
            let ignored = match ignored.len() {
                0 => "no other files".into(),
                1 => "1 ignored file".into(),
                n => format!("{n} ignored files"),
            };
            return (Safety::LikelySafe, format!("Clean, merged into {merged_into}, pushed  ·  {ignored}"));
        }
        Some(Err(why)) => return (Safety::Keep, why.clone()),
        _ => {}
    }
    let mut parts: Vec<String> = Vec::new();
    if w.busy {
        parts.push("In use".into());
    }
    if w.locked {
        parts.push("Locked in Git".into());
    }
    if w.prunable {
        parts.push("Git marks this folder as prunable".into());
    }

    let safety = if let Some(error) = &w.history_error {
        parts.push(format!("Commit history unavailable: {error}"));
        if w.busy || w.locked { Safety::Keep } else { Safety::Unknown }
    } else if w.prunable {
        // Git no longer finds the checkout behind this registration: its commits say nothing of the folder.
        if w.busy || w.locked { Safety::Keep } else { Safety::Unknown }
    } else {
        let base = w.compared.join(" or ");
        let looks_safe = !w.busy && !w.locked && w.merged == Some(true) && w.unpushed == 0;
        if looks_safe {
            parts.push(format!("Merged into {base}, pushed"));
            Safety::LikelySafe
        } else {
            parts.push(match w.merged {
                Some(true) => format!("Merged into {base}"),
                Some(false) => format!("Not merged into {base}"),
                None => "Merge status unknown".into(),
            });
            parts.push(match w.unpushed {
                0 => "pushed".into(),
                1 => "1 commit on no remote".into(),
                n => format!("{n} commits on no remote"),
            });
            if w.busy || w.locked || w.merged == Some(false) || w.unpushed > 0 { Safety::Keep } else { Safety::Unknown }
        }
    };

    parts.push("uncommitted work not checked".into());
    (safety, parts.join("  ·  "))
}

fn former_worktree_group(found: &Found) -> Group {
    let items: Vec<ReportItem> = found.loose.iter().map(loose_item).collect();
    let total_size = items.iter().map(|i| i.size).sum();
    let count = items.len();
    Group {
        kind: GroupKind::FormerWorktrees,
        title: GroupKind::FormerWorktrees.title(),
        items,
        total_size,
        count,
        detail: (count > 0).then(|| GroupKind::FormerWorktrees.about().to_owned()),
        empty_hint: None,
        default_expanded: false,
    }
}

fn loose_item(l: &Loose) -> ReportItem {
    let of = l
        .repo
        .as_deref()
        .map_or_else(|| "its repository is gone".to_owned(), |r| format!("was a worktree of {}", name(r)));
    let (safety, summary) = if l.busy {
        let detail = l.error.as_deref().unwrap_or("only the old Git marker remains");
        (Safety::Keep, format!("In use  ·  {of}  ·  {detail}"))
    } else if let Some(error) = &l.error {
        (Safety::Keep, format!("{of}  ·  {error}"))
    } else {
        (Safety::LikelySafe, format!("Looks safe to remove — {of}, only the old Git marker remains"))
    };
    ReportItem {
        title: name(&l.path),
        summary,
        path_note: Some(l.path.display().to_string()),
        size: l.size,
        safety,
        action: ItemAction::CopyPath(l.path.clone()),
        open_folder: Some(l.path.clone()),
        removal: match (&l.repo, &l.error) {
            _ if l.busy => Err("A session or tab works in it.".into()),
            (_, Some(error)) => {
                Err(format!("It {error}, and Git can no longer tell whether they are saved. Look at it yourself."))
            }
            (None, None) => Err("Its repository is gone, so nothing can say what it was.".into()),
            (Some(repo), None) => Ok(Removal::Former { repo: repo.clone(), path: l.path.clone() }),
        },
    }
}

fn handover_group(found: &Found) -> Group {
    let items: Vec<ReportItem> =
        found.notes.iter().map(|n| note_item(n, found.notes_in_use.contains(&n.path))).collect();
    let total_size = items.iter().map(|i| i.size).sum();
    let count = items.len();
    Group {
        kind: GroupKind::HandoverNotes,
        title: GroupKind::HandoverNotes.title(),
        items,
        total_size,
        count,
        detail: (count > 0).then(|| GroupKind::HandoverNotes.about().to_owned()),
        empty_hint: None,
        default_expanded: false,
    }
}

/// Without a mark a note was opened, was saved for the user alone or is an older version's.
const UNTOLD: &str = "Switch cannot tell whether it was opened";

fn note_item(note: &HandoverNote, in_use: bool) -> ReportItem {
    let (safety, summary) = match note.marker {
        HandoverMarker::Unopened => (Safety::Keep, "Marked unopened — saved handover note".into()),
        HandoverMarker::Absent if in_use => {
            (Safety::Keep, format!("Saved handover note  ·  new, or its session is open  ·  {UNTOLD}"))
        }
        HandoverMarker::Absent => {
            (Safety::LikelySafe, format!("Saved handover note  ·  older than a day, session closed  ·  {UNTOLD}"))
        }
        HandoverMarker::Unreadable => {
            (Safety::Unknown, "Saved handover note  ·  unopened marker could not be checked".into())
        }
    };
    ReportItem {
        title: name(&note.path),
        summary,
        path_note: Some(note.path.display().to_string()),
        size: note.size,
        safety,
        action: ItemAction::CopyPath(note.path.clone()),
        open_folder: note.path.parent().map(Path::to_path_buf),
        removal: match note.marker {
            HandoverMarker::Unopened => Err("This handover was not opened yet. Switch offers it again.".into()),
            HandoverMarker::Unreadable => Err("Switch could not tell whether this handover was opened.".into()),
            HandoverMarker::Absent if in_use => {
                Err("It was saved in the last 24 hours, or its session is open.".into())
            }
            HandoverMarker::Absent => Ok(Removal::Note(note.path.clone())),
        },
    }
}

fn marks_group(found: &Found, marks: &[OrphanMark], total: usize) -> Group {
    let detail = if found.transcripts_complete {
        let uncertain = |id: &str| found.uncertain_transcripts.contains(&id.to_ascii_lowercase());
        let uncertain_count = marks.iter().filter(|m| uncertain(&m.id)).count();
        let mut detail = format!(
            "{} of {total} entries have missing transcripts  ·  Switch prunes them after 90 days of observed absence",
            marks.len() - uncertain_count
        );
        if uncertain_count > 0 {
            detail.push_str(&format!("  ·  {uncertain_count} uncertain"));
        }
        detail
    } else {
        "Transcript check incomplete  ·  marks may be uncertain".into()
    };

    let items: Vec<ReportItem> =
        marks
            .iter()
            .map(|mark| {
                let is_uncertain = found.uncertain_transcripts.contains(&mark.id.to_ascii_lowercase());
                let summary = if is_uncertain {
                    format!("{}  ·  Uncertain: could not verify the hidden transcript", mark.id)
                } else if mark.name.is_some() {
                    format!("{}  ·  Transcript missing", mark.id)
                } else {
                    "Transcript missing".into()
                };
                ReportItem {
                    title: mark.name.as_deref().unwrap_or(&mark.id).to_owned(),
                    summary,
                    path_note: None,
                    size: 0,
                    safety: Safety::Unknown,
                    action: ItemAction::Info,
                    open_folder: None,
                    removal: Err(
                        "A name or pin takes no space. Switch clears it 90 days after its session is gone.".into()
                    ),
                }
            })
            .collect();
    let count = items.len();
    Group {
        kind: GroupKind::SessionMarks,
        title: GroupKind::SessionMarks.title(),
        items,
        total_size: 0,
        count,
        detail: Some(detail),
        empty_hint: None,
        default_expanded: false,
    }
}

/// Quotes `path` for the host shell (PowerShell on Windows, POSIX `sh` elsewhere).
pub fn shell_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    if cfg!(windows) { powershell_path(&path) } else { format!("'{}'", path.replace('\'', "'\"'\"'")) }
}

/// Quotes `path` for PowerShell, doubling straight and typographic apostrophes.
pub fn powershell_path(path: &str) -> String {
    let mut quoted = String::from("'");
    for ch in path.chars() {
        if matches!(ch, '\'' | '‘' | '’' | '‚' | '‛') {
            quoted.push(ch);
        }
        quoted.push(ch);
    }
    quoted.push('\'');
    quoted
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn wt(name: &str, size: u64, merged: Option<bool>, unpushed: usize) -> Worktree {
        Worktree {
            repo: PathBuf::from("/work/repo"),
            path: PathBuf::from(format!("/work/{name}")),
            branch: Some(name.into()),
            base: merged.map(|_| "main".into()),
            merged,
            compared: merged.map(|_| "main".into()).into_iter().collect(),
            unpushed,
            locked: false,
            prunable: false,
            gone: false,
            size,
            busy: false,
            history_error: None,
            head: String::new(),
            removal: None,
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn a_clean_worktree_explains_the_platform_limit() {
        let why = worktree_item(&wt("clean", 0, Some(true), 0)).removal.unwrap_err();
        assert!(why.contains("only on Windows"), "{why}");
        assert!(!why.contains("cannot safely"));
    }

    #[test]
    fn groups_are_ordered_largest_first_and_items_by_size_then_safety() {
        let mut busy_wt = wt("busy-big", 500_000_000, Some(true), 0);
        busy_wt.busy = true;
        let found = Found {
            worktrees: vec![
                wt("small-safe", 100_000_000, Some(true), 0),
                wt("tie-keep", 200_000_000, Some(false), 2),
                wt("tie-safe", 200_000_000, Some(true), 0),
                busy_wt,
            ],
            builds: vec![
                Build { path: PathBuf::from("/cargo/a"), size: 1_000_000_000, drive: PathBuf::from("/"), kept: None },
                Build { path: PathBuf::from("/cargo/b"), size: 4_000_000_000, drive: PathBuf::from("/"), kept: None },
            ],
            notes: vec![HandoverNote {
                path: PathBuf::from("/app/handover/1-note.md"),
                size: 8_000,
                marker: HandoverMarker::Absent,
            }],
            transcripts_complete: true,
            ..Found::default()
        };
        let marks = vec![OrphanMark { id: "s1".into(), name: Some("Old".into()) }];

        let rep = report(&found, &marks, 2);

        // Groups ordered by total_size descending, then non-empty before empty.
        let kinds: Vec<GroupKind> = rep.groups.iter().map(|g| g.kind).collect();
        assert_eq!(
            kinds,
            vec![
                GroupKind::BuildFolders,
                GroupKind::Worktrees,
                GroupKind::HandoverNotes,
                GroupKind::SessionMarks,
                GroupKind::FormerWorktrees,
            ]
        );

        // Build folders sorted largest first.
        let builds = &rep.groups[0];
        assert_eq!(builds.total_size, 5_000_000_000);
        assert_eq!(builds.count, 2);
        assert_eq!(builds.items[0].size, 4_000_000_000);
        assert_eq!(builds.items[1].size, 1_000_000_000);

        // Worktrees sorted by size desc, then safety (LikelySafe before Keep on ties).
        let wts = &rep.groups[1];
        let wt_titles: Vec<&str> = wts.items.iter().map(|i| i.title.as_str()).collect();
        assert!(wt_titles[0].starts_with("busy-big"), "{wt_titles:?}");
        assert!(wt_titles[1].starts_with("tie-safe"), "{wt_titles:?}");
        assert!(wt_titles[2].starts_with("tie-keep"), "{wt_titles:?}");
        assert!(wt_titles[3].starts_with("small-safe"), "{wt_titles:?}");

        // Large groups expanded; small (<10 MB) and empty groups collapsed.
        assert!(rep.groups[0].default_expanded); // Build folders: ~4.7 GB
        assert!(rep.groups[1].default_expanded); // Worktrees: ~954 MB
        assert!(!rep.groups[2].default_expanded); // Handover notes: 8 KB
        assert!(!rep.groups[3].default_expanded); // Session marks: 0 bytes
        assert!(!rep.groups[4].default_expanded); // Former worktrees: empty
    }

    #[test]
    fn summary_reports_total_and_top_groups() {
        let found = Found {
            builds: vec![
                Build { path: PathBuf::from("/cargo/a"), size: 20_000_000_000, drive: PathBuf::from("/"), kept: None },
                Build { path: PathBuf::from("/cargo/b"), size: 24_000_000_000, drive: PathBuf::from("/"), kept: None },
            ],
            worktrees: vec![wt("done", 2_147_483_648, Some(true), 0)],
            notes: vec![HandoverNote {
                path: PathBuf::from("/app/handover/1-note.md"),
                size: 4_096,
                marker: HandoverMarker::Absent,
            }],
            transcripts_complete: true,
            ..Found::default()
        };

        let rep = report(&found, &[], 0);
        assert_eq!(rep.total_size, 44_000_000_000 + 2_147_483_648 + 4_096);
        assert!(rep.summary.contains("total"), "{}", rep.summary);
        assert!(rep.summary.contains("Build folders:"), "{}", rep.summary);
        assert!(rep.summary.contains("in 2 folders"), "{}", rep.summary);
        assert!(rep.summary.contains("Git worktrees:"), "{}", rep.summary);
        assert!(rep.summary.contains("in 1 worktree"), "{}", rep.summary);
        // Only top 2 groups in the summary line so it stays concise.
        assert!(!rep.summary.contains("Handover notes:"), "{}", rep.summary);
    }

    #[test]
    fn empty_scan_and_all_small_groups_behave_sensibly() {
        let empty = report(&Found { transcripts_complete: true, ..Found::default() }, &[], 0);
        assert_eq!(empty.total_size, 0);
        assert_eq!(empty.summary, "Nothing left behind");
        assert!(empty.groups.iter().all(|g| !g.default_expanded));

        // Only small items (< SMALL_GROUP_BYTES): largest non-empty group starts expanded.
        let small = Found {
            notes: vec![HandoverNote {
                path: PathBuf::from("/app/handover/n.md"),
                size: 4_096,
                marker: HandoverMarker::Absent,
            }],
            transcripts_complete: true,
            ..Found::default()
        };
        let marks = vec![OrphanMark { id: "m1".into(), name: None }];
        let rep = report(&small, &marks, 1);
        assert_eq!(rep.groups[0].kind, GroupKind::HandoverNotes);
        assert!(rep.groups[0].default_expanded);
        assert!(!rep.groups[1].default_expanded);

        // Zero-byte items only (marks): summary mentions them instead of "Nothing left behind".
        let marks_only = report(&Found { transcripts_complete: true, ..Found::default() }, &marks, 1);
        assert_eq!(marks_only.summary, "0 bytes total  ·  1 mark");
        assert!(marks_only.groups[0].default_expanded);
    }

    #[test]
    fn safety_hints_reflect_only_what_scan_knows() {
        let mut gone = wt("missing", 0, Some(false), 1);
        gone.gone = true;

        let mut locked_gone = wt("missing-locked", 0, Some(true), 0);
        locked_gone.gone = true;
        locked_gone.locked = true;

        let unknown_merge = wt("detached-base", 10, None, 0);
        let merged_clean = wt("merged-ok", 20, Some(true), 0);

        let found = Found {
            worktrees: vec![gone, locked_gone, unknown_merge, merged_clean],
            loose: vec![
                Loose {
                    path: PathBuf::from("/work/was-empty"),
                    repo: Some(PathBuf::from("/work/repo")),
                    size: 100,
                    busy: false,
                    error: None,
                },
                Loose {
                    path: PathBuf::from("/work/was-files"),
                    repo: Some(PathBuf::from("/work/repo")),
                    size: 200,
                    busy: false,
                    error: Some("contains files from the former checkout".into()),
                },
            ],
            notes: vec![
                HandoverNote { path: PathBuf::from("/h/a.md"), size: 10, marker: HandoverMarker::Unopened },
                HandoverNote { path: PathBuf::from("/h/b.md"), size: 10, marker: HandoverMarker::Absent },
            ],
            uncertain_transcripts: HashSet::from(["uncertain-id".into()]),
            transcripts_complete: true,
            problems: vec!["Git inventory not checked".into()],
            ..Found::default()
        };

        let rep = report(&found, &[OrphanMark { id: "uncertain-id".into(), name: None }], 1);
        assert_eq!(rep.problems, vec!["Git inventory not checked"]);

        let wts = rep.groups.iter().find(|g| g.kind == GroupKind::Worktrees).unwrap();
        let find_wt = |prefix: &str| wts.items.iter().find(|i| i.title.starts_with(prefix)).unwrap();

        let ok = find_wt("merged-ok");
        assert_eq!(ok.safety, Safety::LikelySafe);
        assert!(ok.summary.contains("uncommitted work not checked"), "{}", ok.summary);
        let only_lists = if cfg!(windows) { ", so Switch only lists it." } else { "only lists worktrees" };
        assert!(ok.removal.as_ref().is_err_and(|why| why.contains(only_lists)));
        assert!(ok.open_folder.is_some());

        let unk = find_wt("detached-base");
        assert_eq!(unk.safety, Safety::Unknown);
        assert!(unk.summary.contains("Merge status unknown"));
        assert!(!unk.summary.to_lowercase().contains("safe"));

        let g = find_wt("missing ");
        assert_eq!(g.safety, Safety::LikelySafe);
        assert!(g.summary.contains("pruned"));
        assert!(g.open_folder.is_none());

        let gl = find_wt("missing-locked");
        assert_eq!(gl.safety, Safety::Keep);

        let loose = rep.groups.iter().find(|g| g.kind == GroupKind::FormerWorktrees).unwrap();
        let empty_loose = loose.items.iter().find(|i| i.title == "was-empty").unwrap();
        assert_eq!(empty_loose.safety, Safety::LikelySafe);
        assert!(empty_loose.summary.contains("Looks safe to remove"));
        let files_loose = loose.items.iter().find(|i| i.title == "was-files").unwrap();
        assert_eq!(files_loose.safety, Safety::Keep);
        assert!(!files_loose.summary.to_lowercase().contains("safe"));

        let notes = rep.groups.iter().find(|g| g.kind == GroupKind::HandoverNotes).unwrap();
        let unopened = notes.items.iter().find(|i| i.title == "a.md").unwrap();
        assert_eq!(unopened.safety, Safety::Keep);
        assert_eq!(unopened.open_folder, Some(PathBuf::from("/h")));
        let absent = notes.items.iter().find(|i| i.title == "b.md").unwrap();
        assert_eq!((absent.safety, absent.removal.is_ok()), (Safety::LikelySafe, true));
        assert!(unopened.removal.is_err() && unk.removal.is_err() && gl.removal.is_err() && g.removal.is_err());
        assert!(empty_loose.removal.is_ok() && files_loose.removal.is_err());
    }

    #[test]
    fn a_worktree_that_stays_says_what_is_the_matter_with_it() {
        let row = |change: &dyn Fn(&mut Worktree)| {
            let mut tree = wt("tree", 10, Some(true), 0);
            change(&mut tree);
            let item = worktree_item(&tree);
            (item.summary, item.removal.unwrap_err())
        };
        let (summary, why) = row(&|w| w.prunable = true);
        assert!(!format!("{summary} {why}").contains("erged") && why.contains("prunable"), "{summary} / {why}");
        let (_, why) = row(&|w| w.branch = None);
        assert!(why.starts_with("It is on no branch") && why.ends_with(ONLY_BRANCHES), "{why}");
        let (summary, why) = row(&|w| {
            w.merged = Some(false);
            w.compared = vec!["origin/main".into(), "main".into()];
        });
        assert!(summary.starts_with("Not merged into origin/main or main"), "{summary}");
        assert!(
            why.contains("the tip of its branch is not in origin/main or main") && why.ends_with(SQUASHED),
            "{why}"
        );
        assert!(row(&|w| w.unpushed = 1).1.starts_with("1 of its commits is on no remote"));
        assert!(row(&|w| w.unpushed = 2).1.starts_with("2 of its commits are on no remote"));
    }

    #[test]
    fn an_unmarked_note_says_that_nothing_tells_whether_it_was_opened() {
        let says = |marker, in_use| {
            let note = HandoverNote { path: "/h/a.md".into(), size: 10, marker };
            note_item(&note, in_use).summary.contains("cannot tell whether it was opened")
        };
        assert!(says(HandoverMarker::Absent, true) && says(HandoverMarker::Absent, false));
        assert!(!says(HandoverMarker::Unopened, true));
    }

    #[test]
    fn every_row_can_be_removed_or_says_why_not() {
        let mut found = Found {
            builds: vec![
                Build { path: PathBuf::from("/cargo/app"), size: 1_000, drive: PathBuf::from("/"), kept: None },
                Build {
                    path: "/cargo/used".into(),
                    size: 900,
                    drive: "/".into(),
                    kept: Some("A session works in it.".into()),
                },
            ],
            worktrees: vec![
                wt("done", 2_000, Some(true), 0),
                wt("ahead", 2_000, Some(true), 1),
                wt("open", 2_000, Some(false), 0),
                wt("unknown", 2_000, None, 0),
            ],
            notes: ["old", "new"]
                .map(|n| HandoverNote { path: format!("/h/{n}.md").into(), size: 10, marker: HandoverMarker::Absent })
                .into(),
            notes_in_use: HashSet::from([PathBuf::from("/h/new.md")]),
            transcripts_complete: true,
            ..Found::default()
        };
        let marks = vec![OrphanMark { id: "m1".into(), name: Some("Old".into()) }];
        let removable = |found: &Found| -> Vec<PathBuf> {
            let report = report(found, &marks, 1);
            let items = report.groups.iter().flat_map(|g| &g.items);
            for why in items.clone().filter_map(|i| i.removal.as_ref().err()) {
                assert!(why.ends_with('.') && why.len() > 20, "{why}");
            }
            let mut paths: Vec<_> = items.filter_map(|i| i.removal.as_ref().ok()).map(|r| r.path().into()).collect();
            paths.sort();
            paths
        };
        assert_eq!(removable(&found), ["/cargo/app", "/h/old.md"].map(PathBuf::from));
        found.builds[0].kept = Some("Something changed in it.".into());
        assert_eq!(removable(&found), [PathBuf::from("/h/old.md")]);
    }
}
