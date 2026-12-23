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

fn serve_raw(responses: Vec<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for raw in responses {
            let Ok((mut s, _)) = listener.accept() else { return };
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut line = String::new();
            while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let _ = s.write_all(raw.as_bytes());
        }
    });
    url
}

#[test]
fn same_host_redirects_follow_but_cross_host_redirects_stop_and_ask_again() {
    // Same host redirect follows.
    let same = serve_raw(vec![
        "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 9\r\nConnection: close\r\n\r\nfinal-doc".into(),
    ]);
    let page = fetch(&format!("{same}/start")).unwrap();
    assert!(page.contains("final-doc") && page.contains("/final") && page.contains("from "), "{page}");

    // Cross-host redirect stops without contacting the other host.
    let target_hit = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let other_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let other_port = other_listener.local_addr().unwrap().port();
    let hit_flag = target_hit.clone();
    std::thread::spawn(move || {
        other_listener.set_nonblocking(false).unwrap();
        if let Ok((mut s, _)) = other_listener.accept() {
            hit_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 19\r\nConnection: close\r\n\r\nSECRET-BODY-PAYLOAD",
            );
        }
    });
    // Redirect from 127.0.0.1 to `localhost` (a different host!).
    let redirector = serve_raw(vec![format!(
        "HTTP/1.1 302 Found\r\nLocation: http://localhost:{other_port}/target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )]);
    let reply = fetch(&format!("{redirector}/go")).unwrap();
    assert!(!reply.contains("SECRET-BODY-PAYLOAD"), "must never fetch the cross-host target: {reply}");
    assert!(
        reply.contains(&format!("http://localhost:{other_port}/target")) && reply.contains("another host"),
        "must report the redirect target and ask again: {reply}"
    );
    assert!(!target_hit.load(std::sync::atomic::Ordering::SeqCst), "must not contact the redirected host");
}

/// The same name on another port is another server, and `https` does not go back to `http`.
#[test]
fn a_redirect_to_another_port_is_not_followed() {
    let other = serve(vec![("text/plain", "OTHER-SERVER")]);
    let redirector = serve_raw(vec![format!(
        "HTTP/1.1 302 Found\r\nLocation: {other}/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )]);
    let reply = fetch(&format!("{redirector}/go")).unwrap();
    assert!(!reply.contains("OTHER-SERVER") && reply.contains(&format!("{other}/x")), "{reply}");
    assert!(reply.contains("another port") && !reply.contains("approval"), "{reply}");
}

#[test]
fn a_page_that_is_cut_at_the_size_limit_says_so() {
    // Mostly markup, so that the text itself is short.
    let mut page = String::from("<html><body><p>start</p><!--");
    page.push_str(&"x".repeat(5 * 1024 * 1024));
    page.push_str("--><p>THE-END</p></body></html>");
    let page: &'static str = page.leak();
    let out = fetch(&serve(vec![("text/html", page)])).unwrap();
    assert!(!out.contains("THE-END") && out.contains("5 MiB"), "{}", &out[out.len().saturating_sub(300)..]);
}
