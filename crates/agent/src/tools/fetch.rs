//! WebFetch (roadmap M5 L5): one web page as text. HTML comes back as Markdown, other text as it
//! is; nothing else is read. It asks first, like a command, since the address leaves the computer.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Context, Handler, Output, string};

pub const NAME: &str = "WebFetch";
/// The most read of a page, and the most of its text given to the model.
const MAX_BYTES: usize = 5 * 1024 * 1024;
const MAX_CHARS: usize = 100_000;
const MAX_REDIRECTS: usize = 10;
const LIMIT: Duration = Duration::from_secs(30);

pub struct WebFetch;

impl Handler for WebFetch {
    fn name(&self) -> &'static str {
        NAME
    }

    fn description(&self) -> &'static str {
        "Fetches one web page (http or https) and returns its text: HTML as Markdown, plain text, JSON or \
         XML as it is. Long pages are cut at 100000 characters. Use it for documentation, issues and \
         references the user points to; it cannot sign in or run the page's scripts."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "The page's address, http or https"}
            },
            "required": ["url"],
            "additionalProperties": false
        })
    }

    fn call(&self, _cx: &Context, input: &serde_json::Map<String, Value>) -> Output {
        let raw = string(input, "url").ok_or("url is required.")?.trim().to_owned();
        let url = url::Url::parse(&raw).map_err(|_| format!("Not a web address: {raw}"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("Only http and https pages are fetched.".into());
        }
        // The calls run on the runtime's blocking threads, where blocking on it again is refused.
        std::thread::spawn(move || fetch(url)).join().map_err(|_| "The fetch failed.".to_owned())?
    }
}

/// Whether a redirect stays with the server it came from: the same host, scheme and port, or that
/// host's usual port for `https` instead of the one for `http`.
fn same_fetch_server(from: &url::Url, to: &url::Url) -> bool {
    let place = |url: &url::Url| (url.scheme() == "https", url.port_or_known_default());
    same_fetch_host(from, to)
        && (place(from) == place(to) || (place(from) == (false, Some(80)) && place(to) == (true, Some(443))))
}

fn same_fetch_host(a: &url::Url, b: &url::Url) -> bool {
    match (a.host(), b.host()) {
        (Some(url::Host::Domain(da)), Some(url::Host::Domain(db))) => {
            da.trim_end_matches('.').eq_ignore_ascii_case(db.trim_end_matches('.'))
        }
        (Some(url::Host::Ipv4(ia)), Some(url::Host::Ipv4(ib))) => ia == ib,
        (Some(url::Host::Ipv6(ia)), Some(url::Host::Ipv6(ib))) => ia == ib,
        _ => false,
    }
}

// Only the transport is shared. Each approved call handles its own URL and redirects.
#[derive(Default)]
struct ClientCache(std::sync::Mutex<Option<(Instant, reqwest::Client)>>);

impl ClientCache {
    fn get(
        &self,
        clock: impl FnOnce() -> Instant,
        build: impl FnOnce() -> Result<reqwest::Client, String>,
    ) -> Result<reqwest::Client, String> {
        let mut slot = self.0.lock().unwrap();
        let now = clock();
        // Proxy discovery runs when reqwest builds the client. Expire from construction,
        // even under continuous traffic. Existing fetches retain their own cheap clone.
        if let Some((built, client)) = slot.as_ref()
            && now.duration_since(*built) < Duration::from_secs(60)
        {
            return Ok(client.clone());
        }
        let client = build()?;
        *slot = Some((now, client.clone()));
        Ok(client)
    }
}

fn build_client() -> Result<reqwest::Client, String> {
    crate::runtime::install_crypto();
    let builder = reqwest::Client::builder();
    // Keep the loopback harness local even on machines with a system proxy.
    #[cfg(test)]
    let builder = builder.no_proxy();
    builder
        .timeout(LIMIT)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("claude-switch/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

fn fetch(url: url::Url) -> Output {
    static CLIENT: ClientCache = ClientCache(std::sync::Mutex::new(None));
    let client = CLIENT.get(Instant::now, build_client)?;
    crate::runtime::get().block_on(async {
        let mut current = url.clone();
        let mut hops = 0usize;
        let mut response = loop {
            let resp =
                client.get(current.clone()).send().await.map_err(|e| format!("{current} could not be fetched: {e}"))?;
            if resp.status().is_redirection()
                && let Some(location) = resp.headers().get(reqwest::header::LOCATION)
            {
                let loc =
                    location.to_str().map_err(|_| format!("{current} redirected to an unreadable address."))?.trim();
                let next =
                    current.join(loc).map_err(|_| format!("{current} redirected to an invalid address: {loc}"))?;
                if !matches!(next.scheme(), "http" | "https") {
                    return Err(format!(
                        "{current} redirected to a non-http(s) address ({next}); it was not followed."
                    ));
                }
                if !same_fetch_server(&current, &next) {
                    let (what, asks) = if same_fetch_host(&current, &next) {
                        ("port or protocol", "")
                    } else {
                        ("host", "; another host requires approval")
                    };
                    return Ok(format!(
                        "{current} redirected to {next} on another {what}. Call WebFetch with {next} if you want to \
                         fetch it{asks}."
                    ));
                }
                hops += 1;
                if hops > MAX_REDIRECTS {
                    return Err(format!("{url} redirected too many times."));
                }
                current = next;
                continue;
            }
            break resp;
        };
        let status = response.status();
        let kind = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let textual = kind.is_empty()
            || kind.starts_with("text/")
            || ["json", "xml", "javascript", "yaml", "toml"].iter().any(|t| kind.contains(t));
        if !textual {
            return Err(format!("{current} is not text ({kind}); it was not read."));
        }
        let mut body = Vec::new();
        let mut cut = false;
        while let Some(chunk) = response.chunk().await.map_err(|e| format!("{current} broke off: {e}"))? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BYTES {
                body.truncate(MAX_BYTES);
                cut = true;
                break;
            }
        }
        let text = String::from_utf8_lossy(&body).into_owned();
        let html = kind.contains("html") || (kind.is_empty() && text.trim_start().starts_with('<'));
        let mut text = if html { htmd::convert(&text).unwrap_or(text) } else { text };
        let full = text.chars().count();
        if full > MAX_CHARS {
            text = text.chars().take(MAX_CHARS).collect();
            text.push_str(&format!("\n\n[Cut: {MAX_CHARS} of {full} characters shown.]"));
        }
        if cut {
            text.push_str(&format!("\n\n[Cut: only the first {} MiB of the page were read.]", MAX_BYTES / 1024 / 1024));
        }
        let final_url = current;
        let mut head = format!("{final_url}");
        if final_url != url {
            head.push_str(&format!(" (from {url})"));
        }
        if !status.is_success() {
            head.push_str(&format!(" answered {status}"));
        }
        Ok(format!("{head}\n\n{text}"))
    })
}

#[cfg(test)]
mod tests {
    use super::same_fetch_server;

    #[test]
    fn webfetch_renews_proxy_settings_after_a_minute() {
        use std::cell::Cell;
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let cache = super::ClientCache::default();
        let builds = Cell::new(0);
        let at = |seconds| {
            cache.get(
                || start + Duration::from_secs(seconds),
                || {
                    builds.set(builds.get() + 1);
                    super::build_client()
                },
            )
        };
        let first = at(0).unwrap();
        at(59).unwrap();
        assert_eq!(builds.get(), 1);
        at(60).unwrap();
        assert_eq!(builds.get(), 2);
        at(119).unwrap();
        assert_eq!(builds.get(), 2);
        // A failed refresh must not return the stale transport or poison the next attempt.
        let expired = start + Duration::from_secs(120);
        assert!(cache.get(|| expired, || Err("proxy unavailable".into())).is_err());
        at(120).unwrap();
        assert_eq!(builds.get(), 3);
        drop(first);
    }

    #[test]
    #[ignore = "memory_harness: count local HTTP connections for repeated WebFetch calls"]
    fn memory_harness_webfetch_keep_alive() {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
        use tokio::net::TcpListener;

        const REQUESTS: usize = 8;
        let runtime = crate::runtime::get();
        let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, mut done) = tokio::sync::oneshot::channel();
        let server = runtime.spawn(async move {
            // Hyper can open another connection before a previous one returns to the pool.
            // Keep accepting while idle connections wait for their next request.
            let mut clients = tokio::task::JoinSet::new();
            let mut sockets = 0;
            loop {
                let (stream, _) = tokio::select! {
                    _ = &mut done => break,
                    result = listener.accept() => result.unwrap(),
                };
                sockets += 1;
                clients.spawn(async move {
                    let mut reader = BufReader::new(stream);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap() == 0 {
                            break;
                        }
                        let page = line.strip_prefix("GET /page/").unwrap().strip_suffix(" HTTP/1.1\r\n").unwrap();
                        let page = page.to_owned();
                        loop {
                            line.clear();
                            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                            if line == "\r\n" {
                                break;
                            }
                        }
                        let reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{page}", page.len());
                        reader.get_mut().write_all(reply.as_bytes()).await.unwrap();
                    }
                });
            }
            clients.shutdown().await;
            sockets
        });
        for n in 0..REQUESTS {
            let url = format!("http://{address}/page/{n}");
            assert_eq!(super::fetch(url.parse().unwrap()).unwrap(), format!("{url}\n\n{n}"));
        }
        stop.send(()).unwrap();
        let sockets = runtime.block_on(server).unwrap();
        println!("WebFetch: {REQUESTS} pages, {sockets} TCP connections");
        assert!(sockets < REQUESTS, "no connection was reused");
    }

    #[test]
    fn a_redirect_stays_with_the_server_or_goes_to_its_https() {
        let same = |from: &str, to: &str| same_fetch_server(&from.parse().unwrap(), &to.parse().unwrap());
        assert!(same("https://a.example/x", "https://A.example:443/y"));
        assert!(same("http://a.example:8080/x", "http://a.example:8080/y"));
        assert!(same("http://a.example/x", "https://a.example/x"));
        for (from, to) in [
            ("https://a.example/x", "http://a.example/x"),
            ("https://a.example/x", "https://a.example:8443/x"),
            ("http://a.example/x", "http://a.example:8080/x"),
            ("http://a.example:8080/x", "https://a.example/x"),
            ("https://a.example/x", "https://b.example/x"),
        ] {
            assert!(!same(from, to), "{from} {to}");
        }
    }
}
