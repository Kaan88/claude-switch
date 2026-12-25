//! Seeded randomised lifecycle test on a real native tab with dynamic `FakeModel` servers.
//!
//! Exercises interleaved user actions, background shells (parent and subagent), MCP worker calls,
//! subagents, subagent shell isolation probes, repeated provider call ids, parent and child
//! permission asks and question forms (including follow-ups while a child asks), side questions,
//! model switches, endpoint replacements in Settings, MCP restarts, handovers (request/cancel),
//! undo/redo, Stop, tab close + immediate reopen, and app exit + restart, verifying all seven
//! invariants after every step and at rest.
//!
//! Environment overrides:
//! - `CS_RANDOM_SEQUENCES`: number of sequences to run (default 300).
//! - `CS_RANDOM_SEED`: hex or decimal u64 base seed (default `0x5EED_1220_C1A0_DE57`).
//! - `CS_RANDOM_THREADS`: worker threads (default 4 on Unix, 2 on Windows).
//! - `CS_RANDOM_ONLY_SEQ`: run only a single sequence index for fast reproduction.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Recorded, Reply, Tokens};
use claude_switch_agent::history::History;
use claude_switch_agent::redact::Redactor;
use claude_switch_agent::shown::{self, Shown, ShownKind};
use claude_switch_agent::tools::shells::ShellInfo;
use claude_switch_agent::{Answer, Session};
use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel};
use claude_switch_core::{Roots, config as settings, secret};

use super::NativeTab;
use super::tests::dispatch_send;
use crate::opencode_chat::types::{Ask, Command, LinkState, ModelRef, SendState, Unsent};
use crate::source::Source;
use crate::state::AppState;

mod steering;

const DEFAULT_SEED: u64 = 0x5EED_1220_C1A0_DE57;
const DEFAULT_SEQUENCES: usize = 300;
/// Short test-only gather delay so silence windows (`> 2x` gather delay) truly cover wakes while
/// keeping thousands of sequences fast.
const TEST_GATHER_DELAY: Duration = Duration::from_millis(60);
const SILENCE_OBSERVE: Duration = Duration::from_millis(140);
const KEY_A: &str = "sk-rand-key-a-00000001";
const KEY_B: &str = "sk-rand-key-b-00000002";
const KEY_C: &str = "sk-rand-key-c-00000003";
const DUP_CALL_ID: &str = "dup_call_shared";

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
    ChildProbeShells,
    RepeatedCallIds,
    FollowupWhileChildAsks,
    PermissionAsk,
    QuestionFormAsk,
    PermissionOrFormAnswer,
    SideQuestion,
    ModelSwitch,
    EndpointReplacedInSettings,
    McpRestart,
    HandoverRequest,
    HandoverCancel,
    Undo,
    Redo,
    Stop,
    Clear,
    TabCloseImmediateReopen,
    AppExitAndRestart,
}

/// Test-only deliberate fault injection switches used by
/// `random_test_invariants_catch_every_deliberate_fault` to prove every rule can fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    Rule1DropPrompt,
    Rule1WrongEndpoint,
    Rule2MissingNotice,
    /// The Shells panel never shows a command that runs.
    Rule2MissingFromPanel,
    Rule3DropAskOnClose,
    Rule4WakeAfterStop,
    Rule5DropHandover,
    Rule6StrandedOutgoing,
    Rule7CorruptReopenHistory,
    /// Not a fault, the run must pass: the tab closes while a command is between the start of its
    /// process and its listing, before the command has written anything.
    CloseBeforeListed,
    /// The same for a subagent's command, whose turn to be listed comes only after the tab was
    /// opened again.
    ChildCloseBeforeListed,
    /// The same with Stop.
    StopBeforeListed,
    /// As `CloseBeforeListed`, and the command that was refused a place in the list runs on.
    Rule2UnlistedRunsOn,
    /// Not a fault, the run must pass: every model change goes to B, whose key is refused.
    RefusedSwitch,
}

impl Fault {
    /// Holds a command back between its start and its listing (`hold_listing`).
    fn holds_listing(self) -> bool {
        matches!(
            self,
            Fault::CloseBeforeListed
                | Fault::ChildCloseBeforeListed
                | Fault::StopBeforeListed
                | Fault::Rule2UnlistedRunsOn
        )
    }
}

/// What the key store says of a key that was saved for another address.
const KEY_REFUSED: &str = "Enter the API key again for this address.";

/// The file that makes `bg_shell_command` say that it is up and wait before it writes `started_`.
const HOLD: &str = "hold";
/// The file that says that the closed tab is open again.
const REOPENED: &str = "reopened";

/// Lets the next command of `session` or of a subagent of it into the list only once it wrote
/// `started_<tag>`, which it does when `go_<tag>` is there; with `after_reopen` also only some time
/// after the tab was opened again.
fn hold_listing(dir: &Path, session: &str, tag: &str, after_reopen: bool) {
    std::fs::write(dir.join(HOLD), "1").unwrap();
    let started = dir.join(format!("started_{tag}"));
    let reopened = after_reopen.then(|| dir.join(REOPENED));
    claude_switch_agent::tools::shells::before_listed(session, move || {
        let until = Instant::now() + Duration::from_secs(30);
        let held = || !started.exists() || reopened.as_ref().is_some_and(|r| !r.exists());
        while held() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        if after_reopen {
            std::thread::sleep(Duration::from_millis(200));
        }
    });
}

#[derive(Default)]
struct DynamicState {
    dir: PathBuf,
    child_gates: HashMap<String, mpsc::Receiver<()>>,
    fired_directives: HashSet<String>,
    /// Tool results observed by child probe runs (`(probe_tag, call_id, content)`).
    child_probe_results: Vec<(String, String, String)>,
}

fn bg_shell_command(dir: &Path, tag: &str) -> String {
    let started = dir.join(format!("started_{tag}"));
    let extra = dir.join(format!("extra_{tag}"));
    let extra_done = dir.join(format!("extra_done_{tag}"));
    let end = dir.join(format!("end_{tag}"));
    let escaped = dir.join(format!("escaped_{tag}"));
    let hold = dir.join(HOLD).exists();
    let (up, go) = (dir.join(format!("up_{tag}")), dir.join(format!("go_{tag}")));
    if cfg!(windows) {
        let q = |p: &Path| p.to_string_lossy().replace('\'', "''");
        let held = format!(
            "Set-Content -Path '{}' -Value '1'; while (-not (Test-Path '{}')) {{ Start-Sleep -Milliseconds 15 }}; ",
            q(&up),
            q(&go)
        );
        let held = if hold { held } else { String::new() };
        format!(
            "{held}Write-Output ('BG_OUT_' + '{tag}'); Set-Content -Path '{}' -Value '1'; \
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
        let held = format!("touch '{}'; while [ ! -f '{}' ]; do sleep 0.015; done; ", q(&up), q(&go));
        let held = if hold { held } else { String::new() };
        format!(
            "{held}printf 'BG_OUT_%s\\n' '{tag}'; touch '{}'; \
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

fn sample_question_input(header: &str, question: &str) -> serde_json::Value {
    serde_json::json!({
        "questions": [{
            "header": header,
            "question": question,
            "options": [
                {"label": "Fast", "description": "Quick choice"},
                {"label": "Thorough", "description": "Full choice"}
            ],
            "multiSelect": false
        }]
    })
}

fn extract_last_tag(text: &str, prefix: &str) -> Option<String> {
    let start = text.rfind(prefix)? + prefix.len();
    let rest = &text[start..];
    let end = rest.find(']')?;
    Some(rest[..end].to_owned())
}

fn is_bg_notice_text(text: &str) -> bool {
    text.contains("<task-notification>")
        || (!text.contains("[P:")
            && (text.contains("<system-reminder>") || text.contains("Finished in the background")))
}

fn ends_with_bg_notice(text: &str) -> bool {
    let trimmed = text.trim_end();
    trimmed.ends_with("</task-notification>")
        || trimmed.contains("<task-notification>")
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

fn collect_tool_results(json: &serde_json::Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(msgs) = json["messages"].as_array() {
        for m in msgs {
            if let Some(blocks) = m["content"].as_array() {
                for b in blocks {
                    if b["type"] == "tool_result" {
                        let id = b["tool_use_id"].as_str().unwrap_or_default().to_owned();
                        let content = b["content"].to_string();
                        out.push((id, content));
                    }
                }
            }
        }
    }
    out
}

fn make_handler(shared: Arc<Mutex<DynamicState>>) -> impl Fn(&Recorded) -> Reply + Send + Sync {
    let delay_ms = std::env::var("CS_RANDOM_FAKE_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    move |rec: &Recorded| {
        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
        let json = rec.json();
        let sys = request_system(&json);
        let (last_text, has_tool_result) = last_message_text_and_tool_result(&json);
        let say = |t: &str| fake::anthropic_turn(&[t], &[], Tokens::default());
        let say_thought = |th: &str, t: &str| fake::anthropic_turn_with_thought(Some(th), &[t], &[], Tokens::default());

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
            let full_msgs = json["messages"].to_string();
            // Probe subagent: attempts to read and kill an existing foreign shell id.
            if let Some(probe_spec) = extract_last_tag(&full_msgs, "[CHILD_PROBE:") {
                let mut parts = probe_spec.split('|');
                let tag = parts.next().unwrap_or_default().to_owned();
                let target_id = parts.next().unwrap_or("bash_1").to_owned();
                if has_tool_result {
                    let mut st = shared.lock().unwrap();
                    for (cid, content) in collect_tool_results(&json) {
                        st.child_probe_results.push((tag.clone(), cid, content));
                    }
                    return say(&format!("Probe done {tag}."));
                }
                let first = shared.lock().unwrap().fired_directives.insert(format!("probe:{tag}"));
                if first {
                    return fake::anthropic_turn(
                        &[],
                        &[
                            Call(&format!("pr_read_{tag}"), "BashOutput", serde_json::json!({"bash_id": target_id})),
                            Call(&format!("pr_kill_{tag}"), "KillShell", serde_json::json!({"shell_id": target_id})),
                        ],
                        Tokens::default(),
                    );
                }
            }
            if has_tool_result {
                return say("Child tool finished.");
            }
            if let Some(tag) = extract_last_tag(&last_text, "[CHILD_FORM:") {
                let first = shared.lock().unwrap().fired_directives.insert(format!("child_form:{tag}"));
                if first {
                    return fake::anthropic_turn(
                        &[],
                        &[Call(
                            DUP_CALL_ID,
                            "AskUserQuestion",
                            sample_question_input("ChildMode", &format!("Child question {tag}?")),
                        )],
                        Tokens::default(),
                    );
                }
            }
            if let Some(tag) = extract_last_tag(&last_text, "[CHILD_ASK:") {
                let first = shared.lock().unwrap().fired_directives.insert(format!("child_ask:{tag}"));
                if first {
                    return fake::anthropic_turn(
                        &[],
                        &[Call(
                            &format!("cask_{tag}"),
                            "Bash",
                            serde_json::json!({"command": format!("echo CASK_{tag}"), "description": format!("cask_{tag}")}),
                        )],
                        Tokens::default(),
                    );
                }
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
            return say_thought("Reviewed tool output.", "Tool finished.");
        }
        if last_text.trim_start().starts_with("## Goal") || last_text.contains("\n## Goal\n") {
            return say("Handover continued.");
        }
        if ends_with_bg_notice(&last_text) && !last_text.contains("[P:") {
            return say("Acknowledged background result.");
        }
        let latest_block = last_text.rfind("[P:").map_or(last_text.as_str(), |pos| &last_text[pos..]);
        if let Some(tag) = extract_last_tag(latest_block, "[BG_SHELL:")
            && shared.lock().unwrap().fired_directives.insert(format!("bg:{tag}"))
        {
            let dir = shared.lock().unwrap().dir.clone();
            let cmd = bg_shell_command(&dir, &tag);
            return fake::anthropic_turn_with_thought(
                Some(&format!("Starting bg shell {tag}.")),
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
        if let Some(tag) = extract_last_tag(latest_block, "[ASK_FORM:")
            && shared.lock().unwrap().fired_directives.insert(format!("form:{tag}"))
        {
            return fake::anthropic_turn(
                &[],
                &[Call(
                    &format!("form_{tag}"),
                    "AskUserQuestion",
                    sample_question_input("Mode", &format!("Parent question {tag}?")),
                )],
                Tokens::default(),
            );
        }
        if let Some(tag) = extract_last_tag(latest_block, "[STEER_PAIR:")
            && shared.lock().unwrap().fired_directives.insert(format!("pair:{tag}"))
        {
            return steering::pair(&tag);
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
                    DUP_CALL_ID,
                    "Task",
                    serde_json::json!({"description": format!("subsh_{tag}"), "prompt": format!("[CHILD_SHELL:{tag}]")}),
                )],
                Tokens::default(),
            );
        }
        if let Some(spec) = extract_last_tag(latest_block, "[PROBE_CHILD:")
            && shared.lock().unwrap().fired_directives.insert(format!("probe_parent:{spec}"))
        {
            return fake::anthropic_turn(
                &[],
                &[Call(
                    &format!("task_probe_{spec}"),
                    "Task",
                    serde_json::json!({"description": "probe child", "prompt": format!("[CHILD_PROBE:{spec}]")}),
                )],
                Tokens::default(),
            );
        }
        if let Some(tag) = extract_last_tag(latest_block, "[DUP_CALL:")
            && shared.lock().unwrap().fired_directives.insert(format!("dup:{tag}"))
        {
            return fake::anthropic_turn(
                &[],
                &[Call(DUP_CALL_ID, "Glob", serde_json::json!({"pattern": format!("*.{tag}")}))],
                Tokens::default(),
            );
        }
        if let Some(tag) = extract_last_tag(latest_block, "[CHILD_FORM_START:")
            && shared.lock().unwrap().fired_directives.insert(format!("cform_start:{tag}"))
        {
            return fake::anthropic_turn(
                &[],
                &[Call(
                    &format!("task_cform_{tag}"),
                    "Task",
                    serde_json::json!({
                        "description": format!("cform_{tag}"),
                        "prompt": format!("[CHILD_FORM:{tag}]"),
                        "run_in_background": true
                    }),
                )],
                Tokens::default(),
            );
        }
        if let Some(tag) = extract_last_tag(latest_block, "[CHILD_ASK_START:")
            && shared.lock().unwrap().fired_directives.insert(format!("cask_start:{tag}"))
        {
            return fake::anthropic_turn(
                &[],
                &[Call(
                    &format!("task_cask_{tag}"),
                    "Task",
                    serde_json::json!({
                        "description": format!("cask_{tag}"),
                        "prompt": format!("[CHILD_ASK:{tag}]"),
                        "run_in_background": true
                    }),
                )],
                Tokens::default(),
            );
        }
        if let Some(tag) = extract_last_tag(latest_block, "[P:") {
            return say_thought(&format!("Thinking about {tag}."), &format!("Answered {tag}."));
        }
        say("Prompt answered.")
    }
}

fn model_info(id: &str) -> NativeModel {
    NativeModel {
        id: id.into(),
        window: claude_switch_core::config::ModelWindow { typed: Some(200_000), ..Default::default() },
        efforts: Vec::new(),
        image_input: None,
        gateway_provider: None,
        default_effort: None,
    }
}

fn endpoint(name: &str, url: &str) -> Endpoint {
    Endpoint {
        name: name.into(),
        format: NativeFormat::Anthropic,
        base_url: url.into(),
        key_env: None,
        env_origin_unverified: false,
        chatgpt: false,
        models: vec![model_info("sonnet"), model_info("opus")],
        cold_minutes: None,
        speed_tiers: Default::default(),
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
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        {
            let mut s = self.shared.lock().unwrap();
            s.dir = dir.clone();
            s.child_gates.clear();
            s.fired_directives.clear();
            s.child_probe_results.clear();
        }
        self.a.clear_requests();
        self.b.clear_requests();
        self.c.clear_requests();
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

    fn request_counts(&self) -> [usize; 3] {
        [self.a.model_requests().len(), self.b.model_requests().len(), self.c.model_requests().len()]
    }

    fn requests_since(&self, before: [usize; 3]) -> Vec<(String, Recorded)> {
        let mut out = Vec::new();
        for ((url, m), start) in
            [(&self.a.url, &self.a), (&self.b.url, &self.b), (&self.c.url, &self.c)].into_iter().zip(before)
        {
            for r in m.model_requests().into_iter().skip(start) {
                out.push((url.clone(), r));
            }
        }
        out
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptFate {
    /// Sent to a valid destination: must end up in the conversation (never lost).
    Active,
    /// Sent on an open tab whose bound endpoint was already replaced in Settings (`endpoint_changed`):
    /// may succeed on the original bound server (if its key was already loaded) or be safely held in
    /// `outgoing` (if deferred key lookup saw the key was replaced), but never lost or sent to the new server.
    ActiveOrHeldOnEndpointChange,
    /// Sent while selection was invalid, or still unsent when its destination was invalidated:
    /// must remain visible in outgoing/draft (or never sent to any wrong endpoint).
    HeldByInvalidation,
    /// Still running or queued when the user explicitly clicked Stop: may be in conversation,
    /// held in outgoing, or returned to draft, but never vanished.
    StoppedByUser,
    /// Explicitly undone by Undo (until Redo restores it or a new prompt commits the undo).
    Undone,
    /// Belonged to an earlier session superseded by a completed handover.
    BeforeHandover,
    /// Was waiting in `outgoing` when a handover completed and intentionally carried it as Held.
    HeldByHandover,
    /// Was waiting in `switch_sends` for a pending endpoint when the user picked a different endpoint.
    HeldByRepick,
    /// Held when the user committed a staged undo via another prompt (clearing pre-undo `switch_sends`
    /// so pre-undo messages do not auto-send onto rewritten history).
    HeldByUndoCommit,
    /// Sent without undo confirmation while an undo was staged; returned to draft.
    ReturnedToDraft,
}

#[derive(Debug, Clone)]
struct TrackedPrompt {
    tag: String,
    allowed_urls: HashSet<String>,
    fate: PromptFate,
    /// Saved previous fate when temporarily undone by a staged Undo (restored on Redo).
    before_undo: Option<PromptFate>,
}

#[derive(Debug, Clone)]
struct TrackedShell {
    tag: String,
    from_child: bool,
    released: bool,
    killed_by_close_or_undo: bool,
    recorded_lost_after_release: bool,
    paused_by_stop: bool,
    before_handover: bool,
    /// True once `started_<tag>` was observed on disk (proving the command actually ran).
    observed_started: bool,
    /// Shell id assigned by the ledger once known (e.g. `bash_1`).
    shell_id: Option<String>,
}

impl TrackedShell {
    /// Whether `listed` is this command: the model's description of it ends with its tag.
    fn is_titled(&self, listed: &ShellInfo) -> bool {
        listed.title.ends_with(&format!("bg_{}", self.tag))
    }
}

/// Whether the command of `sh` was refused a place in the list because a close or a Stop came
/// between the start of its process and its listing: it is not listed, and its call, which is in
/// `caller` or for a child's command in a child of `caller`, says that it was stopped. Its end is
/// then told by that answer and not by a notice.
fn stopped_unlisted(caller: &Session, listed: &[ShellInfo], sh: &TrackedShell) -> bool {
    let call = format!("{}_{}", if sh.from_child { "cb" } else { "bg" }, sh.tag);
    let says_so = |shown: Vec<Shown>| {
        shown.iter().any(|s| {
            matches!(&s.kind, ShownKind::Tool { id, result: Some((text, true)), .. }
                if *id == call && matches!(text.as_str(), "The command was stopped." | "The session is closed."))
        })
    };
    !listed.iter().any(|s| sh.is_titled(s))
        && if sh.from_child {
            caller.children().iter().filter_map(|c| caller.child(&c.id)).any(|c| says_so(child_shown(&c)))
        } else {
            says_so(caller.shown())
        }
}

/// What `child` shows. A closed one gives an empty conversation, so its file is read then, which
/// waits for the close to have written it.
fn child_shown(child: &Session) -> Vec<Shown> {
    let shown = child.shown();
    let Some(path) = child.history_path().filter(|path| shown.is_empty() && path.is_file()) else { return shown };
    let (_, conversation) =
        History::open_existing(&path, child.id(), Path::new("."), "", Redactor::default()).expect("a child's file");
    shown::shown(&conversation)
}

/// Marks the commands that a close or a Stop ended before they were listed, and gives the tags of
/// those that were not told to end: they must not reach their end by themselves.
fn mark_stopped_unlisted(
    shells: &mut [TrackedShell],
    stopped: impl Fn(&TrackedShell) -> bool,
    fault: Option<Fault>,
    dir: &Path,
) -> Vec<String> {
    let mut tags = Vec::new();
    for sh in shells.iter_mut().filter(|sh| !sh.killed_by_close_or_undo && !sh.recorded_lost_after_release) {
        if !stopped(sh) {
            continue;
        }
        if sh.released {
            sh.recorded_lost_after_release = true;
        } else {
            sh.killed_by_close_or_undo = true;
            tags.push(sh.tag.clone());
        }
    }
    if !tags.is_empty() {
        // The refused place and the end of the process are two steps.
        claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(5));
        if fault == Some(Fault::Rule2UnlistedRunsOn) {
            std::fs::write(dir.join(format!("escaped_{}", tags[0])), "1").unwrap();
        }
    }
    tags
}

/// Lets the commands that `hold_listing` holds go on.
fn let_go(dir: &Path, shells: &[TrackedShell]) {
    for sh in shells {
        std::fs::write(dir.join(format!("go_{}", sh.tag)), "1").unwrap();
    }
}

struct TrackedMcp {
    call_id: String,
    job: String,
    finish: Option<Box<dyn FnOnce() + Send>>,
    released: bool,
    killed_by_close: bool,
    paused_by_stop: bool,
    before_handover: bool,
}

struct TrackedSubagent {
    release: Option<mpsc::Sender<()>>,
    released: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HandoverState {
    Pending,
    Started,
    Cancelled,
    Refused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ShownItem {
    kind: String,
    text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TabSnapshot {
    shown: Vec<ShownItem>,
    draft: Option<String>,
    held: Vec<String>,
}

fn snapshot_shown(session: &Session) -> Vec<ShownItem> {
    session
        .shown()
        .into_iter()
        .map(|s| match s.kind {
            ShownKind::Prompt(p) => ShownItem { kind: "prompt".into(), text: p },
            ShownKind::Answer(a) => ShownItem { kind: "answer".into(), text: a },
            ShownKind::Thought(t) => ShownItem { kind: "thought".into(), text: t },
            ShownKind::Tool { id, name, input, result, .. } => {
                let res = result.map(|(t, err)| format!("{err}:{t}")).unwrap_or_default();
                ShownItem { kind: format!("tool:{name}:{id}"), text: format!("in={input}|out={res}") }
            }
            ShownKind::Compacted(c) => ShownItem { kind: "compacted".into(), text: c },
            ShownKind::Background(b) => ShownItem { kind: "background".into(), text: b },
            ShownKind::Error(e) => ShownItem { kind: "error".into(), text: e },
        })
        .collect()
}

fn snapshot_tab(st: &AppState, id: u64) -> Option<TabSnapshot> {
    let session = st.native_session(id)?;
    let pane = st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref())?;
    let draft = pane.draft().map(|d| d.prompt.full);
    let held = pane
        .attention_status()
        .map(|s| {
            s.outgoing.iter().filter(|o| o.state == SendState::Held).map(|o| o.text.full.clone()).collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(TabSnapshot { shown: snapshot_shown(&session), draft, held })
}

fn held_unsent_for_reopen(st: &AppState, id: u64) -> (Option<crate::opencode_chat::types::DraftText>, Vec<Unsent>) {
    let Some(pane) = st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()) else {
        return (None, Vec::new());
    };
    let draft = pane.draft();
    let unsent = pane.attach().unsent;
    (draft, unsent)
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

/// Returns `(key, is_form, is_child)` for every open user-facing ask (permissions AND question forms,
/// parent AND child), excluding auto-approved bg/child shell setup asks.
fn open_asks(st: &AppState, id: u64) -> Vec<(crate::opencode_chat::types::AskKey, bool, bool)> {
    st.tabs
        .get(id)
        .and_then(|t| t.opencode_chat.as_ref())
        .and_then(|p| p.attention_status())
        .map(|status| {
            status
                .asks
                .iter()
                .filter_map(|a| match a {
                    Ask::Permission(p) if !p.key.id.starts_with("bg_") && !p.key.id.starts_with("cb_") => {
                        Some((p.key.clone(), false, p.subagent.is_some()))
                    }
                    Ask::Form(f) => Some((f.key.clone(), true, f.subagent.is_some())),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn answer_open_ask(
    st: &mut AppState,
    id: u64,
    key: crate::opencode_chat::types::AskKey,
    is_form: bool,
    is_child: bool,
    allow: bool,
) {
    if is_form {
        let mut ans = serde_json::Map::new();
        ans.insert("q0".into(), serde_json::json!(if allow { "Fast" } else { "Thorough" }));
        if let Some(pane) = st.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
            let _ = pane.send_port_command(Command::FormReply { key, answer: ans });
        }
    } else if let Some(session) = st.native_session(id) {
        let ans = if allow { Answer::Once } else { Answer::Reject };
        if is_child {
            session.answer_child(&key.session, &key.id, ans);
        } else {
            session.answer(&key.id, ans);
        }
    }
}

/// Whether what a failed check missed comes after all, so that the report tells a tab that is only
/// slow from one that is stuck.
fn comes_late(st: &mut AppState, done: impl Fn(&AppState) -> bool) -> String {
    let since = Instant::now();
    while since.elapsed() < Duration::from_secs(20) {
        tick(st);
        if done(st) {
            return format!("came {} ms later: slow, not stuck", since.elapsed().as_millis());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    "did not come in 20 more seconds: stuck".into()
}

/// The most sequences of a run that may be slow. A computer that holds up the start of a process
/// slows the two or so that run then; more of them have a cause of their own.
const MOST_SLOW: usize = 3;
static SLOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Past the tests' capture of output: a run that passes says so as well.
fn report_slow(what: &str) {
    use std::io::Write as _;
    SLOW.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let _ = writeln!(std::io::stderr(), "RANDOM TAB TEST: SLOW, not stuck: {what}");
}

/// Everything a tab at rest must be done with, for the report of one that is not.
fn unrest(st: &AppState, id: u64, dir: &Path) -> String {
    let mut out = String::new();
    let mut say = |what: &str, value: String| out.push_str(&format!("  {what}: {value}\n"));
    if let Some(s) = st.native_session(id) {
        say(
            "session",
            format!(
                "running={} asking={} stopped={} suspended={} automatic={:?} writer={:?} ready={:?}",
                s.is_running(),
                s.is_asking(),
                s.is_stopped(),
                s.is_suspended(),
                s.automatic(),
                s.writer_status(),
                s.prepare_action().map_err(|e| e.to_string())
            ),
        );
        say("staged", format!("{:?}", s.staged()));
        for c in s.children() {
            let child = s.child(&c.id).map(|c| (c.is_running(), c.is_asking()));
            say("child", format!("{} {:?} (running, asking)={child:?} asks={:?}", c.title, c.state, c.asks));
        }
        for shell in s.shells() {
            say("shell", format!("{shell:?}"));
        }
        let shown = s.shown();
        for item in &shown[shown.len().saturating_sub(4)..] {
            say("shown", format!("{:?}", item.kind).chars().take(300).collect());
        }
    } else {
        say("session", "none".into());
    }
    if let Some(status) = st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()).and_then(|p| p.attention_status()) {
        for o in &status.outgoing {
            say("outgoing", format!("{:?} {:?}", o.state, o.text.full));
        }
        say("notice", format!("{:?} asks={}", status.notice, status.asks.len()));
    }
    // What the commands themselves did and when: one that wrote `escaped_` is over, whatever the
    // session says of it.
    for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        if ["started_", "end_", "escaped_"].iter().any(|kind| name.starts_with(kind)) {
            let age = file.metadata().and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok());
            say("command", format!("{name} {} ms ago", age.unwrap_or_default().as_millis()));
        }
    }
    if let Some(l) = st.native_lives.get(&id) {
        say(
            "tab",
            format!(
                "writing={} handover_waiting={} switch={:?} allow_mcp={} invalid={}",
                l.writing(),
                l.handover_waiting,
                l.meter.switch.lock().unwrap(),
                l.meter.allow_mcp.lock().unwrap().len(),
                l.meter.is_selection_invalid()
            ),
        );
    }
    out
}

fn prompt_in_shown(session: &Session, tag: &str) -> bool {
    let needle = format!("[P:{tag}]");
    session.shown().into_iter().any(|s| matches!(s.kind, ShownKind::Prompt(p) if p.contains(&needle)))
}

fn prompt_answered_in_shown(session: &Session, tag: &str) -> bool {
    let needle = format!("[P:{tag}]");
    let shown = session.shown();
    let Some(pos) = shown.iter().position(|s| matches!(&s.kind, ShownKind::Prompt(p) if p.contains(&needle))) else {
        return false;
    };
    shown[pos + 1..]
        .iter()
        .take_while(|s| !matches!(s.kind, ShownKind::Prompt(_)))
        .any(|s| matches!(s.kind, ShownKind::Answer(_) | ShownKind::Tool { result: Some(_), .. }))
}

fn count_bg_notices_in_session(session: &Session, marker: &str) -> usize {
    let mut count = 0usize;
    for m in session.conversation().messages() {
        let txt = m.as_concat_text();
        if is_bg_notice_text(&txt) && txt.contains(marker) {
            count += 1;
        }
    }
    count
}

/// The key store may still give the record from before a save, on a busy computer. The key is then
/// refused when the model changes, and the tab stays where it was, or with the first message after
/// it. Either way what was sent for that endpoint stays held. It keeps that endpoint as the only
/// one allowed (Rule 1).
fn follow_refused_switch(
    st: &mut AppState,
    id: u64,
    prompts: &mut [TrackedPrompt],
    chosen_endpoint: &mut String,
    chosen_url: &mut String,
) {
    let status = st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()).and_then(|p| p.attention_status());
    let refused_change = st.info.as_ref().is_some_and(|info| info.title() == "The model was not changed");
    let refused_message = status.as_ref().is_some_and(|s| s.notice.as_deref() == Some(KEY_REFUSED));
    if !refused_change && !refused_message {
        return;
    }
    for held in status.iter().flat_map(|s| &s.outgoing).filter(|o| o.state == SendState::Held) {
        for p in prompts.iter_mut() {
            if p.fate == PromptFate::Active && held.text.full.contains(&format!("[P:{}]", p.tag)) {
                p.fate = PromptFate::HeldByRepick;
            }
        }
    }
    if refused_change {
        st.info = None;
        let on = st.native_lives[&id].endpoint.as_ref().unwrap();
        chosen_endpoint.clone_from(&on.name);
        chosen_url.clone_from(&on.base_url);
    }
}

fn run_sequence_inner(
    pool: &WorkerPool,
    base_seed: u64,
    seq_idx: usize,
    script_override: Option<Vec<EventKind>>,
    fault: Option<Fault>,
) {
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

    let make_state = || {
        let mut s = AppState::new(Source::Real(pool.roots.clone()), None, Default::default());
        s.test_gather_delay = Some(TEST_GATHER_DELAY);
        s
    };

    let mut st = make_state();
    let initial_tab = NativeTab {
        scheduled: None,
        session: format!("ses_rand_{seq_idx}_{}", rng.next_u64() & 0xffff),
        endpoint: pool.a_name.clone(),
        model: "sonnet".into(),
        mode: crate::native_chat_tab::NativeMode::Ask,
        effort: None,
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
    let mut handovers: Vec<HandoverState> = Vec::new();
    let mut b_url = pool.b.url.clone();
    let mut chosen_endpoint = pool.a_name.clone();
    let mut chosen_url = pool.a.url.clone();
    let mut selection_invalid = false;
    let mut stopped_quiet = false;
    // A newly opened tab starts quiet (`Session::with_store` sets `quiet: true`) until a user prompt runs.
    let mut reopened_quiet = true;
    let mut handover_held_quiet = false;
    let mut handover_summary_held = false;
    let mut last_session_id = st.tabs.get(id).unwrap().native.as_ref().unwrap().session.clone();
    let mut mcp_counter = 0usize;
    let mut prompt_counter = 0usize;
    let mut answered_asks: HashSet<(String, String)> = HashSet::new();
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

    let observe_handover_and_shells = |st: &mut AppState,
                                       id: u64,
                                       prompts: &mut [TrackedPrompt],
                                       shells: &mut [TrackedShell],
                                       mcps: &mut [TrackedMcp],
                                       handovers: &mut [HandoverState],
                                       last_session_id: &mut String,
                                       handover_held_quiet: &mut bool,
                                       handover_summary_held: &mut bool,
                                       selection_invalid: &mut bool,
                                       trace: &[String]| {
        tick(st);
        auto_approve_bg_asks(st, id);
        let now_invalid = st.native_meter(id).is_some_and(|m| m.is_selection_invalid());
        if now_invalid && !*selection_invalid {
            *selection_invalid = true;
            if let Some(session) = st.native_session(id) {
                for p in prompts.iter_mut() {
                    if p.fate == PromptFate::Active && !prompt_in_shown(&session, &p.tag) {
                        p.fate = PromptFate::HeldByInvalidation;
                    }
                }
            }
        } else if !now_invalid && *selection_invalid {
            *selection_invalid = false;
        }
        // Update started/id tracking for shells.
        if let Some(session) = st.native_session(id) {
            let live_shells = session.shells();
            for sh in shells.iter_mut() {
                if !sh.observed_started && dir.join(format!("started_{}", sh.tag)).exists() {
                    sh.observed_started = true;
                }
                if sh.shell_id.is_none() {
                    let needle = format!("bg_{}", sh.tag);
                    if let Some(found) = live_shells.iter().find(|s| s.title.contains(&needle)) {
                        sh.shell_id = Some(found.id.clone());
                    }
                }
            }
        }
        // Detect handover completion.
        if let Some(cur_sid) = st.tabs.get(id).and_then(|t| t.native.as_ref()).map(|n| n.session.clone())
            && cur_sid != *last_session_id
        {
            if let Some(pending) = handovers.iter_mut().find(|h| **h == HandoverState::Pending) {
                *pending = HandoverState::Started;
            } else {
                fail(
                    &format!(
                        "Rule 5: handover completed into {cur_sid} with no Pending handover request: {handovers:?}"
                    ),
                    trace,
                );
            }
            let held_after_handover: Vec<String> = st
                .tabs
                .get(id)
                .and_then(|t| t.opencode_chat.as_ref())
                .and_then(|p| p.attention_status())
                .map(|s| {
                    s.outgoing.iter().filter(|o| o.state == SendState::Held).map(|o| o.text.full.clone()).collect()
                })
                .unwrap_or_default();
            for p in prompts.iter_mut() {
                let needle = format!("[P:{}]", p.tag);
                if held_after_handover.iter().any(|h| h.contains(&needle)) {
                    p.fate = PromptFate::HeldByHandover;
                } else if p.fate == PromptFate::Active || p.fate == PromptFate::Undone {
                    p.fate = PromptFate::BeforeHandover;
                }
            }
            // Work that had already finished before handover belonged to the old session's history.
            for sh in shells.iter_mut() {
                if sh.released || sh.killed_by_close_or_undo {
                    sh.before_handover = true;
                }
            }
            for m in mcps.iter_mut() {
                if m.released || m.killed_by_close {
                    m.before_handover = true;
                }
            }
            let armed = st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()).is_some_and(|p| p.handover_armed());
            let held_handover = st
                .tabs
                .get(id)
                .and_then(|t| t.opencode_chat.as_ref())
                .and_then(|p| p.attention_status())
                .is_some_and(|s| s.outgoing.iter().any(|o| o.text.handover && o.state == SendState::Held));
            if held_handover {
                *handover_summary_held = true;
            }
            let new_empty =
                st.native_session(id).is_some_and(|s| !s.is_running() && s.conversation().messages().is_empty());
            *handover_held_quiet = !armed && new_empty;
            *last_session_id = cur_sid;
        } else if handovers.contains(&HandoverState::Pending)
            && st.native_lives.get(&id).is_some_and(|l| !l.writing_summary() && !l.handover_waiting)
        {
            // A pending handover stopped without opening a new session: this is only valid when
            // the app explicitly refused/held it with a visible reason (toast, error banner, or
            // held handover in outgoing). A silent drop stays Pending and fails Rule 5.
            let held_handover = st
                .tabs
                .get(id)
                .and_then(|t| t.opencode_chat.as_ref())
                .and_then(|p| p.attention_status())
                .is_some_and(|s| s.outgoing.iter().any(|o| o.text.handover && o.state == SendState::Held));
            let visible_refusal = st
                .toasts
                .find(|t| {
                    let low = t.to_ascii_lowercase();
                    low.contains("handover waits")
                        || low.contains("given up")
                        || low.contains("cancelled by stop")
                        || low.contains("nothing to hand over")
                        || low.contains("handover held")
                        || low.contains("destination")
                })
                .is_some()
                || st.info.as_ref().is_some_and(|i| i.title().contains("handover"))
                || held_handover;
            if visible_refusal && let Some(pending) = handovers.iter_mut().find(|h| **h == HandoverState::Pending) {
                if held_handover {
                    *handover_summary_held = true;
                }
                *pending = HandoverState::Refused;
            }
        }
    };

    let check_step_invariants = |st: &mut AppState,
                                 id: u64,
                                 prompts: &[TrackedPrompt],
                                 shells: &[TrackedShell],
                                 trace: &[String]| {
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
                    fail(&format!("Rule 1: prompt {} was sent {} times: {details:?}", p.tag, hits.len()), trace);
                }
                for (u, _) in hits {
                    if !p.allowed_urls.contains(u) {
                        fail(
                            &format!(
                                "Rule 1: prompt {} was sent to wrong endpoint {u} (allowed: {:?})",
                                p.tag, p.allowed_urls
                            ),
                            trace,
                        );
                    }
                }
            }
        }

        // Rule 2 (step check): no background shell escaped after close/undo, running shells listed
        // in Shells panel, and no child shell probe leaked or killed a foreign shell.
        for sh in shells {
            if sh.killed_by_close_or_undo && dir.join(format!("escaped_{}", sh.tag)).exists() {
                fail(&format!("Rule 2: shell {} kept running after close/undo", sh.tag), trace);
            }
        }
        {
            let probes = pool.shared.lock().unwrap().child_probe_results.clone();
            for (tag, cid, content) in probes {
                if (cid.starts_with("pr_read_") || cid.starts_with("pr_kill_"))
                    && (!content.contains("No background shell has the ID") || content.contains("BG_OUT_"))
                {
                    fail(
                        &format!("Rule 2 (isolation): child probe {tag} call {cid} accessed foreign shell: {content}"),
                        trace,
                    );
                }
            }
        }
        // The panel follows the session's list by an event. Each look takes the list and the panel
        // together, and a failure is about that look: a command listed since would be in no panel yet.
        let panel_deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let session_shells = st.native_session(id).map(|s| s.shells()).unwrap_or_default();
            st.drain_opencode_chats(Instant::now());
            let Some(after) = st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()).and_then(|p| p.attention_status())
            else {
                break;
            };
            let mut panel = after.panels.shells.clone();
            if fault == Some(Fault::Rule2MissingFromPanel) {
                panel.clear();
            }
            let missing = session_shells
                .iter()
                .find(|s| s.ended.is_none() && !panel.iter().any(|p| p.id == s.id && p.ended.is_none()));
            let Some(missing) = missing else { break };
            if Instant::now() >= panel_deadline {
                fail(
                    &format!(
                        "Rule 2: running shell {} missing from Shells panel: panel={panel:?} session_shells={session_shells:?}",
                        missing.id
                    ),
                    trace,
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    let use_override = script_override.is_some();
    let events: Vec<EventKind> = match script_override {
        Some(list) => list,
        None => {
            let n_events = rng.range(5, 13);
            (0..n_events).map(|_| EventKind::Send).collect() // placeholder length; chosen dynamically below
        }
    };

    for (step, &preset_ev) in events.iter().enumerate() {
        let ev = if use_override {
            preset_ev
        } else {
            let mut choices = vec![
                EventKind::Send,
                EventKind::BgShellStart,
                EventKind::McpCallStart,
                EventKind::SubagentStart,
                EventKind::SubagentStartShell,
                EventKind::RepeatedCallIds,
                EventKind::FollowupWhileChildAsks,
                EventKind::PermissionAsk,
                EventKind::QuestionFormAsk,
                EventKind::SideQuestion,
                EventKind::ModelSwitch,
                EventKind::EndpointReplacedInSettings,
                EventKind::McpRestart,
                EventKind::HandoverRequest,
                EventKind::Stop,
                EventKind::TabCloseImmediateReopen,
                EventKind::AppExitAndRestart,
            ];
            if shells.iter().any(|s| !s.released && !s.killed_by_close_or_undo && s.shell_id.is_some()) {
                choices.push(EventKind::ChildProbeShells);
            }
            if shells.iter().any(|s| !s.released && !s.killed_by_close_or_undo) {
                choices.push(EventKind::BgShellOutput);
                choices.push(EventKind::BgShellEnd);
                choices.push(EventKind::BgShellEnd);
            }
            if mcps.iter().any(|m| !m.released && !m.killed_by_close) {
                choices.push(EventKind::McpCallEnd);
                choices.push(EventKind::McpCallEnd);
            }
            if subagents.iter().any(|s| !s.released) {
                choices.push(EventKind::SubagentEnd);
                choices.push(EventKind::SubagentEnd);
            }
            if !open_asks(&st, id).is_empty() {
                choices.push(EventKind::PermissionOrFormAnswer);
                choices.push(EventKind::PermissionOrFormAnswer);
            }
            if handovers.contains(&HandoverState::Pending) {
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
            choices[rng.range(0, choices.len())]
        };
        trace.push(format!("step {step}: {ev:?} (ep={chosen_endpoint}, invalid={selection_invalid})"));

        match ev {
            EventKind::Send
            | EventKind::BgShellStart
            | EventKind::PermissionAsk
            | EventKind::QuestionFormAsk
            | EventKind::SubagentStart
            | EventKind::SubagentStartShell
            | EventKind::ChildProbeShells
            | EventKind::RepeatedCallIds => {
                prompt_counter += 1;
                let tag = format!("s{seq_idx}_{prompt_counter}");
                let probe_target = shells
                    .iter()
                    .find_map(|s| (!s.released && !s.killed_by_close_or_undo).then(|| s.shell_id.clone()).flatten())
                    .unwrap_or_else(|| "bash_1".into());
                let body = match ev {
                    EventKind::Send => format!("[P:{tag}] Hello {tag}"),
                    EventKind::BgShellStart => format!("[P:{tag}] [BG_SHELL:{tag}]"),
                    EventKind::PermissionAsk => format!("[P:{tag}] [ASK_PERM:{tag}]"),
                    EventKind::QuestionFormAsk => format!("[P:{tag}] [ASK_FORM:{tag}]"),
                    EventKind::SubagentStart => format!("[P:{tag}] [SUBAGENT:{tag}]"),
                    EventKind::SubagentStartShell => format!("[P:{tag}] [SUBAGENT_SHELL:{tag}]"),
                    EventKind::ChildProbeShells => format!("[P:{tag}] [PROBE_CHILD:{tag}|{probe_target}]"),
                    EventKind::RepeatedCallIds => format!("[P:{tag}] [DUP_CALL:{tag}]"),
                    _ => unreachable!(),
                };
                if ev == EventKind::SubagentStart {
                    let (tx, rx) = mpsc::channel();
                    pool.shared.lock().unwrap().child_gates.insert(tag.clone(), rx);
                    subagents.push(TrackedSubagent { release: Some(tx), released: false });
                }
                let held = matches!(ev, EventKind::BgShellStart | EventKind::SubagentStartShell)
                    && fault.is_some_and(Fault::holds_listing);
                if held {
                    hold_listing(&dir, &last_session_id, &tag, fault == Some(Fault::ChildCloseBeforeListed));
                }
                let had_staged_undo = st.native_session(id).is_some_and(|s| s.staged().is_some());
                selection_invalid = st.native_meter(id).is_some_and(|m| m.is_selection_invalid());
                let dispatched = if fault == Some(Fault::Rule1DropPrompt) && ev == EventKind::Send {
                    // Deliberate Rule 1 fault: track prompt as Active without ever dispatching it.
                    true
                } else {
                    try_stage_and_dispatch(&mut st, id, &body)
                };
                if !dispatched {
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
                            recorded_lost_after_release: false,
                            paused_by_stop: false,
                            before_handover: false,
                            observed_started: false,
                            shell_id: None,
                        });
                    } else if ev == EventKind::SubagentStartShell {
                        shells.push(TrackedShell {
                            tag: tag.clone(),
                            from_child: true,
                            released: false,
                            killed_by_close_or_undo: false,
                            recorded_lost_after_release: false,
                            paused_by_stop: false,
                            before_handover: false,
                            observed_started: false,
                            shell_id: None,
                        });
                    }
                    let mut allowed = HashSet::new();
                    if !selection_invalid {
                        if fault == Some(Fault::Rule1WrongEndpoint) && ev == EventKind::Send {
                            // Deliberate Rule 1 fault: forbid the endpoint the prompt is actually going to.
                            allowed.insert(pool.c.url.clone());
                        } else {
                            allowed.insert(chosen_url.clone());
                        }
                    }
                    // The check of the panel needs a command that is in the list and still runs.
                    let listed = fault == Some(Fault::Rule2MissingFromPanel);
                    let wait_until = Instant::now() + Duration::from_millis(if held || listed { 60_000 } else { 60 });
                    while Instant::now() < wait_until && !(held && dir.join(format!("up_{tag}")).exists()) {
                        tick(&mut st);
                        auto_approve_bg_asks(&st, id);
                        let running = || {
                            st.native_session(id).is_some_and(|s| s.shells().iter().any(|shell| shell.ended.is_none()))
                        };
                        if matches!(ev, EventKind::BgShellStart | EventKind::SubagentStartShell)
                            && dir.join(format!("started_{tag}")).exists()
                            && (!listed || running())
                        {
                            break;
                        }
                        if matches!(ev, EventKind::PermissionAsk | EventKind::QuestionFormAsk)
                            && !open_asks(&st, id).is_empty()
                        {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(8));
                    }
                    let returned_to_draft = had_staged_undo
                        && st.native_session(id).is_some_and(|s| s.staged().is_some())
                        && st
                            .tabs
                            .get(id)
                            .and_then(|t| t.opencode_chat.as_ref())
                            .and_then(|p| p.draft())
                            .is_some_and(|d| d.prompt.full.contains(&format!("[P:{tag}]")));
                    let ep_changed = st
                        .native_meter(id)
                        .is_some_and(|m| m.endpoint_changed.load(std::sync::atomic::Ordering::Acquire));
                    let fate = if returned_to_draft {
                        PromptFate::ReturnedToDraft
                    } else if selection_invalid {
                        PromptFate::HeldByInvalidation
                    } else if ep_changed {
                        PromptFate::ActiveOrHeldOnEndpointChange
                    } else {
                        PromptFate::Active
                    };
                    prompts.push(TrackedPrompt { tag: tag.clone(), allowed_urls: allowed, fate, before_undo: None });
                    if !selection_invalid && !returned_to_draft {
                        stopped_quiet = false;
                        reopened_quiet = false;
                        handover_held_quiet = false;
                        // A new saved user prompt lifts Stop's pause watermark on earlier background work.
                        for sh in &mut shells {
                            sh.paused_by_stop = false;
                        }
                        for m in &mut mcps {
                            m.paused_by_stop = false;
                        }
                        if had_staged_undo && st.native_session(id).is_some_and(|s| s.staged().is_none()) {
                            // Confirming a send during staged undo makes undone prompts permanently undone
                            // and intentionally leaves pre-undo held `switch_sends` in outgoing for review.
                            let held_now: Vec<String> = st
                                .tabs
                                .get(id)
                                .and_then(|t| t.opencode_chat.as_ref())
                                .and_then(|p| p.attention_status())
                                .map(|s| {
                                    s.outgoing
                                        .iter()
                                        .filter(|o| o.state == SendState::Held)
                                        .map(|o| o.text.full.clone())
                                        .collect()
                                })
                                .unwrap_or_default();
                            for p in &mut prompts {
                                if p.fate == PromptFate::Undone {
                                    p.before_undo = None;
                                } else if p.fate == PromptFate::Active
                                    && p.tag != tag
                                    && held_now.iter().any(|h| h.contains(&format!("[P:{}]", p.tag)))
                                {
                                    p.fate = PromptFate::HeldByUndoCommit;
                                }
                            }
                        }
                    }
                }
            }
            EventKind::FollowupWhileChildAsks => {
                // Launch a background child that opens an Ask::Form (or Ask::Permission), wait until
                // the child ask is visible, then send a parent follow-up calling Glob with DUP_CALL_ID
                // and assert the child's open ask/form remains visible during the running turn.
                if !selection_invalid
                    && st.native_session(id).is_some_and(|s| !s.is_running() && !s.is_asking() && s.staged().is_none())
                {
                    prompt_counter += 1;
                    let ctag = format!("s{seq_idx}_{prompt_counter}");
                    let use_form = rng.chance(60);
                    let launch_body = if use_form {
                        format!("[P:{ctag}] [CHILD_FORM_START:{ctag}]")
                    } else {
                        format!("[P:{ctag}] [CHILD_ASK_START:{ctag}]")
                    };
                    if try_stage_and_dispatch(&mut st, id, &launch_body) {
                        let ep_changed = st
                            .native_meter(id)
                            .is_some_and(|m| m.endpoint_changed.load(std::sync::atomic::Ordering::Acquire));
                        let mut allowed = HashSet::new();
                        allowed.insert(chosen_url.clone());
                        prompts.push(TrackedPrompt {
                            tag: ctag.clone(),
                            allowed_urls: allowed,
                            fate: if ep_changed {
                                PromptFate::ActiveOrHeldOnEndpointChange
                            } else {
                                PromptFate::Active
                            },
                            before_undo: None,
                        });
                        stopped_quiet = false;
                        reopened_quiet = false;
                        handover_held_quiet = false;
                        for sh in &mut shells {
                            sh.paused_by_stop = false;
                        }
                        for m in &mut mcps {
                            m.paused_by_stop = false;
                        }
                        let wait_child_ask = Instant::now() + Duration::from_secs(3);
                        let mut child_ask_key = None;
                        while Instant::now() < wait_child_ask {
                            tick(&mut st);
                            auto_approve_bg_asks(&st, id);
                            let parent_idle = st.native_session(id).is_some_and(|s| !s.is_running() && !s.is_asking());
                            if let Some((k, is_f, is_c)) = open_asks(&st, id).into_iter().find(|(_, _, c)| *c)
                                && parent_idle
                            {
                                child_ask_key = Some((k, is_f, is_c));
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(12));
                        }
                        if let Some((ckey, is_form, _)) = child_ask_key {
                            prompt_counter += 1;
                            let ftag = format!("s{seq_idx}_{prompt_counter}");
                            let followup = format!("[P:{ftag}] [DUP_CALL:{ftag}]");
                            follow_refused_switch(&mut st, id, &mut prompts, &mut chosen_endpoint, &mut chosen_url);
                            if try_stage_and_dispatch(&mut st, id, &followup) {
                                let ep_changed = st
                                    .native_meter(id)
                                    .is_some_and(|m| m.endpoint_changed.load(std::sync::atomic::Ordering::Acquire));
                                let mut allowed = HashSet::new();
                                allowed.insert(chosen_url.clone());
                                prompts.push(TrackedPrompt {
                                    tag: ftag.clone(),
                                    allowed_urls: allowed,
                                    fate: if ep_changed {
                                        PromptFate::ActiveOrHeldOnEndpointChange
                                    } else {
                                        PromptFate::Active
                                    },
                                    before_undo: None,
                                });
                                // Wait for the follow-up turn to run and finish while checking the
                                // child's ask/form is NEVER hidden mid-turn or after ToolResult!
                                let fu_deadline = Instant::now() + Duration::from_secs(3);
                                while Instant::now() < fu_deadline {
                                    tick(&mut st);
                                    let still_open = open_asks(&st, id).iter().any(|(k, f, c)| {
                                        *c && *f == is_form && k.session == ckey.session && k.id == ckey.id
                                    });
                                    if !still_open {
                                        fail(
                                            &format!(
                                                "Rule 3: child ask ({:?}, is_form={is_form}) vanished during parent follow-up turn {ftag}",
                                                ckey
                                            ),
                                            &trace,
                                        );
                                    }
                                    if st.native_session(id).is_some_and(|s| !s.is_running())
                                        && prompt_answered_in_shown(&st.native_session(id).unwrap(), &ftag)
                                    {
                                        break;
                                    }
                                    std::thread::sleep(Duration::from_millis(10));
                                }
                            }
                        }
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
                // In real operation, an MCP tool call can only be launched during a model turn
                // (never on a freshly reopened or handover-held quiet tab before any user prompt).
                if !reopened_quiet
                    && !stopped_quiet
                    && !handover_held_quiet
                    && let Some(session) = st.native_session(id)
                    && !session.is_running()
                {
                    mcp_counter += 1;
                    let job = format!("mcp_{seq_idx}_{mcp_counter}");
                    let (call_id, finish) = session.fake_worker_cancellable(&job);
                    if !call_id.is_empty() {
                        mcps.push(TrackedMcp {
                            call_id,
                            job,
                            finish: Some(finish),
                            released: false,
                            killed_by_close: false,
                            paused_by_stop: false,
                            before_handover: false,
                        });
                    }
                    tick(&mut st);
                }
            }
            EventKind::McpCallEnd => {
                if let Some(m) = mcps.iter_mut().find(|m| !m.released && !m.killed_by_close) {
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
            EventKind::PermissionOrFormAnswer => {
                let asks = open_asks(&st, id);
                if let Some((key, is_form, is_child)) = asks.into_iter().next() {
                    let allow = rng.chance(70);
                    answered_asks.insert((key.session.clone(), key.id.clone()));
                    answer_open_ask(&mut st, id, key, is_form, is_child, allow);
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
            EventKind::ModelSwitch if st.native_meter(id).is_some_and(|m| m.change_refused().is_some()) => {
                // Never both: the pick leaves the handover and the model as they are.
                if let Some(pane) = st.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
                    pane.pick_native_model(ModelRef {
                        provider: pool.c_name.clone(),
                        id: "refused".into(),
                        variant: None,
                    });
                }
                if st.native_meter(id).is_some_and(|m| m.switch.lock().unwrap().is_some()) {
                    fail("a model change waits beside a handover", &trace);
                }
                tick(&mut st);
            }
            EventKind::ModelSwitch => {
                let targets = [(&pool.a_name, "sonnet"), (&pool.b_name, "sonnet"), (&pool.c_name, "opus")];
                let mut target = targets[rng.range(0, targets.len())];
                if fault == Some(Fault::RefusedSwitch) {
                    target = targets[1];
                    super::keys::NEXT_LOADER.set(Some(Box::new(|| Err(KEY_REFUSED.into()))));
                }
                let (ep_name, model_id) = target;
                let target_url = url_for_name(ep_name, &b_url);
                let switching_away = ep_name != &chosen_endpoint;
                if switching_away && let Some(session) = st.native_session(id) {
                    let held_now: Vec<String> = st
                        .tabs
                        .get(id)
                        .and_then(|t| t.opencode_chat.as_ref())
                        .and_then(|p| p.attention_status())
                        .map(|s| {
                            s.outgoing
                                .iter()
                                .filter(|o| o.state == SendState::Held)
                                .map(|o| o.text.full.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    for p in &mut prompts {
                        if p.fate == PromptFate::Active
                            && !prompt_in_shown(&session, &p.tag)
                            && held_now.iter().any(|h| h.contains(&format!("[P:{}]", p.tag)))
                        {
                            p.fate = PromptFate::HeldByRepick;
                        }
                    }
                }
                if let Some(pane) = st.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
                    pane.pick_native_model(ModelRef { provider: ep_name.clone(), id: model_id.into(), variant: None });
                }
                st.switch_native_models();
                chosen_endpoint = ep_name.clone();
                chosen_url = target_url;
                selection_invalid = false;
                tick(&mut st);
            }
            EventKind::EndpointReplacedInSettings => {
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
                    // Per-prompt model: ONLY prompts not yet in `session.shown()` become HeldByInvalidation!
                    if let Some(session) = st.native_session(id) {
                        for p in &mut prompts {
                            if p.fate == PromptFate::Active && !prompt_in_shown(&session, &p.tag) {
                                p.fate = PromptFate::HeldByInvalidation;
                            }
                        }
                    }
                    // Rule 4: once any already-running turn/child finishes, observe > 2x gather_delay
                    // and assert NOTHING starts by itself while invalid.
                    let settle_until = Instant::now() + Duration::from_secs(3);
                    while st.native_session(id).is_some_and(|s| s.is_running()) && Instant::now() < settle_until {
                        tick(&mut st);
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    if st.native_session(id).is_some_and(|s| !s.is_running() && !s.has_active_children()) {
                        let invalid_session = st.native_session(id);
                        let before_admitted = invalid_session.as_ref().map_or(0, |s| s.admitted_calls().len());
                        let before_counts = pool.request_counts();
                        let obs_until = Instant::now() + SILENCE_OBSERVE;
                        while Instant::now() < obs_until {
                            tick(&mut st);
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        let after_admitted = invalid_session.as_ref().map(|s| s.admitted_calls()).unwrap_or_default();
                        if after_admitted.len() > before_admitted {
                            let new_admitted = &after_admitted[before_admitted..];
                            let extras: Vec<String> = pool
                                .requests_since(before_counts)
                                .into_iter()
                                .filter(|(_, r)| !is_side_question_request(&r.json()))
                                .map(|(u, r)| format!("url={u} sys={:?}", request_system(&r.json())))
                                .collect();
                            fail(
                                &format!(
                                    "Rule 4: automatic request started while selection was invalid: admitted={new_admitted:?} reqs={extras:?}"
                                ),
                                &trace,
                            );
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
                let already_active = st.native_lives.get(&id).is_some_and(|l| l.writing() || l.handover_waiting);
                let staged_undo = st.native_session(id).is_some_and(|s| s.staged().is_some());
                let invalid_now = st.native_meter(id).is_some_and(|m| m.is_selection_invalid());
                let empty_idle =
                    st.native_session(id).is_some_and(|s| s.conversation().messages().is_empty() && !s.is_running());
                let changing = st.native_meter(id).is_some_and(|m| m.handover_refused().is_some());
                let is_empty_or_refused = staged_undo || invalid_now || empty_idle || changing;
                st.toasts.clear();
                st.info = None;
                st.start_native_handover(id);
                tick(&mut st);
                if !already_active {
                    if is_empty_or_refused {
                        let visible_reason = !st.toasts.is_empty()
                            || st.info.is_some()
                            || st
                                .tabs
                                .get(id)
                                .and_then(|t| t.opencode_chat.as_ref())
                                .and_then(|p| p.attention_status())
                                .is_some_and(|s| s.notice.is_some());
                        if !visible_reason {
                            fail(
                                &format!(
                                    "Rule 5: refused handover (staged_undo={staged_undo}, invalid={invalid_now}, empty={empty_idle}, model change={changing}) showed no visible reason"
                                ),
                                &trace,
                            );
                        }
                        handovers.push(HandoverState::Refused);
                    } else {
                        handovers.push(HandoverState::Pending);
                        if fault == Some(Fault::Rule5DropHandover) {
                            // Deliberate Rule 5 fault: silently drop the pending handover without any visible reason.
                            st.toasts.clear();
                            st.info = None;
                            if let Some(l) = st.native_lives.get_mut(&id) {
                                l.handover_waiting = false;
                                l.handover = None;
                            }
                        }
                    }
                }
            }
            EventKind::HandoverCancel => {
                if let Some(pending) = handovers.iter_mut().find(|h| **h == HandoverState::Pending) {
                    st.cancel_native_handover(id);
                    *pending = HandoverState::Cancelled;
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
                        // Wait for any background shell kill spawned by `kill_undone_child_shells`
                        // to finish reaping before end-of-sequence writes `end_<tag>`.
                        claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(5));
                        // Per-prompt model: ONLY the specific undone prompt becomes Undone!
                        if let Some(undone_tag) = extract_last_tag(last_text, "[P:") {
                            for p in &mut prompts {
                                if p.tag == undone_tag && p.fate == PromptFate::Active {
                                    p.before_undo = Some(p.fate);
                                    p.fate = PromptFate::Undone;
                                }
                            }
                            for sh in &mut shells {
                                if sh.from_child && !sh.released && sh.tag == undone_tag {
                                    sh.killed_by_close_or_undo = true;
                                }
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
                    && session.redo(false).is_ok()
                {
                    for p in &mut prompts {
                        if p.fate == PromptFate::Undone
                            && let Some(prev) = p.before_undo.take()
                        {
                            p.fate = prev;
                        }
                    }
                }
                tick(&mut st);
            }
            EventKind::Stop => {
                if let Some(pane) = st.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
                    if pane.attention_status().is_some_and(|s| s.outgoing.iter().any(|o| o.text.handover))
                        || pane.handover_armed()
                    {
                        handover_summary_held = true;
                    }
                    pane.send_stop();
                }
                if fault == Some(Fault::StopBeforeListed) {
                    let_go(&dir, &shells);
                }
                stopped_quiet = true;
                // Per-prompt model: ONLY prompts not yet answered become StoppedByUser!
                if let Some(session) = st.native_session(id) {
                    for p in &mut prompts {
                        if p.fate == PromptFate::Active && !prompt_answered_in_shown(&session, &p.tag) {
                            p.fate = PromptFate::StoppedByUser;
                        }
                    }
                }
                // Running OR finished-but-undelivered background work gets held by Stop (`quiet=true`)
                // until the next saved user prompt lifts Stop.
                let stop_session = st.native_session(id);
                for sh in &mut shells {
                    if !sh.killed_by_close_or_undo
                        && stop_session
                            .as_ref()
                            .is_none_or(|s| count_bg_notices_in_session(s, &format!("BG_OUT_{}", sh.tag)) == 0)
                    {
                        sh.paused_by_stop = true;
                    }
                }
                for m in &mut mcps {
                    if !m.killed_by_close
                        && stop_session
                            .as_ref()
                            .is_none_or(|s| count_bg_notices_in_session(s, &format!("REPORT_{}", m.job)) == 0)
                    {
                        m.paused_by_stop = true;
                    }
                }
                let settle_until = Instant::now() + Duration::from_secs(5);
                tick(&mut st);
                while st.native_session(id).is_some_and(|s| s.is_running() || s.is_asking() || s.has_active_children())
                    && Instant::now() < settle_until
                {
                    tick(&mut st);
                    std::thread::sleep(Duration::from_millis(10));
                }
                if st.native_session(id).is_some_and(|s| s.is_running() || s.is_asking() || s.has_active_children()) {
                    let before = unrest(&st, id, &dir);
                    let late = comes_late(&mut st, |st| {
                        st.native_session(id)
                            .is_none_or(|s| !s.is_running() && !s.is_asking() && !s.has_active_children())
                    });
                    let s = st.native_session(id).unwrap();
                    fail(
                        &format!(
                            "Rule 4 (Stop hang): Stop did not settle within 5s:\n{before}  its end {late}\nrunning={} asking={} children={:?} shells={:?} msgs={:?} reqs={:?}",
                            s.is_running(),
                            s.is_asking(),
                            s.children(),
                            s.shells(),
                            s.conversation().messages(),
                            pool.all_requests()
                                .iter()
                                .map(|(u, r)| (u, r.json()["messages"].clone()))
                                .collect::<Vec<_>>(),
                        ),
                        &trace,
                    );
                }
                if let Some(session) = &stop_session {
                    let listed = session.shells();
                    let stopped = |sh: &TrackedShell| stopped_unlisted(session, &listed, sh);
                    // The checks after this step see one that is still there to be told to end.
                    for tag in mark_stopped_unlisted(&mut shells, stopped, fault, &dir) {
                        std::fs::write(dir.join(format!("end_{tag}")), "1").unwrap();
                    }
                }
                // Rule 4: observe > 2x gather_delay after Stop; nothing automatic may be admitted.
                // Count by client-side admission on the session Stop was actually sent to (captured
                // above before settle_until, never a fresh session opened by a requested manual
                // handover during settle_until) and compare fake-server requests per server.
                let stop_session = stop_session.or_else(|| st.native_session(id));
                let before_admitted = stop_session.as_ref().map_or(0, |s| s.admitted_calls().len());
                let before_counts = pool.request_counts();
                if fault == Some(Fault::Rule4WakeAfterStop) {
                    // Deliberate Rule 4 fault: fire an unrequested model turn right after Stop.
                    if let Some(session) = &stop_session {
                        session.send("ILLEGAL_POST_STOP_WAKE");
                    }
                }
                let pending_manual_handover = handovers.contains(&HandoverState::Pending);
                let sid_before_obs = last_session_id.clone();
                let obs_until = Instant::now() + SILENCE_OBSERVE;
                while Instant::now() < obs_until {
                    tick(&mut st);
                    std::thread::sleep(Duration::from_millis(10));
                }
                let handover_opened_new_session = pending_manual_handover
                    && st.tabs.get(id).and_then(|t| t.native.as_ref()).is_some_and(|n| n.session != sid_before_obs);
                let after_admitted = stop_session.as_ref().map(|s| s.admitted_calls()).unwrap_or_default();
                let new_admitted: Vec<_> = after_admitted[before_admitted..]
                    .iter()
                    .copied()
                    .filter(|c| *c != claude_switch_agent::session::AdmittedCall::Title)
                    .collect();
                if !new_admitted.is_empty() {
                    let extras: Vec<String> = pool
                        .requests_since(before_counts)
                        .into_iter()
                        .filter(|(_, r)| {
                            let j = r.json();
                            let (txt, _) = last_message_text_and_tool_result(&j);
                            let is_handover_work = is_summary_request(&j)
                                || txt.trim_start().starts_with("## Goal")
                                || (request_system(&j).contains("You name chat sessions.") && txt.contains("## Goal"))
                                || (handover_opened_new_session && is_bg_notice_text(&txt));
                            !is_side_question_request(&j) && !(pending_manual_handover && is_handover_work)
                        })
                        .map(|(u, r)| {
                            let j = r.json();
                            let (txt, tr) = last_message_text_and_tool_result(&j);
                            let sys = request_system(&j);
                            format!(
                                "url={u} tr={tr} sys={:?} last={:?} msgs={}",
                                &sys[..sys.len().min(60)],
                                &txt[..txt.len().min(100)],
                                j["messages"]
                            )
                        })
                        .collect();
                    fail(
                        &format!(
                            "Rule 4: automatic request started after Stop: admitted={new_admitted:?} reqs={extras:?}"
                        ),
                        &trace,
                    );
                }
            }
            EventKind::Clear => {
                if !selection_invalid {
                    let old_session_id =
                        st.tabs.get(id).and_then(|t| t.native.as_ref()).map(|n| n.session.clone()).unwrap_or_default();
                    let running_shells_before: Vec<String> = shells
                        .iter()
                        .filter(|s| {
                            !s.released && !s.killed_by_close_or_undo && dir.join(format!("started_{}", s.tag)).exists()
                        })
                        .map(|s| s.tag.clone())
                        .collect();
                    st.dialog = None;
                    st.ask_native_clear(id, false);
                    if let Some(crate::dialogs::Dialog::Confirm {
                        then: crate::dialogs::Pending::NativeClear { session, from_editor, snapshot, .. },
                        ..
                    }) = st.dialog.take()
                    {
                        st.confirm_native_clear(id, &session, from_editor, &snapshot);
                        let new_session_id = st
                            .tabs
                            .get(id)
                            .and_then(|t| t.native.as_ref())
                            .map(|n| n.session.clone())
                            .unwrap_or_default();
                        if new_session_id != old_session_id {
                            for h in &mut handovers {
                                if *h == HandoverState::Pending {
                                    *h = HandoverState::Cancelled;
                                }
                            }
                            for p in &mut prompts {
                                p.fate = PromptFate::BeforeHandover;
                            }
                            for sh in &mut shells {
                                sh.before_handover = true;
                                if !sh.released && running_shells_before.contains(&sh.tag) {
                                    sh.killed_by_close_or_undo = true;
                                }
                            }
                            for m in &mut mcps {
                                m.before_handover = true;
                                if !m.released {
                                    m.killed_by_close = true;
                                    m.finish = None;
                                }
                            }
                            for sub in &mut subagents {
                                sub.released = true;
                                if let Some(tx) = sub.release.take() {
                                    let _ = tx.send(());
                                }
                            }
                            answered_asks.clear();
                            let clear_deadline = Instant::now() + Duration::from_secs(15);
                            while !tab_ready(&st, id) {
                                if Instant::now() >= clear_deadline {
                                    fail("Clear: fresh tab never became ready", &trace);
                                }
                                std::thread::sleep(Duration::from_millis(10));
                                tick(&mut st);
                            }
                            let fresh = st.native_session(id).unwrap();
                            if let Err(err) = fresh.writer_status() {
                                fail(&format!("Clear: fresh session ended read-only: {err}"), &trace);
                            }
                            if !fresh.shells().is_empty() {
                                fail("Rule 2: Clear carried running shells into the fresh session", &trace);
                            }
                            for tag in &running_shells_before {
                                let _ = std::fs::write(dir.join(format!("end_{tag}")), "1");
                            }
                            if !running_shells_before.is_empty() {
                                std::thread::sleep(Duration::from_millis(80));
                                for tag in &running_shells_before {
                                    if dir.join(format!("escaped_{tag}")).exists() {
                                        fail(&format!("Rule 2: Clear shell {tag} kept running after Clear!"), &trace);
                                    }
                                }
                            }
                            chosen_endpoint =
                                st.tabs.get(id).and_then(|t| t.native.as_ref()).map(|n| n.endpoint.clone()).unwrap();
                            chosen_url = url_for_name(&chosen_endpoint, &b_url);
                            selection_invalid = false;
                            stopped_quiet = false;
                            reopened_quiet = true;
                            handover_held_quiet = false;
                            last_session_id = new_session_id;
                        }
                    }
                }
            }
            EventKind::TabCloseImmediateReopen | EventKind::AppExitAndRestart => {
                let saved_tab = st.tabs.get(id).unwrap().native.clone().unwrap();
                let (saved_draft, saved_unsent) = held_unsent_for_reopen(&st, id);
                if saved_unsent.iter().any(|u| u.text.handover)
                    || st.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()).is_some_and(|p| p.handover_armed())
                {
                    handover_summary_held = true;
                }
                if fault == Some(Fault::Rule3DropAskOnClose) {
                    let dl = Instant::now() + Duration::from_secs(5);
                    while open_asks(&st, id).iter().all(|(_, _, is_child)| *is_child) && Instant::now() < dl {
                        tick(&mut st);
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                let parent_asks_before: Vec<(String, bool)> = if !stopped_quiet {
                    open_asks(&st, id)
                        .into_iter()
                        .filter(|(k, _, is_child)| {
                            !*is_child && !answered_asks.contains(&(k.session.clone(), k.id.clone()))
                        })
                        .map(|(k, is_form, _)| (k.id, is_form))
                        .collect()
                } else {
                    Vec::new()
                };
                if fault == Some(Fault::Rule3DropAskOnClose) && !parent_asks_before.is_empty() {
                    // Deliberate Rule 3 fault: stop session before close so unanswered ask is wiped.
                    if let Some(session) = st.native_session(id) {
                        session.stop();
                        let dl = Instant::now() + Duration::from_secs(2);
                        while session.is_running() && Instant::now() < dl {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                }
                let idle_no_undo = st.native_session(id).is_some_and(|s| {
                    !s.is_running() && !s.is_asking() && s.staged().is_none() && !s.has_active_children()
                });
                let snap_before = idle_no_undo.then(|| snapshot_tab(&st, id)).flatten();
                let closed = st.native_session(id);
                let mut running_shells_before: Vec<String> = shells
                    .iter()
                    .filter(|s| {
                        !s.released && !s.killed_by_close_or_undo && dir.join(format!("started_{}", s.tag)).exists()
                    })
                    .map(|s| s.tag.clone())
                    .collect();

                // Any pending handover is cancelled by closing the tab.
                for h in &mut handovers {
                    if *h == HandoverState::Pending {
                        *h = HandoverState::Cancelled;
                    }
                }
                // Prompts still unsent in `outgoing` on a plain tab close without reopen-unsent carry
                // stay tracked accurately: pass `saved_draft`/`saved_unsent` on AppExitAndRestart.
                let (reopen_draft, reopen_unsent) = (saved_draft.clone(), saved_unsent.clone());
                if let Some(session) = st.native_session(id) {
                    // Only prompts that were NEVER written to history AND not in held_unsent (e.g.
                    // mid-stream cancelled by close) may become StoppedByUser. Already-saved prompts stay Active!
                    for p in &mut prompts {
                        if p.fate == PromptFate::Active && !prompt_in_shown(&session, &p.tag) {
                            p.fate = PromptFate::StoppedByUser;
                        }
                    }
                }

                if ev == EventKind::TabCloseImmediateReopen {
                    st.close_tab_now(id);
                } else {
                    st.close_all_native_tabs();
                    drop(st);
                    st = make_state();
                }
                if fault.is_some_and(Fault::holds_listing) {
                    let_go(&dir, &shells);
                }

                for sh in &mut shells {
                    if !sh.released && running_shells_before.contains(&sh.tag) {
                        sh.killed_by_close_or_undo = true;
                    }
                }
                for m in &mut mcps {
                    if !m.released {
                        m.killed_by_close = true;
                        m.finish = None;
                    }
                }
                for sub in &mut subagents {
                    sub.released = true;
                    if let Some(tx) = sub.release.take() {
                        let _ = tx.send(());
                    }
                }

                // Immediate reopen without waiting for background close!
                id = st
                    .open_native_agent_tab_with_unsent(&dir, Some(saved_tab.clone()), reopen_draft, reopen_unsent)
                    .unwrap();
                let reopen_deadline = Instant::now() + Duration::from_secs(15);
                while !tab_ready(&st, id) {
                    if Instant::now() >= reopen_deadline {
                        fail(&format!("{ev:?}: reopened tab never became ready"), &trace);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    tick(&mut st);
                }
                let reopened = st.native_session(id).unwrap();
                if fault == Some(Fault::ChildCloseBeforeListed) {
                    std::fs::write(dir.join(REOPENED), "1").unwrap();
                }
                if let Err(err) = reopened.writer_status() {
                    fail(&format!("{ev:?}: immediate reopen ended read-only: {err}"), &trace);
                }
                // Rule 3: unanswered parent permission asks AND question forms survive close and reopen.
                if !parent_asks_before.is_empty() {
                    let asks_after: Vec<(String, bool)> =
                        open_asks(&st, id).into_iter().filter(|(_, _, c)| !*c).map(|(k, f, _)| (k.id, f)).collect();
                    for (aid, is_form) in &parent_asks_before {
                        if !asks_after.iter().any(|(id_after, f_after)| id_after == aid && f_after == is_form) {
                            fail(
                                &format!(
                                    "Rule 3: {ev:?} lost unanswered parent ask ({aid}, is_form={is_form}); after={asks_after:?}"
                                ),
                                &trace,
                            );
                        }
                    }
                }
                // Rule 2: nothing runs on after close or exit, and interrupted shells/calls are
                // recorded as Lost. If a recently released shell or MCP call had not finished yet
                // when close ran and was recorded as Lost/Killed, reflect that recorded fate.
                let reopened_shells = reopened.shells();
                for sh in &reopened_shells {
                    if sh.ended.is_none() {
                        fail(&format!("Rule 2: {ev:?} shell {} still running after close+reopen", sh.id), &trace);
                    }
                }
                // One that was listed after the last look at the list has no ID here yet.
                for sh in shells.iter_mut().filter(|sh| sh.shell_id.is_none()) {
                    sh.shell_id = reopened_shells.iter().find(|s| sh.is_titled(s)).map(|s| s.id.clone());
                }
                for sh in &mut shells {
                    if let Some(sid) = &sh.shell_id
                        && reopened_shells.iter().any(|s| {
                            s.id == *sid
                                && matches!(
                                    s.ended,
                                    Some((
                                        claude_switch_agent::tools::shells::Ending::Lost
                                            | claude_switch_agent::tools::shells::Ending::Killed,
                                        _
                                    ))
                                )
                        })
                    {
                        if sh.released {
                            sh.recorded_lost_after_release = true;
                        } else {
                            sh.killed_by_close_or_undo = true;
                        }
                    }
                }
                for m in &mut mcps {
                    if reopened_shells.iter().any(|s| {
                        s.id == m.call_id
                            && matches!(
                                s.ended,
                                Some((
                                    claude_switch_agent::tools::shells::Ending::Lost
                                        | claude_switch_agent::tools::shells::Ending::Killed,
                                    _
                                ))
                            )
                    }) {
                        m.killed_by_close = true;
                    }
                }
                // The tab does not wait for its closed subagents before it opens again: a child's call
                // has its answer once the child is over.
                if let Some(closed) = &closed
                    && shells.iter().any(|sh| sh.from_child && !sh.killed_by_close_or_undo)
                {
                    let over = Instant::now() + Duration::from_secs(15);
                    while closed.has_active_children() {
                        if Instant::now() >= over {
                            fail(&format!("Rule 2: {ev:?} left a subagent running: {:?}", closed.children()), &trace);
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                // What the model is told is in the reopened history; a child's is in the child's own.
                let stopped = |sh: &TrackedShell| {
                    let caller = if sh.from_child { closed.as_ref() } else { Some(&reopened) };
                    caller.is_some_and(|session| stopped_unlisted(session, &reopened_shells, sh))
                };
                running_shells_before.extend(mark_stopped_unlisted(&mut shells, stopped, fault, &dir));
                for tag in &running_shells_before {
                    let _ = std::fs::write(dir.join(format!("end_{tag}")), "1");
                }
                if !running_shells_before.is_empty() {
                    std::thread::sleep(Duration::from_millis(80));
                    for tag in &running_shells_before {
                        if dir.join(format!("escaped_{tag}")).exists() {
                            fail(&format!("Rule 2: {ev:?} shell {tag} kept running after close!"), &trace);
                        }
                    }
                }
                // Rule 7: reopened history equals what was shown (including thoughts, tool inputs,
                // draft, and held unsent prompts).
                if let Some(before) = snap_before {
                    let mut after = snapshot_tab(&st, id).unwrap();
                    if fault == Some(Fault::Rule7CorruptReopenHistory) {
                        after.shown.push(ShownItem { kind: "thought".into(), text: "CORRUPTED".into() });
                    }
                    let after_non_trailing_bg = if after.shown.len() >= before.shown.len()
                        && after.shown[before.shown.len()..].iter().all(|item| item.kind == "background")
                    {
                        &after.shown[..before.shown.len()]
                    } else {
                        &after.shown[..]
                    };
                    if after_non_trailing_bg != before.shown.as_slice() {
                        fail(
                            &format!(
                                "Rule 7: {ev:?} reopened shown mismatch\nbefore: {:?}\nafter:  {:?}",
                                before.shown, after.shown
                            ),
                            &trace,
                        );
                    }
                    if after.draft != before.draft {
                        fail(
                            &format!(
                                "Rule 7: {ev:?} reopened draft mismatch\nbefore: {:?}\nafter:  {:?}",
                                before.draft, after.draft
                            ),
                            &trace,
                        );
                    }
                    if after.held != before.held {
                        fail(
                            &format!(
                                "Rule 7: {ev:?} reopened held drafts mismatch\nbefore: {:?}\nafter:  {:?}",
                                before.held, after.held
                            ),
                            &trace,
                        );
                    }
                }
                chosen_endpoint = saved_tab.endpoint.clone();
                chosen_url = url_for_name(&chosen_endpoint, &b_url);
                selection_invalid = st.native_meter(id).is_some_and(|m| m.is_selection_invalid());
                stopped_quiet = false;
                reopened_quiet = true;
                handover_held_quiet = false;
                last_session_id = saved_tab.session;
            }
        }

        observe_handover_and_shells(
            &mut st,
            id,
            &mut prompts,
            &mut shells,
            &mut mcps,
            &mut handovers,
            &mut last_session_id,
            &mut handover_held_quiet,
            &mut handover_summary_held,
            &mut selection_invalid,
            &trace,
        );
        check_step_invariants(&mut st, id, &prompts, &shells, &trace);
        // After the last look at the tab: each look may carry the model change out.
        follow_refused_switch(&mut st, id, &mut prompts, &mut chosen_endpoint, &mut chosen_url);
    }

    // === END-OF-SEQUENCE SETTLE & FINAL INVARIANT VERIFICATION ===
    for sh in &mut shells {
        if !sh.released {
            sh.released = true;
            let _ = std::fs::write(dir.join(format!("end_{}", sh.tag)), "1");
        }
    }
    for m in &mut mcps {
        if !m.released && !m.killed_by_close {
            m.released = true;
            if let Some(finish) = m.finish.take() {
                finish();
            }
        }
    }
    for sub in &mut subagents {
        if !sub.released {
            sub.released = true;
            if let Some(tx) = sub.release.take() {
                let _ = tx.send(());
            }
        }
    }
    if selection_invalid {
        if st.native_meter(id).is_some_and(|m| m.change_refused().is_some()) {
            st.cancel_native_handover(id);
            for h in handovers.iter_mut().filter(|h| **h == HandoverState::Pending) {
                *h = HandoverState::Cancelled;
            }
        }
        if let Some(pane) = st.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
            pane.pick_native_model(ModelRef { provider: pool.a_name.clone(), id: "sonnet".into(), variant: None });
        }
        st.switch_native_models();
    }

    // Rule 6: with all fake work finished, the tab MUST come to rest within a bounded time limit
    // AND have no stranded outgoing prompts (`Sending`/`Queued`). Use a generous calm window
    // (> 5x TEST_GATHER_DELAY) when background work ran so CPU contention across parallel workers
    // never exits before a legitimate wake_soon() timer fires.
    let calm_window = if !shells.is_empty() || !mcps.is_empty() || !subagents.is_empty() {
        Duration::from_millis(350)
    } else {
        Duration::from_millis(40)
    };
    let mut rest_deadline = Instant::now() + Duration::from_secs(15);
    let mut slow = None;
    let mut calm_since: Option<Instant> = None;
    loop {
        observe_handover_and_shells(
            &mut st,
            id,
            &mut prompts,
            &mut shells,
            &mut mcps,
            &mut handovers,
            &mut last_session_id,
            &mut handover_held_quiet,
            &mut handover_summary_held,
            &mut selection_invalid,
            &trace,
        );
        for (key, is_form, is_child) in open_asks(&st, id) {
            answer_open_ask(&mut st, id, key, is_form, is_child, true);
        }
        if let Some(session) = st.native_session(id)
            && !session.is_running()
            && !session.is_asking()
            && session.staged().is_some()
            && session.redo(false).is_ok()
        {
            for p in &mut prompts {
                if p.fate == PromptFate::Undone
                    && let Some(prev) = p.before_undo.take()
                {
                    p.fate = prev;
                }
            }
        }
        check_step_invariants(&mut st, id, &prompts, &shells, &trace);
        // After the last look at the tab: each look may carry the model change out.
        follow_refused_switch(&mut st, id, &mut prompts, &mut chosen_endpoint, &mut chosen_url);
        let outgoing_at_rest = st
            .tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.attention_status())
            .is_some_and(|s| s.outgoing.iter().all(|o| !matches!(o.state, SendState::Sending | SendState::Queued)));
        let at_rest = outgoing_at_rest
            && st.native_session(id).is_some_and(|s| {
                !s.is_running()
                    && !s.is_asking()
                    && !s.has_active_children()
                    && s.staged().is_none()
                    && s.shells().iter().all(|sh| sh.ended.is_some())
            })
            && st.native_lives.get(&id).is_some_and(|l| {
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
            // The whole computer can hold up the start of a process for ten seconds and more. A tab
            // that waits for one is slow; one whose work does not come at all is stuck.
            let state = unrest(&st, id, &dir);
            if let Some(before) = slow {
                fail(
                    &format!(
                        "Rule 6: tab did not come to rest within 15s, nor in 20 more\n{before}  20 s later:\n{state}"
                    ),
                    &trace,
                );
            }
            slow = Some(state);
            rest_deadline += Duration::from_secs(20);
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    if let Some(state) = slow {
        report_slow(&format!(
            "seq={seq_idx} came to rest only {} ms after the 15 s it has. At 15 s:\n{state}",
            (Instant::now() + Duration::from_secs(20)).duration_since(rest_deadline).as_millis()
        ));
    }

    if fault == Some(Fault::Rule6StrandedOutgoing) {
        // Deliberate Rule 6 fault: inject a stranded Held message that was never held by Stop/invalidation.
        if let Some(pane) = st.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
            pane.hold_native_messages(vec![Unsent::new("stranded_1", "[P:ghost] stranded")]);
        }
        tick(&mut st);
    }

    // Rule 5 final check: every requested handover must have ended as Started, Cancelled, or Refused
    // — ZERO Pending (silently dropped) handovers allowed.
    if handovers.contains(&HandoverState::Pending) {
        fail(
            &format!("Rule 5: requested handover was silently dropped (still Pending at rest): {handovers:?}"),
            &trace,
        );
    }

    // Rule 1 & Rule 6 final per-prompt check.
    {
        let final_session = st.native_session(id).unwrap();
        let outgoing = st
            .tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.attention_status())
            .map(|s| s.outgoing.clone())
            .unwrap_or_default();
        let draft_text = st
            .tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.draft())
            .map(|d| d.prompt.full)
            .unwrap_or_default();

        // Rule 6: every held outgoing entry at rest must belong to a prompt that was legitimately
        // held by invalidation or Stop (never a stranded Active or unknown prompt).
        for o in &outgoing {
            if matches!(o.state, SendState::Sending | SendState::Queued) {
                fail(&format!("Rule 6: outgoing prompt stranded in {:?} at rest: {:?}", o.state, o.text.full), &trace);
            }
            if o.state == SendState::Held {
                let expected_held = (o.text.handover && (handover_held_quiet || handover_summary_held))
                    || (!o.text.handover
                        && extract_last_tag(&o.text.full, "[P:").is_some_and(|tag| {
                            prompts.iter().any(|p| {
                                p.tag == tag
                                    && matches!(
                                        p.fate,
                                        PromptFate::HeldByInvalidation
                                            | PromptFate::ActiveOrHeldOnEndpointChange
                                            | PromptFate::StoppedByUser
                                            | PromptFate::HeldByHandover
                                            | PromptFate::HeldByRepick
                                            | PromptFate::HeldByUndoCommit
                                    )
                            })
                        }));
                if !expected_held {
                    fail(
                        &format!(
                            "Rule 6: unexpected stranded Held prompt in outgoing at rest: {:?} (notice={:?} info={:?} invalid={} ep_changed={:?} switch={:?} live_ep={:?} fate={:?})",
                            o.text.full,
                            st.tabs
                                .get(id)
                                .and_then(|t| t.opencode_chat.as_ref())
                                .and_then(|p| p.attention_status())
                                .and_then(|s| s.notice.clone()),
                            st.info.as_ref().map(|i| i.title()),
                            selection_invalid,
                            st.native_meter(id).map(|m| m.endpoint_changed.load(std::sync::atomic::Ordering::Acquire)),
                            st.native_meter(id).map(|m| m.switch.lock().unwrap().clone()),
                            st.native_lives.get(&id).and_then(|l| l.endpoint.as_ref().map(|e| (&e.name, &e.base_url))),
                            extract_last_tag(&o.text.full, "[P:")
                                .and_then(|t| prompts.iter().find(|p| p.tag == t).map(|p| p.fate)),
                        ),
                        &trace,
                    );
                }
            }
        }

        // Rule 1: check every single tracked prompt by its exact fate.
        for p in &prompts {
            let needle = format!("[P:{}]", p.tag);
            let in_shown = prompt_in_shown(&final_session, &p.tag);
            let in_outgoing = outgoing.iter().any(|o| o.text.full.contains(&needle));
            let in_draft = draft_text.contains(&needle);
            match p.fate {
                PromptFate::Active => {
                    if !in_shown {
                        fail(
                            &format!(
                                "Rule 1: Active prompt {} was lost (in_shown=false, in_outgoing={in_outgoing}, in_draft={in_draft})",
                                p.tag
                            ),
                            &trace,
                        );
                    }
                }
                PromptFate::HeldByInvalidation
                | PromptFate::ActiveOrHeldOnEndpointChange
                | PromptFate::StoppedByUser
                | PromptFate::HeldByHandover
                | PromptFate::HeldByRepick
                | PromptFate::HeldByUndoCommit
                | PromptFate::ReturnedToDraft => {
                    if !in_shown && !in_outgoing && !in_draft {
                        fail(
                            &format!(
                                "Rule 1: {:?} prompt {} vanished completely (not in shown, outgoing, or draft)",
                                p.fate, p.tag
                            ),
                            &trace,
                        );
                    }
                }
                PromptFate::Undone => {
                    if in_shown {
                        fail(&format!("Rule 1: permanently Undone prompt {} still present in shown", p.tag), &trace);
                    }
                }
                PromptFate::BeforeHandover => {}
            }
        }
    }

    // Rule 2 final check: every background work item that ran and finished normally in the final
    // session (not killed by close/undo, not paused by Stop) MUST deliver its notice EXACTLY ONCE
    // (missing notice fails AND duplicate notice fails!).
    {
        let final_session = st.native_session(id).unwrap();
        let final_outgoing = st
            .tabs
            .get(id)
            .and_then(|t| t.opencode_chat.as_ref())
            .and_then(|p| p.attention_status())
            .map(|s| s.outgoing.clone())
            .unwrap_or_default();
        // A prompt sent after `EndpointReplacedInSettings` on an active tab whose deferred key was
        // replaced fails its turn (`finish(End::Failed)` -> `state.quiet = true`) and stays Held in
        // `outgoing`. Unless a later user prompt ran in `shown`, the session rightly stays quiet.
        let failed_turn_quiet = prompts.iter().enumerate().any(|(idx, p)| {
            p.fate == PromptFate::ActiveOrHeldOnEndpointChange
                && final_outgoing
                    .iter()
                    .any(|o| o.state == SendState::Held && o.text.full.contains(&format!("[P:{}]", p.tag)))
                && !prompts[idx + 1..].iter().any(|later| prompt_in_shown(&final_session, &later.tag))
        });
        for sh in &shells {
            if !sh.observed_started || sh.before_handover {
                continue;
            }
            let marker = format!("BG_OUT_{}", sh.tag);
            let mut count = count_bg_notices_in_session(&final_session, &marker);
            if fault == Some(Fault::Rule2MissingNotice) && !sh.killed_by_close_or_undo && !sh.paused_by_stop {
                count = 0;
            }
            if sh.killed_by_close_or_undo
                || sh.recorded_lost_after_release
                || sh.paused_by_stop
                || handover_held_quiet
                || reopened_quiet
                || failed_turn_quiet
            {
                if count > 1 {
                    fail(&format!("Rule 2: killed/paused/quiet shell {} delivered {count} notices", sh.tag), &trace);
                }
            } else if count != 1 {
                let shown_summary: Vec<String> =
                    final_session.shown().into_iter().map(|s| format!("{:?}", s.kind)).collect();
                let out_summary: Vec<String> =
                    final_outgoing.iter().map(|o| format!("{:?}:{}", o.state, o.text.full)).collect();
                let before = unrest(&st, id, &dir);
                let late = comes_late(&mut st, |st| {
                    st.native_session(id).is_some_and(|s| count_bg_notices_in_session(&s, &marker) == 1)
                });
                fail(
                    &format!(
                        "{before}  the notice {late}\nRule 2: finished shell {} expected exactly 1 notice (including standalone <task-notification>), got {count} (shells={:?}, msgs={}, outgoing={out_summary:?}, shown={shown_summary:?})",
                        sh.tag,
                        final_session.shells(),
                        final_session.conversation().messages().len()
                    ),
                    &trace,
                );
            }
        }
        for m in &mcps {
            if m.before_handover {
                continue;
            }
            let marker = format!("REPORT_{}", m.job);
            let count = count_bg_notices_in_session(&final_session, &marker);
            if m.killed_by_close || m.paused_by_stop || handover_held_quiet || reopened_quiet || failed_turn_quiet {
                if count > 1 {
                    fail(&format!("Rule 2: closed/paused/quiet MCP {} delivered {count} notices", m.job), &trace);
                }
            } else if count != 1 {
                let out_summary: Vec<String> =
                    final_outgoing.iter().map(|o| format!("{:?}:{}", o.state, o.text.full)).collect();
                let before = unrest(&st, id, &dir);
                let late = comes_late(&mut st, |st| {
                    st.native_session(id).is_some_and(|s| count_bg_notices_in_session(&s, &marker) == 1)
                });
                fail(
                    &format!(
                        "Rule 2: finished MCP call {} ({}) expected exactly 1 notice, got {count} (shells={:?}, outgoing={out_summary:?})\n{before}  the notice {late}",
                        m.job,
                        m.call_id,
                        final_session.shells(),
                    ),
                    &trace,
                );
            }
        }
    }

    // Rule 7 final check: final close + immediate reopen equals what was shown (thoughts, tool
    // inputs, draft, AND held drafts) and stays writable.
    let final_tab = st.tabs.get(id).unwrap().native.clone().unwrap();
    let final_snap = snapshot_tab(&st, id).unwrap();
    let (final_draft, final_unsent) = held_unsent_for_reopen(&st, id);
    st.close_tab_now(id);
    let reopened_id = st.open_native_agent_tab_with_unsent(&dir, Some(final_tab), final_draft, final_unsent).unwrap();
    let reopen_deadline = Instant::now() + Duration::from_secs(15);
    while !tab_ready(&st, reopened_id) {
        if Instant::now() >= reopen_deadline {
            fail("Rule 7: final reopen never became ready", &trace);
        }
        std::thread::sleep(Duration::from_millis(10));
        tick(&mut st);
    }
    let reopened = st.native_session(reopened_id).unwrap();
    if let Err(err) = reopened.writer_status() {
        fail(&format!("Rule 7: final immediate reopen ended read-only: {err}"), &trace);
    }
    let mut reopened_snap = snapshot_tab(&st, reopened_id).unwrap();
    if fault == Some(Fault::Rule7CorruptReopenHistory) {
        reopened_snap.shown.push(ShownItem { kind: "thought".into(), text: "CORRUPTED".into() });
    }
    let reopened_non_trailing_bg = if reopened_snap.shown.len() >= final_snap.shown.len()
        && reopened_snap.shown[final_snap.shown.len()..].iter().all(|item| item.kind == "background")
    {
        &reopened_snap.shown[..final_snap.shown.len()]
    } else {
        &reopened_snap.shown[..]
    };
    if reopened_non_trailing_bg != final_snap.shown.as_slice() {
        fail(
            &format!(
                "Rule 7: final reopened shown mismatch\nbefore: {:?}\nafter:  {:?}",
                final_snap.shown, reopened_snap.shown
            ),
            &trace,
        );
    }
    if reopened_snap.draft != final_snap.draft {
        fail(
            &format!(
                "Rule 7: final reopened draft mismatch\nbefore: {:?}\nafter:  {:?}",
                final_snap.draft, reopened_snap.draft
            ),
            &trace,
        );
    }
    if reopened_snap.held != final_snap.held {
        fail(
            &format!(
                "Rule 7: final reopened held drafts mismatch\nbefore: {:?}\nafter:  {:?}",
                final_snap.held, reopened_snap.held
            ),
            &trace,
        );
    }
    st.close_all_native_tabs();
    drop(st);
    for h in side_threads {
        let _ = h.join();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn random_test_invariants_catch_every_deliberate_fault() {
    let pool = WorkerPool::new(900);
    let cases: &[(&str, Fault, Vec<EventKind>, &str)] = &[
        ("Rule 1 (dropped prompt)", Fault::Rule1DropPrompt, vec![EventKind::Send], "Rule 1:"),
        ("Rule 1 (wrong endpoint)", Fault::Rule1WrongEndpoint, vec![EventKind::Send], "Rule 1:"),
        (
            "Rule 2 (missing bg notice)",
            Fault::Rule2MissingNotice,
            vec![EventKind::BgShellStart, EventKind::BgShellEnd],
            "Rule 2:",
        ),
        (
            "Rule 2 (a running command missing from the Shells panel)",
            Fault::Rule2MissingFromPanel,
            vec![EventKind::BgShellStart],
            "missing from Shells panel",
        ),
        (
            "Rule 2 (a command that was refused a place in the list runs on)",
            Fault::Rule2UnlistedRunsOn,
            vec![EventKind::BgShellStart, EventKind::TabCloseImmediateReopen, EventKind::Send],
            "kept running after close",
        ),
        (
            "Rule 3 (dropped ask on close)",
            Fault::Rule3DropAskOnClose,
            vec![EventKind::PermissionAsk, EventKind::TabCloseImmediateReopen],
            "Rule 3:",
        ),
        (
            "Rule 4 (automatic send after Stop)",
            Fault::Rule4WakeAfterStop,
            vec![EventKind::Send, EventKind::Stop],
            "Rule 4:",
        ),
        (
            "Rule 5 (dropped handover)",
            Fault::Rule5DropHandover,
            vec![EventKind::Send, EventKind::HandoverRequest],
            "Rule 5:",
        ),
        ("Rule 6 (stranded outgoing)", Fault::Rule6StrandedOutgoing, vec![EventKind::Send], "Rule 6:"),
        (
            "Rule 7 (reopened thought/history mismatch)",
            Fault::Rule7CorruptReopenHistory,
            vec![EventKind::Send],
            "Rule 7:",
        ),
    ];
    for (idx, (label, fault, events, expected)) in cases.iter().enumerate() {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_sequence_inner(&pool, 0xFACE_0001, idx, Some(events.clone()), Some(*fault));
        }));
        let err = res.expect_err(&format!("{label}: deliberate fault was NOT caught!"));
        let msg = err
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| err.downcast_ref::<&str>().copied())
            .unwrap_or("<non-string panic>");
        assert!(msg.contains(expected), "{label}: expected panic containing {expected:?}, got:\n{msg}");
    }
}

/// A close or a Stop that comes between the start of a command's process and its listing: the
/// command is ended, its call says so, and no notice is owed for it.
#[test]
fn a_command_stopped_before_it_is_listed_ends_and_owes_no_notice() {
    let pool = WorkerPool::new(901);
    for (idx, (fault, start, event)) in [
        (Fault::CloseBeforeListed, EventKind::BgShellStart, EventKind::TabCloseImmediateReopen),
        (Fault::StopBeforeListed, EventKind::BgShellStart, EventKind::Stop),
        (Fault::ChildCloseBeforeListed, EventKind::SubagentStartShell, EventKind::TabCloseImmediateReopen),
    ]
    .into_iter()
    .enumerate()
    {
        run_sequence_inner(&pool, 0xFACE_0002, idx, Some(vec![start, event, EventKind::Send]), Some(fault));
    }
}

/// A model change that is refused leaves the tab where it was. What was sent for the other model
/// stays held, and what is sent afterwards goes to the endpoint the tab is on.
#[test]
fn a_refused_model_change_keeps_the_tabs_endpoint_and_holds_what_was_sent_for_the_other() {
    use EventKind::{ModelSwitch, PermissionAsk, PermissionOrFormAnswer, Send};
    let pool = WorkerPool::new(902);
    let runs = [
        vec![Send, ModelSwitch, Send, Send, Send],
        vec![PermissionAsk, ModelSwitch, Send, PermissionOrFormAnswer, Send, Send],
        vec![Send, ModelSwitch, ModelSwitch, Send, ModelSwitch, Send, Send],
    ];
    for (idx, events) in runs.into_iter().enumerate() {
        run_sequence_inner(&pool, 0xFACE_0003, idx, Some(events), Some(Fault::RefusedSwitch));
        super::keys::NEXT_LOADER.take();
    }
}

#[test]
fn randomised_native_tab_lifecycle() {
    let sequences =
        std::env::var("CS_RANDOM_SEQUENCES").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(DEFAULT_SEQUENCES);
    let base_seed = std::env::var("CS_RANDOM_SEED")
        .ok()
        .and_then(|s| {
            let trimmed = s.trim();
            if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
                u64::from_str_radix(hex, 16).ok()
            } else {
                trimmed.parse::<u64>().ok()
            }
        })
        .unwrap_or(DEFAULT_SEED);
    let only_seq = std::env::var("CS_RANDOM_ONLY_SEQ").ok().and_then(|v| v.parse::<usize>().ok());
    let default_threads = if cfg!(windows) { 2 } else { 4 };
    let threads = std::env::var("CS_RANDOM_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(default_threads)
        .max(1)
        .min(sequences.max(1));

    let started = Instant::now();
    if let Some(seq) = only_seq {
        let pool = WorkerPool::new(0);
        run_sequence_inner(&pool, base_seed, seq, None, None);
        eprintln!(
            "randomised_native_tab_lifecycle: seq={seq} passed in {:.2}s (seed=0x{base_seed:016x})",
            started.elapsed().as_secs_f64()
        );
        return;
    }

    let next_seq = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut handles = Vec::with_capacity(threads);
    for worker_idx in 0..threads {
        let next_seq = next_seq.clone();
        let failed = failed.clone();
        handles.push(
            std::thread::Builder::new()
                .name(format!("rand-tab-w{worker_idx}"))
                .spawn(move || {
                    let pool = WorkerPool::new(worker_idx);
                    loop {
                        if failed.load(std::sync::atomic::Ordering::Acquire) {
                            break;
                        }
                        let seq = next_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if seq >= sequences {
                            break;
                        }
                        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            run_sequence_inner(&pool, base_seed, seq, None, None);
                        }));
                        if let Err(payload) = res {
                            failed.store(true, std::sync::atomic::Ordering::Release);
                            std::panic::resume_unwind(payload);
                        }
                    }
                })
                .unwrap(),
        );
    }

    let mut first_panic = None;
    for h in handles {
        if let Err(p) = h.join()
            && first_panic.is_none()
        {
            first_panic = Some(p);
        }
    }
    if let Some(p) = first_panic {
        std::panic::resume_unwind(p);
    }
    let slow = SLOW.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        slow <= MOST_SLOW,
        "{slow} of {sequences} sequences came to rest only after 15 s (at most {MOST_SLOW} may); the reports above say \
         what each waited for (seed=0x{base_seed:016x})"
    );
    eprintln!(
        "randomised_native_tab_lifecycle: {sequences}/{sequences} passed in {:.2}s (seed=0x{base_seed:016x}, threads={threads})",
        started.elapsed().as_secs_f64()
    );
}

#[test]
fn randomised_native_tab_clear_lifecycle() {
    let pool = WorkerPool::new(0);
    let scripts: &[&[EventKind]] = &[
        &[
            EventKind::Send,
            EventKind::BgShellStart,
            EventKind::Clear,
            EventKind::Send,
            EventKind::TabCloseImmediateReopen,
        ],
        &[EventKind::Send, EventKind::McpCallStart, EventKind::ModelSwitch, EventKind::Clear, EventKind::Send],
        &[EventKind::PermissionAsk, EventKind::Clear, EventKind::Send, EventKind::AppExitAndRestart],
        &[EventKind::Send, EventKind::HandoverRequest, EventKind::Clear, EventKind::Send],
    ];
    for (idx, script) in scripts.iter().enumerate() {
        run_sequence_inner(&pool, DEFAULT_SEED, 10_000 + idx, Some(script.to_vec()), None);
    }
}
