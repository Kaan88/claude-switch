//! Read: a file's lines, numbered as `cat -n` numbers them.

use std::io::{self, BufRead as _, BufReader};

use rmcp::model::ContentBlock;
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
        "Reads text, pictures (PNG, JPEG, GIF, WebP) and PDF text. file_path is absolute or \
         relative to the working folder. offset is the first line to read (1-based) and limit the number of \
         numbered lines, up to 2000. Long lines are cut at 2000 characters. PDF pages are 1-based; use pages \
         like 3-8, up to 20 pages. Read a text file before you Edit or Write it."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": "The file to read"},
                "offset": {"type": "integer", "description": "The line number to start from (1-based)"},
                "limit": {"type": "integer", "description": "How many lines to read"},
                "pages": {"type": "string", "description": "PDF page or inclusive range, such as 3 or 3-8"}
            },
            "required": ["file_path"],
            "additionalProperties": false
        })
    }

    fn call(&self, cx: &Context, input: &serde_json::Map<String, Value>) -> Output {
        self.content(cx, input).map(|blocks| blocks[0].as_text().expect("Read includes a text result").text.clone())
    }

    fn content(&self, cx: &Context, input: &serde_json::Map<String, Value>) -> Result<Vec<ContentBlock>, String> {
        self.content_approved(cx, input, None)
    }

    fn content_approved(
        &self,
        cx: &Context,
        input: &serde_json::Map<String, Value>,
        approved_target: Option<&std::path::Path>,
    ) -> Result<Vec<ContentBlock>, String> {
        let raw = string(input, "file_path").ok_or("file_path is required.")?;
        let path = cx.resolve(raw);
        if cx.read_files.as_ref().is_some_and(|files| !files.contains(&path)) {
            return Err("Read can only open the fixture files.".into());
        }
        if cx.is_settings_private(&path) {
            return Err(format!(
                "{} is in Claude Switch's settings folder, which holds its keys; it is not read.",
                shown(&path)
            ));
        }
        let resolved = crate::path_policy::resolve_path(&cx.cwd, &path);
        let approved = approved_target.is_some_and(|t| crate::path_policy::paths_equal(t, &resolved));
        if !approved {
            if let Some(label) =
                cx.private_location_label(&path).or_else(|| cx.private_location_label(std::path::Path::new(raw)))
            {
                return Err(format!(
                    "{} is in a private location ({label}); it is not read without approval.",
                    shown(&path)
                ));
            }
            if crate::path_policy::is_dotenv_path(&cx.cwd, &path) {
                return Err(format!("{} is a .env file; it is not read without approval.", shown(&path)));
            }
        }
        let real = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !cx.capture_space.resolved().allows(&real, false) {
            return Err("This command output belongs to another session.".into());
        }
        if super::capture_space::CaptureSpace::is_command_log(&real) {
            let read = cx.command_output.read(&real, || {
                self.file_content(cx, input, &real, true)
                    .map(|blocks| blocks[0].as_text().expect("command logs are text").text.clone())
            });
            return match read {
                Some(result) => result.map(|text| vec![ContentBlock::text(text)]),
                None => Ok(vec![ContentBlock::text(cx.shells.saved_log_preview_for(cx, &real))]),
            };
        }
        self.file_content(cx, input, &path, false)
    }
}

impl Read {
    fn file_content(
        &self,
        cx: &Context,
        input: &serde_json::Map<String, Value>,
        path: &std::path::Path,
        command_log: bool,
    ) -> Result<Vec<ContentBlock>, String> {
        let meta = std::fs::metadata(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("File does not exist: {}", shown(path)),
            _ => format!("Cannot read {}: {e}", shown(path)),
        })?;
        if meta.is_dir() {
            return Err(format!("{} is a folder, not a file. Use Glob to list it.", shown(path)));
        }
        if !meta.is_file() {
            return Err(format!("{} is not a regular file.", shown(path)));
        }
        // Taken before the content: a save while it is read must be read again.
        let stamp = super::Stamp::of(path);
        let read_error = |e| format!("Cannot read {}: {e}", shown(path));
        let file = std::fs::File::open(path).map_err(read_error)?;
        let mut reader = BufReader::new(Seen { file, utf8: Utf8::default(), held: crate::undo::Sum::EMPTY });
        let prefix = reader.fill_buf().map_err(read_error)?;
        if !command_log && let Some(mime) = super::read_media::image_mime(prefix) {
            return super::read_media::image(
                reader,
                meta.len(),
                path,
                mime,
                cx.read_images.load(std::sync::atomic::Ordering::Acquire),
            );
        }
        if !command_log && prefix.starts_with(b"%PDF-") {
            return super::read_media::pdf(reader, meta.len(), path, input.get("pages"), cx)
                .map(|text| vec![ContentBlock::text(text)]);
        }
        if !command_log && (prefix.starts_with(b"\xFF\xFE") || prefix.starts_with(b"\xFE\xFF")) {
            return Err(format!(
                "{} looks like UTF-16 text, which Read does not show; it was not read. {}; or read and write it with \
                 commands.",
                shown(path),
                super::write::INTO_A_COPY
            ));
        }
        if prefix.contains(&0) {
            return Err(format!("{} looks like a binary file; it was not read.", shown(path)));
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
            if command_log {
                cx.command_output.redact_bytes(&mut bytes);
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
        if total > 0 && offset > total {
            return Err(format!("{} has {total} lines; offset {offset} is past the end.", shown(path)));
        }
        cx.note_stamp(path, stamp, reader.get_ref().held);
        if total == 0 {
            return Ok(vec![ContentBlock::text(format!("{} is empty.", shown(path)))]);
        }
        if last < total {
            let why = if cut_by_bytes { format!("{} KiB", MAX_BYTES / 1024) } else { format!("{limit} lines") };
            out.push_str(&format!(
                "\n[Showing lines {offset} to {last} of {total} (at most {why} per call). \
                 Read again with offset {} for more.]\n",
                last + 1
            ));
        }
        if !command_log && !reader.get_ref().utf8.is_text(true) {
            out.push_str(&format!(
                "\n[This file is not UTF-8 text: some letters are not shown right here (as \u{FFFD} or missing). Write \
                 and Edit do not change it. {}]\n",
                super::write::own_encoding()
            ));
        }
        Ok(vec![ContentBlock::text(out)])
    }
}

/// Whether what was seen of a file so far is UTF-8.
#[derive(Default)]
pub(super) struct Utf8 {
    /// The start of a letter whose other bytes come next.
    split: Vec<u8>,
    bad: bool,
}

impl Utf8 {
    pub(super) fn see(&mut self, bytes: &[u8]) {
        if self.bad {
            return;
        }
        self.split.extend_from_slice(bytes);
        match std::str::from_utf8(&self.split).map_err(|e| (e.valid_up_to(), e.error_len())) {
            Ok(_) => self.split.clear(),
            Err((whole, None)) => drop(self.split.drain(..whole)),
            Err(_) => self.bad = true,
        }
    }

    /// `whole`: the file was seen to its end.
    pub(super) fn is_text(&self, whole: bool) -> bool {
        !self.bad && (!whole || self.split.is_empty())
    }
}

/// A file, and what was read of it so far.
struct Seen {
    file: std::fs::File,
    utf8: Utf8,
    held: crate::undo::Sum,
}

impl io::Read for Seen {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(buf)?;
        self.utf8.see(&buf[..n]);
        self.held = self.held.and(&buf[..n]);
        Ok(n)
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
