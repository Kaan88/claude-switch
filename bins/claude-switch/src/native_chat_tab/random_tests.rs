//! Seeded randomised lifecycle test on a real native tab with dynamic `FakeModel` servers.
//!
//! Exercises interleaved user actions, background shells (parent and subagent), MCP worker calls,
//! subagents, permission asks, side questions, model switches, endpoint replacements in Settings,
//! MCP restarts, handovers (request/cancel), undo/redo, Stop, tab close + immediate reopen, and
//! app exit + restart, verifying all session/tab invariants after every step and at rest.
//!
//! Environment overrides:
//! - `CS_RANDOM_SEQUENCES`: number of sequences to run (default 300).
//! - `CS_RANDOM_SEED`: hex or decimal u64 base seed (default `0x5EED_1220_C1A0_DE57`).
//! - `CS_RANDOM_THREADS`: worker threads (default 4 on Unix, 2 on Windows).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Recorded, Reply, Tokens};
use claude_switch_agent::shown::ShownKind;
use claude_switch_agent::{Answer, Session};
use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};
use claude_switch_core::{Roots, config as settings, secret};

use super::NativeTab;
use super::tests::dispatch_send;
use crate::opencode_chat::types::{Ask, LinkState, ModelRef, SendState};
use crate::source::Source;
use crate::state::AppState;

const DEFAULT_SEED: u64 = 0x5EED_1220_C1A0_DE57;
const DEFAULT_SEQUENCES: usize = 300;
const KEY_A: &str = "sk-rand-key-a-00000001";
const KEY_B: &str = "sk-rand-key-b-00000002";
const KEY_C: &str = "sk-rand-key-c-00000003";

/// Simple deterministic SplitMix64 PRNG so every sequence is 100% reproducible from its seed.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range(&mut self, lo: usize, hi: usize) -> usize {
        debug_assert!(lo < hi);
        lo + (self.next_u64() as usize) % (hi - lo)
    }

    fn chance(&mut self, pct: usize) -> bool {
        self.range(0, 100) < pct
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventKind {
    Send,
    BgShellStart,
    BgShellOutput,
    BgShellEnd,
    McpCallStart,
    McpCallEnd,
    SubagentStart,
    SubagentEnd,
    SubagentStartShell,
    PermissionAsk,
    PermissionAnswer,
    SideQuestion,
    ModelSwitch,
    EndpointReplacedInSettings,
    McpRestart,
    HandoverRequest,
    HandoverCancel,
    Undo,
    Redo,
    Stop,
    TabCloseImmediateReopen,
    AppExitAndRestart,
}

#[derive(Default)]
struct DynamicState {
    dir: PathBuf,
    child_gates: HashMap<String, mpsc::Receiver<()>>,
    fired_directives: HashSet<String>,
}

fn bg_shell_command(dir: &Path, tag: &str) -> String {
    let started = dir.join(format!("started_{tag}"));
    let extra = dir.join(format!("extra_{tag}"));
    let extra_done = dir.join(format!("extra_done_{tag}"));
    let end = dir.join(format!("end_{tag}"));
    let escaped = dir.join(format!("escaped_{tag}"));
    if cfg!(windows) {
        let q = |p: &Path| p.to_string_lossy().replace('\'', "''");
        format!(
            "Write-Output ('BG_OUT_' + '{tag}'); Set-Content -Path '{}' -Value '1'; \
             while (-not (Test-Path '{}')) {{ \
               if ((Test-Path '{}') -and (-not (Test-Path '{}'))) {{ \
                 Write-Output ('BG_EXTRA_' + '{tag}'); Set-Content -Path '{}' -Value '1' \
               }}; \
               Start-Sleep -Milliseconds 15 \
             }}; \
             Set-Content -Path '{}' -Value '1'",
            q(&started),
            q(&end),
            q(&extra),
            q(&extra_done),
            q(&extra_done),
            q(&escaped)
        )
    } else {
        let q = |p: &Path| p.to_string_lossy().replace('\'', "'\\''");
        format!(
            "printf 'BG_OUT_%s\\n' '{tag}'; touch '{}'; \
             while [ ! -f '{}' ]; do \
               if [ -f '{}' ] && [ ! -f '{}' ]; then \
                 printf 'BG_EXTRA_%s\\n' '{tag}'; touch '{}'; \
               fi; \
               sleep 0.015; \
             done; \
             touch '{}'",
            q(&started),
            q(&end),
            q(&extra),
            q(&extra_done),
            q(&extra_done),
            q(&escaped)
        )
    }
}

fn extract_last_tag(text: &str, prefix: &str) -> Option<String> {
    let start = text.rfind(prefix)? + prefix.len();
    let rest = &text[start..];
    let end = rest.find(']')?;
    Some(rest[..end].to_owned())
}

fn ends_with_bg_notice(text: &str) -> bool {
    let trimmed = text.trim_end();
    trimmed.ends_with("</task-notification>")
        || (!trimmed.contains("[P:")
            && (trimmed.contains("<system-reminder>") || trimmed.contains("Finished in the background")))
}

fn request_system(json: &serde_json::Value) -> String {
    match &json["system"] {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(items) => {
            items.iter().filter_map(|v| v["text"].as_str()).collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

fn last_message_text_and_tool_result(json: &serde_json::Value) -> (String, bool) {
    let Some(last) = json["messages"].as_array().and_then(|arr| arr.last()) else {
        return (String::new(), false);
    };
    let mut text = String::new();
    let mut has_tool_result = false;
    match &last["content"] {
        serde_json::Value::String(s) => text.push_str(s),
        serde_json::Value::Array(blocks) => {
            for b in blocks {
                if b["type"].as_str() == Some("tool_result") {
                    has_tool_result = true;
                }
                if let Some(t) = b["text"].as_str() {
                    text.push_str(t);
                    text.push('\n');
                }
            }
        }
        _ => {}
    }
    (text, has_tool_result)
}

fn is_side_question_request(json: &serde_json::Value) -> bool {
    let sys = request_system(json);
    let (last, _) = last_message_text_and_tool_result(json);
    sys.contains("Answer only the following side question") || last.contains("Answer only the following side question")
}

fn is_summary_request(json: &serde_json::Value) -> bool {
    let sys = request_system(json);
    let (last, _) = last_message_text_and_tool_result(json);
    sys.contains("Return only a JSON object of eight Markdown strings:")
        || last.contains("Return only a JSON object of eight Markdown strings:")
        || sys.contains("Summarize the supplied conversation excerpt.")
        || last.contains("Write a checkpoint for the model that will continue this task.")
}

fn is_aux_request(json: &serde_json::Value) -> bool {
    let sys = request_system(json);
    sys.contains("You name chat sessions.")
        || sys.contains("You are a subagent:")
        || is_side_question_request(json)
        || is_summary_request(json)
}

fn make_handler(shared: Arc<Mutex<DynamicState>>) -> impl Fn(&Recorded) -> Reply + Send + Sync {
    move |rec: &Recorded| {
        let json = rec.json();
        let sys = request_system(&json);
        let (last_text, has_tool_result) = last_message_text_and_tool_result(&json);
        let say = |t: &str| fake::anthropic_turn(&[t], &[], Tokens::default());

        if sys.contains("You name chat sessions.") {
            return say("Random tab title");
        }
        if is_side_question_request(&json) {
            return say("Side answer ok.");
        }
        if is_summary_request(&json) {
            return say(r#"{"goal":"Random handover summary"}"#);
        }
        if sys.contains("You are a subagent:") {
            if has_tool_result {
                return say("Child tool finished.");
            }
            if let Some(tag) = extract_last_tag(&last_text, "[CHILD_SHELL:") {
                let first = shared.lock().unwrap().fired_directives.insert(format!("child_sh:{tag}"));
                if first {
                    let dir = shared.lock().unwrap().dir.clone();
                    let cmd = bg_shell_command(&dir, &tag);
                    return fake::anthropic_turn(
                        &[],
                        &[Call(
                            &format!("cb_{tag}"),
                            "Bash",
                            serde_json::json!({"command": cmd, "run_in_background": true, "description": format!("child_bg_{tag}")}),
                        )],
                        Tokens::default(),
                    );
                }
            }
            if let Some(tag) = extract_last_tag(&last_text, "[CHILD:") {
                let gate = shared.lock().unwrap().child_gates.remove(&tag);
                if let Some(rx) = gate {
                    return Reply::Gate(rx, Box::new(say(&format!("Child done {tag}."))));
                }
                return say(&format!("Child done {tag}."));
            }
            return say("Child ok.");
        }
        // Parent conversation turn.
        if has_tool_result {
            return say("Tool finished.");
        }
        if last_text.trim_start().starts_with("## Goal") || last_text.contains("\n## Goal\n") {
            return say("Handover continued.");
        }
        if ends_with_bg_notice(&last_text) {
            return say("Acknowledged background result.");
        }
        // Only honor a directive from the newest user prompt block (after any merged earlier
        // unanswered prompt), and fire each directive at most once per sequence.
        let latest_block = last_text.rfind("[P:").map_or(last_text.as_str(), |pos| &last_text[pos..]);
        if let Some(tag) = extract_last_tag(latest_block, "[BG_SHELL:")
            && shared.lock().unwrap().fired_directives.insert(format!("bg:{tag}"))
        {
            let dir = shared.lock().unwrap().dir.clone();
            let cmd = bg_shell_command(&dir, &tag);
            return fake::anthropic_turn(
                &[],
                &[Call(
                    &format!("bg_{tag}"),
                    "Bash",
                    serde_json::json!({"command": cmd, "run_in_background": true, "description": format!("bg_{tag}")}),
                )],
                Tokens::default(),
            );
        }
        if let Some(tag) = extract_last_tag(latest_block, "[ASK_PERM:")
            && shared.lock().unwrap().fired_directives.insert(format!("ask:{tag}"))
        {
            return fake::anthropic_turn(
                &[],
                &[Call(
                    &format!("ask_{tag}"),
                    "Bash",
                    serde_json::json!({"command": format!("echo ASK_OK_{tag}"), "description": format!("ask_{tag}")}),
                )],
                Tokens::default(),
            );
        }
        if let Some(tag) = extract_last_tag(latest_block, "[SUBAGENT:")
            && shared.lock().unwrap().fired_directives.insert(format!("sub:{tag}"))
        {
            return fake::anthropic_turn(
                &[],
                &[Call(
                    &format!("task_{tag}"),
                    "Task",
                    serde_json::json!({"description": format!("sub_{tag}"), "prompt": format!("[CHILD:{tag}]"), "run_in_background": true}),
                )],
                Tokens::default(),
            );
        }
        if let Some(tag) = extract_last_tag(latest_block, "[SUBAGENT_SHELL:")
            && shared.lock().unwrap().fired_directives.insert(format!("subsh:{tag}"))
        {
            return fake::anthropic_turn(
                &[],
                &[Call(
                    &format!("tasksh_{tag}"),
                    "Task",
                    serde_json::json!({"description": format!("subsh_{tag}"), "prompt": format!("[CHILD_SHELL:{tag}]")}),
                )],
                Tokens::default(),
            );
        }
        say("Prompt answered.")
    }
}

fn model_info(id: &str) -> NativeModel {
    NativeModel { id: id.into(), context_window: Some(200_000), manual_window: true, efforts: Vec::new() }
}

fn endpoint(name: &str, url: &str) -> Endpoint {
    Endpoint {
        name: name.into(),
        format: NativeFormat::Anthropic,
        base_url: url.into(),
        key_env: None,
        chatgpt: false,
        models: vec![model_info("sonnet"), model_info("opus")],
        cold_minutes: None,
        provider: None,
    }
}

struct WorkerPool {
    scratch: crate::testing::Scratch,
    roots: Roots,
    keys: secret::testing::Keys,
    a: FakeModel,
    b: FakeModel,
    c: FakeModel,
    origin_b: String,
    origin_c: String,
    a_name: String,
    b_name: String,
    c_name: String,
    shared: Arc<Mutex<DynamicState>>,
}

impl WorkerPool {
    fn new(worker_idx: usize) -> Self {
        let scratch = crate::testing::Scratch::created(&format!("cs-rand-w{worker_idx}"));
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let shared = Arc::new(Mutex::new(DynamicState::default()));
        let a = FakeModel::start_dynamic(make_handler(shared.clone()));
        let b = FakeModel::start_dynamic(make_handler(shared.clone()));
        let c = FakeModel::start_dynamic(make_handler(shared.clone()));
        let origin = |url: &str| claude_switch_agent::providers::origin(url).unwrap();
        let (origin_a, origin_b, origin_c) = (origin(&a.url), origin(&b.url), origin(&c.url));
        let keys = secret::testing::Keys::new(&roots);
        let a_name = keys.endpoint("Rand A");
        let b_name = keys.endpoint("Rand B");
        let c_name = keys.endpoint("Rand C");
        keys.save_at("Rand A", Some(&origin_a), KEY_A).unwrap();
        keys.save_at("Rand B", Some(&origin_b), KEY_B).unwrap();
        keys.save_at("Rand C", Some(&origin_c), KEY_C).unwrap();
        Self { scratch, roots, keys, a, b, c, origin_b, origin_c, a_name, b_name, c_name, shared }
    }

    fn reset_for_sequence(&self, seq_idx: usize) -> PathBuf {
        let dir = self.scratch.join(format!("seq_{seq_idx}"));
        std::fs::create_dir_all(&dir).unwrap();
        {
            let mut s = self.shared.lock().unwrap();
            s.dir = dir.clone();
            s.child_gates.clear();
            s.fired_directives.clear();
        }
        self.a.clear_requests();
        self.b.clear_requests();
        self.c.clear_requests();
        // Ensure B points back to its own original server/key before every sequence.
        let _ = self.keys.remove_queued("Rand B");
        self.keys.save_at("Rand B", Some(&self.origin_b), KEY_B).unwrap();
        let mut cfg = settings::load(&self.roots);
        cfg.native_agent.endpoints = vec![
            endpoint(&self.a_name, &self.a.url),
            endpoint(&self.b_name, &self.b.url),
            endpoint(&self.c_name, &self.c.url),
        ];
        settings::save(&self.roots, &cfg).unwrap();
        dir
    }

    fn all_requests(&self) -> Vec<(String, Recorded)> {
        let mut out = Vec::new();
        for (url, m) in [(&self.a.url, &self.a), (&self.b.url, &self.b), (&self.c.url, &self.c)] {
            for r in m.model_requests() {
                out.push((url.clone(), r));
            }
        }
        out
    }
}

struct TrackedPrompt {
    tag: String,
    allowed_urls: HashSet<String>,
    /// True if sent while selection was invalid, or invalidated before delivery.
    may_be_held_or_undone: bool,
}

struct TrackedShell {
    tag: String,
    from_child: bool,
    released: bool,
    killed_by_close_or_undo: bool,
}

struct TrackedMcp {
    job: String,
    finish: Option<Box<dyn FnOnce() + Send>>,
    released: bool,
}

struct TrackedSubagent {
    release: Option<mpsc::Sender<()>>,
    released: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ShownItem {
    kind: String,
    text: String,
}

fn snapshot_shown(session: &Session) -> Vec<ShownItem> {
    session
        .shown()
        .into_iter()
        .filter_map(|s| match s.kind {
            ShownKind::Prompt(p) => Some(ShownItem { kind: "prompt".into(), text: p }),
            ShownKind::Answer(a) => Some(ShownItem { kind: "answer".into(), text: a }),
            ShownKind::Tool { id, name, result, .. } => {
                let res = result.map(|(t, err)| format!("{err}:{t}")).unwrap_or_default();
                Some(ShownItem { kind: format!("tool:{name}:{id}"), text: res })
            }
            ShownKind::Compacted(c) => Some(ShownItem { kind: "compacted".into(), text: c }),
            ShownKind::Background(b) => Some(ShownItem { kind: "background".into(), text: b }),
            ShownKind::Error(e) => Some(ShownItem { kind: "error".into(), text: e }),
            ShownKind::Thought(_) => None,
        })
        .collect()
}

fn tick(st: &mut AppState) {
    st.take_native_handovers();
    st.check_native_points(Instant::now());
    st.drain_opencode_chats(Instant::now());
}

fn tab_ready(st: &AppState, id: u64) -> bool {
    st.native_session(id).is_some()
        && st
            .tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.attention_status())
            .is_some_and(|s| matches!(s.link, LinkState::Ready { .. }))
}

fn auto_approve_bg_asks(st: &AppState, id: u64) {
    let Some(session) = st.native_session(id) else { return };
    if let Some(status) = st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()).and_then(|p| p.attention_status()) {
        for ask in &status.asks {
            if let Ask::Permission(p) = ask
                && (p.key.id.starts_with("bg_") || p.key.id.starts_with("cb_"))
            {
                session.answer(&p.key.id, Answer::Once);
            }
        }
    }
    for c in session.children() {
        for ask in &c.asks {
            if ask.id.starts_with("cb_") {
                session.answer_child(&c.id, &ask.id, Answer::Once);
            }
        }
    }
}

fn try_stage_and_dispatch(st: &mut AppState, id: u64, prompt: &str) -> bool {
    use mdshared_ui::host::KeyPress;
    use mdshared_ui::keys::{KeyName, Mods};

    let Some(pane) = st.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) else {
        return false;
    };
    let now = Instant::now();
    // Clear any leftover PutBack draft so our prompt is staged cleanly as one message.
    if pane.draft().is_some() {
        return false;
    }
    pane.paste(now, prompt, None);
    let enter = KeyPress { name: Some(KeyName::Enter), mods: Mods::default(), text: None, repeat: false };
    if !pane.key(now, &enter).checkpoint_send {
        return false;
    }
    pane.tag_staged_ops(1);
    dispatch_send(st, id);
    true
}

fn open_user_asks(st: &AppState, id: u64) -> Vec<String> {
    st.tabs
        .get(id)
        .and_then(|t| t.opencode_chat.as_ref())
        .and_then(|p| p.attention_status())
        .map(|status| {
            status
                .asks
                .iter()
                .filter_map(|a| match a {
                    Ask::Permission(p) if p.key.id.starts_with("ask_") => Some(p.key.id.clone()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn run_sequence(pool: &WorkerPool, base_seed: u64, seq_idx: usize) {
    let seq_seed = base_seed ^ ((seq_idx as u64).wrapping_mul(0xD1B5_4A32_D192_ED03));
    let mut rng = Rng::new(seq_seed);
    let dir = pool.reset_for_sequence(seq_idx);
    let mut trace: Vec<String> = Vec::new();
    let fail = |msg: &str, trace: &[String]| -> ! {
        panic!(
            "RANDOM TAB TEST FAILED\nbase_seed=0x{base_seed:016x} seq={seq_idx} seq_seed=0x{seq_seed:016x}\n\
             reason: {msg}\ntrace:\n  {}",
            trace.join("\n  ")
        );
    };

    let mut st = AppState::new(Source::Real(pool.roots.clone()), None, Default::default());
    let initial_tab = NativeTab {
        scheduled: None,
        session: format!("ses_rand_{seq_idx}_{}", rng.next_u64() & 0xffff),
        endpoint: pool.a_name.clone(),
        model: "sonnet".into(),
        edits: false,
        effort: None,
        auto: false,
        network: false,
    };
    let mut id = st.open_native_agent_tab(&dir, Some(initial_tab), None).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !tab_ready(&st, id) {
        if Instant::now() >= deadline {
            fail("initial tab never became ready", &trace);
        }
        std::thread::sleep(Duration::from_millis(10));
        tick(&mut st);
    }

    let mut prompts: Vec<TrackedPrompt> = Vec::new();
    let mut shells: Vec<TrackedShell> = Vec::new();
    let mut mcps: Vec<TrackedMcp> = Vec::new();
    let mut subagents: Vec<TrackedSubagent> = Vec::new();
    let mut b_url = pool.b.url.clone();
    let mut chosen_endpoint = pool.a_name.clone();
    let mut chosen_url = pool.a.url.clone();
    let mut selection_invalid = false;
    let mut stopped_quiet = false;
    let mut handover_requested = false;
    let mut handovers_completed: usize = 0;
    let mut expected_max_handovers: usize = 0;
    let mut last_session_id = st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();
    let mut mcp_counter = 0usize;
    let mut prompt_counter = 0usize;
    let mut answered_asks: HashSet<String> = HashSet::new();
    let mut side_threads: Vec<std::thread::JoinHandle<()>> = Vec::new();

    let url_for_name = |name: &str, b_url: &str| -> String {
        if name == pool.a_name {
            pool.a.url.clone()
        } else if name == pool.b_name {
            b_url.to_owned()
        } else {
            pool.c.url.clone()
        }
    };

    let check_invariants = |st: &mut AppState,
                            id: u64,
                            prompts: &[TrackedPrompt],
                            shells: &[TrackedShell],
                            handover_requested: &mut bool,
                            handovers_completed: &mut usize,
                            expected_max_handovers: usize,
                            last_session_id: &mut String,
                            trace: &[String]| {
        tick(st);
        auto_approve_bg_asks(st, id);
        if let Some(cur_sid) = st.tabs.get(id).and_then(|t| t.native.as_ref()).map(|n| n.session.clone())
            && cur_sid != *last_session_id
        {
            *handovers_completed += 1;
            *handover_requested = false;
            *last_session_id = cur_sid;
            if *handovers_completed > expected_max_handovers {
                fail(
                    &format!(
                        "handover completed {} times but at most {} were requested",
                        *handovers_completed, expected_max_handovers
                    ),
                    trace,
                );
            }
        }

        // Rule 1: no prompt sent twice or to an endpoint other than the one chosen for it.
        let mut seen_new_prompt: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for (url, rec) in pool.all_requests() {
            let json = rec.json();
            if is_aux_request(&json) {
                continue;
            }
            let (last_text, has_tool_result) = last_message_text_and_tool_result(&json);
            if has_tool_result {
                continue;
            }
            if !ends_with_bg_notice(&last_text)
                && !last_text.trim_start().starts_with("## Goal")
                && !last_text.trim_start().starts_with("<task-notification>")
                && !last_text.contains("\n## Goal\n")
                && let Some(tag) = extract_last_tag(&last_text, "[P:")
            {
                let sys = request_system(&json);
                let summary = format!(
                    "url={url} msgs={} sys={:?} last={:?}",
                    json["messages"].as_array().map_or(0, Vec::len),
                    &sys[..sys.len().min(60)],
                    &last_text[..last_text.len().min(100)]
                );
                seen_new_prompt.entry(tag).or_default().push((url, summary));
            }
        }
        for p in prompts {
            if let Some(hits) = seen_new_prompt.get(&p.tag) {
                if hits.len() > 1 {
                    let details: Vec<&str> = hits.iter().map(|(_, s)| s.as_str()).collect();
                    fail(&format!("prompt {} was sent {} times: {details:?}", p.tag, hits.len()), trace);
                }
                for (u, _) in hits {
                    if !p.allowed_urls.contains(u) {
                        fail(
                            &format!(
                                "prompt {} was sent to wrong endpoint {u} (allowed: {:?}; A={} B={} C={} live_ep={:?} ep_changed={:?} invalid={:?} switch={:?})",
                                p.tag,
                                p.allowed_urls,
                                pool.a.url,
                                pool.b.url,
                                pool.c.url,
                                st.native_lives
                                    .get(&id)
                                    .and_then(|l| l.endpoint.as_ref().map(|e| (&e.name, &e.base_url))),
                                st.native_meter(id)
                                    .map(|m| m.endpoint_changed.load(std::sync::atomic::Ordering::Acquire)),
                                st.native_meter(id).map(|m| m.is_selection_invalid()),
                                st.native_meter(id).map(|m| m.switch.lock().unwrap().clone()),
                            ),
                            trace,
                        );
                    }
                }
            }
        }

        // Rule 2 (step check): no background shell escaped after being killed by close/undo.
        for sh in shells {
            if sh.killed_by_close_or_undo && dir.join(format!("escaped_{}", sh.tag)).exists() {
                let diag = format!(
                    "shell {} kept running after close/undo (escaped marker found; released={} from_child={} started={} end={} live_shells={:?})",
                    sh.tag,
                    sh.released,
                    sh.from_child,
                    dir.join(format!("started_{}", sh.tag)).exists(),
                    dir.join(format!("end_{}", sh.tag)).exists(),
                    st.native_session(id).map(|s| s.shells())
                );
                fail(&diag, trace);
            }
        }
        // Running shells on the live session must also appear in panels.shells after drain.
        if let Some(session) = st.native_session(id) {
            let running_ids: Vec<String> =
                session.shells().into_iter().filter(|s| s.ended.is_none()).map(|s| s.id).collect();
            if !running_ids.is_empty() {
                let missing = st
                    .tabs
                    .get(id)
                    .and_then(|t| t.opencode_chat.as_ref())
                    .and_then(|p| p.attention_status())
                    .is_some_and(|status| {
                        running_ids
                            .iter()
                            .any(|rid| !status.panels.shells.iter().any(|p| p.id == *rid && p.ended.is_none()))
                    });
                if missing {
                    // Allow a brief window for register()'s disk save -> Event::Shells notification.
                    let panel_deadline = Instant::now() + Duration::from_millis(250);
                    while Instant::now() < panel_deadline {
                        st.drain_opencode_chats(Instant::now());
                        let still_missing = st
                            .tabs
                            .get(id)
                            .and_then(|t| t.opencode_chat.as_ref())
                            .and_then(|p| p.attention_status())
                            .is_some_and(|after| {
                                running_ids.iter().any(|rid| {
                                    session.shells().iter().any(|s| s.id == *rid && s.ended.is_none())
                                        && !after.panels.shells.iter().any(|p| p.id == *rid && p.ended.is_none())
                                })
                            });
                        if !still_missing {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    if let Some(after) =
                        st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()).and_then(|p| p.attention_status())
                    {
                        for rid in &running_ids {
                            if session.shells().iter().any(|s| s.id == *rid && s.ended.is_none())
                                && !after.panels.shells.iter().any(|p| p.id == *rid && p.ended.is_none())
                            {
                                fail(
                                    &format!(
                                        "running shell {rid} missing from Shells panel: {:?}",
                                        after.panels.shells
                                    ),
                                    trace,
                                );
                            }
                        }
                    }
                }
            }
        }
    };

    let n_events = rng.range(5, 13);
    for step in 0..n_events {
        // Choose from all 22 event kinds, weighting toward meaningful transitions for current state.
        let mut choices = vec![
            EventKind::Send,
            EventKind::BgShellStart,
            EventKind::McpCallStart,
            EventKind::SubagentStart,
            EventKind::SubagentStartShell,
            EventKind::PermissionAsk,
            EventKind::SideQuestion,
            EventKind::ModelSwitch,
            EventKind::EndpointReplacedInSettings,
            EventKind::McpRestart,
            EventKind::HandoverRequest,
            EventKind::Stop,
            EventKind::TabCloseImmediateReopen,
            EventKind::AppExitAndRestart,
        ];
        if shells.iter().any(|s| !s.released && !s.killed_by_close_or_undo) {
            choices.push(EventKind::BgShellOutput);
            choices.push(EventKind::BgShellEnd);
            choices.push(EventKind::BgShellEnd);
        }
        if mcps.iter().any(|m| !m.released) {
            choices.push(EventKind::McpCallEnd);
            choices.push(EventKind::McpCallEnd);
        }
        if subagents.iter().any(|s| !s.released) {
            choices.push(EventKind::SubagentEnd);
            choices.push(EventKind::SubagentEnd);
        }
        if !open_user_asks(&st, id).is_empty() {
            choices.push(EventKind::PermissionAnswer);
            choices.push(EventKind::PermissionAnswer);
        }
        if handover_requested {
            choices.push(EventKind::HandoverCancel);
        }
        if st.native_session(id).is_some_and(|s| s.staged().is_some()) {
            choices.push(EventKind::Redo);
            choices.push(EventKind::Redo);
        } else {
            choices.push(EventKind::Undo);
        }
        if selection_invalid {
            choices.push(EventKind::ModelSwitch);
            choices.push(EventKind::ModelSwitch);
        }
        let ev = choices[rng.range(0, choices.len())];
        trace.push(format!("step {step}: {ev:?} (ep={chosen_endpoint}, invalid={selection_invalid})"));

        match ev {
            EventKind::Send
            | EventKind::BgShellStart
            | EventKind::PermissionAsk
            | EventKind::SubagentStart
            | EventKind::SubagentStartShell => {
                prompt_counter += 1;
                let tag = format!("s{seq_idx}_{prompt_counter}");
                let body = match ev {
                    EventKind::Send => format!("[P:{tag}] Hello {tag}"),
                    EventKind::BgShellStart => format!("[P:{tag}] [BG_SHELL:{tag}]"),
                    EventKind::PermissionAsk => format!("[P:{tag}] [ASK_PERM:{tag}]"),
                    EventKind::SubagentStart => format!("[P:{tag}] [SUBAGENT:{tag}]"),
                    EventKind::SubagentStartShell => format!("[P:{tag}] [SUBAGENT_SHELL:{tag}]"),
                    _ => unreachable!(),
                };
                if ev == EventKind::SubagentStart {
                    let (tx, rx) = mpsc::channel();
                    pool.shared.lock().unwrap().child_gates.insert(tag.clone(), rx);
                    subagents.push(TrackedSubagent { release: Some(tx), released: false });
                }
                if !try_stage_and_dispatch(&mut st, id, &body) {
                    if ev == EventKind::SubagentStart {
                        pool.shared.lock().unwrap().child_gates.remove(&tag);
                        if let Some(sub) = subagents.pop()
                            && let Some(tx) = sub.release
                        {
                            let _ = tx.send(());
                        }
                    }
                } else {
                    if ev == EventKind::BgShellStart {
                        shells.push(TrackedShell {
                            tag: tag.clone(),
                            from_child: false,
                            released: false,
                            killed_by_close_or_undo: false,
                        });
                    } else if ev == EventKind::SubagentStartShell {
                        shells.push(TrackedShell {
                            tag: tag.clone(),
                            from_child: true,
                            released: false,
                            killed_by_close_or_undo: false,
                        });
                    }
                    let mut allowed = HashSet::new();
                    if !selection_invalid {
                        allowed.insert(chosen_url.clone());
                    }
                    prompts.push(TrackedPrompt {
                        tag: tag.clone(),
                        allowed_urls: allowed,
                        may_be_held_or_undone: selection_invalid,
                    });
                    if !selection_invalid {
                        stopped_quiet = false;
                    }
                    // Give the turn a brief window to start and auto-approve bg/child shell asks.
                    let wait_until = Instant::now() + Duration::from_millis(50);
                    while Instant::now() < wait_until {
                        tick(&mut st);
                        auto_approve_bg_asks(&st, id);
                        if matches!(ev, EventKind::BgShellStart | EventKind::SubagentStartShell)
                            && dir.join(format!("started_{tag}")).exists()
                        {
                            break;
                        }
                        if ev == EventKind::PermissionAsk && !open_user_asks(&st, id).is_empty() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(8));
                    }
                }
            }
            EventKind::BgShellOutput => {
                if let Some(sh) = shells.iter().find(|s| !s.released && !s.killed_by_close_or_undo) {
                    let _ = std::fs::write(dir.join(format!("extra_{}", sh.tag)), "1");
                    std::thread::sleep(Duration::from_millis(12));
                }
            }
            EventKind::BgShellEnd => {
                if let Some(sh) = shells.iter_mut().find(|s| !s.released && !s.killed_by_close_or_undo) {
                    sh.released = true;
                    let _ = std::fs::write(dir.join(format!("end_{}", sh.tag)), "1");
                    std::thread::sleep(Duration::from_millis(12));
                }
            }
            EventKind::McpCallStart => {
                if let Some(session) = st.native_session(id)
                    && !session.is_running()
                {
                    mcp_counter += 1;
                    let job = format!("mcp_{seq_idx}_{mcp_counter}");
                    let (_call_id, finish) = session.fake_worker_cancellable(&job);
                    mcps.push(TrackedMcp { job, finish: Some(finish), released: false });
                    tick(&mut st);
                }
            }
            EventKind::McpCallEnd => {
                if let Some(m) = mcps.iter_mut().find(|m| !m.released) {
                    m.released = true;
                    if let Some(finish) = m.finish.take() {
                        finish();
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            EventKind::SubagentEnd => {
                if let Some(sub) = subagents.iter_mut().find(|s| !s.released) {
                    sub.released = true;
                    if let Some(tx) = sub.release.take() {
                        let _ = tx.send(());
                    }
                    std::thread::sleep(Duration::from_millis(12));
                }
            }
            EventKind::PermissionAnswer => {
                let asks = open_user_asks(&st, id);
                if let Some(ask_id) = asks.first()
                    && let Some(session) = st.native_session(id)
                {
                    let ans = if rng.chance(70) { Answer::Once } else { Answer::Reject };
                    answered_asks.insert(ask_id.clone());
                    session.answer(ask_id, ans);
                    std::thread::sleep(Duration::from_millis(12));
                }
            }
            EventKind::SideQuestion => {
                if let Some(session) = st.native_session(id) {
                    let q = session.side_question("Quick side check?".into());
                    side_threads.push(std::thread::spawn(move || {
                        let _ = q.run();
                    }));
                }
            }
            EventKind::ModelSwitch => {
                let targets = [(&pool.a_name, "sonnet"), (&pool.b_name, "sonnet"), (&pool.c_name, "opus")];
                let (ep_name, model_id) = targets[rng.range(0, targets.len())];
                let target_url = url_for_name(ep_name, &b_url);
                if let Some(pane) = st.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
                    pane.pick_native_model(ModelRef { provider: ep_name.clone(), id: model_id.into(), variant: None });
                }
                st.switch_native_models();
                chosen_endpoint = ep_name.clone();
                chosen_url = target_url.clone();
                selection_invalid = false;
                // Any held prompts that had not been sent before this pick are now explicitly held
                // or re-targeted only if re-sent by the user; do not loosen already-sent prompts.
                tick(&mut st);
            }
            EventKind::EndpointReplacedInSettings => {
                // Swap B's target URL between B and C under the same endpoint name.
                let new_is_c = b_url == pool.b.url;
                let (new_url, new_origin, new_key) = if new_is_c {
                    (pool.c.url.clone(), &pool.origin_c, KEY_C)
                } else {
                    (pool.b.url.clone(), &pool.origin_b, KEY_B)
                };
                let _ = pool.keys.remove_queued("Rand B");
                pool.keys.save_at("Rand B", Some(new_origin), new_key).unwrap();
                st.config.native_agent.endpoints[1].base_url = new_url.clone();
                st.save_config();
                b_url = new_url;
                let affected = chosen_endpoint == pool.b_name
                    || st.tabs.get(id).and_then(|t| t.native.as_ref()).is_some_and(|n| n.endpoint == pool.b_name);
                tick(&mut st);
                if affected && st.native_meter(id).is_some_and(|m| m.is_selection_invalid()) {
                    selection_invalid = true;
                    for p in &mut prompts {
                        p.may_be_held_or_undone = true;
                    }
                    // Rule 4 check: once any already-running turn/child finishes, NOTHING automatic
                    // starts by itself while invalid (excluding user-initiated side questions).
                    let settle_until = Instant::now() + Duration::from_secs(3);
                    while st.native_session(id).is_some_and(|s| s.is_running()) && Instant::now() < settle_until {
                        tick(&mut st);
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    if st.native_session(id).is_some_and(|s| !s.is_running() && !s.has_active_children()) {
                        // Let FakeModel's accept/serve threads finish recording any TCP request
                        // that was already in flight before invalidation settled.
                        std::thread::sleep(Duration::from_millis(20));
                        let before_reqs = pool.all_requests();
                        let before = before_reqs.len();
                        std::thread::sleep(Duration::from_millis(40));
                        tick(&mut st);
                        let after_reqs = pool.all_requests();
                        let after = after_reqs.len();
                        if after > before {
                            let extras: Vec<String> = after_reqs[before..]
                                .iter()
                                .filter(|(_, r)| !is_side_question_request(&r.json()))
                                .map(|(u, r)| {
                                    let j = r.json();
                                    let sys = request_system(&j);
                                    let (txt, tr) = last_message_text_and_tool_result(&j);
                                    format!(
                                        "url={u} sys={:?} tr={tr} last={:?}",
                                        &sys[..sys.len().min(80)],
                                        &txt[..txt.len().min(120)]
                                    )
                                })
                                .collect();
                            if !extras.is_empty() {
                                fail(
                                    &format!(
                                        "automatic request started while selection was invalid ({before} -> {after}): {extras:?}"
                                    ),
                                    &trace,
                                );
                            }
                        }
                    }
                }
            }
            EventKind::McpRestart => {
                let server_name = format!("demo_{step}");
                let cfg_text = format!(r#"{{"mcpServers":{{"{server_name}":{{"command":"stand-in"}}}}}}"#);
                std::fs::write(dir.join(".mcp.json"), cfg_text).unwrap();
                if let Some(server) = claude_switch_core::config::project_mcp(&dir).pop() {
                    let mark = server.fingerprint();
                    if let Some(meter) = st.native_meter(id) {
                        meter.allow_mcp.lock().unwrap().push((server.name, mark));
                    }
                }
                tick(&mut st);
            }
            EventKind::HandoverRequest => {
                let already_writing = st.native_lives.get(&id).is_some_and(|l| l.writing());
                let staged_undo = st.native_session(id).is_some_and(|s| s.staged().is_some());
                st.start_native_handover(id);
                if !already_writing && !staged_undo && !handover_requested && !selection_invalid {
                    handover_requested = true;
                    expected_max_handovers += 1;
                }
                tick(&mut st);
            }
            EventKind::HandoverCancel => {
                if handover_requested {
                    st.cancel_native_handover(id);
                    handover_requested = false;
                    tick(&mut st);
                }
            }
            EventKind::Undo => {
                if let Some(session) = st.native_session(id)
                    && !session.is_running()
                    && !session.is_asking()
                    && session.staged().is_none()
                {
                    let prompt_entries: Vec<(String, String)> = session
                        .shown()
                        .into_iter()
                        .filter_map(|s| match s.kind {
                            ShownKind::Prompt(text) => s.message_id.map(|mid| (mid, text)),
                            _ => None,
                        })
                        .collect();
                    if let Some((last_pid, last_text)) = prompt_entries.last()
                        && session.stage_undo(last_pid, false).is_ok()
                    {
                        for p in &mut prompts {
                            p.may_be_held_or_undone = true;
                        }
                        for sh in &mut shells {
                            if sh.from_child && !sh.released && last_text.contains(&format!("[P:{}]", sh.tag)) {
                                sh.killed_by_close_or_undo = true;
                            }
                        }
                    }
                }
                tick(&mut st);
            }
            EventKind::Redo => {
                if let Some(session) = st.native_session(id)
                    && !session.is_running()
                    && !session.is_asking()
                    && session.staged().is_some()
                {
                    let _ = session.redo(false);
                }
                tick(&mut st);
            }
            EventKind::Stop => {
                if let Some(pane) = st.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
                    pane.send_stop();
                }
                stopped_quiet = true;
                for p in &mut prompts {
                    p.may_be_held_or_undone = true;
                }
                let settle_until = Instant::now() + Duration::from_secs(5);
                // Tick first so NativePort forwards Stop to Session before checking is_running/is_asking.
                tick(&mut st);
                while st.native_session(id).is_some_and(|s| s.is_running() || s.is_asking() || s.has_active_children())
                    && Instant::now() < settle_until
                {
                    tick(&mut st);
                    std::thread::sleep(Duration::from_millis(10));
                }
                // Let FakeModel's serve threads finish recording any cancelled pre-Stop TCP bytes,
                // then assert nothing automatic starts by itself after Stop (excluding user side
                // questions and explicitly user-requested manual handovers, which survive Stop).
                std::thread::sleep(Duration::from_millis(20));
                let before_reqs = pool.all_requests();
                let before = before_reqs.len();
                std::thread::sleep(Duration::from_millis(35));
                tick(&mut st);
                let after_reqs = pool.all_requests();
                let after = after_reqs.len();
                if after > before {
                    let extras: Vec<String> = after_reqs[before..]
                        .iter()
                        .filter(|(_, r)| {
                            let j = r.json();
                            !is_side_question_request(&j) && !(handover_requested && is_summary_request(&j))
                        })
                        .map(|(u, r)| {
                            let j = r.json();
                            let sys = request_system(&j);
                            let (txt, tr) = last_message_text_and_tool_result(&j);
                            format!(
                                "url={u} sys={:?} tr={tr} last={:?}",
                                &sys[..sys.len().min(80)],
                                &txt[..txt.len().min(120)]
                            )
                        })
                        .collect();
                    if !extras.is_empty() {
                        fail(
                            &format!("automatic request started after Stop ({before} -> {after}): {extras:?}"),
                            &trace,
                        );
                    }
                }
            }
            EventKind::TabCloseImmediateReopen | EventKind::AppExitAndRestart => {
                let saved_tab = st.tabs.get(id).unwrap().native.clone().unwrap();
                let asks_before: Vec<String> = if !stopped_quiet {
                    open_user_asks(&st, id).into_iter().filter(|a| !answered_asks.contains(a)).collect()
                } else {
                    Vec::new()
                };
                let idle_no_undo = st.native_session(id).is_some_and(|s| {
                    !s.is_running() && !s.is_asking() && s.staged().is_none() && !s.has_active_children()
                });
                let shown_before = idle_no_undo.then(|| snapshot_shown(&st.native_session(id).unwrap()));
                let running_shells_before: Vec<String> = shells
                    .iter()
                    .filter(|s| {
                        !s.released && !s.killed_by_close_or_undo && dir.join(format!("started_{}", s.tag)).exists()
                    })
                    .map(|s| s.tag.clone())
                    .collect();

                // Cancel any pending handover because closing the tab discards in-flight summary jobs.
                handover_requested = false;
                if ev == EventKind::TabCloseImmediateReopen {
                    st.close_tab_now(id);
                } else {
                    st.close_all_native_tabs();
                    drop(st);
                    st = AppState::new(Source::Real(pool.roots.clone()), None, Default::default());
                }

                // Mark shells that had actually started before close as ended by close; shells whose
                // Bash permission ask was still unanswered before close may legitimately start after reopen.
                for sh in &mut shells {
                    if !sh.released && running_shells_before.contains(&sh.tag) {
                        sh.killed_by_close_or_undo = true;
                    }
                }
                for m in &mut mcps {
                    m.released = true;
                    m.finish = None;
                }
                for sub in &mut subagents {
                    sub.released = true;
                    if let Some(tx) = sub.release.take() {
                        let _ = tx.send(());
                    }
                }
                for p in &mut prompts {
                    p.may_be_held_or_undone = true;
                }

                // Immediate reopen without waiting for background close!
                id = st.open_native_agent_tab(&dir, Some(saved_tab.clone()), None).unwrap();
                let reopen_deadline = Instant::now() + Duration::from_secs(15);
                while !tab_ready(&st, id) {
                    if Instant::now() >= reopen_deadline {
                        fail(&format!("{ev:?}: reopened tab never became ready"), &trace);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    tick(&mut st);
                }
                let reopened = st.native_session(id).unwrap();
                if let Err(err) = reopened.writer_status() {
                    fail(&format!("{ev:?}: immediate reopen ended read-only: {err}"), &trace);
                }
                // Rule 3: unanswered permission asks survive close and reopen.
                if !asks_before.is_empty() {
                    let asks_after = open_user_asks(&st, id);
                    for a in &asks_before {
                        if !asks_after.contains(a) {
                            fail(
                                &format!(
                                    "{ev:?}: unanswered permission ask {a} was lost on reopen (after={asks_after:?})"
                                ),
                                &trace,
                            );
                        }
                    }
                }
                // Rule 2: nothing runs on after close or exit.
                for sh in reopened.shells() {
                    if sh.ended.is_none() {
                        fail(&format!("{ev:?}: shell {} still running after close+reopen", sh.id), &trace);
                    }
                }
                for tag in &running_shells_before {
                    let _ = std::fs::write(dir.join(format!("end_{tag}")), "1");
                }
                if !running_shells_before.is_empty() {
                    std::thread::sleep(Duration::from_millis(80));
                    for tag in &running_shells_before {
                        if dir.join(format!("escaped_{tag}")).exists() {
                            fail(&format!("{ev:?}: shell {tag} kept running after close!"), &trace);
                        }
                    }
                }
                // Rule 7: reopened history equals what was shown (allowing only Background notices
                // that close's `save_news()` intentionally persisted for work interrupted/draining at close).
                if let Some(before) = shown_before {
                    let after = snapshot_shown(&reopened);
                    let after_non_trailing_bg = if after.len() >= before.len()
                        && after[before.len()..].iter().all(|item| item.kind == "background")
                    {
                        &after[..before.len()]
                    } else {
                        &after[..]
                    };
                    if after_non_trailing_bg != before.as_slice() {
                        fail(
                            &format!("{ev:?}: reopened shown mismatch\nbefore: {before:?}\nafter:  {after:?}"),
                            &trace,
                        );
                    }
                }
                chosen_endpoint = saved_tab.endpoint.clone();
                chosen_url = url_for_name(&chosen_endpoint, &b_url);
                selection_invalid = st.native_meter(id).is_some_and(|m| m.is_selection_invalid());
                stopped_quiet = false;
                last_session_id = saved_tab.session;
            }
        }

        check_invariants(
            &mut st,
            id,
            &prompts,
            &shells,
            &mut handover_requested,
            &mut handovers_completed,
            expected_max_handovers,
            &mut last_session_id,
            &trace,
        );
    }

    // === END-OF-SEQUENCE SETTLE & FINAL INVARIANT VERIFICATION ===
    // 1. Release all remaining fake work (shells, MCP calls, subagents), resolve invalid selection
    //    and staged undo, and answer any remaining permission asks so the tab must come to rest.
    let mut released_bg = false;
    for sh in &mut shells {
        if !sh.released {
            sh.released = true;
            released_bg = true;
            let _ = std::fs::write(dir.join(format!("end_{}", sh.tag)), "1");
        }
    }
    for m in &mut mcps {
        if !m.released {
            m.released = true;
            released_bg = true;
            if let Some(finish) = m.finish.take() {
                finish();
            }
        }
    }
    for sub in &mut subagents {
        if !sub.released {
            sub.released = true;
            released_bg = true;
            if let Some(tx) = sub.release.take() {
                let _ = tx.send(());
            }
        }
    }
    if selection_invalid {
        if let Some(pane) = st.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
            pane.pick_native_model(ModelRef { provider: pool.a_name.clone(), id: "sonnet".into(), variant: None });
        }
        st.switch_native_models();
    }

    // Rule 6: with all fake work finished, the tab MUST come to rest within a bounded time limit.
    // Only wait past the 500ms gather delay when background work actually ran in this sequence.
    let calm_window = if released_bg || !shells.is_empty() || !mcps.is_empty() || !subagents.is_empty() {
        Duration::from_millis(550)
    } else {
        Duration::from_millis(40)
    };
    let rest_deadline = Instant::now() + Duration::from_secs(15);
    let mut calm_since: Option<Instant> = None;
    loop {
        tick(&mut st);
        auto_approve_bg_asks(&st, id);
        if let Some(session) = st.native_session(id) {
            for ask_id in open_user_asks(&st, id) {
                session.answer(&ask_id, Answer::Once);
            }
            if !session.is_running() && !session.is_asking() && session.staged().is_some() {
                let _ = session.redo(false);
            }
        }
        check_invariants(
            &mut st,
            id,
            &prompts,
            &shells,
            &mut handover_requested,
            &mut handovers_completed,
            expected_max_handovers,
            &mut last_session_id,
            &trace,
        );
        let at_rest = st.native_session(id).is_some_and(|s| {
            !s.is_running()
                && !s.is_asking()
                && !s.has_active_children()
                && s.staged().is_none()
                && s.shells().iter().all(|sh| sh.ended.is_some())
        }) && st.native_lives.get(&id).is_some_and(|l| {
            !l.writing()
                && !l.handover_waiting
                && l.meter.switch.lock().unwrap().is_none()
                && l.meter.allow_mcp.lock().unwrap().is_empty()
                && !l.meter.is_selection_invalid()
        });
        if at_rest {
            let since = *calm_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= calm_window {
                break;
            }
        } else {
            calm_since = None;
        }
        if Instant::now() >= rest_deadline {
            let diag = format!(
                "tab did not come to rest within 15s: running={:?} asking={:?} children={:?} staged={:?} \
                 shells={:?} writing={:?} handover_waiting={:?} switch={:?} allow_mcp={:?} invalid={:?}",
                st.native_session(id).map(|s| s.is_running()),
                st.native_session(id).map(|s| s.is_asking()),
                st.native_session(id).map(|s| s.has_active_children()),
                st.native_session(id).map(|s| s.staged().is_some()),
                st.native_session(id).map(|s| s.shells()),
                st.native_lives.get(&id).map(|l| l.writing()),
                st.native_lives.get(&id).map(|l| l.handover_waiting),
                st.native_lives.get(&id).map(|l| l.meter.switch.lock().unwrap().clone()),
                st.native_lives.get(&id).map(|l| l.meter.allow_mcp.lock().unwrap().clone()),
                st.native_lives.get(&id).map(|l| l.meter.is_selection_invalid()),
            );
            fail(&diag, &trace);
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    // Rule 1 final check: no valid, non-undone/non-held prompt silently vanished (when no handover replaced history).
    if handovers_completed == 0 {
        let final_session = st.native_session(id).unwrap();
        let shown_text: String =
            final_session.shown().into_iter().map(|s| format!("{:?}", s.kind)).collect::<Vec<_>>().join("\n");
        let outgoing_text: String = st
            .tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.attention_status())
            .map(|s| s.outgoing.iter().map(|o| o.text.full.clone()).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();
        let draft_text: String = st
            .tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.draft())
            .map(|d| d.prompt.full)
            .unwrap_or_default();
        for p in &prompts {
            if !p.may_be_held_or_undone {
                let needle = format!("[P:{}]", p.tag);
                if !shown_text.contains(&needle) && !outgoing_text.contains(&needle) && !draft_text.contains(&needle) {
                    fail(
                        &format!(
                            "prompt {} was lost (neither in conversation, outgoing, nor draft)\nshown:\n{shown_text}\noutgoing:\n{outgoing_text}\ndraft:\n{draft_text}",
                            p.tag
                        ),
                        &trace,
                    );
                }
            }
        }
    }

    // Rule 2 final check: no background work received duplicate completion notices in the final session.
    {
        let final_session = st.native_session(id).unwrap();
        let mut delivered_markers: HashMap<String, usize> = HashMap::new();
        for m in final_session.conversation().messages() {
            let txt = m.as_concat_text();
            if txt.contains("<system-reminder>") || txt.contains("Finished in the background") {
                for sh in &shells {
                    let marker = format!("BG_OUT_{}", sh.tag);
                    if txt.contains(&marker) {
                        *delivered_markers.entry(marker).or_insert(0) += 1;
                    }
                }
                for m_item in &mcps {
                    let marker = format!("REPORT_{}", m_item.job);
                    if txt.contains(&marker) {
                        *delivered_markers.entry(marker).or_insert(0) += 1;
                    }
                }
            }
        }
        for (marker, count) in delivered_markers {
            if count > 1 {
                fail(&format!("background completion {marker} delivered {count} times"), &trace);
            }
        }
    }

    // Rule 7 final check: final close + immediate reopen equals what was shown and stays writable.
    let final_tab = st.tabs.get(id).unwrap().native.clone().unwrap();
    let final_shown = snapshot_shown(&st.native_session(id).unwrap());
    let outgoing_held: Vec<String> = st
        .tabs
        .get(id)
        .and_then(|t| t.opencode_chat.as_ref())
        .and_then(|p| p.attention_status())
        .map(|s| s.outgoing.iter().filter(|o| o.state == SendState::Held).map(|o| o.text.full.clone()).collect())
        .unwrap_or_default();
    let _ = outgoing_held;
    st.close_tab_now(id);
    let reopened_id = st.open_native_agent_tab(&dir, Some(final_tab), None).unwrap();
    let reopen_deadline = Instant::now() + Duration::from_secs(15);
    while !tab_ready(&st, reopened_id) {
        if Instant::now() >= reopen_deadline {
            fail("final reopen never became ready", &trace);
        }
        std::thread::sleep(Duration::from_millis(10));
        tick(&mut st);
    }
    let reopened = st.native_session(reopened_id).unwrap();
    if let Err(err) = reopened.writer_status() {
        fail(&format!("final immediate reopen ended read-only: {err}"), &trace);
    }
    let reopened_shown = snapshot_shown(&reopened);
    let reopened_non_trailing_bg = if reopened_shown.len() >= final_shown.len()
        && reopened_shown[final_shown.len()..].iter().all(|item| item.kind == "background")
    {
        &reopened_shown[..final_shown.len()]
    } else {
        &reopened_shown[..]
    };
    if reopened_non_trailing_bg != final_shown.as_slice() {
        fail(&format!("final reopened shown mismatch\nbefore: {final_shown:?}\nafter:  {reopened_shown:?}"), &trace);
    }
    st.close_all_native_tabs();
    drop(st);
    for h in side_threads {
        let _ = h.join();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn randomised_native_tab_lifecycle() {
    let sequences =
        std::env::var("CS_RANDOM_SEQUENCES").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(DEFAULT_SEQUENCES);
    let base_seed = std::env::var("CS_RANDOM_SEED")
        .ok()
        .and_then(|v| {
            let trimmed = v.trim();
            if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
                u64::from_str_radix(hex, 16).ok()
            } else {
                trimmed.parse::<u64>().ok()
            }
        })
        .unwrap_or(DEFAULT_SEED);
    let default_threads = if cfg!(windows) { 2 } else { 6 };
    let threads = std::env::var("CS_RANDOM_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(default_threads)
        .clamp(1, sequences.max(1));

    if let Ok(only) = std::env::var("CS_RANDOM_ONLY_SEQ") {
        let list: Vec<usize> = only.split(',').filter_map(|s| s.trim().parse::<usize>().ok()).collect();
        if !list.is_empty() {
            let pool = WorkerPool::new(0);
            for seq in &list {
                run_sequence(&pool, base_seed, *seq);
            }
            eprintln!("randomised_native_tab_lifecycle: seqs {list:?} passed (seed=0x{base_seed:016x})");
            return;
        }
    }
    let next_seq = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let started = Instant::now();
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(threads);
        for w in 0..threads {
            let next_seq = next_seq.clone();
            handles.push(scope.spawn(move || {
                let pool = WorkerPool::new(w);
                loop {
                    let seq = next_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seq >= sequences {
                        break;
                    }
                    run_sequence(&pool, base_seed, seq);
                }
            }));
        }
        for h in handles {
            if let Err(payload) = h.join() {
                std::panic::resume_unwind(payload);
            }
        }
    });
    eprintln!(
        "randomised_native_tab_lifecycle: {sequences} sequences passed in {:.2}s (seed=0x{base_seed:016x}, threads={threads})",
        started.elapsed().as_secs_f64()
    );
}
