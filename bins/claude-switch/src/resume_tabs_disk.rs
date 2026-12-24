//! Metadata rows have no session id, so older versions skip them. A receipt says that
//! this snapshot replaced a side file: the replacement and its meaning commit in one rename.

use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use claude_switch_core::{APP_FILE_LIMIT, Refusal, read_bounded, write_recovery_file};

// Keep the normal manifest small, including when JSON escaping makes a paste much
// larger on disk. Only this dedicated format can request the larger bounded read.
pub(super) const LARGE_LIMIT: usize = 128 * 1024 * 1024;
const HEADER: &str = "{\"tabs-overflow\":";

fn part(file: &Path, slot: u8) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(if slot == 0 { ".large-0" } else { ".large-1" });
    PathBuf::from(name)
}

fn slot(header: &str) -> io::Result<Option<(u8, usize)>> {
    if !header.starts_with(HEADER) {
        return Ok(None);
    }
    let v: Value = serde_json::from_str(header)?;
    v["tabs-overflow"]
        .as_u64()
        .filter(|n| *n <= 1)
        .zip(v["bytes"].as_u64().filter(|n| *n > APP_FILE_LIMIT as u64 && *n <= LARGE_LIMIT as u64))
        .map(|(n, size)| Some((n as u8, size as usize)))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid large snapshot header"))
}

fn raw(file: &Path) -> io::Result<String> {
    String::from_utf8(read_bounded(file, APP_FILE_LIMIT)?).map_err(io::Error::other)
}

fn expand(file: &Path, head: String) -> io::Result<String> {
    let Some((slot, size)) = slot(&head)? else { return Ok(head) };
    let p = part(file, slot);
    // NotFound here is a damaged snapshot, not a first run.
    let meta = fs::symlink_metadata(&p).map_err(io::Error::other)?;
    if !meta.is_file() || meta.len() != size as u64 {
        return Err(io::Error::other("Large snapshot is not the expected file"));
    }
    let bytes = read_bounded(&p, size).map_err(io::Error::other)?;
    if bytes.len() != size || raw(file).map_err(io::Error::other)? != head {
        return Err(io::Error::other("Large snapshot changed during the read"));
    }
    String::from_utf8(bytes).map_err(io::Error::other)
}

#[cfg(test)]
pub(super) fn read(file: &Path) -> io::Result<String> {
    load(file).map(|(text, _)| text)
}

pub(super) fn load(file: &Path) -> io::Result<(String, super::pictures::Files)> {
    let text = expand(file, raw(file)?)?;
    validate(&text)?;
    let pictures = super::pictures::restore(file, &text)?;
    // Another window's save removes the pictures of the one it replaces: read that one instead.
    if super::pictures::missing(&text, &pictures)
        && raw(file).and_then(|head| expand(file, head)).map_err(io::Error::other)? != text
    {
        return Err(io::Error::other("Saved tabs changed during the read"));
    }
    Ok((text, pictures))
}

pub(super) fn remove_parts(file: &Path) {
    remove_overflow(file);
    super::pictures::cleanup(file, &BTreeSet::new());
}

fn remove_overflow(file: &Path) {
    for n in [0, 1] {
        let _ = fs::remove_file(part(file, n));
    }
}

pub(super) fn validate(text: &str) -> io::Result<()> {
    // Validate the entire array. A truncated suffix can contain the only copy of a draft.
    serde_json::from_str::<Vec<Value>>(text).map(drop).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub(super) fn receipts(text: &str) -> BTreeSet<String> {
    if !text.contains("\"absorbed\"") {
        return BTreeSet::new();
    }
    serde_json::from_str::<Vec<Value>>(text)
        .unwrap_or_default()
        .iter()
        .filter_map(|row| row.get("absorbed")?.as_array())
        .flatten()
        .filter_map(Value::as_str)
        .filter(|name| super::side::side_name(name))
        .map(str::to_owned)
        .collect()
}

pub(super) fn with_receipts(mut text: String, names: &BTreeSet<String>) -> String {
    if !names.is_empty() {
        text.pop(); // `encode` always returns a compact JSON array.
        if text.len() > 1 {
            text.push(',');
        }
        text.push_str(&json!({"absorbed": names}).to_string());
        text.push(']');
    }
    text
}

pub(super) fn write(
    file: &Path,
    text: &str,
    compare: Option<Option<&str>>,
    pictures: &super::pictures::Files,
) -> Result<(), Refusal> {
    // A private file already has its lifetime lock. For the main file hold the
    // same lock as older builds across comparison, staging, commit and cleanup.
    let _guard = compare.map(|_| claude_switch_core::lock_app_file(file)).transpose()?;
    let err = |e: io::Error| Refusal::Io(format!("Could not read {}: {e}", file.display()));
    let head = match raw(file) {
        Ok(head) => Some(head),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(err(e)),
    };
    let old = head.as_deref().map(slot).transpose().map_err(err)?.flatten();
    if let Some(expected) = compare {
        let current = head.map(|head| expand(file, head)).transpose().map_err(err)?;
        if current.as_deref() != expected {
            return Err(Refusal::Invalid("Saved tabs changed in another window; the newer snapshot was kept.".into()));
        }
    }
    if text.len() > LARGE_LIMIT {
        return Err(Refusal::Io("The saved tabs exceed 128 MiB. The previous save was kept.".into()));
    }
    let keep = super::pictures::stage(file, text, pictures)?;
    if text.len() > APP_FILE_LIMIT {
        let n = old.map_or(0, |(n, _)| 1 - n);
        let rev = getrandom::u64().map_err(|e| Refusal::Io(e.to_string()))?;
        write_recovery_file(&part(file, n), text.as_bytes())?;
        // Use a fixed first key to distinguish this header from an ordinary array.
        let header = format!("{HEADER}{n},\"bytes\":{},\"revision\":{rev}}}", text.len());
        write_recovery_file(file, header.as_bytes())?;
        if let Some((old, _)) = old {
            let _ = fs::remove_file(part(file, old));
        }
    } else {
        write_recovery_file(file, text.as_bytes())?;
        if old.is_some() {
            remove_overflow(file);
        }
    }
    super::pictures::cleanup(file, &keep);
    Ok(())
}
