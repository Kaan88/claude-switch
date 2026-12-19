//! M5 L5: WebFetch reads one page: HTML as Markdown, plain text as it is, a picture refused, and
//! only http and https addresses.

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;

use claude_switch_agent::tools::{Context, Handler, WebFetch};
use serde_json::json;

/// A server that answers each request with the next of `pages` (content type, body).
fn serve(pages: Vec<(&'static str, &'static str)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for (kind, body) in pages {
            let Ok((mut s, _)) = listener.accept() else { return };
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut line = String::new();
            while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

fn fetch(url: &str) -> Result<String, String> {
    let cx = Context::new(std::env::temp_dir());
    let input = json!({"url": url});
    WebFetch.call(&cx, input.as_object().unwrap())
}

#[test]
fn a_page_comes_back_as_markdown_and_other_kinds_as_they_are_or_not_at_all() {
    let url = serve(vec![
        ("text/html; charset=utf-8", "<html><body><h1>Title</h1><p>Some <b>bold</b> text.</p></body></html>"),
        ("application/json", r#"{"a": 1}"#),
        ("image/png", "PNG"),
    ]);
    let page = fetch(&format!("{url}/doc")).unwrap();
    assert!(page.contains("# Title") && page.contains("**bold**"), "{page}");
    assert!(fetch(&format!("{url}/data")).unwrap().contains(r#"{"a": 1}"#));
    assert!(fetch(&format!("{url}/pic")).unwrap_err().contains("not text"));
    assert!(fetch("file:///etc/passwd").unwrap_err().contains("Only http and https"));
    assert!(fetch("not a url").is_err());
}
