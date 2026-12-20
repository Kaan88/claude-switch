//! Read: a file's lines, numbered as `cat -n` numbers them.

use std::io::Read as _;

use serde_json::{Value, json};

use super::{Context, Handler, Output, number, shown, string};

pub const MAX_LINES: u64 = 2_000;
pub const MAX_BYTES: usize = 256 * 1024;
const MAX_LINE_CHARS: usize = 2_000;

pub struct Read;

impl Handler for Read {
    fn name(&self) -> &'static str {
        "Read"
    }

    fn description(&self) -> &'static str {
        "Reads a text file and returns its lines numbered from 1 (cat -n style). file_path is absolute or \
         relative to the working folder. offset is the first line to read (1-based) and limit the number of \
         lines; by default up to 2000 lines from the start. Long lines are cut at 2000 characters. Read a \
         file before you Edit or Write it."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": "The file to read"},
                "offset": {"type": "integer", "description": "The line number to start from (1-based)"},
                "limit": {"type": "integer", "description": "How many lines to read"}
            },
            "required": ["file_path"],
            "additionalProperties": false
        })
    }

    fn call(&self, cx: &Context, input: &serde_json::Map<String, Value>) -> Output {
        let path = cx.resolve(string(input, "file_path").ok_or("file_path is required.")?);
        if cx.read_files.as_ref().is_some_and(|files| !files.contains(&path)) {
            return Err("Read can only open the fixture files.".into());
        }
        if cx.is_private(&path) {
            return Err(format!(
                "{} is in Claude Switch's settings folder, which holds its keys; it is not read.",
                shown(&path)
            ));
        }
        let meta = std::fs::metadata(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("File does not exist: {}", shown(&path)),
            _ => format!("Cannot read {}: {e}", shown(&path)),
        })?;
        if meta.is_dir() {
            return Err(format!("{} is a folder, not a file. Use Glob to list it.", shown(&path)));
        }
        let mut bytes = Vec::new();
        std::fs::File::open(&path)
            .and_then(|f| f.take(64 * 1024 * 1024).read_to_end(&mut bytes))
            .map_err(|e| format!("Cannot read {}: {e}", shown(&path)))?;
        if bytes.iter().take(8 * 1024).any(|b| *b == 0) {
            return Err(format!("{} looks like a binary file; it was not read.", shown(&path)));
        }
        let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).into_owned();
        cx.note_read(&path);
        if text.is_empty() {
            return Ok(format!("{} is empty.", shown(&path)));
        }
        let offset = number(input, "offset").unwrap_or(1).max(1);
        let limit = number(input, "limit").unwrap_or(MAX_LINES).clamp(1, MAX_LINES);
        let total = text.lines().count() as u64;
        if offset > total {
            return Err(format!("{} has {total} lines; offset {offset} is past the end.", shown(&path)));
        }
        let mut out = String::new();
        let mut last = offset - 1;
        let mut cut_by_bytes = false;
        for (i, line) in text.lines().enumerate().skip((offset - 1) as usize).take(limit as usize) {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut shown_line: String = line.chars().take(MAX_LINE_CHARS).collect();
            if shown_line.len() < line.len() {
                shown_line.push_str(" [line cut]");
            }
            let row = format!("{:>6}\t{shown_line}\n", i + 1);
            if out.len() + row.len() > MAX_BYTES {
                cut_by_bytes = true;
                break;
            }
            out.push_str(&row);
            last = i as u64 + 1;
        }
        if last < total {
            let why = if cut_by_bytes { format!("{} KiB", MAX_BYTES / 1024) } else { format!("{limit} lines") };
            out.push_str(&format!(
                "\n[Showing lines {offset} to {last} of {total} (at most {why} per call). \
                 Read again with offset {} for more.]\n",
                last + 1
            ));
        }
        Ok(out)
    }
}
