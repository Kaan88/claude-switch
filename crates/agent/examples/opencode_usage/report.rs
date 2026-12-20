//! The sums behind `opencode_usage`: one OpenCode session's model calls and tokens, read from its
//! server's `/api/session/{id}/message` rows, and the two groups (with and without Magic Context)
//! side by side. Nothing here reads or prints a message's text.

use std::collections::BTreeMap;

use serde_json::Value;

/// Tokens as OpenCode records them on an assistant row (one model call).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tokens {
    /// Input sent at full price (not read from or written to the cache).
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Tokens {
    pub fn read(v: &Value) -> Option<Self> {
        let o = v.as_object()?;
        let n = |v: Option<&Value>| v.and_then(Value::as_u64).unwrap_or(0);
        let cache = o.get("cache");
        let t = Tokens {
            input: n(o.get("input")),
            output: n(o.get("output")),
            reasoning: n(o.get("reasoning")),
            cache_read: n(cache.and_then(|c| c.get("read")).or(o.get("cacheRead"))),
            cache_write: n(cache.and_then(|c| c.get("write")).or(o.get("cacheWrite"))),
        };
        (t != Tokens::default()).then_some(t)
    }

    pub fn add(&mut self, o: &Tokens) {
        self.input += o.input;
        self.output += o.output;
        self.reasoning += o.reasoning;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
    }

    /// Everything the model read for its answer: the history it was sent.
    pub fn prompt(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }

    /// Tokens weighted by Anthropic's API price ratios, plain input = 1: a cache write 1.25 (five
    /// minute cache), a cache read 0.1, output and reasoning 5. Only a way to put the kinds on one
    /// scale; how a subscription counts them is not published.
    pub fn weighted(&self) -> f64 {
        self.input as f64
            + 1.25 * self.cache_write as f64
            + 0.1 * self.cache_read as f64
            + 5.0 * (self.output + self.reasoning) as f64
    }
}

/// One top-level OpenCode session, from its message rows.
#[derive(Clone, Debug, Default)]
pub struct SessionStats {
    /// `provider/model` of most of its calls.
    pub model: String,
    pub provider: String,
    /// The person's prompts.
    pub turns: u64,
    /// Assistant rows with usage: one model call each.
    pub calls: u64,
    pub tokens: Tokens,
    /// The longest history one call was sent.
    pub peak_prompt: u64,
    /// OpenCode's own compactions (Magic Context turns these off).
    pub compactions: u64,
    /// Calls of Magic Context's tools (`ctx_*`), which exist only while it is loaded.
    pub ctx_tools: u64,
    /// Calls whose cache write was at least half their prompt: the cache started over.
    pub cold_calls: u64,
}

impl SessionStats {
    pub fn from_rows(rows: &[Value]) -> Self {
        let mut s = SessionStats::default();
        let mut models: BTreeMap<(String, String), u64> = BTreeMap::new();
        for row in rows {
            match row["type"].as_str().unwrap_or_default() {
                "user" => s.turns += 1,
                "assistant" => {
                    for item in row["content"].as_array().into_iter().flatten() {
                        if item["type"] == "tool" && item["name"].as_str().is_some_and(|n| n.starts_with("ctx_")) {
                            s.ctx_tools += 1;
                        }
                    }
                    let Some(t) = Tokens::read(&row["tokens"]) else { continue };
                    s.calls += 1;
                    s.tokens.add(&t);
                    s.peak_prompt = s.peak_prompt.max(t.prompt());
                    if t.prompt() > 0 && t.cache_write * 2 >= t.prompt() {
                        s.cold_calls += 1;
                    }
                    let m = &row["model"];
                    let provider = m["providerID"].as_str().or(row["providerID"].as_str()).unwrap_or("?");
                    let model = m["modelID"].as_str().or(row["modelID"].as_str()).unwrap_or("?");
                    *models.entry((provider.to_owned(), model.to_owned())).or_default() += 1;
                }
                "compaction" | "compact" | "summary" => s.compactions += 1,
                "system" if row["metadata"]["notice"] == "compaction" => s.compactions += 1,
                _ => {}
            }
        }
        if let Some(((p, m), _)) = models.into_iter().max_by_key(|(_, n)| *n) {
            s.model = format!("{p}/{m}");
            s.provider = p;
        }
        s
    }
}

/// What Magic Context's own store says about one session.
#[derive(Clone, Debug, Default)]
pub struct McStats {
    /// The session is in its store at all.
    pub seen: bool,
    pub tags: u64,
    pub compartments: u64,
    /// Passes that rewrote the history sent to the model (each one costs a cache write).
    pub rewrites: u64,
    /// Its own model runs for this session (historian, recomp, dreamer and the like).
    pub runs: u64,
    pub run_tokens: Tokens,
}

/// A session as it goes into the report.
#[derive(Clone, Debug, Default)]
pub struct Row {
    pub id: String,
    pub created_ms: i64,
    pub stats: SessionStats,
    pub mc: McStats,
    /// Magic Context's child sessions seen under this one in OpenCode's list.
    pub mc_children: u64,
}

impl Row {
    pub fn with_mc(&self) -> bool {
        self.mc.seen || self.mc.tags > 0 || self.mc.runs > 0 || self.mc_children > 0 || self.stats.ctx_tools > 0
    }
}

/// The sums for one group.
#[derive(Clone, Debug, Default)]
pub struct Group {
    pub sessions: u64,
    pub turns: u64,
    pub calls: u64,
    pub tokens: Tokens,
    pub mc_runs: u64,
    pub mc_tokens: Tokens,
    pub rewrites: u64,
    pub compactions: u64,
    pub cold_calls: u64,
    pub peak_sum: u64,
}

impl Group {
    pub fn add(&mut self, r: &Row) {
        self.sessions += 1;
        self.turns += r.stats.turns;
        self.calls += r.stats.calls;
        self.tokens.add(&r.stats.tokens);
        self.mc_runs += r.mc.runs;
        self.mc_tokens.add(&r.mc.run_tokens);
        self.rewrites += r.mc.rewrites;
        self.compactions += r.stats.compactions;
        self.cold_calls += r.stats.cold_calls;
        self.peak_sum += r.stats.peak_prompt;
    }
}

/// Rows grouped by (provider, with Magic Context).
pub fn groups(rows: &[Row]) -> BTreeMap<(String, bool), Group> {
    let mut out: BTreeMap<(String, bool), Group> = BTreeMap::new();
    for r in rows {
        out.entry((r.stats.provider.clone(), r.with_mc())).or_default().add(r);
    }
    out
}

/// The whole report as text.
pub fn render(rows: &[Row], db_note: &str) -> String {
    let mut o = String::new();
    o.push_str(&format!(
        "{:<10} {:<10} {:<2} {:<30} {:>5} {:>5} {:>8} {:>8} {:>8} {:>8} {:>8} {:>5} {:>5} {:>8} {:>4} {:>4}\n",
        "date",
        "session",
        "MC",
        "model",
        "turns",
        "calls",
        "input",
        "c.write",
        "c.read",
        "output",
        "peak",
        "cold",
        "mcrun",
        "mc.tok",
        "rewr",
        "comp"
    ));
    for r in rows {
        let s = &r.stats;
        let id: String = r.id.chars().rev().take(10).collect::<Vec<_>>().into_iter().rev().collect();
        o.push_str(&format!(
            "{:<10} {:<10} {:<2} {:<30} {:>5} {:>5} {:>8} {:>8} {:>8} {:>8} {:>8} {:>5} {:>5} {:>8} {:>4} {:>4}\n",
            date(r.created_ms),
            id,
            if r.with_mc() { "y" } else { "n" },
            cut(&s.model, 30),
            s.turns,
            s.calls,
            k(s.tokens.input),
            k(s.tokens.cache_write),
            k(s.tokens.cache_read),
            k(s.tokens.output + s.tokens.reasoning),
            k(s.peak_prompt),
            s.cold_calls,
            r.mc.runs,
            k(r.mc.run_tokens.prompt() + r.mc.run_tokens.output + r.mc.run_tokens.reasoning),
            r.mc.rewrites,
            r.mc.compartments,
        ));
    }
    o.push_str("\nSummary (per user turn; MC overhead = Magic Context's own runs, weighted)\n");
    o.push_str(&format!(
        "{:<12} {:<4} {:>4} {:>6} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9} {:>6} {:>6}\n",
        "provider",
        "MC",
        "sess",
        "turns",
        "calls/t",
        "input/t",
        "write/t",
        "read/t",
        "out/t",
        "MCovh/t",
        "weight/t",
        "avgpeak",
        "hit%",
        "cold%"
    ));
    let gs = groups(rows);
    for ((provider, mc), g) in &gs {
        let per = |v: f64| if g.turns == 0 { 0.0 } else { v / g.turns as f64 };
        let prompt = g.tokens.prompt() as f64;
        let pct = |v: f64, of: f64| if of == 0.0 { 0.0 } else { 100.0 * v / of };
        o.push_str(&format!(
            "{:<12} {:<4} {:>4} {:>6} {:>9.1} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9} {:>5.0}% {:>5.0}%\n",
            cut(provider, 12),
            if *mc { "with" } else { "w/o" },
            g.sessions,
            g.turns,
            per(g.calls as f64),
            k(per(g.tokens.input as f64) as u64),
            k(per(g.tokens.cache_write as f64) as u64),
            k(per(g.tokens.cache_read as f64) as u64),
            k(per((g.tokens.output + g.tokens.reasoning) as f64) as u64),
            k(per(g.mc_tokens.weighted()) as u64),
            k(per(g.tokens.weighted() + g.mc_tokens.weighted()) as u64),
            k(g.peak_sum.checked_div(g.sessions).unwrap_or(0)),
            pct(g.tokens.cache_read as f64, prompt),
            pct(g.cold_calls as f64, g.calls as f64),
        ));
    }
    o.push_str("\nPer 100K tokens of history sent (input + cache read + cache write)\n");
    o.push_str(&format!(
        "{:<12} {:<4} {:>10} {:>10} {:>10} {:>10} {:>10} {:>8} {:>8}\n",
        "provider", "MC", "input", "c.write", "output", "MCovh", "weighted", "rewrites", "OCcomp"
    ));
    for ((provider, mc), g) in &gs {
        let prompt = g.tokens.prompt() as f64;
        let per = |v: f64| if prompt == 0.0 { 0.0 } else { v * 100_000.0 / prompt };
        o.push_str(&format!(
            "{:<12} {:<4} {:>10} {:>10} {:>10} {:>10} {:>10} {:>8} {:>8}\n",
            cut(provider, 12),
            if *mc { "with" } else { "w/o" },
            k(per(g.tokens.input as f64) as u64),
            k(per(g.tokens.cache_write as f64) as u64),
            k(per((g.tokens.output + g.tokens.reasoning) as f64) as u64),
            k(per(g.mc_tokens.weighted()) as u64),
            k(per(g.tokens.weighted() + g.mc_tokens.weighted()) as u64),
            g.rewrites,
            g.compactions,
        ));
    }
    o.push_str(&format!(
        "\n{db_note}\nSessions differ in length, task and model, so treat the groups as a rough comparison.\n\
         weight = Anthropic API price ratios (input 1, cache write 1.25, cache read 0.1, output 5).\n\
         cold = calls whose cache write was at least half their history (the cache started over).\n\
         Subagent sessions (Task) are not counted; Magic Context's own runs are, from its store,\n\
         weighted the same though they may run on a cheaper model.\n"
    ));
    o
}

/// `12.3K`, `4.5M`.
pub fn k(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{:.1}K", n as f64 / 1000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut kept: String = s.chars().take(max - 1).collect();
    kept.push('~');
    kept
}

/// `YYYY-MM-DD` (UTC) of a time in milliseconds.
pub fn date(ms: i64) -> String {
    if ms <= 0 {
        return "?".into();
    }
    let (y, m, d) = civil(ms.div_euclid(86_400_000));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Milliseconds at the start of `YYYY-MM-DD` (UTC).
pub fn parse_date(s: &str) -> Option<i64> {
    let mut it = s.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, d) = (it.next()??, it.next()??, it.next()??);
    if it.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days from civil (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400_000)
}

fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(provider: &str, input: u64, write: u64, read: u64, out: u64) -> Value {
        json!({"type": "assistant", "model": {"providerID": provider, "modelID": "m"},
               "tokens": {"input": input, "output": out, "reasoning": 0, "cache": {"read": read, "write": write}},
               "content": [{"type": "text", "text": "secret"}]})
    }

    #[test]
    fn a_session_counts_calls_turns_and_tokens() {
        let rows = vec![
            json!({"type": "user", "text": "hi"}),
            call("anthropic", 10, 50_000, 0, 100),
            json!({"type": "assistant", "tokens": {"input": 0, "output": 0, "cache": {"read": 0, "write": 0}}}),
            json!({"type": "user", "text": "more"}),
            call("anthropic", 5, 1_000, 50_000, 200),
            json!({"type": "assistant", "content": [{"type": "tool", "name": "ctx_search"}]}),
            json!({"type": "compaction", "summary": "x"}),
        ];
        let s = SessionStats::from_rows(&rows);
        assert_eq!((s.turns, s.calls, s.compactions, s.ctx_tools, s.cold_calls), (2, 2, 1, 1, 1));
        assert_eq!(s.tokens.cache_write, 51_000);
        assert_eq!(s.peak_prompt, 51_005);
        assert_eq!(s.model, "anthropic/m");
        assert_eq!(s.provider, "anthropic");
    }

    #[test]
    fn groups_split_by_provider_and_magic_context() {
        let mut a = Row { id: "ses_a".into(), ..Default::default() };
        a.stats = SessionStats::from_rows(&[json!({"type": "user"}), call("anthropic", 1, 2, 3, 4)]);
        let mut b = a.clone();
        b.mc.tags = 4;
        b.mc.runs = 1;
        b.mc.run_tokens = Tokens { input: 100, ..Default::default() };
        let gs = groups(&[a.clone(), b.clone(), b]);
        assert_eq!(gs[&("anthropic".to_owned(), false)].sessions, 1);
        assert_eq!(gs[&("anthropic".to_owned(), true)].sessions, 2);
        assert_eq!(gs[&("anthropic".to_owned(), true)].mc_runs, 2);
        let text = render(&[a], "db");
        assert!(!text.contains("secret"));
        assert!(text.contains("anthropic"));
    }

    #[test]
    fn weighting_and_dates() {
        let t = Tokens { input: 100, output: 10, reasoning: 0, cache_read: 1000, cache_write: 100 };
        assert!((t.weighted() - (100.0 + 125.0 + 100.0 + 50.0)).abs() < 1e-9);
        assert_eq!(date(parse_date("2026-12-19").unwrap()), "2026-12-19");
        assert_eq!(date(parse_date("2000-02-29").unwrap() + 3_600_000), "2000-02-29");
        assert_eq!(parse_date("2026-13-01"), None);
        assert_eq!(k(12_345), "12.3K");
        assert_eq!(k(2_500_000), "2.5M");
    }
}
