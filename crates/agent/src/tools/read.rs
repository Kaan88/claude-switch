//! Read: a file's lines, numbered as `cat -n` numbers them.

use std::io::{self, BufRead as _, BufReader};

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
        if !meta.is_file() {
            return Err(format!("{} is not a regular file.", shown(&path)));
        }
        let read_error = |e| format!("Cannot read {}: {e}", shown(&path));
        let mut reader = BufReader::new(std::fs::File::open(&path).map_err(read_error)?);
        if reader.fill_buf().map_err(read_error)?.contains(&0) {
            return Err(format!("{} looks like a binary file; it was not read.", shown(&path)));
        }
        if reader.fill_buf().map_err(read_error)?.starts_with(b"\xEF\xBB\xBF") {
            reader.consume(3);
        }
        let offset = number(input, "offset").unwrap_or(1).max(1);
        let limit = number(input, "limit").unwrap_or(MAX_LINES).clamp(1, MAX_LINES);
        let mut out = String::new();
        let mut last = offset - 1;
        let mut cut_by_bytes = false;
        let mut total = 0;
        let mut bytes = Vec::new();
        while let Some(clipped) = line(&mut reader, &mut bytes).map_err(read_error)? {
            total += 1;
            if total < offset || total - offset >= limit || cut_by_bytes {
                continue;
            }
            let line = String::from_utf8_lossy(bytes.strip_suffix(b"\r").unwrap_or(&bytes));
            let mut shown_line: String = line.chars().take(MAX_LINE_CHARS).collect();
            if clipped || shown_line.len() < line.len() {
                shown_line.push_str(" [line cut]");
            }
            let row = format!("{total:>6}\t{shown_line}\n");
            if out.len() + row.len() > MAX_BYTES {
                cut_by_bytes = true;
                continue;
            }
            out.push_str(&row);
            last = total;
        }
        cx.note_read(&path);
        if total == 0 {
            return Ok(format!("{} is empty.", shown(&path)));
        }
        if offset > total {
            return Err(format!("{} has {total} lines; offset {offset} is past the end.", shown(&path)));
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

/// Read one line, keeping only the most bytes that can contribute to its preview.
fn line(reader: &mut impl io::BufRead, bytes: &mut Vec<u8>) -> io::Result<Option<bool>> {
    const KEEP: usize = MAX_LINE_CHARS * 4 + 4;
    bytes.clear();
    let mut clipped = false;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok((!bytes.is_empty()).then_some(clipped));
        }
        let newline = buffer.iter().position(|&b| b == b'\n');
        let len = newline.unwrap_or(buffer.len());
        let keep = len.min(KEEP - bytes.len());
        bytes.extend_from_slice(&buffer[..keep]);
        clipped |= keep < len;
        reader.consume(len + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(Some(clipped));
        }
    }
}
