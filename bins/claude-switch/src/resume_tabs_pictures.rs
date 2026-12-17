//! Picture files belong to a single snapshot, including a secondary window's
//! recovery file. Publish bytes before the manifest and collect only after its
//! atomic rename, under the same lock. The in-memory baseline stays portable
//! when a secondary window's saved rows are absorbed into another snapshot.
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use claude_switch_core::{Refusal, read_bounded, write_recovery_file};
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};

const MAX_FILE: usize = 96 * 1024 * 1024;

fn key(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(digest(&SHA256, bytes))
}

fn valid(hash: &str) -> bool {
    hash.len() == 43 && hash.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn path(file: &Path, hash: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".picture-");
    name.push(hash);
    name.into()
}

fn visit<E>(rows: &mut [Value], mut picture: impl FnMut(&mut Value) -> Result<(), E>) -> Result<(), E> {
    for row in rows.iter_mut().filter(|r| r["kind"] == "opencode") {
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

pub(super) fn stage<'a>(file: &Path, text: &'a str, keep: &mut BTreeSet<String>) -> Result<Cow<'a, str>, Refusal> {
    if !text.contains("data:image/") {
        return Ok(Cow::Borrowed(text));
    }
    let mut rows: Vec<Value> = serde_json::from_str(text).map_err(|e| Refusal::Io(e.to_string()))?;
    visit(&mut rows, |item| -> Result<(), Refusal> {
        let Some((mime, data)) = item["uri"].as_str().and_then(|s| s.strip_prefix("data:")?.split_once(";base64,"))
        else {
            return Ok(());
        };
        let bytes = STANDARD.decode(data).map_err(|e| Refusal::Io(e.to_string()))?;
        let hash = key(&bytes);
        if keep.insert(hash.clone()) {
            let p = path(file, &hash);
            if !fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
                || !read_bounded(&p, bytes.len()).is_ok_and(|old| old == bytes)
            {
                write_recovery_file(&p, &bytes)?;
            }
        }
        *item = json!({"pictureSha256":hash,"mime":mime});
        Ok(())
    })?;
    Ok(Cow::Owned(Value::Array(rows).to_string()))
}

pub(super) fn restore(file: &Path, text: String) -> io::Result<String> {
    if !text.contains("\"pictureSha256\"") {
        return Ok(text);
    }
    let mut rows: Vec<Value> = serde_json::from_str(&text)?;
    // Bound expansion even for a corrupted manifest repeating one reference.
    let mut remaining = 1024 * 1024 * 1024usize;
    visit(&mut rows, |item| -> io::Result<()> {
        let Some(hash) = item.get("pictureSha256") else { return Ok(()) };
        let bad = || io::Error::other("Invalid saved picture");
        let hash = hash.as_str().filter(|s| valid(s)).ok_or_else(bad)?;
        let mime = item["mime"].as_str().filter(|s| s.starts_with("image/") && s.len() <= 128).ok_or_else(bad)?;
        let p = path(file, hash);
        if !fs::symlink_metadata(&p).map_err(io::Error::other)?.is_file() {
            return Err(bad());
        }
        let bytes = read_bounded(&p, remaining.min(MAX_FILE)).map_err(io::Error::other)?;
        if key(&bytes) != hash {
            return Err(bad());
        }
        remaining -= bytes.len();
        let mut uri = format!("data:{mime};base64,");
        STANDARD.encode_string(bytes, &mut uri);
        *item = json!({"uri":uri});
        Ok(())
    })?;
    Ok(Value::Array(rows).to_string())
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

    #[test]
    fn five_twenty_mib_pictures_do_not_block_another_tabs_checkpoint() {
        let dir = crate::testing::Scratch::created("oc-picture-save");
        let file = dir.join("tabs.json");
        let bytes = vec![42; 20 * 1024 * 1024];
        let blob = path(&file, &key(&bytes));
        let uri = format!(r#"{{"uri":"data:image/png;base64,{}"}}"#, STANDARD.encode(&bytes));
        let files = [uri.as_str(); 5].join(",");
        let text = format!(
            r#"[{{"draft":"","draftFiles":[{files}],"kind":"opencode","mode":"chat"}},{{"kind":"opencode","mode":"terminal","parkedChat":{{"unsent":[{{"files":[{uri}],"id":"msg_1","text":"another tab"}}]}}}}]"#
        );
        drop(files);
        drop(uri);
        assert!(text.len() > disk::LARGE_LIMIT);
        disk::write(&file, &text, Some(None)).unwrap();
        assert!(fs::metadata(&file).unwrap().len() < 2048);
        assert_eq!(fs::metadata(&blob).unwrap().len(), bytes.len() as u64);
        assert!(disk::read(&file).unwrap() == text);
        assert!(disk::write(&file, "[]", Some(Some("[]"))).is_err());
        assert!(blob.exists());
        disk::write(&file, "[]", Some(Some(&text))).unwrap();
        assert!(!blob.exists());
    }

    #[test]
    fn a_damaged_picture_is_not_a_missing_snapshot_and_cleanup_is_isolated() {
        let dir = crate::testing::Scratch::created("oc-picture-digest");
        let file = dir.join("tabs.json");
        let other = dir.join("another.json");
        let text = r#"[{"draftFiles":[{"uri":"data:image/png;base64,YQ=="}],"kind":"opencode"}]"#;
        for f in [&file, &other] {
            disk::write(f, text, None).unwrap();
        }
        let blob = path(&file, &key(b"a"));
        fs::write(&blob, b"b").unwrap();
        assert!(disk::read(&file).is_err());
        fs::remove_file(&blob).unwrap();
        assert_ne!(disk::read(&file).unwrap_err().kind(), io::ErrorKind::NotFound);
        disk::remove_parts(&file);
        assert_eq!(disk::read(&other).unwrap(), text);
    }
}
