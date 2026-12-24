//! Picture files belong to a single snapshot, including a secondary window's
//! recovery file. Publish bytes before the manifest and collect only after its
//! atomic rename, under the same lock. The in-memory baseline stays portable
//! when a secondary window's saved rows are absorbed into another snapshot.
use super::PromptText;
use claude_switch_core::transcript::Picture;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use claude_switch_core::{Refusal, read_bounded, write_recovery_file};

use serde_json::{Value, json};

const MAX_FILE: usize = 96 * 1024 * 1024;

pub(super) fn key(pic: &Picture) -> String {
    URL_SAFE_NO_PAD.encode(pic.digest().expect("OpenCode pictures have a digest"))
}

pub(super) fn valid(hash: &str) -> bool {
    hash.len() == 43 && hash.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn path(file: &Path, hash: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".picture-");
    name.push(hash);
    name.into()
}

fn visit<E>(rows: &mut [Value], mut picture: impl FnMut(&mut Value) -> Result<(), E>) -> Result<(), E> {
    for row in rows.iter_mut().filter(|r| r["kind"] == "opencode" || r["kind"] == "native") {
        let chat = if row["mode"] == "terminal" {
            let Some(parked) = row.get_mut("parkedChat") else { continue };
            parked
        } else {
            row
        };
        if let Some(files) = chat.get_mut("draftFiles").and_then(Value::as_array_mut) {
            for file in files {
                picture(file)?;
            }
        }
        for msg in chat.get_mut("unsent").and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(files) = msg.get_mut("files").and_then(Value::as_array_mut) {
                for file in files {
                    picture(file)?;
                }
            }
        }
    }
    Ok(())
}

/// One entry per digest, shared with the composer and in-flight sends.
pub(super) type Files = std::collections::BTreeMap<String, Picture>;
const MAX_TOTAL: usize = 1024 * 1024 * 1024;

pub(super) fn references(pictures: &[Picture], files: &mut Files) -> Value {
    Value::Array(
        pictures
            .iter()
            .map(|pic| {
                let hash = key(pic);
                files.entry(hash.clone()).or_insert_with(|| pic.clone());
                json!({"pictureSha256":hash, "mime":pic.media_type})
            })
            .collect(),
    )
}

pub(super) fn resolve(prompt: &mut PromptText, items: &Value, files: &Files) {
    let Some(parts) = items.as_array() else { return };
    if parts.iter().all(|v| v.get("pictureSha256").is_none()) {
        // Legacy snapshots used wire data URLs.
        prompt.load_files(items, true);
        return;
    }
    let resolved: Vec<Picture> = parts
        .iter()
        .filter_map(|item| {
            let mut pic = files.get(item["pictureSha256"].as_str()?)?.clone();
            pic.media_type = item["mime"].as_str()?.to_owned();
            Some(pic)
        })
        .collect();
    prompt.unavailable = resolved.len() < parts.len();
    prompt.pictures = resolved.into();
}

/// Whether `text` names a picture [`restore`] left out.
pub(super) fn missing(text: &str, files: &Files) -> bool {
    let mut missing = false;
    let _ = check(text, |hash, _| {
        missing |= !files.contains_key(hash);
        Ok(0)
    });
    missing
}

// Both directions charge every reference, even if multiple tabs share a file.
// Finish validation before creating files or replacing the previous snapshot.
fn check(text: &str, mut size: impl FnMut(&str, &str) -> io::Result<usize>) -> io::Result<()> {
    if !text.contains("\"pictureSha256\"") {
        return Ok(());
    }
    let mut rows: Vec<Value> = serde_json::from_str(text)?;
    let mut room = MAX_TOTAL;
    visit(&mut rows, |item| {
        let bad = || io::Error::other("Invalid saved picture");
        let Some(hash) = item.get("pictureSha256") else { return Ok(()) };
        let hash = hash.as_str().filter(|s| valid(s)).ok_or_else(bad)?;
        let mime = item["mime"].as_str().filter(|s| s.starts_with("image/") && s.len() <= 128).ok_or_else(bad)?;
        let len = size(hash, mime)?;
        if len > MAX_FILE {
            return Err(bad());
        }
        room = room
            .checked_sub(len)
            .ok_or_else(|| io::Error::other("Saved pictures exceed 1 GiB. The previous save was kept."))?;
        Ok(())
    })
}

pub(super) fn stage(file: &Path, text: &str, files: &Files) -> Result<BTreeSet<String>, Refusal> {
    let mut keep = BTreeSet::new();
    check(text, |hash, _| {
        let bytes =
            files.get(hash).and_then(Picture::bytes).ok_or_else(|| io::Error::other("Missing saved picture"))?;
        keep.insert(hash.to_owned());
        Ok(bytes.len())
    })
    .map_err(|e| Refusal::Io(e.to_string()))?;
    for hash in &keep {
        let bytes = files[hash].bytes().unwrap();
        let p = path(file, hash);
        if !fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
            || !read_bounded(&p, bytes.len()).is_ok_and(|old| old == bytes)
        {
            write_recovery_file(&p, bytes)?;
        }
    }
    Ok(keep)
}

/// The saved pictures, without one whose file is gone or damaged: its draft or message comes
/// back with its text and says that a picture is missing ([`resolve`]). A file that is there but
/// cannot be read just now is an error, so the load is tried again: saved over without it, it
/// would be removed.
pub(super) fn restore(file: &Path, text: &str) -> io::Result<Files> {
    let mut files = Files::new();
    check(text, |hash, mime| {
        if let Some(pic) = files.get(hash) {
            return Ok(pic.bytes().unwrap().len());
        }
        let p = path(file, hash);
        match fs::symlink_metadata(&p) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_FILE as u64 => {}
            Ok(_) => return Ok(0),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(io::Error::other(e)),
        }
        let bytes = read_bounded(&p, MAX_FILE).map_err(io::Error::other)?;
        let len = bytes.len();
        let pic = Picture::inline(mime, bytes);
        if key(&pic) != hash {
            return Ok(0);
        }
        files.insert(hash.to_owned(), pic);
        Ok(len)
    })?;
    Ok(files)
}

pub(super) fn cleanup(file: &Path, keep: &BTreeSet<String>) {
    let Some(name) = file.file_name().and_then(|n| n.to_str()) else { return };
    let prefix = format!("{name}.picture-");
    let Ok(entries) = fs::read_dir(file.parent().unwrap_or(Path::new("."))) else { return };
    for entry in entries.flatten() {
        if let Some(hash) = entry.file_name().to_str().and_then(|s| s.strip_prefix(&prefix))
            && valid(hash)
            && !keep.contains(hash)
            && entry.file_type().is_ok_and(|t| t.is_file())
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resume_tabs::disk;

    fn plan(pic: &Picture, n: usize) -> (String, Files) {
        let mut files = Files::new();
        use crate::opencode_chat::types::{DraftText, Unsent};
        use crate::resume_tabs::{Entry, encode_with, read_chat};
        let folder = std::env::temp_dir();
        let mut draft = read_chat(&json!({}), &files);
        draft.draft = Some(DraftText {
            prompt: PromptText { pictures: vec![pic.clone(); n].into(), ..Default::default() },
            ..Default::default()
        });
        let mut parked = read_chat(&json!({}), &files);
        let mut queued = PromptText::from("another tab");
        queued.pictures = vec![pic.clone()].into();
        parked.unsent.push(Unsent::new("msg_1", queued));
        let mut terminal = Entry::opencode(folder.clone(), false);
        terminal.parked_chat = Some(parked);
        let text = encode_with([Entry::opencode_chat(folder, true, draft, 0), terminal], &mut files);
        (text, files)
    }

    #[test]
    fn large_draft_and_queued_message_share_bytes_and_enforce_restore_budget_before_commit() {
        let dir = crate::testing::Scratch::created("oc-picture-save");
        let file = dir.join("tabs.json");
        let pic = Picture::inline("image/png", vec![42; 20 * 1024 * 1024]);
        let blob = path(&file, &key(&pic));
        let (text, files) = plan(&pic, 5);
        assert_eq!(files.len(), 1);
        assert!(std::ptr::eq(files[&key(&pic)].bytes().unwrap(), pic.bytes().unwrap()));
        assert!(text.len() < 2048 && !text.contains("base64"));
        disk::write(&file, &text, Some(None), &files).unwrap();
        let (saved, images) = disk::load(&file).unwrap();
        assert_eq!(saved, text);
        assert_eq!(images, files);
        let rows = crate::resume_tabs::decode_with(&saved, &images);
        let draft = rows[0].opencode_chat.as_ref().unwrap().draft.as_ref().unwrap();
        assert_eq!(draft.prompt.pictures.len(), 5);
        let queued = &rows[1].parked_chat.as_ref().unwrap().unsent;
        assert_eq!(queued[0].text.pictures[0], pic);
        // 51 draft references and one queued reference exceed 1 GiB.
        let (huge, files) = plan(&pic, 51);
        assert!(disk::write(&file, &huge, Some(Some(&text)), &files).is_err());
        assert!(restore(&file, &huge).is_err());
        assert_eq!(disk::read(&file).unwrap(), text);
        assert!(blob.exists());
        disk::write(&file, "[]", Some(Some(&text)), &Files::new()).unwrap();
        assert!(!blob.exists());
    }

    #[test]
    fn a_damaged_picture_is_not_a_missing_snapshot_and_cleanup_is_isolated() {
        let dir = crate::testing::Scratch::created("oc-picture-digest");
        let file = dir.join("tabs.json");
        let other = dir.join("another.json");
        let pic = Picture::inline("image/png", vec![42]);
        let (text, files) = plan(&pic, 1);
        for f in [&file, &other] {
            disk::write(f, &text, None, &files).unwrap();
        }
        let blob = path(&file, &key(&pic));
        let blank = |files: &Files| {
            let rows = crate::resume_tabs::decode_with(&text, files);
            let draft = rows[0].saved_chat().unwrap().1.unwrap().prompt;
            assert!(draft.unavailable && draft.pictures.is_empty());
            let queued = rows[1].parked().unwrap().0.unsent;
            assert_eq!(queued[0].text.full, "another tab");
            assert!(queued[0].text.unavailable && queued[0].text.pictures.is_empty());
        };
        fs::write(&blob, b"b").unwrap();
        blank(&disk::load(&file).unwrap().1);
        fs::remove_file(&blob).unwrap();
        let (saved, images) = disk::load(&file).unwrap();
        assert_eq!(saved, text);
        assert!(missing(&saved, &images));
        blank(&images);
        disk::remove_parts(&file);
        let (saved, images) = disk::load(&other).unwrap();
        assert_eq!(saved, text);
        assert!(!missing(&saved, &images));
    }

    #[test]
    fn a_damaged_picture_larger_than_the_room_left_is_left_out_and_the_rest_loads() {
        let dir = crate::testing::Scratch::created("oc-picture-room");
        let file = dir.join("tabs.json");
        let large = Picture::inline("image/png", vec![42; 20 * 1024 * 1024]);
        let damaged = Picture::inline("image/png", vec![7]);
        for pic in [&large, &damaged] {
            fs::write(path(&file, &key(pic)), pic.bytes().unwrap()).unwrap();
        }
        // 51 of 20 MiB leave 4 MiB of the total.
        let mut pictures = vec![large.clone(); 51];
        pictures.push(damaged.clone());
        let mut files = Files::new();
        let text = json!([{"kind": "native", "draftFiles": references(&pictures, &mut files)}]).to_string();
        assert_eq!(restore(&file, &text).unwrap(), files);
        fs::write(path(&file, &key(&damaged)), vec![0; 6 * 1024 * 1024]).unwrap();
        let restored = restore(&file, &text).unwrap();
        assert_eq!(restored.keys().collect::<Vec<_>>(), [&key(&large)]);
        assert!(missing(&text, &restored));
    }

    #[test]
    fn one_missing_picture_leaves_the_others_and_the_text_of_its_draft() {
        use crate::opencode_chat::types::DraftText;
        use crate::resume_tabs::{Entry, decode_with, encode_with, read_chat};
        let dir = crate::testing::Scratch::created("oc-picture-one-missing");
        let file = dir.join("tabs.json");
        let (gone, kept) = (Picture::inline("image/png", vec![1]), Picture::inline("image/png", vec![2]));
        let mut files = Files::new();
        let mut chat = read_chat(&json!({}), &files);
        let mut prompt = PromptText::from("compare these");
        prompt.pictures = vec![gone.clone(), kept.clone()].into();
        chat.draft = Some(DraftText { prompt, ..Default::default() });
        let text = encode_with([Entry::opencode_chat(dir.to_path_buf(), true, chat, 0)], &mut files);
        disk::write(&file, &text, None, &files).unwrap();
        fs::remove_file(path(&file, &key(&gone))).unwrap();
        let (saved, images) = disk::load(&file).unwrap();
        let rows = decode_with(&saved, &images);
        let draft = rows[0].saved_chat().unwrap().1.unwrap().prompt;
        assert_eq!(draft.full, "compare these");
        assert_eq!(*draft.pictures, [kept]);
        assert!(draft.unavailable, "the draft says that one is missing");
    }

    #[test]
    fn pictures_of_a_native_tabs_draft_are_saved_with_it() {
        use crate::opencode_chat::types::DraftText;
        use crate::resume_tabs::{decode_with, encode_with, native_of, read_chat};
        let dir = crate::testing::Scratch::created("native-picture-save");
        let file = dir.join("tabs.json");
        let pic = Picture::inline("image/png", vec![7; 64]);
        let row = json!({"kind": "native", "folder": dir.to_str().unwrap(), "active": true, "mode": "open",
            "session": "0f8fad5b-d9cb-469f-a165-70867728950e", "endpoint": "Claude", "model": "sonnet"});
        let mut files = Files::new();
        let mut entry = native_of(&row, &files).expect("a native row");
        let mut chat = read_chat(&json!({}), &files);
        let mut prompt = PromptText::from("what is this?");
        prompt.pictures = vec![pic.clone()].into();
        chat.draft = Some(DraftText { prompt, ..Default::default() });
        entry.opencode_chat = Some(chat);
        let text = encode_with([entry], &mut files);
        disk::write(&file, &text, None, &files).unwrap();
        let (saved, images) = disk::load(&file).unwrap();
        let rows = decode_with(&saved, &images);
        let draft = &rows[0].opencode_chat.as_ref().unwrap().draft.as_ref().unwrap().prompt;
        assert!(!draft.unavailable, "the picture is there after a restart");
        assert_eq!(*draft.pictures, [pic]);
    }
}
