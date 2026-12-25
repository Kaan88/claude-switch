//! App-owned metadata. A damaged file is never replaced with empty defaults.

use crate::transcript::{ItemId, RenameConfirmation};
use crate::util::{io_refusal, json_bytes, lock_beside, write_private};
use crate::{Refusal, Roots};
use serde_json::{Value, json};
use std::path::Path;

const RETAIN_MS: u64 = 90 * 86_400_000;

fn valid_link_id(id: &str) -> bool {
    crate::launch::validate_session_id(id).is_ok() || crate::native_lock::valid_native_id(id)
}

fn normalise_link_id(id: &str) -> String {
    if crate::launch::validate_session_id(id).is_ok() { id.to_ascii_lowercase() } else { id.to_owned() }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoverRename<'a> {
    Terminal(RenameConfirmation<'a>),
    Stream { name: &'a str, request_id: &'a str },
}

impl<'a> HandoverRename<'a> {
    pub fn name(self) -> &'a str {
        match self {
            Self::Terminal(r) => r.name,
            Self::Stream { name, .. } => name,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Marks {
    data: Value,
    /// The file's bytes when last read or written, and what they said: the base this window's
    /// own changes are taken from when another window wrote in between.
    original: Option<Vec<u8>>,
    base: Value,
}

/// Only the fields changed by an early handover link. Undo compares each written value so
/// a rename or a new link made while the handover waited is kept.
#[derive(Debug)]
pub struct LinkUndo(Vec<(String, &'static str, Option<Value>, Value)>);

impl LinkUndo {
    pub fn between(before: &Marks, after: &Marks, old: &str, new: &str) -> Self {
        let fields = [
            (old, "handedOverTo"),
            (old, "handedOverCoverage"),
            (new, "parentSessionId"),
            (new, "handoverFrom"),
            (new, "name"),
            (new, "givenName"),
            (new, "file"),
        ];
        Self(
            fields
                .into_iter()
                .filter_map(|(id, key)| {
                    let was = before.data["sessions"][id].get(key);
                    let set = after.data["sessions"][id].get(key)?;
                    (was != Some(set)).then(|| (id.to_owned(), key, was.cloned(), set.clone()))
                })
                .collect(),
        )
    }

    pub fn restore(self, marks: &mut Marks) {
        for (id, key, was, written) in self.0 {
            if marks.data["sessions"][&id].get(key) == Some(&written) {
                match was {
                    Some(value) => {
                        marks.set("sessions", &id, key, value);
                    }
                    None if key == "file"
                        && marks.data["sessions"][&id].as_object().is_some_and(|entry| entry.len() > 1) => {}
                    None => marks.clear_session_key(&id, key),
                }
            }
        }
    }
}

impl Default for Marks {
    fn default() -> Self {
        Self { data: json!({}), original: None, base: json!({}) }
    }
}

/// Sessions and folders, each a map of entries, each a map of fields.
const DEPTH: usize = 3;

/// Only the continuation fields an early handover link can write. Other marks (including
/// the transcript path, which unrelated marks use too) belong to the session.
#[derive(Debug)]
pub struct ContinuationMarks([Option<Value>; 4]);

const LINK_FIELDS: [&str; 4] = ["name", "givenName", "parentSessionId", "handoverFrom"];

fn decode(path: &Path, bytes: &[u8]) -> Result<Value, Refusal> {
    let mut data: Value = serde_json::from_slice(bytes).map_err(|e| io_refusal("decode", path, &e))?;
    if !data.is_object() || ["sessions", "folders"].iter().any(|k| data.get(k).is_some_and(|v| !v.is_object())) {
        return Err(Refusal::Io(format!("The structure of {} is not recognized.", path.display())));
    }
    // An earlier version's merge could leave `"id": null`, which refused every mark for that
    // entry; it holds nothing, so it is dropped (other unrecognized entries are kept as they are).
    for group in ["sessions", "folders"] {
        if let Some(map) = data.get_mut(group).and_then(Value::as_object_mut) {
            map.retain(|_, entry| !entry.is_null());
        }
    }
    Ok(data)
}

/// Fields each window keeps up by itself are no conflict: the later `seenMs`, the earlier
/// `missingSinceMs`, and the transcript `file` as on disk. True when `path` was one of them.
/// An entry the other window removed (pruned) stays removed: bookkeeping alone never brings it
/// back, and never leaves a null in its place; the next scan that finds it starts a new one.
fn bookkeeping(merged: &mut Value, ours: &Value, path: &[String]) -> bool {
    let [group, key, field] = path else { return false };
    if !matches!(field.as_str(), "file" | "seenMs" | "missingSinceMs") {
        return false;
    }
    let target = merged.get_mut(group.as_str()).and_then(|g| g.get_mut(key.as_str())).and_then(Value::as_object_mut);
    let (Some(target), "seenMs" | "missingSinceMs") = (target, field.as_str()) else { return true };
    let pick = |a: u64, b: u64| if field == "seenMs" { a.max(b) } else { a.min(b) };
    let mine = ours[group.as_str()][key.as_str()][field.as_str()].as_u64();
    let theirs = target.get(field.as_str()).and_then(Value::as_u64);
    match (mine, theirs) {
        (Some(a), Some(b)) => _ = target.insert(field.clone(), json!(pick(a, b))),
        (Some(a), None) if field == "seenMs" => _ = target.insert(field.clone(), json!(a)),
        _ => {}
    }
    true
}

/// "the name of session 1a2b3c4d", for a conflict notice.
fn describe(path: &[String]) -> String {
    let short = |key: &str| key.chars().take(8).collect::<String>();
    match path {
        [group, key, field, ..] => {
            let what = if group == "folders" { "folder" } else { "session" };
            let key = if group == "folders" { key.clone() } else { short(key) };
            let field = if field == "givenName" { "name" } else { field };
            format!("the {field} of {what} {key}")
        }
        [group, key] => format!("{group} entry {}", short(key)),
        other => other.join("/"),
    }
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, Refusal> {
    crate::util::regular_target(path)?;
    read_bytes(path)
}

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, Refusal> {
    match crate::read_bounded(path, crate::APP_FILE_LIMIT) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_refusal("read", path, &e)),
    }
}

fn path(roots: &Roots) -> std::path::PathBuf {
    roots.config_file().with_file_name("marks.json")
}

fn is_stale(id: &str, entry: &Value, present: &dyn Fn(&str) -> bool) -> bool {
    let Some(entry) = entry.as_object() else { return false };
    let Some(file) = entry.get("file").and_then(Value::as_str).map(Path::new) else { return false };
    !present(&id.to_ascii_lowercase())
        && !entry.contains_key("pendingPinFile")
        && !entry.contains_key("handoverLaunchName")
        && file.is_absolute()
        && std::fs::symlink_metadata(file).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

impl Marks {
    pub fn unchanged(&self, roots: &Roots) -> bool {
        ["sessions", "folders"].iter().all(|k| {
            self.data.get(k).is_none_or(|v| {
                v.as_object().is_some_and(|map| {
                    map.values().all(|entry| entry.is_object() && entry.get("hidden").is_none_or(Value::is_boolean))
                })
            })
        }) && read(&path(roots)).is_ok_and(|bytes| bytes == self.original)
    }

    pub fn load(roots: &Roots) -> Result<Self, Refusal> {
        let path = path(roots);
        Self::from_bytes(&path, read(&path)?)
    }

    /// Read the saved marks even when their file has been made read-only.
    pub fn load_for_inventory(roots: &Roots) -> Result<Self, Refusal> {
        let path = path(roots);
        let Some(_) = crate::util::regular_file(&path)? else { return Ok(Self::default()) };
        Self::from_bytes(&path, read_bytes(&path)?)
    }

    fn from_bytes(path: &Path, bytes: Option<Vec<u8>>) -> Result<Self, Refusal> {
        let Some(bytes) = bytes else { return Ok(Self::default()) };
        let data = decode(path, &bytes)?;
        Ok(Self { base: data.clone(), data, original: Some(bytes) })
    }

    /// Writes this window's changes. When another window wrote in between, only this window's
    /// own changes (per entry and field) are applied onto the file as it is now, and this
    /// window then also has the other one's; a field both changed differently refuses the save
    /// and takes the other window's value.
    pub fn save(&mut self, roots: &Roots) -> Result<(), Refusal> {
        let path = path(roots);
        let _lock = lock_beside(&path)?;
        self.take_disk(&path)?;
        self.write_locked(&path)
    }

    /// Takes in what a save made of `sent`, a copy of these marks handed to another thread:
    /// `saved` is that copy as the save left it (the file as it was then, with `sent`'s changes
    /// applied, written or not). Changes made here since `sent` was taken stay, and win over a
    /// value the save took in from another window; the next save writes them.
    pub fn adopt(&mut self, sent: &Marks, saved: Marks) {
        if self.data == sent.data {
            *self = saved;
            return;
        }
        // `theirs` is kept for a field both changed: here, that is this window's newer change.
        let merged = crate::merge::three_way(Some(&sent.data), Some(&saved.data), Some(&self.data), DEPTH);
        self.data = merged.value.unwrap_or_else(|| json!({}));
        self.base = saved.base;
        self.original = saved.original;
    }

    fn write_locked(&mut self, path: &Path) -> Result<(), Refusal> {
        let written = json_bytes(path, &self.data)?;
        write_private(path, &written)?;
        self.original = Some(written);
        self.base = self.data.clone();
        Ok(())
    }

    /// Takes in what another window wrote since this one last read or wrote the file, without
    /// writing: a decision made on a mark (is this session pinned?) is then made on the mark as
    /// saved, not as this window last saw it. This window's own unsaved changes stay, by the
    /// rules of `save` (a field both changed differently takes the other window's value and is
    /// an error).
    pub fn refresh(&mut self, roots: &Roots) -> Result<(), Refusal> {
        self.take_disk(&path(roots))
    }

    /// The file as it is now, with this window's own changes applied onto it.
    fn take_disk(&mut self, path: &Path) -> Result<(), Refusal> {
        let disk = read(path)?;
        if disk == self.original {
            return Ok(());
        }
        let theirs = match &disk {
            Some(bytes) => decode(path, bytes).map_err(|_| {
                Refusal::Io(format!(
                    "Another window left {} damaged or unrecognized; nothing was saved.",
                    path.display()
                ))
            })?,
            None => json!({}),
        };
        let merged = crate::merge::three_way(Some(&self.base), Some(&self.data), Some(&theirs), DEPTH);
        let mut value = merged.value.unwrap_or_else(|| json!({}));
        let conflicts: Vec<_> =
            merged.conflicts.into_iter().filter(|p| !bookkeeping(&mut value, &self.data, p)).collect();
        self.data = value;
        self.base = theirs;
        self.original = disk;
        let Some(first) = conflicts.first() else { return Ok(()) };
        let more = conflicts.len() - 1;
        let more = if more > 0 { format!(" and {more} more") } else { String::new() };
        Err(Refusal::Io(format!(
            "Another Claude Switch window changed {}{more} at the same time. That window's change is kept; nothing else was saved, so try again.",
            describe(first)
        )))
    }

    pub fn name(&self, id: &str) -> Option<&str> {
        self.data["sessions"][id]["name"].as_str().filter(|name| !name.is_empty())
    }

    /// The name the user gave the session. A name saved with a handover or copy can be one Switch
    /// suggested from a generated title: `givenName` says whose it is (empty: nobody's), and is the
    /// name itself where only Claude Code was told it. An earlier version's handover left no such
    /// record, so the name of a session it linked counts as nobody's until it is renamed.
    pub fn given_name(&self, id: &str) -> Option<&str> {
        let entry = &self.data["sessions"][id];
        let linked = || self.parent(id).is_some() || self.handover_from(id).is_some();
        match (self.name(id), entry["givenName"].as_str()) {
            (_, Some("")) => None,
            (Some(_), None) if linked() => None,
            (name, given) => name.or(given),
        }
    }

    /// Early links can belong to interrupted handovers. Only a confirmed cut has this mark.
    pub fn completed_handover(&self, id: &str) -> Option<(&str, Option<u8>)> {
        let done = &self.data["sessions"][id]["completedHandover"];
        let from = done["from"].as_str()?;
        self.parent(id)?
            .eq_ignore_ascii_case(from)
            .then(|| (from, done["percent"].as_u64().filter(|&p| p <= 100).map(|p| p as u8)))
    }

    pub fn complete_handover(&mut self, id: &str, from: &str, percent: Option<u8>) {
        if self.parent(id).is_some_and(|p| p.eq_ignore_ascii_case(from)) {
            self.set("sessions", id, "completedHandover", json!({"from": from, "percent": percent}));
        }
    }

    pub fn confirm_handover_rename(&mut self, id: &str, rename: HandoverRename<'_>) -> bool {
        if self.completed_handover(id).is_none() {
            return false;
        }
        let done = &mut self.data["sessions"][id]["completedHandover"];
        done["rename"] = match rename {
            HandoverRename::Terminal(r) => json!({"name": r.name, "command": r.command,
                "output": r.reply.offset, "block": r.reply.block, "uuid": r.uuid}),
            HandoverRename::Stream { name, request_id } => json!({"name": name, "requestId": request_id}),
        };
        true
    }

    pub fn handover_rename(&self, id: &str) -> Option<HandoverRename<'_>> {
        self.completed_handover(id)?;
        let r = &self.data["sessions"][id]["completedHandover"]["rename"];
        let name = r["name"].as_str()?;
        if let Some(request_id) = r["requestId"].as_str() {
            return Some(HandoverRename::Stream { name, request_id });
        }
        Some(HandoverRename::Terminal(RenameConfirmation {
            name,
            command: r["command"].as_u64()?,
            reply: ItemId { offset: r["output"].as_u64()?, block: r["block"].as_u64()?.try_into().ok()? },
            uuid: r["uuid"].as_str()?,
        }))
    }

    pub fn handover_from(&self, id: &str) -> Option<&str> {
        self.data["sessions"][id]["handoverFrom"].as_str()
    }

    pub fn parent(&self, id: &str) -> Option<&str> {
        self.data["sessions"][id]["parentSessionId"]
            .as_str()
            .filter(|p| valid_link_id(p) && !p.eq_ignore_ascii_case(id))
    }

    /// Every recorded `(session_id, parent_session_id)` pair, validated and normalised (UUIDs
    /// lowercased, native ids kept exact). Entries whose keys collide with conflicting parents
    /// are dropped as ambiguous.
    pub fn parent_links(&self) -> std::collections::BTreeMap<String, String> {
        let mut map: std::collections::BTreeMap<String, Option<String>> = std::collections::BTreeMap::new();
        for (id, entry) in self.data["sessions"].as_object().into_iter().flatten() {
            if !valid_link_id(id) {
                continue;
            }
            let parent = entry["parentSessionId"]
                .as_str()
                .filter(|p| valid_link_id(p) && !p.eq_ignore_ascii_case(id))
                .map(normalise_link_id);
            map.entry(normalise_link_id(id))
                .and_modify(|existing| {
                    if *existing != parent {
                        *existing = None;
                    }
                })
                .or_insert(parent);
        }
        map.into_iter().filter_map(|(id, parent)| Some((id, parent?))).collect()
    }

    pub fn set_parent(&mut self, id: &str, parent: &str) -> bool {
        valid_link_id(id)
            && valid_link_id(parent)
            && !id.eq_ignore_ascii_case(parent)
            && self.parent(id).is_none()
            && self.set("sessions", id, "parentSessionId", json!(normalise_link_id(parent)))
    }

    pub fn clear_parent(&mut self, id: &str) {
        self.clear_session_key(id, "parentSessionId");
    }

    /// The folder session `id` was moved to with "Continue in another folder". Claude Code names
    /// a new folder only in the records written there, and the list reads a session's folder
    /// from its first records, so the move is kept here.
    pub fn folder(&self, id: &str) -> Option<&str> {
        self.data["sessions"][id]["folder"].as_str().filter(|s| !s.is_empty())
    }

    /// Native transcripts stay under the first working folder, even after repeated moves.
    pub fn native_origin(&self, id: &str) -> Option<&Path> {
        self.data["sessions"][id]["nativeOrigin"].as_str().map(Path::new)
    }

    /// The permission mode native session `id` had in its tab, as the window writes it.
    pub fn native_mode(&self, id: &str) -> Option<&Value> {
        self.data["sessions"][id].get("nativeMode").filter(|v| v.is_object())
    }

    pub fn set_native_mode(&mut self, id: &str, mode: Value) -> bool {
        crate::native_lock::valid_native_id(id) && self.set("sessions", id, "nativeMode", mode)
    }

    pub fn move_native(&mut self, id: &str, file: &Path, origin: &Path, folder: &Path) -> bool {
        self.session(id, file, "nativeOrigin", json!(origin));
        self.set_folder(id, file, folder)
    }

    /// Reverts a persisted [`Self::move_native`] mark change explicitly (recording dirty edits
    /// so `Marks::save` overwrites the moved values on disk instead of merging them back).
    pub fn revert_native_move(
        &mut self,
        id: &str,
        file: &Path,
        prev_folder: Option<&str>,
        prev_origin: Option<&Path>,
    ) -> bool {
        match prev_folder {
            Some(folder) => {
                self.session(id, file, "folder", json!(folder));
            }
            None => self.clear_session_key(id, "folder"),
        }
        match prev_origin {
            Some(origin) => {
                self.session(id, file, "nativeOrigin", json!(origin));
            }
            None => self.clear_session_key(id, "nativeOrigin"),
        }
        true
    }

    pub fn set_folder(&mut self, id: &str, file: &Path, folder: &Path) -> bool {
        self.session(id, file, "folder", json!(folder.to_string_lossy()))
    }

    pub fn topic(&self, id: &str) -> Option<&str> {
        crate::grouping::valid_topic(self.data["sessions"][id]["topic"].as_str()?)
    }

    pub fn set_topic(&mut self, id: &str, file: &Path, topic: &str) -> bool {
        if !topic.trim().is_empty() && crate::grouping::valid_topic(topic).is_none() {
            return false;
        }
        let topic = crate::grouping::valid_topic(topic).map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "));
        self.session(id, file, "topic", json!(topic))
    }

    pub fn set_handover_from(&mut self, id: &str, name: &str) -> bool {
        self.set("sessions", id, "handoverFrom", json!(name))
    }

    pub fn clear_handover_from(&mut self, id: &str) {
        self.clear_session_key(id, "handoverFrom");
    }

    pub fn continuation_marks(&self, id: &str) -> ContinuationMarks {
        ContinuationMarks(LINK_FIELDS.map(|key| self.data["sessions"][id].get(key).cloned()))
    }

    /// Undo the job's changes only while they still have the values it installed.
    pub fn undo_continuation(&mut self, id: &str, before: &ContinuationMarks, after: &ContinuationMarks) {
        for (i, key) in LINK_FIELDS.into_iter().enumerate() {
            if before.0[i] != after.0[i] && self.data["sessions"][id].get(key) == after.0[i].as_ref() {
                match &before.0[i] {
                    Some(value) => _ = self.set("sessions", id, key, value.clone()),
                    None => self.clear_session_key(id, key),
                }
            }
        }
    }

    /// The goal Claude Switch keeps for session `id` (`goal`): its text only. Whether it is
    /// running is the window's, so a goal read back from here starts paused.
    pub fn goal(&self, id: &str) -> Option<&str> {
        self.data["sessions"][id]["goal"].as_str().filter(|goal| !goal.trim().is_empty())
    }

    /// Native session ids use the OpenCode form. Only the text survives restart.
    pub fn set_native_goal(&mut self, id: &str, text: &str) -> bool {
        id.starts_with("ses_")
            && crate::goal::clean(text).is_some_and(|goal| self.set("sessions", id, "goal", json!(goal)))
    }

    pub fn set_goal(&mut self, id: &str, goal: &str) -> bool {
        crate::launch::validate_session_id(id).is_ok()
            && crate::goal::clean(goal).is_some_and(|goal| self.set("sessions", id, "goal", json!(goal)))
    }

    pub fn clear_goal(&mut self, id: &str) -> bool {
        let had = self.data["sessions"][id].get("goal").is_some();
        self.clear_session_key(id, "goal");
        had
    }

    /// What Switch did about the usage limit in session `id` (`limit::Tracker::saved`): the
    /// cancel and the continues, so a restart neither forgets a cancel nor sends again.
    pub fn limit(&self, id: &str) -> Option<&Value> {
        self.data["sessions"][id].get("usageLimit").filter(|v| v.is_object())
    }

    /// Keeps (or with `None` forgets) what [`limit`](Self::limit) reads. Whether it changed.
    pub fn set_limit(&mut self, id: &str, value: Option<Value>) -> bool {
        match value {
            Some(v) => crate::launch::validate_session_id(id).is_ok() && self.set("sessions", id, "usageLimit", v),
            None => {
                let had = self.data["sessions"][id].get("usageLimit").is_some();
                self.clear_session_key(id, "usageLimit");
                had
            }
        }
    }

    /// The session a handover continued this one in, once it was handed over.
    pub fn handed_over_to(&self, id: &str) -> Option<&str> {
        self.data["sessions"][id]["handedOverTo"]
            .as_str()
            .filter(|to| valid_link_id(to) && !to.eq_ignore_ascii_case(id))
    }

    pub fn set_handed_over_to(&mut self, id: &str, to: &str) -> bool {
        valid_link_id(id)
            && valid_link_id(to)
            && !id.eq_ignore_ascii_case(to)
            && self.set("sessions", id, "handedOverTo", json!(normalise_link_id(to)))
    }

    pub fn clear_handed_over_to(&mut self, id: &str) {
        self.clear_session_key(id, "handedOverTo");
        self.clear_session_key(id, "handedOverCoverage");
    }

    /// The covered transcript boundary recorded with `handedOverTo` for session `id`.
    pub fn handed_over_coverage(&self, id: &str) -> Option<crate::handed_over::Coverage> {
        let obj = self.data["sessions"][id]["handedOverCoverage"].as_object()?;
        let successor = obj.get("successor")?.as_str()?;
        if !valid_link_id(successor) {
            return None;
        }
        let file = obj.get("file")?.as_str().filter(|s| !s.is_empty())?;
        let covered_bytes = obj.get("coveredBytes")?.as_u64()?;
        let digest = obj.get("digest")?.as_str().filter(|d| d.len() == 64)?;
        let skill_tail = obj.get("skillTail").and_then(Value::as_bool).unwrap_or(false);
        Some(crate::handed_over::Coverage {
            successor: normalise_link_id(successor),
            file: std::path::PathBuf::from(file),
            covered_bytes,
            digest: digest.to_ascii_lowercase(),
            skill_tail,
            prompt_digest: obj.get("promptDigest").and_then(Value::as_str).map(str::to_owned),
        })
    }

    pub fn set_handed_over_coverage(&mut self, id: &str, coverage: &crate::handed_over::Coverage) -> bool {
        valid_link_id(id)
            && valid_link_id(&coverage.successor)
            && self.set(
                "sessions",
                id,
                "handedOverCoverage",
                json!({
                    "successor": normalise_link_id(&coverage.successor),
                    "file": coverage.file.to_string_lossy(),
                    "coveredBytes": coverage.covered_bytes,
                    "digest": coverage.digest.to_ascii_lowercase(),
                    "skillTail": coverage.skill_tail,
                    "promptDigest": coverage.prompt_digest,
                }),
            )
    }

    pub fn clear_handed_over_coverage(&mut self, id: &str) {
        self.clear_session_key(id, "handedOverCoverage");
    }

    /// Names reserved for new handovers not yet visible in the index. Never overrides a native title.
    pub fn handover_launch_names(&self, now_ms: u64) -> impl Iterator<Item = (&str, &str)> {
        self.data["sessions"].as_object().into_iter().flatten().filter_map(move |(id, entry)| {
            let reservation = &entry["handoverLaunchName"];
            let at = reservation["at"].as_u64()?;
            (now_ms.saturating_sub(at) < 120_000).then_some((id.as_str(), reservation["name"].as_str()?))
        })
    }

    pub fn set_handover_launch_name(&mut self, id: &str, name: &str, now_ms: u64) -> bool {
        valid_link_id(id)
            && self.data["sessions"][id].get("handoverLaunchName").is_none()
            && self.set("sessions", id, "handoverLaunchName", json!({"name": name, "at": now_ms}))
    }

    pub fn set_launch_percent(&mut self, id: &str, percent: u8) {
        self.set("sessions", id, "launchPercent", json!(percent));
    }

    pub fn clear_handover_launch_name(&mut self, id: &str) {
        self.clear_session_key(id, "handoverLaunchName");
    }

    fn clear_session_key(&mut self, id: &str, key: &str) {
        if let Some(sessions) = self.data["sessions"].as_object_mut()
            && let Some(entry) = sessions.get_mut(id).and_then(Value::as_object_mut)
        {
            entry.remove(key);
            if entry.is_empty() {
                sessions.remove(id);
            }
        }
    }

    /// Forgets session `id`: its own entry (name, topic, pin, hide, archive, seen time,
    /// handover links) goes. Other sessions' entries are kept, even those that name it. True
    /// when there was an entry.
    pub fn forget(&mut self, id: &str) -> bool {
        let Some(sessions) = self.data["sessions"].as_object_mut() else { return false };
        let before = sessions.len();
        sessions.retain(|key, _| !key.eq_ignore_ascii_case(id));
        sessions.len() != before
    }

    /// How many sessions have an entry.
    pub fn session_count(&self) -> usize {
        self.data["sessions"].as_object().map_or(0, serde_json::Map::len)
    }

    /// The sessions whose entries are left behind (Housekeeping): `present` does not know the id
    /// (no transcript of it in any account) and the transcript the entry names is gone from disk.
    /// An entry that names no transcript, or that waits for a handover's new session to appear, is
    /// never listed: its session may still be written.
    pub fn stale(&self, present: &dyn Fn(&str) -> bool) -> Vec<String> {
        let Some(sessions) = self.data["sessions"].as_object() else { return Vec::new() };
        let mut ids: Vec<String> =
            sessions.iter().filter(|(id, entry)| is_stale(id, entry, present)).map(|(id, _)| id.clone()).collect();
        ids.sort_unstable();
        ids
    }

    /// Drops `id`'s marks (name, topic, pin, hide, archive, etc.), keeping only its bare
    /// `parentSessionId` link when another session names `id` as its `parentSessionId` so
    /// multi-hop handover lineage (`A -> B -> C`) survives recycling `B`.
    pub fn forget_or_keep_parent(&mut self, id: &str) -> bool {
        let links = self.parent_links();
        let has_child = links.values().any(|parent| parent.eq_ignore_ascii_case(id));
        let parent = has_child.then(|| links.get(&id.to_ascii_lowercase()).cloned()).flatten();
        let Some(sessions) = self.data["sessions"].as_object_mut() else { return false };
        let before = sessions.clone();
        sessions.retain(|key, _| !key.eq_ignore_ascii_case(id));
        if let Some(parent) = parent {
            sessions.insert(id.to_ascii_lowercase(), json!({ "parentSessionId": parent }));
        }
        *sessions != before
    }

    /// Forgets recycled session `id` under the marks lock against the current file on disk: if
    /// any session names `id` as its `parentSessionId`, keeps only `id`'s bare `parentSessionId`
    /// link; otherwise forgets `id` completely. Refuses without modifying anything if the lock is
    /// busy or the disk file cannot be read/merged.
    pub fn forget_recycled(&mut self, roots: &Roots, id: &str) -> Result<bool, Refusal> {
        let path = path(roots);
        let _lock = lock_beside(&path)?;
        self.take_disk(&path)?;
        let mut next = self.clone();
        let changed = next.forget_or_keep_parent(id);
        if changed {
            next.write_locked(&path)?;
            *self = next;
        }
        Ok(changed)
    }

    pub fn pinned(&self, id: &str) -> bool {
        self.data["sessions"][id]["pinned"] == true
    }

    pub fn hidden(&self, id: &str) -> bool {
        self.data["sessions"][id]["hidden"] == true
    }

    pub fn folder_hidden(&self, key: &str) -> bool {
        self.data["folders"][key]["hidden"] == true
    }

    pub fn archived_at(&self, id: &str) -> Option<u64> {
        self.data["sessions"][id]["archivedMs"].as_u64()
    }

    pub fn archive(&mut self, id: &str, file: &Path, at: Option<u64>) -> bool {
        if at.is_some() && (self.pinned(id) || self.archived_at(id).is_some()) {
            return false;
        }
        self.session(id, file, "archivedMs", json!(at))
    }

    pub fn clear_archive(&mut self) -> usize {
        let Some(entries) = self.data["sessions"].as_object_mut() else { return 0 };
        entries
            .values_mut()
            .filter_map(Value::as_object_mut)
            .map(|entry| {
                if entry.get("archivedMs").is_some_and(Value::is_u64) {
                    entry.remove("archivedMs");
                    1
                } else {
                    0
                }
            })
            .sum()
    }

    pub fn folder_default(&self, key: &str) -> Option<(&str, crate::App)> {
        crate::folder_defaults::decode(&self.data["folders"][key]["openDefault"])
    }

    pub fn folder_default_parts(&self, key: &str) -> Option<(Option<&str>, crate::App)> {
        crate::folder_defaults::decode_parts(&self.data["folders"][key]["openDefault"])
    }

    pub fn set_folder_default(&mut self, key: &str, value: Option<(&str, crate::App)>) -> bool {
        !key.is_empty() && self.set("folders", key, "openDefault", crate::folder_defaults::encode(value))
    }

    pub fn set_folder_default_parts(&mut self, key: &str, value: Option<(Option<&str>, crate::App)>) -> bool {
        !key.is_empty() && self.set("folders", key, "openDefault", crate::folder_defaults::encode_parts(value))
    }

    pub fn unseen(&self, id: &str, modified: u64) -> bool {
        modified > self.data["sessions"][id]["seenMs"].as_u64().unwrap_or(0)
    }

    fn set(&mut self, group: &str, key: &str, field: &str, value: Value) -> bool {
        if self.data[group][key][field] == value || self.data[group].get(key).is_some_and(|v| !v.is_object()) {
            return false;
        }
        self.data[group][key][field] = value;
        true
    }

    fn session(&mut self, id: &str, file: &Path, field: &str, value: Value) -> bool {
        if !self.set("sessions", id, field, value) {
            return false;
        }
        if let Some(file) = file.to_str().filter(|_| file.is_absolute()) {
            self.set("sessions", id, "file", json!(file));
        }
        true
    }

    /// Session `id` was opened in a tab by Switch in JSON mode (docs/JSON-MODE.md, "The session
    /// list"): its transcript starts with `entrypoint:"sdk-cli"`, which alone would list it as a
    /// worker. Whether the mark is (now) set.
    pub fn set_opened_in_tab(&mut self, id: &str, file: &Path) -> bool {
        self.opened_in_tab(id) || self.session(id, file, "openedInTab", json!(true))
    }

    pub fn opened_in_tab(&self, id: &str) -> bool {
        self.data["sessions"][id]["openedInTab"] == true
    }

    /// The user names the session (blank: takes the name back).
    pub fn rename(&mut self, id: &str, file: &Path, name: &str) -> bool {
        let entry = &self.data["sessions"][id];
        let linked = ["givenName", "parentSessionId", "handoverFrom"].iter().any(|key| entry.get(key).is_some());
        let given = linked && self.set_given_name(id, name);
        self.session(id, file, "name", json!(name.trim())) | given
    }

    /// The name a handover or copy brings along; `given`: the user gave it ([`Self::given_name`]).
    pub fn carry_name(&mut self, id: &str, file: &Path, name: &str, given: bool) -> bool {
        let given = self.set_given_name(id, if given { name } else { "" });
        self.session(id, file, "name", json!(name.trim())) | given
    }

    /// Whose name the session has, where Switch keeps no name of its own for it.
    pub fn set_given_name(&mut self, id: &str, name: &str) -> bool {
        self.set("sessions", id, "givenName", json!(name.trim()))
    }

    pub fn pin(&mut self, id: &str, file: &Path, pinned: bool) -> bool {
        self.session(id, file, "pinned", json!(pinned))
    }

    /// A new CLI has an allocated UUID but no transcript yet. Remember where it must appear;
    /// do not take the pin off a visible session to put it on one that may never exist.
    pub fn await_handover_pin(&mut self, id: &str, file: &Path) -> bool {
        self.session(id, file, "pendingPinFile", json!(file))
    }

    pub fn awaits_handover_pin(&self, id: &str, file: &Path) -> bool {
        self.data["sessions"][id]["pendingPinFile"].as_str().map(Path::new) == Some(file)
    }

    pub fn has_pending_handover_pin(&self, id: &str) -> bool {
        self.data["sessions"][id].get("pendingPinFile").is_some_and(Value::is_string)
    }

    /// Re-read, judge the pin, and move it under the same lock. A second window or a restart
    /// may have completed the move, or the user may have removed the pin in between.
    pub fn finish_handover_pin(&mut self, roots: &Roots, id: &str, file: &Path) -> Result<(), Refusal> {
        let path = path(roots);
        let _lock = lock_beside(&path)?;
        self.take_disk(&path)?;
        if !self.awaits_handover_pin(id, file) {
            return Ok(());
        }
        let mut next = self.clone();
        if let Some(old) = self.parent(id)
            && self.handed_over_to(old) == Some(id)
            && self.pinned(old)
            && (next.pinned(id) || next.pin(id, file, true))
        {
            next.pin(old, Path::new(""), false);
        }
        if let Some(parent) = self.parent(id) {
            let percent = self.data["sessions"][id]["launchPercent"].as_u64().and_then(|p| u8::try_from(p).ok());
            next.complete_handover(id, parent, percent);
        }
        next.clear_session_key(id, "launchPercent");
        next.clear_session_key(id, "pendingPinFile");
        next.write_locked(&path)?;
        *self = next;
        Ok(())
    }

    /// Clears a legacy `pendingPinFile` reservation on a native-involved handover without moving
    /// the original session's pin (Item 7).
    pub fn clear_handover_pin(&mut self, roots: &Roots, id: &str) -> Result<(), Refusal> {
        let path = path(roots);
        let _lock = lock_beside(&path)?;
        self.take_disk(&path)?;
        if !self.has_pending_handover_pin(id) {
            return Ok(());
        }
        let mut next = self.clone();
        next.clear_session_key(id, "launchPercent");
        next.clear_session_key(id, "pendingPinFile");
        next.write_locked(&path)?;
        *self = next;
        Ok(())
    }

    /// Puts session `id`'s own entry back as it is in `before`, gone when it has none there: the
    /// undo for marks set on a session that then never started. Other entries are not touched.
    pub fn restore_entry(&mut self, id: &str, before: &Marks) {
        let Some(sessions) = self.data.get_mut("sessions").and_then(Value::as_object_mut) else { return };
        match before.data["sessions"].get(id) {
            Some(entry) => _ = sessions.insert(id.to_owned(), entry.clone()),
            None => _ = sessions.remove(id),
        }
    }

    pub fn hide(&mut self, id: &str, file: &Path, hidden: bool) -> bool {
        self.session(id, file, "hidden", json!(hidden))
    }

    pub fn hide_folder(&mut self, key: &str, hidden: bool) -> bool {
        self.set("folders", key, "hidden", json!(hidden))
    }

    pub fn see(&mut self, id: &str, file: &Path, modified: u64) -> bool {
        self.unseen(id, modified) && self.session(id, file, "seenMs", json!(modified))
    }

    /// Only forget a known transcript after at least 90 days of observed absence.
    /// `found` includes unfiltered sessions; an inaccessible file isn't evidence of deletion.
    pub fn prune<'a>(&mut self, found: impl IntoIterator<Item = (&'a str, &'a Path)>, now_ms: u64) -> bool {
        let Some(marks) = self.data.get_mut("sessions").and_then(Value::as_object_mut) else { return false };
        let mut changed = false;
        let mut present = std::collections::HashSet::new();
        for (id, file) in found {
            let Some(entry) = marks.get_mut(id).and_then(Value::as_object_mut) else { continue };
            present.insert(id);
            if let Some(path) = file.to_str().filter(|_| file.is_absolute())
                && entry.get("file").and_then(Value::as_str) != Some(path)
            {
                entry.insert("file".into(), json!(path));
                changed = true;
            }
        }
        marks.retain(|id, entry| {
            let Some(entry) = entry.as_object_mut() else { return true };
            let Some(file) = entry.get("file").and_then(Value::as_str).map(Path::new) else { return true };
            let missing = !present.contains(id.as_str())
                && file.is_absolute()
                && std::fs::metadata(file).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            if !missing {
                changed |= entry.remove("missingSinceMs").is_some();
                return true;
            }
            if let Some(since) = entry.get("missingSinceMs").and_then(Value::as_u64) {
                let keep = now_ms.saturating_sub(since) < RETAIN_MS;
                changed |= !keep;
                keep
            } else {
                entry.insert("missingSinceMs".into(), json!(now_ms));
                changed = true;
                true
            }
        });
        changed
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn adopting_a_save_keeps_the_changes_made_while_it_ran() {
        let file = Path::new("/t/a.jsonl");
        let mut here = Marks::default();
        here.rename("a", file, "Sent");
        let sent = here.clone();
        // The save took in another window's mark and wrote both.
        let mut saved = sent.clone();
        saved.data["sessions"]["b"] = json!({"name": "Theirs"});
        saved.base = saved.data.clone();
        saved.original = Some(b"written".to_vec());
        // Meanwhile, here: a pin, and the same name changed again.
        here.pin("a", file, true);
        here.rename("a", file, "Newer");
        here.adopt(&sent, saved.clone());
        assert_eq!((here.name("a"), here.pinned("a"), here.name("b")), (Some("Newer"), true, Some("Theirs")));
        assert_eq!(here.original, saved.original);
        assert_ne!(here.data, here.base, "the newer changes are still to be saved");
        // Nothing changed meanwhile: the save's result is taken whole.
        let mut quiet = sent.clone();
        quiet.adopt(&sent, saved.clone());
        assert_eq!(quiet.data, saved.data);
    }

    #[test]
    fn unchanged_but_damaged_hidden_marks_do_not_authorize_batch_naming() {
        let t = TempDir::new("marks-privacy");
        let roots = t.roots();
        put(&path(&roots), r#"{"sessions":{"s":{"hidden":"yes"}}}"#);
        assert!(!Marks::load(&roots).unwrap().unchanged(&roots));
    }

    #[cfg(unix)]
    #[test]
    fn inventory_can_read_a_read_only_marks_file() {
        use std::os::unix::fs::PermissionsExt as _;

        let t = TempDir::new("marks-read-only");
        let roots = t.roots();
        let file = path(&roots);
        put(&file, r#"{"sessions":{"s":{"name":"Saved name"}}}"#);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
        let inventory = Marks::load_for_inventory(&roots).unwrap();
        assert_eq!(inventory.name("s"), Some("Saved name"));
        assert!(Marks::load(&roots).is_err());
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o444);
    }
    #[test]
    fn the_usage_limits_record_is_kept_per_session_and_cleared_without_leaving_an_empty_entry() {
        let t = TempDir::new("marks-limit");
        let roots = t.roots();
        let mut marks = Marks::default();
        let a = "aaaaaaaa-0000-4000-8000-000000000001";
        assert!(marks.set_limit(a, Some(json!({"cancelled": 100}))));
        assert!(!marks.set_limit(a, Some(json!({"cancelled": 100}))), "unchanged");
        assert!(!marks.set_limit("not an id", Some(json!({"cancelled": 1}))));
        marks.save(&roots).unwrap();
        let mut read = Marks::load(&roots).unwrap();
        assert_eq!(read.limit(a), Some(&json!({"cancelled": 100})));
        assert!(read.set_limit(a, None) && !read.set_limit(a, None));
        assert_eq!(read.data, json!({"sessions": {}}));
    }

    #[test]
    fn a_goal_is_kept_per_session_as_one_clean_line_and_cleared_without_leaving_an_empty_entry() {
        let (a, b) = ("aaaaaaaa-0000-4000-8000-000000000001", "bbbbbbbb-0000-4000-8000-000000000002");
        let t = TempDir::new("marks-goal");
        let roots = t.roots();
        let mut marks = Marks::default();
        assert!(marks.set_goal(a, "  Make the\nsuite green "));
        assert!(!marks.set_goal(a, "Make the suite green"), "unchanged");
        assert!(!marks.set_goal(a, " \n") && !marks.set_goal("not an id", "x"));
        marks.save(&roots).unwrap();
        let mut read = Marks::load(&roots).unwrap();
        assert_eq!((read.goal(a), read.goal(b)), (Some("Make the suite green"), None));
        assert!(read.clear_goal(a) && !read.clear_goal(a));
        assert_eq!(read.data, json!({"sessions": {}}));
    }

    #[test]
    fn marks_compare_and_replace_refuses_when_another_handle_holds_the_lock() {
        let t = crate::util::testing::TempDir::new("marks-locked");
        let roots = t.roots();
        let lock = lock_beside(&path(&roots)).unwrap();
        let mut marks = Marks::default();
        assert!(marks.save(&roots).is_err());
        assert!(!path(&roots).exists());
        drop(lock);
        marks.save(&roots).unwrap();
        assert_eq!(marks.original.as_deref(), Some(std::fs::read(path(&roots)).unwrap().as_slice()));
    }
    use super::*;
    use crate::util::testing::{TempDir, put};

    #[test]
    fn a_handover_rename_with_missing_or_mistyped_fields_reads_as_none() {
        let (new, old) = ("aaaaaaaa-0000-4000-8000-000000000001", "bbbbbbbb-0000-4000-8000-000000000002");
        let mut m = Marks::default();
        assert!(m.handover_rename(new).is_none(), "no handover at all");
        assert!(m.set_parent(new, old));
        m.complete_handover(new, old, Some(46));
        assert!(m.handover_rename(new).is_none(), "no rename yet");
        let base = json!({"name":"Next","command":10,"output":20,"block":0,"uuid":old});
        let set = |m: &mut Marks, r: Value| m.data["sessions"][new]["completedHandover"]["rename"] = r;
        set(&mut m, base.clone());
        assert!(matches!(m.handover_rename(new),
            Some(HandoverRename::Terminal(r)) if r.name == "Next" && r.command == 10 && r.reply.offset == 20));
        for key in ["name", "command", "output", "block", "uuid"] {
            let mut missing = base.clone();
            missing.as_object_mut().unwrap().remove(key);
            set(&mut m, missing);
            assert!(m.handover_rename(new).is_none(), "missing {key}");
            let mut wrong = base.clone();
            wrong[key] = if key == "name" || key == "uuid" { json!(5) } else { json!("5") };
            set(&mut m, wrong);
            assert!(m.handover_rename(new).is_none(), "mistyped {key}");
        }
        let mut negative = base.clone();
        negative["block"] = json!(-1);
        set(&mut m, negative);
        assert!(m.handover_rename(new).is_none(), "a negative block");
        set(&mut m, json!({"name":"Next","requestId":"r1"}));
        assert!(matches!(m.handover_rename(new), Some(HandoverRename::Stream { name: "Next", request_id: "r1" })));
        set(&mut m, json!({"name":"Next","requestId":7}));
        assert!(
            m.handover_rename(new).is_none(),
            "a mistyped request id falls to the terminal form, which lacks fields"
        );
    }

    #[test]
    fn round_trip_preserves_unknowns_and_never_touches_transcripts() {
        let t = TempDir::new("marks");
        let roots = t.roots();
        let file = t.0.join("transcript.jsonl");
        put(&file, "private transcript");
        put(&path(&roots), r#"{"extra":42,"sessions":{"s":{"future":true},"broken":5}}"#);
        let mut m = Marks::load(&roots).unwrap();
        assert!(m.rename("s", &file, "  New name  "));
        assert!(m.pin("s", &file, true));
        assert!(m.hide("s", &file, true));
        assert!(m.hide_folder("folder", true));
        assert!(m.see("s", &file, 10));
        assert!(!m.rename("broken", &file, "don't overwrite"));
        m.save(&roots).unwrap();
        let mut m = Marks::load(&roots).unwrap();
        assert_eq!(m.name("s"), Some("New name"));
        assert!(m.pinned("s") && m.hidden("s") && m.folder_hidden("folder"));
        assert!(!m.unseen("s", 10) && m.unseen("s", 11));
        assert_eq!(m.data["extra"], 42);
        assert_eq!(m.data["sessions"]["s"]["future"], true);
        assert_eq!(m.data["sessions"]["broken"], 5);
        assert!(m.rename("s", &file, ""));
        assert_eq!(m.name("s"), None);
        assert_eq!(std::fs::read_to_string(file).unwrap(), "private transcript");
    }

    #[test]
    fn damage_and_concurrent_replacement_do_not_get_overwritten() {
        let t = TempDir::new("marks-broken");
        let roots = t.roots();
        let mut m = Marks::load(&roots).unwrap();
        put(&path(&roots), r#"{"sessions":1,"folders":{"keep":true}}"#);
        assert!(Marks::load(&roots).is_err());
        assert!(m.save(&roots).is_err());
        assert_eq!(std::fs::read_to_string(path(&roots)).unwrap(), r#"{"sessions":1,"folders":{"keep":true}}"#);
    }

    #[test]
    fn a_session_pruned_in_one_window_and_seen_in_the_other_never_becomes_null() {
        // The reviewer's case: one window prunes a session and saves; the other, loaded before,
        // sees it and saves. The merge wrote "a": null, which then refused every mark for it.
        let t = TempDir::new("marks-null");
        let roots = t.roots();
        let gone = t.0.join("gone.jsonl");
        let old = 1_000;
        put(&path(&roots), &json!({"sessions": {"a": {"file": gone, "seenMs": 1, "missingSinceMs": old}}}).to_string());
        let mut one = Marks::load(&roots).unwrap();
        let mut two = Marks::load(&roots).unwrap();
        assert!(one.prune([], old + RETAIN_MS));
        one.save(&roots).unwrap();
        assert!(two.see("a", &gone, 7));
        two.save(&roots).unwrap();
        let disk: Value = serde_json::from_slice(&std::fs::read(path(&roots)).unwrap()).unwrap();
        assert!(disk["sessions"].get("a").is_none_or(Value::is_object), "{disk}");
        for mut m in [two, Marks::load(&roots).unwrap()] {
            assert!(m.pin("a", &gone, true) && m.rename("a", &gone, "Back"), "marks work again");
            assert!(m.data["sessions"]["a"].is_object());
        }
    }

    #[test]
    fn a_null_entry_left_by_an_earlier_version_is_repaired_on_load() {
        let t = TempDir::new("marks-null-load");
        let roots = t.roots();
        let file = t.0.join("a.jsonl");
        put(&path(&roots), r#"{"sessions":{"a":null,"b":{"name":"B"},"odd":5},"folders":{"C:/w":null}}"#);
        let mut m = Marks::load(&roots).unwrap();
        assert!(m.pin("a", &file, true) && m.hide_folder("C:/w", true));
        assert_eq!((m.name("b"), &m.data["sessions"]["odd"]), (Some("B"), &json!(5)), "the rest is kept");
        m.save(&roots).unwrap();
        assert!(Marks::load(&roots).unwrap().pinned("a"));
    }

    #[test]
    fn two_windows_keep_each_others_changes_and_refuse_only_the_same_field() {
        let t = TempDir::new("marks-two");
        let roots = t.roots();
        let file = t.0.join("a.jsonl");
        let mut one = Marks::load(&roots).unwrap();
        let mut two = Marks::load(&roots).unwrap();
        one.rename("a", &file, "From one");
        one.save(&roots).unwrap();
        two.pin("a", &file, true);
        two.hide_folder("C:/w", true);
        two.see("a", &file, 5);
        two.save(&roots).expect("a different field of the same session saves");
        assert_eq!(two.name("a"), Some("From one"), "and this window now has the other's change");
        let back = Marks::load(&roots).unwrap();
        assert_eq!((back.name("a"), back.pinned("a"), back.folder_hidden("C:/w")), (Some("From one"), true, true));
        one.see("a", &file, 9);
        one.save(&roots).expect("seen times merge: the later one");
        assert!(!Marks::load(&roots).unwrap().unseen("a", 9));
        assert!(one.pinned("a"));
        two.rename("a", &file, "From two");
        one.rename("a", &file, "Also one");
        one.save(&roots).unwrap();
        let e = two.save(&roots).expect_err("both renamed the same session").to_string();
        assert!(e.contains("the name of session a") && !e.contains("Restart"), "{e}");
        assert_eq!(two.name("a"), Some("Also one"), "the other window's name is kept");
        assert_eq!(Marks::load(&roots).unwrap().name("a"), Some("Also one"));
        two.hide("a", &file, true);
        two.save(&roots).expect("after a conflict the next change saves");
        assert!(Marks::load(&roots).unwrap().hidden("a"));
    }

    #[test]
    fn refresh_takes_in_another_windows_marks_without_writing_and_keeps_unsaved_changes() {
        let t = TempDir::new("marks-refresh");
        let roots = t.roots();
        let file = t.0.join("a.jsonl");
        let mut one = Marks::load(&roots).unwrap();
        let mut two = Marks::load(&roots).unwrap();
        one.pin("a", &file, true);
        one.save(&roots).unwrap();
        let written = std::fs::read(path(&roots)).unwrap();
        two.rename("b", &file, "Unsaved");
        assert!(!two.pinned("a"));
        // Read only: another window in the middle of a write does not stop it.
        let lock = lock_beside(&path(&roots)).unwrap();
        two.refresh(&roots).unwrap();
        drop(lock);
        assert!(two.pinned("a"), "the other window's pin is seen");
        assert_eq!(two.name("b"), Some("Unsaved"), "this window's own change stays");
        assert_eq!(std::fs::read(path(&roots)).unwrap(), written, "nothing was written");
        two.refresh(&roots).unwrap();
        two.save(&roots).unwrap();
        let disk = Marks::load(&roots).unwrap();
        assert_eq!((disk.pinned("a"), disk.name("b")), (true, Some("Unsaved")));
        // The same field changed in both: the other window's value, and an error, as for a save.
        one.pin("a", &file, false);
        two.rename("a", &file, "Mine");
        one.rename("a", &file, "Theirs");
        one.save(&roots).unwrap();
        assert!(two.refresh(&roots).is_err());
        assert_eq!((two.name("a"), two.pinned("a")), (Some("Theirs"), false));
    }

    #[test]
    fn a_name_saved_with_a_handover_is_the_users_only_when_he_gave_it() {
        let file = Path::new("a.jsonl");
        let (old, new) = ("aaaaaaaa-0000-4000-8000-000000000001", "bbbbbbbb-0000-4000-8000-000000000002");
        let mut m = Marks::default();
        assert!(m.rename(old, file, "Mine"));
        assert_eq!((m.given_name(old), m.given_name(new)), (Some("Mine"), None));
        assert!(m.data["sessions"][old].get("givenName").is_none(), "a plain name needs no record");
        // As an earlier version left a handover: nobody knows whose name it is, until it is renamed.
        let before = m.continuation_marks(new);
        m.set_parent(new, old);
        m.data["sessions"][new]["name"] = json!("Suggested");
        assert_eq!((m.name(new), m.given_name(new)), (Some("Suggested"), None));
        assert!(m.rename(new, file, "Suggested"), "the same name, now given");
        assert_eq!(m.given_name(new), Some("Suggested"));
        for (given, whose) in [(false, None), (true, Some("Carried"))] {
            m.carry_name(new, file, "Carried", given);
            assert_eq!((m.name(new), m.given_name(new)), (Some("Carried"), whose));
        }
        m.rename(new, file, " ");
        assert_eq!((m.name(new), m.given_name(new)), (None, None), "taken back");
        // Only Claude Code was told the name.
        m.set_given_name(new, "Typed");
        assert_eq!((m.name(new), m.given_name(new)), (None, Some("Typed")));
        let after = m.continuation_marks(new);
        m.undo_continuation(new, &before, &after);
        assert_eq!((m.name(new), m.given_name(new), m.parent(new)), (None, None, None));
    }

    #[test]
    fn restoring_an_entry_takes_back_all_that_was_set_on_it_and_nothing_else() {
        let file = Path::new(r"C:\p\a.jsonl");
        let mut m = Marks::default();
        m.rename("kept", file, "Kept");
        let before = m.clone();
        m.set_handover_from("new", "Old");
        m.pin("new", file, true);
        m.rename("kept", file, "Renamed");
        m.restore_entry("new", &before);
        assert!(m.data["sessions"].get("new").is_none(), "{}", m.data);
        assert_eq!(m.name("kept"), Some("Renamed"), "another entry is not touched");
        m.restore_entry("kept", &before);
        assert_eq!(m.name("kept"), Some("Kept"));
        Marks::default().restore_entry("new", &before);
    }

    #[test]
    fn forgetting_a_session_removes_only_its_own_entry_and_saves_over_another_windows_change() {
        let t = TempDir::new("marks-forget");
        let roots = t.roots();
        let (gone, kept) = ("aaaaaaaa-0000-4000-8000-000000000001", "bbbbbbbb-0000-4000-8000-000000000002");
        let file = t.0.join("a.jsonl");
        let mut m = Marks::default();
        m.rename(gone, &file, "Gone");
        m.pin(gone, &file, true);
        m.set_topic(gone, &file, "Build");
        m.set_handed_over_to(gone, kept);
        m.set_parent(kept, gone);
        m.rename(kept, &file, "Kept");
        m.hide_folder("C:/w", true);
        m.save(&roots).unwrap();
        let mut other = Marks::load(&roots).unwrap();
        assert!(m.forget(&gone.to_ascii_uppercase()), "ids compare without case");
        assert!(!m.forget(gone), "nothing left to forget");
        assert!(!m.pinned(gone) && m.name(gone).is_none() && m.topic(gone).is_none());
        assert_eq!((m.name(kept), m.parent(kept)), (Some("Kept"), Some(gone)), "the other session's marks stay");
        other.hide("cccccccc-0000-4000-8000-000000000003", &file, true);
        other.save(&roots).unwrap();
        m.save(&roots).expect("another window's change elsewhere merges");
        let disk = Marks::load(&roots).unwrap();
        assert!(disk.data["sessions"].get(gone).is_none());
        assert!(disk.hidden("cccccccc-0000-4000-8000-000000000003") && disk.folder_hidden("C:/w"));
        assert_eq!(disk.name(kept), Some("Kept"));
    }

    #[test]
    fn a_moved_sessions_folder_is_kept_and_an_empty_one_is_none() {
        let mut m = Marks::default();
        let file = Path::new(r"C:\p\s.jsonl");
        assert_eq!(m.folder("s"), None);
        assert!(m.set_folder(
            "s",
            file,
            Path::new(
                r"C:\work
ew"
            )
        ));
        assert_eq!(
            m.folder("s"),
            Some(
                r"C:\work
ew"
            )
        );
        assert!(m.set_folder("s", file, Path::new("")));
        assert_eq!(m.folder("s"), None);
    }

    #[test]
    fn a_missing_transcript_has_a_full_grace_period() {
        let t = TempDir::new("marks-expire");
        let file = t.0.join("transcript.jsonl");
        let mut m = Marks::default();
        m.pin("s", &file, true);
        assert!(m.prune([], 10));
        assert!(!m.prune([], 10 + RETAIN_MS - 1));
        put(&file, "returned");
        assert!(m.prune([], 10 + RETAIN_MS));
        assert!(m.pinned("s"));
        std::fs::remove_file(file).unwrap();
        assert!(m.prune([], 20 + RETAIN_MS));
        assert!(m.prune([], 20 + 2 * RETAIN_MS));
        assert!(!m.pinned("s"));
    }

    #[test]
    fn forget_recycled_keeps_bare_parent_for_children_and_drops_childless_or_keeps_when_locked() {
        let t = TempDir::new("marks-forget-recycled");
        let roots = t.roots();
        let (a, b, c) = (
            "aaaaaaaa-0000-4000-8000-000000000001",
            "bbbbbbbb-0000-4000-8000-000000000002",
            "cccccccc-0000-4000-8000-000000000003",
        );
        let file = t.0.join("b.jsonl");

        // Window 1 loads B (with pin, name, topic and parent A) before Window 2 creates child C -> B.
        let mut w1 = Marks::default();
        w1.rename(b, &file, "Middle");
        w1.pin(b, &file, true);
        w1.set_topic(b, &file, "Work");
        assert!(w1.set_parent(b, a));
        w1.save(&roots).unwrap();

        let mut w2 = Marks::load(&roots).unwrap();
        assert!(w2.set_parent(c, b));
        w2.save(&roots).unwrap();

        // Busy marks lock: nothing is written and B's link stays intact.
        let lock = lock_beside(&path(&roots)).unwrap();
        assert!(w1.forget_recycled(&roots, b).is_err());
        assert_eq!(w1.parent(b), Some(a));
        drop(lock);
        assert_eq!(Marks::load(&roots).unwrap().parent(b), Some(a));

        // Once unlocked, w1 decides against disk under the lock, sees C, drops B's pin/name/topic
        // and keeps only B's bare parentSessionId link.
        assert!(w1.forget_recycled(&roots, b).unwrap());
        let disk = Marks::load(&roots).unwrap();
        assert_eq!(disk.parent(b), Some(a));
        assert_eq!(disk.name(b), None);
        assert!(!disk.pinned(b));
        assert_eq!(disk.topic(b), None);
        assert_eq!(disk.data["sessions"][b], json!({ "parentSessionId": a }));

        // Recycling C (which has no child) forgets C completely.
        assert!(w1.forget_recycled(&roots, c).unwrap());
        let disk = Marks::load(&roots).unwrap();
        assert!(disk.data["sessions"].get(c).is_none());
    }

    #[test]
    fn legacy_handover_receipt_entries_in_marks_load_without_error_and_are_ignored() {
        let t = TempDir::new("marks-legacy-receipt");
        let roots = t.roots();
        let marks_file = path(&roots);
        put(
            &marks_file,
            &json!({
                "sessions": {
                    "ses_dest_legacy": {
                        "name": "Kept title",
                        "parentSessionId": "ses_src_legacy",
                        "handoverFrom": "Source title",
                        "handoverReceipt": {
                            "state": "sent",
                            "sourceId": "ses_src_legacy",
                            "sourceFile": "src.jsonl",
                            "destinationId": "ses_dest_legacy",
                            "destinationFile": "dst.jsonl",
                            "destinationIsNative": true,
                            "expectedPromptDigest": "abc",
                            "goalSnapshot": { "kind": "present", "text": "Finish task", "active": true },
                            "hadPin": true,
                            "archiveOriginal": true
                        }
                    }
                }
            })
            .to_string(),
        );
        let mut loaded = Marks::load(&roots).expect("marks.json with legacy handoverReceipt must load cleanly");
        assert_eq!(loaded.name("ses_dest_legacy"), Some("Kept title"));
        assert_eq!(loaded.parent("ses_dest_legacy"), Some("ses_src_legacy"));
        assert_eq!(loaded.handover_from("ses_dest_legacy"), Some("Source title"));
        // Subsequent edits and saves succeed cleanly alongside the ignored legacy field.
        loaded.set_handed_over_to("ses_src_legacy", "ses_dest_legacy");
        loaded.save(&roots).unwrap();
        let reloaded = Marks::load(&roots).unwrap();
        assert_eq!(reloaded.handed_over_to("ses_src_legacy"), Some("ses_dest_legacy"));
    }
}
