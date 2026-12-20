//! The binary formats Read can return as model content.

use std::io::Read;
use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use rmcp::model::ContentBlock;
use serde_json::Value;

use super::shown;

const IMAGE_LIMIT: u64 = 5 * 1024 * 1024;
pub(crate) const PDF_LIMIT: u64 = 16 * 1024 * 1024;
pub(crate) const PDF_PAGE_LIMIT: u32 = 20;
const PDF_STREAM_LIMIT: usize = 4 * 1024 * 1024;

pub(super) fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    Some(if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        return None;
    })
}

pub(super) fn image(
    reader: impl Read,
    len: u64,
    path: &Path,
    mime: &str,
    supported: bool,
) -> Result<Vec<ContentBlock>, String> {
    if !supported {
        return Err("The selected model has no confirmed picture support. Choose a model that takes pictures.".into());
    }
    let bytes = bounded(reader, len, IMAGE_LIMIT, path)?;
    Ok(vec![
        ContentBlock::text(format!("Picture from {}", shown(path))),
        ContentBlock::image(STANDARD.encode(bytes), mime),
    ])
}

pub(super) fn pdf(
    reader: impl Read,
    len: u64,
    path: &Path,
    pages: Option<&Value>,
    cx: &super::Context,
) -> Result<String, String> {
    let bytes = bounded(reader, len, PDF_LIMIT, path)?;
    let (first, last) = if let Some(pages) = pages {
        let pages = pages.as_str().ok_or("Use a PDF page number or range, such as 3 or 3-8.")?;
        let (a, b) = pages.split_once('-').unwrap_or((pages, pages));
        let parse = |s: &str| s.trim().parse::<u32>().ok().filter(|&n| n > 0);
        parse(a).zip(parse(b)).filter(|&(a, b)| a <= b).ok_or("Use a PDF page number or range, such as 3 or 3-8.")?
    } else {
        (1, PDF_PAGE_LIMIT)
    };
    if last - first >= PDF_PAGE_LIMIT {
        return Err(format!("Read at most {PDF_PAGE_LIMIT} PDF pages per call."));
    }
    #[cfg(not(feature = "fake"))]
    let _ = cx;
    crate::pdf_worker::read(
        bytes,
        first,
        last,
        #[cfg(feature = "fake")]
        cx.pdf_test_worker,
    )
    .map_err(|error| format!("{}: {error}", shown(path)))
}

pub(crate) fn extract(bytes: &[u8], first: u32, last: u32) -> Result<String, String> {
    let doc = lopdf::Document::load_mem(bytes).map_err(|_| "Cannot open the PDF.")?;
    if doc.is_encrypted() {
        return Err("This PDF is password-protected.".into());
    }
    let total = doc.page_iter().count() as u32;
    if first > total {
        return Err(format!("The PDF has {total} pages. Page {first} is past the end."));
    }
    let mut out = String::new();
    let mut shown_last = first;
    for page in first..=last.min(total) {
        let text = doc
            .extract_text_with_limit(&[page], PDF_STREAM_LIMIT)
            .map_err(|_| format!("Cannot extract text from PDF page {page}."))?;
        let text = text.trim();
        let header = format!("Page {page} of {total}\n");
        let remaining = super::read::MAX_BYTES - out.len();
        if remaining <= header.len() {
            break;
        }
        out.push_str(&header);
        let text = if text.is_empty() { "(no extractable text)" } else { text };
        let keep = text.floor_char_boundary((remaining - header.len()).min(text.len()));
        out.push_str(&text[..keep]);
        out.push_str("\n\n");
        shown_last = page;
        if keep < text.len() {
            out.push_str("[PDF text cut at 256 KiB.]\n");
            break;
        }
        if out.len() >= super::read::MAX_BYTES {
            break;
        }
    }
    if shown_last < total {
        out.push_str(&format!(
            "Read again with pages \"{}-{}\" for more.",
            shown_last + 1,
            total.min(shown_last + PDF_PAGE_LIMIT)
        ));
    }
    Ok(out)
}

fn bounded(reader: impl Read, len: u64, max: u64, path: &Path) -> Result<Vec<u8>, String> {
    let too_large = || format!("{} is over the {} MiB limit.", shown(path), max / (1024 * 1024));
    if len > max {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    reader.take(max + 1).read_to_end(&mut bytes).map_err(|e| format!("Cannot read {}: {e}", shown(path)))?;
    if bytes.len() as u64 > max {
        return Err(too_large());
    }
    Ok(bytes)
}
