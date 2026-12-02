//! Rich text paste (owner, 2026-12-01): what a browser, Word or another app puts on the
//! clipboard as HTML (Windows "HTML Format") becomes Markdown in the message box, so headings,
//! lists, bold, links, code and tables keep their structure. Plain text, pictures and files are
//! pasted as before: the HTML is used only when the clipboard also holds text (a copied picture
//! carries an `<img>` and no text), and only when it has structure worth keeping.

use super::rich_clean as clean;
use htmd::HtmlToMarkdown;
use htmd::options::{BulletListMarker, Options};
#[cfg(test)]
use mdshared_ui::cf_html;

/// Tags whose presence means the HTML says more than its text: a selection of plain words comes
/// from a browser as `<span>`s and `<div>`s, and an editor (VS Code) copies code the same way;
/// those stay plain text, unescaped.
const STRUCTURE: [&str; 21] = [
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "li",
    "table",
    "a",
    "strong",
    "b",
    "em",
    "i",
    "pre",
    "code",
    "blockquote",
    "del",
    "s",
    "hr",
];

/// The Markdown for a CF_HTML text (header, fragment markers and all), or `None` when the plain
/// text is what to paste: no structure, nothing left after conversion, or a failed conversion.
#[cfg(test)]
pub fn markdown_of_cf_html(cf: &[u8]) -> Option<String> {
    markdown_of(&cf_html::fragment(cf)?)
}

/// What a paste puts in the box: Markdown made from the clipboard's HTML fragment (`html`, read
/// only when needed) when it has structure, else the plain text as copied. A plain text that is
/// one address is pasted as it is: Chrome copies its address bar as a link titled with the page
/// (owner, 2026-12-02: a URL came in as `[Forgejo: Beyond coding. We forge.](https://…/)`).
pub fn pasted(plain: String, html: impl FnOnce() -> Option<String>) -> String {
    if one_url(&plain) {
        return plain;
    }
    html().and_then(|html| markdown_of(&html)).unwrap_or(plain)
}

/// One address alone on one line, spaces around it aside: `scheme://…` or `mailto:…`.
fn one_url(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() || text.contains(char::is_whitespace) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("mailto:") {
        return !rest.is_empty();
    }
    lower.split_once("://").is_some_and(|(scheme, rest)| {
        !rest.is_empty()
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

/// The Markdown for an HTML fragment, `None` as above.
pub fn markdown_of(html: &str) -> Option<String> {
    if html.len() > clean::MAX_HTML || clean::too_deep(html) {
        return None;
    }
    let html = clean::unwrap_one_cell_table(&clean::unwrap_docs_bold(html));
    let html = html.as_str();
    if !has_structure(html) {
        return None;
    }
    let options = Options {
        bullet_list_marker: BulletListMarker::Dash,
        bare_pre_as_code_block: true,
        ul_bullet_spacing: 1,
        ol_number_spacing: 1,
        ..Options::default()
    };
    // Pictures stay out (a pasted `![](data:…)` is megabytes), as do the page's own scripts and
    // styles, which Word's fragments carry.
    let converter = HtmlToMarkdown::builder()
        .options(options)
        .skip_tags(vec!["script", "style", "img", "svg", "head", "title", "meta", "link", "o:p"])
        .build();
    let text = converter.convert(html).ok()?;
    let text = tidy(&clean::unescape(&without_empty_links(&text)));
    // A paste that is only one code span or one fenced line is a command or a name, not prose:
    // the wrapper would turn `git status` into command substitution in a shell and hide a leading
    // `/` from a slash command, so the plain text goes in as copied.
    (!text.is_empty() && !clean::only_code(&text)).then_some(text)
}

/// A link with no text (what is left of a link around a picture) is dropped with its address.
fn without_empty_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("[](") {
        out.push_str(&rest[..at]);
        rest = match rest[at..].find(')') {
            Some(end) => &rest[at + end + 1..],
            None => &rest[at + 3..],
        };
    }
    out.push_str(rest);
    out
}

/// Whether the fragment has a tag of [`STRUCTURE`] (opening, any case).
fn has_structure(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(at) = rest.find('<') {
        rest = &rest[at + 1..];
        let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        if STRUCTURE.contains(&name.as_str()) {
            return true;
        }
    }
    false
}

/// Line ends as the box keeps them, no run of blank lines longer than one, no blank lines at the
/// ends; non-breaking spaces (Word's) become spaces.
fn tidy(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n").replace('\u{a0}', " ");
    let mut out = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
            if blank > 0 {
                out.push('\n');
            }
        }
        blank = 0;
        out.push_str(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Chrome and Edge put on the clipboard: a header, the page around the fragment and the
    /// markers (their offsets are the toolkit's job; the fragment is read as the toolkit reads it).
    fn from_browser(fragment: &str) -> Option<String> {
        markdown_of_cf_html(cf_html::cf_html(fragment).as_bytes())
    }

    #[test]
    fn headings_lists_emphasis_and_links_become_markdown() {
        let md = from_browser(
            "<h2>Plan</h2><p>Do <strong>this</strong> and <em>that</em>, see \
             <a href=\"https://example.test/a\">the page</a>.</p><ul><li>one</li><li>two</li></ul>\
             <ol><li>first</li><li>second</li></ol>",
        )
        .unwrap();
        assert!(md.contains("## Plan"), "{md}");
        assert!(md.contains("**this**") && md.contains("*that*") || md.contains("_that_"), "{md}");
        assert!(md.contains("[the page](https://example.test/a)"), "{md}");
        assert!(md.contains("- one") && md.contains("- two"), "{md}");
        assert!(md.contains("1. first") && md.contains("2. second"), "{md}");
    }

    #[test]
    fn code_inline_and_in_blocks_keeps_its_text() {
        let md = from_browser(
            "<p>Run <code>cargo test</code> now:</p><pre><code class=\"language-rust\">fn main() {\n    \
             println!(\"hi\");\n}\n</code></pre>",
        )
        .unwrap();
        assert!(md.contains("`cargo test`"), "{md}");
        assert!(md.contains("```rust\nfn main() {\n    println!(\"hi\");\n}\n```"), "{md}");
    }

    #[test]
    fn a_table_becomes_a_markdown_table() {
        let md = from_browser(
            "<table><thead><tr><th>Name</th><th>Size</th></tr></thead>\
             <tbody><tr><td>a</td><td>1</td></tr><tr><td>b</td><td>2</td></tr></tbody></table>",
        )
        .unwrap();
        let lines: Vec<_> = md.lines().collect();
        assert_eq!(lines.len(), 4, "{md}");
        assert!(lines[0].contains("Name") && lines[0].contains("Size"), "{md}");
        assert!(lines[1].contains('-') && !lines[1].contains("Name"), "{md}");
        assert!(lines[2].contains('a') && lines[3].contains('b'), "{md}");
    }

    #[test]
    fn word_fragments_lose_their_office_noise() {
        // Word: conditional comments, o:p, a style block, nbsp, mso classes.
        let md = from_browser(
            "<style>p.MsoNormal {margin:0}</style><!--[if gte mso 9]><xml><o:x/></xml><![endif]-->\
             <h1 class=MsoHeading1>Report</h1><p class=MsoNormal>Total:&nbsp;<b>42</b><o:p></o:p></p>\
             <p class=MsoListParagraph style='mso-list:l0 level1 lfo1'>item</p>",
        )
        .unwrap();
        assert!(md.starts_with("# Report"), "{md}");
        assert!(md.contains("Total: **42**"), "{md}");
        assert!(!md.contains("MsoNormal") && !md.contains("mso") && !md.contains('\u{a0}'), "{md}");
    }

    #[test]
    fn a_real_cf_html_text_with_its_header_and_markers_is_read_from_its_fragment() {
        let fragment = "<b>bold</b> word";
        let page = format!("<html><body>\r\n<!--StartFragment-->{fragment}<!--EndFragment-->\r\n</body></html>");
        let start = "Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:0000000999\r\nStartFragment:0000000141\r\nEndFragment:0000000999\r\n";
        // Offsets that are wrong fall back to the comment markers.
        let text = format!("{start}{page}");
        assert_eq!(markdown_of_cf_html(text.as_bytes()).as_deref(), Some("**bold** word"));
        // `-1` offsets, as some programs write them.
        let text = format!("Version:1.0\r\nStartHTML:-1\r\nEndHTML:-1\r\nStartFragment:-1\r\nEndFragment:-1\r\n{page}");
        assert_eq!(markdown_of_cf_html(text.as_bytes()).as_deref(), Some("**bold** word"));
    }

    #[test]
    fn plain_selections_and_editor_copies_stay_plain_text() {
        // A browser's plain selection, and VS Code's copy: spans and divs only.
        assert_eq!(from_browser("<span style=\"color:red\">snake_case * stars</span>"), None);
        assert_eq!(from_browser("<div><span>let a_b = 1;</span></div><div><span>a * b</span></div>"), None);
    }

    #[test]
    fn a_link_beside_paths_and_underscores_does_not_double_the_backslashes() {
        let md = from_browser(
            "<p>See <a href=\"https://example.test\">the docs</a>. The file is C:\\Users\\me\\my_notes.txt, \
             costs $5, R&amp;D</p>",
        )
        .unwrap();
        assert!(md.contains(r"C:\Users\me\my_notes.txt, costs $5, R&D"), "{md}");
        assert!(md.contains("[the docs](https://example.test)"), "{md}");
    }

    #[test]
    fn google_docs_plain_text_is_not_made_bold_and_one_cell_is_its_value() {
        let docs = "<b style=\"font-weight:normal;\" id=\"docs-internal-guid-1\"><span>just words</span></b>";
        assert_eq!(from_browser(docs), None);
        assert_eq!(from_browser("<table><tbody><tr><td>42</td></tr></tbody></table>"), None);
    }

    #[test]
    fn a_command_in_one_code_span_or_fence_is_left_as_copied() {
        assert_eq!(from_browser("<code>git status</code>"), None);
        assert_eq!(from_browser("<pre>/model opus</pre>"), None);
        assert!(from_browser("<p>Run <code>git status</code> now</p>").is_some());
    }

    #[test]
    fn a_huge_or_deeply_nested_fragment_is_not_converted() {
        let deep = format!("{}<b>x</b>{}", "<div>".repeat(500), "</div>".repeat(500));
        assert_eq!(from_browser(&deep), None);
        let big = format!("<b>x</b>{}", "y".repeat(2 << 20));
        assert_eq!(markdown_of(&big), None);
    }

    #[test]
    fn a_picture_alone_leaves_nothing_to_paste() {
        assert_eq!(from_browser("<a href=\"x\"><img src=\"data:image/png;base64,AAAA\"></a>"), None);
        assert_eq!(from_browser("<img src=\"https://example.test/a.png\">"), None);
    }

    /// What Chrome writes when its address bar is copied: the page's title as a link in the HTML
    /// (with the header and the page around the fragment), the bare address as the text.
    fn chrome_address_bar(url: &str, title: &str) -> Vec<u8> {
        let page = format!(
            "<html>\r\n<body>\r\n<!--StartFragment--><a href=\"{url}\">{title}</a><!--EndFragment-->\r\n</body>\r\n</html>"
        );
        let header = |at: [usize; 4]| {
            format!(
                "Version:0.9\r\nStartHTML:{:010}\r\nEndHTML:{:010}\r\nStartFragment:{:010}\r\nEndFragment:{:010}\r\n",
                at[0], at[1], at[2], at[3]
            )
        };
        let start = header([0; 4]).len();
        let fragment = start + page.find("<a ").unwrap();
        let end = start + page.find("<!--EndFragment").unwrap();
        format!("{}{page}", header([start, start + page.len(), fragment, end])).into_bytes()
    }

    #[test]
    fn an_address_copied_from_the_address_bar_pastes_as_the_address() {
        let url = "https://forge.example.test/";
        let cf = chrome_address_bar(url, "Forgejo: Beyond coding. We forge.");
        let html = || cf_html::fragment(&cf);
        // The HTML alone is a titled link: what was pasted before.
        assert_eq!(
            markdown_of(&html().unwrap()).as_deref(),
            Some("[Forgejo: Beyond coding. We forge.](https://forge.example.test/)")
        );
        assert_eq!(pasted(url.into(), html), url);
        // Copied with a line end, or a long address with a query: the text as copied.
        let long = "https://example.test/a/b?q=one+two&x=%20#part";
        let cf = chrome_address_bar(&long.replace('&', "&amp;"), "A page &amp; more");
        assert_eq!(pasted(format!("{long}\r\n"), || cf_html::fragment(&cf)), format!("{long}\r\n"));
        let mail = "mailto:someone@example.test";
        assert_eq!(pasted(mail.into(), || cf_html::fragment(&cf)), mail);
        // The HTML is not even read.
        assert_eq!(pasted(url.into(), || panic!("read")), url);
    }

    #[test]
    fn a_link_inside_more_text_still_becomes_markdown() {
        let cf = cf_html::cf_html("<p>See <a href=\"https://example.test/\">the page</a> first</p>");
        let html = || cf_html::fragment(cf.as_bytes());
        assert_eq!(pasted("See the page first".into(), html), "See [the page](https://example.test/) first");
        // Two addresses, an address in a sentence, a scheme-less name: not one address.
        let not = ["https://a.test/ https://b.test/", "see https://a.test/", "https://a.test/\nnext", "example.test"];
        for text in not.into_iter().chain(["C:\\x", "://x", "1http://x", "mailto:", ""]) {
            assert!(!one_url(text), "{text}");
        }
        let one = ["https://a.test", "  http://localhost:8080/x\n", "chrome://settings", "file:///C:/a.txt"];
        for text in one.into_iter().chain(["MAILTO:a@b.test"]) {
            assert!(one_url(text), "{text}");
        }
    }

    #[test]
    fn blank_runs_collapse_and_the_ends_are_trimmed() {
        assert_eq!(tidy("\n\na\r\n\r\n\r\n\r\nb  \n\n"), "a\n\nb");
    }
}
