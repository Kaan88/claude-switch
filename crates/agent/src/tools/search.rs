//! WebSearch (roadmap M5 L9, decision E8): a web search through the provider chosen in Settings ›
//! Native agent. SearXNG is the first kind (the owner hosts one); Brave, Tavily and Exa are there
//! too. It asks first, like WebFetch, since the query leaves the computer.

use std::time::Duration;

use serde_json::{Value, json};

use super::{Context, Handler, Output, string};
use crate::Secret;

pub const NAME: &str = "WebSearch";
const LIMIT: Duration = Duration::from_secs(30);
/// Results given to the model when the call names no count, and the most it may ask for.
const DEFAULT_COUNT: usize = 8;
const MAX_COUNT: usize = 20;
/// The most of one result's text kept.
const SNIPPET: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchKind {
    /// A SearXNG instance's JSON API (`/search?format=json`); its `settings.yml` must list `json`
    /// under `search.formats`.
    SearXng,
    Brave,
    Tavily,
    Exa,
}

impl SearchKind {
    /// The address a provider of this kind answers at when Settings give none.
    pub fn default_url(self) -> &'static str {
        match self {
            Self::SearXng => "",
            Self::Brave => "https://api.search.brave.com/res/v1/web/search",
            Self::Tavily => "https://api.tavily.com/search",
            Self::Exa => "https://api.exa.ai/search",
        }
    }

    pub fn needs_key(self) -> bool {
        self != Self::SearXng
    }
}

/// The search provider a session searches with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchProvider {
    pub name: String,
    pub kind: SearchKind,
    /// For SearXNG, the instance's address (`https://search.example`); for the others, their API's
    /// address, or empty for its default.
    pub base_url: String,
    pub key: Option<Secret>,
}

pub struct WebSearch(pub SearchProvider);

/// One result as the model reads it.
#[derive(Debug, PartialEq, Eq)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

impl Handler for WebSearch {
    fn name(&self) -> &'static str {
        NAME
    }

    fn description(&self) -> &'static str {
        "Searches the web and returns the results' titles, addresses and short snippets. Use it to find \
         pages, then WebFetch to read one. Keep queries to what the task needs: they go to the user's search \
         provider."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "What to search for"},
                "count": {"type": "integer", "minimum": 1, "maximum": MAX_COUNT,
                          "description": "How many results, 8 if not given"}
            },
            "required": ["query"],
            "additionalProperties": false
        })
    }

    fn call(&self, _cx: &Context, input: &serde_json::Map<String, Value>) -> Output {
        let query = string(input, "query").ok_or("query is required.")?.trim().to_owned();
        if query.is_empty() {
            return Err("query is empty.".into());
        }
        let count =
            input.get("count").and_then(Value::as_u64).map_or(DEFAULT_COUNT, |n| n as usize).clamp(1, MAX_COUNT);
        let provider = self.0.clone();
        // The calls run on the runtime's blocking threads, where blocking on it again is refused.
        let hits = std::thread::spawn(move || search(&provider, &query, count))
            .join()
            .map_err(|_| "The search failed.".to_owned())??;
        Ok(render(&hits))
    }
}

/// The results as text: a numbered list of title, address and snippet.
pub fn render(hits: &[Hit]) -> String {
    if hits.is_empty() {
        return "No results.".into();
    }
    let mut out = String::new();
    for (i, hit) in hits.iter().enumerate() {
        out.push_str(&format!("{}. {}\n   {}\n", i + 1, hit.title, hit.url));
        if !hit.snippet.is_empty() {
            out.push_str(&format!("   {}\n", hit.snippet));
        }
    }
    out
}

fn search(provider: &SearchProvider, query: &str, count: usize) -> Result<Vec<Hit>, String> {
    crate::runtime::install_crypto();
    let key = provider.key.as_ref().map(Secret::expose).filter(|k| !k.is_empty());
    if provider.kind.needs_key() && key.is_none() {
        return Err(format!("{} has no key: add it in Settings › Native tabs › Tools.", provider.name));
    }
    let base = match provider.base_url.trim() {
        "" => provider.kind.default_url().to_owned(),
        url => url.trim_end_matches('/').to_owned(),
    };
    if base.is_empty() {
        return Err(format!("{} has no address: add it in Settings › Native tabs › Tools.", provider.name));
    }
    // A key travels only over https, to the address set, never on to where a redirect points.
    if key.is_some() && !base.starts_with("https://") {
        return Err(format!("{}'s address must start with https:// to send its key.", provider.name));
    }
    let client = reqwest::Client::builder()
        .timeout(LIMIT)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("claude-switch/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    let request = match provider.kind {
        SearchKind::SearXng => {
            let url = if base.ends_with("/search") { base.clone() } else { format!("{base}/search") };
            client.get(with_query(&url, &[("q", query), ("format", "json")])?)
        }
        SearchKind::Brave => client
            .get(with_query(&base, &[("q", query), ("count", &count.to_string())])?)
            .header("Accept", "application/json")
            .header("X-Subscription-Token", key.unwrap_or_default()),
        SearchKind::Tavily => {
            client.post(&base).bearer_auth(key.unwrap_or_default()).json(&json!({"query": query, "max_results": count}))
        }
        SearchKind::Exa => client.post(&base).header("x-api-key", key.unwrap_or_default()).json(&json!({
            "query": query, "numResults": count, "contents": {"text": {"maxCharacters": SNIPPET}}
        })),
    };
    let body: Value = crate::runtime::get().block_on(async {
        let response =
            request.send().await.map_err(|e| format!("{} could not be reached: {}", provider.name, e.without_url()))?;
        let status = response.status();
        let text = response.text().await.map_err(|e| format!("{} broke off: {}", provider.name, e.without_url()))?;
        if !status.is_success() {
            let hint = if provider.kind == SearchKind::SearXng && status.as_u16() == 403 {
                " SearXNG answers JSON only when its settings.yml lists json under search.formats."
            } else {
                ""
            };
            let said: String = text.chars().take(200).collect();
            return Err(format!("{} answered {status}: {said}.{hint}", provider.name));
        }
        serde_json::from_str(&text).map_err(|_| format!("{} did not answer in JSON.", provider.name))
    })?;
    Ok(hits(provider.kind, &body, count))
}

fn with_query(base: &str, pairs: &[(&str, &str)]) -> Result<url::Url, String> {
    let mut url = url::Url::parse(base).map_err(|_| format!("Not a web address: {base}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("Not a web address: {base}"));
    }
    url.query_pairs_mut().extend_pairs(pairs);
    Ok(url)
}

/// The results in a provider's answer.
pub fn hits(kind: SearchKind, body: &Value, count: usize) -> Vec<Hit> {
    let (list, snippet) = match kind {
        SearchKind::SearXng => (&body["results"], "content"),
        SearchKind::Brave => (&body["web"]["results"], "description"),
        SearchKind::Tavily => (&body["results"], "content"),
        SearchKind::Exa => (&body["results"], "text"),
    };
    let text = |v: &Value| v.as_str().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let url = text(&r["url"]);
            (!url.is_empty()).then(|| Hit {
                title: text(&r["title"]),
                url,
                snippet: text(&r[snippet]).chars().take(SNIPPET).collect(),
            })
        })
        .take(count)
        .collect()
}
