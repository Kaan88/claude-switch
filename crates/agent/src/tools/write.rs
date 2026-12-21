//! Write: a whole file's new text, written through a temporary file and a rename.

use serde_json::{Value, json};

use super::{Context, Handler, Output, Stamp, shown, string};

pub struct Write;

impl Handler for Write {
    fn name(&self) -> &'static str {
        "Write"
    }

    fn description(&self) -> &'static str {
        "Writes a file with the given content, replacing it whole if it exists. file_path is absolute or \
         relative to the working folder; missing folders are made. An existing file must have been read \
         with Read in this session first, and not changed since. Prefer Edit for changes to an existing file."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": "The file to write"},
                "content": {"type": "string", "description": "The file's whole new text"}
            },
            "required": ["file_path", "content"],
            "additionalProperties": false
        })
    }

    fn call(&self, cx: &Context, input: &serde_json::Map<String, Value>) -> Output {
        let path = cx.resolve(string(input, "file_path").ok_or("file_path is required.")?);
        let content = string(input, "content").ok_or("content is required.")?;
        if path.is_dir() {
            return Err(format!("{} is a folder.", shown(&path)));
        }
        let existed = path.exists();
        if existed {
            check_read(cx, &path)?;
        }
        let bytes = if existed {
            let old = std::fs::read(&path).map_err(|e| format!("Cannot read {}: {e}", shown(&path)))?;
            let mut new = if old.contains(&b'\r') && old.windows(2).any(|pair| pair == b"\r\n") {
                content.replace("\r\n", "\n").replace('\n', "\r\n")
            } else {
                content.to_owned()
            };
            if old.starts_with(b"\xEF\xBB\xBF") && !new.starts_with('\u{feff}') {
                new.insert(0, '\u{feff}');
            }
            new.into_bytes()
        } else {
            content.as_bytes().to_vec()
        };
        cx.before_change(&path)?;
        write_atomic(&path, &bytes)?;
        cx.after_change(&path);
        cx.note_read(&path);
        Ok(if existed {
            format!("Wrote {} ({} lines).", shown(&path), content.lines().count())
        } else {
            format!("Created {} ({} lines).", shown(&path), content.lines().count())
        })
    }
}

/// An existing file may be changed only when it was read in this session and is as it was then.
pub fn check_read(cx: &Context, path: &std::path::Path) -> Result<(), String> {
    match cx.read_stamp(path) {
        None => Err(format!("Read {} first: a file must be read before it is changed.", shown(path))),
        Some(stamp) if Some(stamp) != Stamp::of(path) => Err(format!(
            "{} changed since it was read (by someone else, or a command). Read it again before changing it.",
            shown(path)
        )),
        Some(_) => Ok(()),
    }
}

/// Writes beside the target and renames over it, so a reader never sees half a file.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("Cannot make the folder {}: {e}", shown(dir)))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = (|| -> std::io::Result<()> {
        use std::io::Write as _;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        if let Ok(meta) = std::fs::metadata(path) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(|e| format!("Cannot write {}: {e}", shown(path)))
}

/// A rename that tries again for a moment: on Windows a scanner may hold a file just written.
fn rename(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if cfg!(windows) && tries < 10 && e.kind() == std::io::ErrorKind::PermissionDenied => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50 * tries));
            }
            Err(e) => return Err(e),
        }
    }
}
